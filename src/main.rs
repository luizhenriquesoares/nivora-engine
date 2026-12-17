mod checkpoint;
mod fast;
mod layered;
mod replay;
mod reuse;
use std::{
    env, fs,
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    process::ExitCode,
    time::Instant,
};
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const HELP: &str = "nivora convert INPUT.laz --output OUT.copc.laz [--wkt FILE] [--spill-dir DIR] [--node-size 100000] [--packed-mib 1024] [--threads N] [--compact | --disk] [--ram-mib 1228] [--resume | --reuse | --plan]\nnivora replay INPUT.laz [--wkt FILE] [--shift-x METRES] [--compact]";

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
    let mut resume = false;
    let (mut plan, mut reuse) = (false, false);
    let mut budget = 1024u64;
    let mut ram = None::<u64>;
    let mut threads = std::thread::available_parallelism()
        .map_or(1, usize::from)
        .min(256);
    let mut compact = false;
    let mut disk_only = false;
    let mut args = env::args().skip(1);
    let action = args.next();
    let replay = action.as_deref() == Some("replay");
    match action.as_deref() {
        Some("convert" | "replay") => (),
        Some("--help" | "-h") => {
            println!("{HELP}");
            return Ok(());
        }
        _ => return Err(HELP.into()),
    }
    let mut shift = 0.0f64;
    let input = PathBuf::from(args.next().ok_or(HELP)?);
    let (mut output, mut wkt, mut spill, mut size) = (None, None, None, 100000u32);
    while let Some(k) = args.next() {
        match k.as_str() {
            "--disk" => {
                disk_only = true;
                continue;
            }
            "--compact" => {
                compact = true;
                continue;
            }
            "--plan" => {
                plan = true;
                continue;
            }
            "--resume" => {
                resume = true;
                reuse = true;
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
            "--shift-x" if replay => shift = v.parse()?,
            "--packed-mib" => budget = v.parse()?,
            "--threads" => threads = v.parse()?,
            "--ram-mib" => ram = Some(v.parse()?),
            "--wkt" => wkt = Some(fs::read_to_string(v)?),
            "--spill-dir" => spill = Some(PathBuf::from(v)),
            "--node-size" => size = v.parse()?,
            _ => return Err(HELP.into()),
        }
    }
    if replay && (output.is_some() || reuse || plan || !shift.is_finite() || shift.abs() > 1e7) {
        return Err(HELP.into());
    }
    let out = if replay {
        PathBuf::from("discard.copc.laz")
    } else {
        output.ok_or(HELP)?
    };
    if size == 0 || !out.to_string_lossy().ends_with(".copc.laz") {
        return Err(HELP.into());
    }
    if (plan && reuse) || (compact && disk_only) {
        return Err(HELP.into());
    }
    if !replay && !plan && !reuse && out.try_exists()? {
        return Err("destination already exists".into());
    }
    let parent = out
        .parent()
        .filter(|x| !x.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let start = Instant::now();
    // A compact run can revisit any source block after the first pass.
    let original = fs::metadata(&input)?;
    let reader = las::Reader::from_path(&input)?;
    let h = reader.header();
    let n = h.number_of_points();
    if n == 0 {
        return Err("empty cloud".into());
    }
    let fmt = h.point_format();
    if h.version() != las::Version::new(1, 4) || !fmt.is_extended || fmt.has_waveform {
        return Err("requires LAS 1.4 point format 6, 7 or 8".into());
    }
    let base = (fmt.len() - fmt.extra_bytes) as usize;
    if !matches!(base, 30 | 36 | 38) {
        return Err("unsupported record width".into());
    }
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
    if threads == 0 || threads > 256 {
        return Err("threads must be 1..256".into());
    }
    if let Some(mib) = ram {
        if mib < 512 {
            return Err("minimum RAM hint is 512 MiB".into());
        }
        let block_mib = (fmt.len() as u64 * 100000).div_ceil(1048576);
        let node_mib = (fmt.len() as u64 * size as u64).div_ceil(1048576);
        let per_lane = 16 + block_mib + node_mib;
        threads = threads.min(((mib - 320) / per_lane).max(1) as usize);
        budget = budget.min((mib - 128).saturating_mul(4) / 5);
        if !disk_only && record_bytes > budget.saturating_mul(1048576) {
            compact = true;
        }
    }
    rayon::ThreadPoolBuilder::new()
        .num_threads(threads)
        .build_global()?;
    let packed = !disk_only
        && !compact
        && record_bytes <= budget.saturating_mul(1048576)
        && n <= u32::MAX as u64
        && h.version() == las::Version::new(1, 4);
    if !packed && (fmt.len() as u64 * size as u64 > 64 * 1024 * 1024 || fmt.len() > 1024) {
        return Err("disk mode requires records <= 1024 bytes and nodes <= 64 MiB".into());
    }
    let route = if packed {
        "memory"
    } else if compact {
        "compact"
    } else {
        "disk"
    };
    let subtree = fast::subtree_bytes(ram, fmt.len() as usize, size as usize);
    if plan {
        println!(
            "{}",
            serde_json::json!({"global_index_bits":64,"subtree_record_budget":subtree,"engine":env!("CARGO_PKG_VERSION"),"points":n,"record_bytes":record_bytes,"packed_budget_mib":budget,"route":route,"node_size":size,"threads":rayon::current_num_threads()})
        );
        return Ok(());
    }
    if replay {
        let mut sink = replay::Counter::default();
        fast::convert(
            &input,
            &mut sink,
            h,
            crs,
            size as usize,
            None,
            (!packed).then(|| spill.as_deref().unwrap_or(parent)),
            shift,
            compact,
            subtree,
        )?;
        println!(
            "{}",
            serde_json::json!({"points":n,"output_bytes":sink.len,"shift_x":shift,"route":route})
        );
        return Ok(());
    }
    let mut cache = None;
    let job = if reuse {
        let job = reuse::Job::start(&input, &out, crs, size, route)?;
        if resume
            && (!out.try_exists()?
                || out
                    .with_extension("laz.checkpoints")
                    .join("manifest.json")
                    .is_file())
        {
            let c = checkpoint::Cache::open(&out, parent, &job.key)?;
            let pending = c.dir.join("pending.json");
            if out.try_exists()? && !job.receipt_exists()? && pending.is_file() {
                job.recover_receipt(&out, &pending, n)?;
            }
            cache = Some(c);
        }
        if job.hit(&out)? {
            if let Some(c) = &cache {
                c.finish()
            }
            check(&out, n)?;
            println!("reused verified output: {n} points");
            return Ok(());
        }
        Some(job)
    } else {
        None
    };
    let temp = tempfile::Builder::new()
        .prefix(".nivora-tmp-")
        .suffix(".copc.laz")
        .tempfile_in(cache.as_ref().map_or(parent, |c| c.dir.as_path()))?
        .into_temp_path();
    let disk = (!packed).then(|| spill.as_deref().unwrap_or(parent));
    fast::convert(
        &input,
        fs::File::create(&temp)?,
        h,
        crs,
        size as usize,
        cache.as_ref(),
        disk,
        0.,
        compact,
        subtree,
    )?;
    if compact {
        let current = fs::metadata(&input)?;
        if original.len() != current.len() || original.modified()? != current.modified()? {
            return Err("input changed during compact conversion".into());
        }
    }
    check(&temp, n)?;
    let bytes = fs::metadata(&temp)?.len();
    if let Some(job) = job.as_ref() {
        let receipt = job.prepare(&temp, parent)?;
        if let Some(c) = &cache {
            fs::File::open(&temp)?.sync_all()?;
            let mut pending = tempfile::Builder::new()
                .prefix(".nivora-tmp-")
                .tempfile_in(&c.dir)?;
            std::io::copy(&mut receipt.reopen()?, &mut pending)?;
            pending.as_file().sync_all()?;
            pending.persist(c.dir.join("pending.json"))?;
        }
        temp.persist_noclobber(&out)?;
        job.finish(receipt)?;
        if let Some(c) = &cache {
            c.finish()
        }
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
