mod fast;
mod reuse;
use copc_core::{LasPointRecord, NeverCancel, StreamingLayout};
use copc_writer::{CopcWriteMetadata, CopcWriterParams, write_streaming_with_cancel};
use std::{
    env, fs,
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    process::ExitCode,
    time::Instant,
};
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const HELP: &str = "nivora convert INPUT.laz --output OUT.copc.laz [--wkt FILE] [--spill-dir DIR] [--node-size 100000] [--packed-mib 1024] [--threads N] [--reuse | --plan]";

// LAS 1.4 formats 6–8. Read the original bytes because las::Point normalizes
// class 12 to class 1 and sets overlap, even in extended point formats.
fn decode(b: &[u8], t: &las::Vector<las::Transform>, base: usize) -> LasPointRecord {
    let word = |i: usize| u16::from_le_bytes([b[i], b[i + 1]]);
    let coord = |i: usize| i32::from_le_bytes(b[i..i + 4].try_into().unwrap());
    LasPointRecord {
        x: t.x.direct(coord(0)),
        y: t.y.direct(coord(4)),
        z: t.z.direct(coord(8)),
        intensity: word(12),
        return_number: b[14] & 15,
        number_of_returns: b[14] >> 4,
        synthetic: b[15] & 1 != 0,
        key_point: b[15] & 2 != 0,
        withheld: b[15] & 4 != 0,
        overlap: b[15] & 8 != 0,
        scan_channel: (b[15] >> 4) & 3,
        scan_direction_flag: b[15] & 64 != 0,
        edge_of_flight_line: b[15] & 128 != 0,
        classification: b[16],
        user_data: b[17],
        scan_angle: (word(18) as i16) as f32 * 0.006,
        point_source_id: word(20),
        gps_time: f64::from_le_bytes(b[22..30].try_into().unwrap()),
        red: if base >= 36 { word(30) } else { 0 },
        green: if base >= 36 { word(32) } else { 0 },
        blue: if base >= 36 { word(34) } else { 0 },
        nir: if base == 38 { word(36) } else { 0 },
        extra_bytes: b[base..].to_vec(),
        ..Default::default()
    }
}
fn check(path: &Path, n: u64) -> Result<()> {
    let mut f = fs::File::open(path)?;
    f.seek(SeekFrom::Start(247))?;
    let mut b = [0; 8];
    f.read_exact(&mut b)?;
    if u64::from_le_bytes(b) != n {
        return Err("point count mismatch".into());
    }
    f.seek(SeekFrom::Start(375))?;
    let mut vlr = [0; 20];
    f.read_exact(&mut vlr)?;
    if &vlr[2..7] != b"copc\0" || vlr[18..] != [1, 0] {
        return Err("missing COPC info".into());
    }
    Ok(())
}
fn run() -> Result<()> {
    let (mut plan, mut reuse) = (false, false);
    let mut budget = 1024u64;
    let mut args = env::args().skip(1);
    match args.next().as_deref() {
        Some("convert") => (),
        Some("--help" | "-h") => {
            println!("{HELP}");
            return Ok(());
        }
        _ => return Err(HELP.into()),
    }
    let input = PathBuf::from(args.next().ok_or(HELP)?);
    let (mut output, mut wkt, mut spill, mut size) = (None, None, None, 100000u32);
    while let Some(k) = args.next() {
        match k.as_str() {
            "--plan" => {
                plan = true;
                continue;
            }
            "--reuse" => {
                reuse = true;
                continue;
            }
            _ => (),
        }
        let v = args.next().ok_or(HELP)?;
        match k.as_str() {
            "--output" | "-o" => output = Some(PathBuf::from(v)),
            "--packed-mib" => budget = v.parse()?,
            "--threads" => rayon::ThreadPoolBuilder::new()
                .num_threads(v.parse()?)
                .build_global()?,
            "--wkt" => wkt = Some(fs::read_to_string(v)?),
            "--spill-dir" => spill = Some(PathBuf::from(v)),
            "--node-size" => size = v.parse()?,
            _ => return Err(HELP.into()),
        }
    }
    let out = output.ok_or(HELP)?;
    if size == 0 || !out.to_string_lossy().ends_with(".copc.laz") {
        return Err(HELP.into());
    }
    if plan && reuse {
        return Err(HELP.into());
    }
    if !plan && !reuse && out.try_exists()? {
        return Err("destination already exists".into());
    }
    let parent = out
        .parent()
        .filter(|x| !x.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let start = Instant::now();
    let mut reader = las::Reader::from_path(&input)?;
    let h = reader.header();
    let n = h.number_of_points();
    if n == 0 {
        return Err("empty cloud".into());
    }
    let fmt = h.point_format();
    if !fmt.is_extended || fmt.has_waveform {
        return Err("requires LAS 1.4 point format 6, 7 or 8".into());
    }
    let base = (fmt.len() - fmt.extra_bytes) as usize;
    if !matches!(base, 30 | 36 | 38) {
        return Err("unsupported record width".into());
    }
    let layout = StreamingLayout::from_las_header(h);
    let t = *h.transforms();
    let mut meta = CopcWriteMetadata::default();
    let embedded = h
        .all_vlrs()
        .find(|v| v.user_id == "LASF_Projection" && v.record_id == 2112)
        .map(|v| std::str::from_utf8(&v.data))
        .transpose()?
        .map(|s| s.trim_end_matches('\0').trim())
        .filter(|s| !s.is_empty());
    let crs = embedded
        .or(wkt.as_deref())
        .ok_or("missing WKT, supply --wkt with verified CRS")?
        .trim();
    if !crs.contains('[') || !crs.ends_with(']') || crs.contains('\0') {
        return Err("invalid WKT".into());
    }
    let record_bytes = n
        .checked_mul(fmt.len() as u64)
        .ok_or("record size overflow")?;
    let packed = record_bytes <= budget.saturating_mul(1048576)
        && n <= u32::MAX as u64
        && h.version() == las::Version::new(1, 4);
    let route = if packed { "memory" } else { "disk" };
    if plan {
        println!(
            "{}",
            serde_json::json!({"engine":env!("CARGO_PKG_VERSION"),"points":n,"record_bytes":record_bytes,"packed_budget_mib":budget,"route":route,"node_size":size,"threads":rayon::current_num_threads()})
        );
        return Ok(());
    }
    let job = if reuse {
        let job = reuse::Job::start(&input, &out, crs, size, route)?;
        if job.hit(&out)? {
            check(&out, n)?;
            println!("reused verified output: {n} points");
            return Ok(());
        }
        Some(job)
    } else {
        None
    };
    meta.wkt_crs = Some(crs.to_owned());
    meta.scale = Some((t.x.scale, t.y.scale, t.z.scale));
    meta.offset = Some((t.x.offset, t.y.offset, t.z.offset));
    meta.file_source_id = h.file_source_id();
    meta.guid = h.guid().to_bytes_le();
    meta.gps_standard_time = h.gps_time_type().is_standard();
    meta.generating_software = Some(concat!("Nivora Engine ", env!("CARGO_PKG_VERSION")).into());
    let temp = tempfile::Builder::new()
        .prefix(".nivora-")
        .suffix(".copc.laz")
        .tempfile_in(parent)?
        .into_temp_path();
    if packed {
        fast::convert(&input, &temp, h, crs, size as usize)?;
    } else {
        let mut batch = las::PointDataBuilder::new().for_header(h).build();
        let width = batch.record_len();
        let mut i = 0;
        let records = std::iter::from_fn(|| {
            if i == batch.len() {
                match reader.fill_points(65536, &mut batch) {
                    Ok(0) => return None,
                    Ok(_) => i = 0,
                    Err(e) => return Some(Err(copc_core::Error::Las(e.to_string()))),
                }
            }
            let b = &batch.raw_bytes()[i * width..(i + 1) * width];
            i += 1;
            Some(Ok(decode(b, &t, base)))
        });
        let work = tempfile::tempdir_in(spill.as_deref().unwrap_or(parent))?;
        write_streaming_with_cancel(
            &temp,
            layout,
            records,
            &CopcWriterParams::new(size),
            &meta,
            work.path(),
            &NeverCancel,
        )?;
    }
    check(&temp, n)?;
    let bytes = fs::metadata(&temp)?.len();
    if let Some(job) = job.as_ref() {
        let receipt = job.prepare(&temp, parent)?;
        temp.persist_noclobber(&out)?;
        job.finish(receipt)?;
    } else {
        temp.persist_noclobber(&out)?;
    }
    println!(
        "{n} points, {bytes} bytes, {:.3} s",
        start.elapsed().as_secs_f64()
    );
    Ok(())
}
fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("nivora: {e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn class_and_overlap_are_independent() {
        for flags in [0u8, 8, 255] {
            for class in [1u8, 12, 95, 255] {
                let mut b = [0; 42];
                b[15] = flags;
                b[16] = class;
                b[36..].copy_from_slice(&[0x34, 0x12, 42, 0, 0, 0]);
                let r = decode(&b, &Default::default(), 38);
                assert_eq!(r.classification, class);
                assert_eq!(r.overlap, flags & 8 != 0);
                assert_eq!(r.scan_channel, (flags >> 4) & 3);
                assert_eq!(r.nir, 0x1234);
                assert_eq!(r.extra_bytes, [42, 0, 0, 0]);
            }
        }
    }
    #[test]
    fn extended_formats() {
        let mut b = [0; 38];
        b[14] = 0x42;
        b[18..20].copy_from_slice(&(-1000i16).to_le_bytes());
        b[30] = 42;
        for base in [30, 36, 38] {
            let p = decode(&b[..base], &Default::default(), base);
            assert_eq!((p.return_number, p.number_of_returns), (2, 4));
            assert_eq!(p.scan_angle, -6.0);
            assert_eq!(p.red, if base == 30 { 0 } else { 42 });
        }
    }
}
