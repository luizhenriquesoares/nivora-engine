//! Legacy input: LAS/LAZ 1.0 to 1.4 with point formats 0 to 5.
//!
//! COPC stores LAS 1.4 point formats 6 to 8 only. A legacy cloud is first
//! rewritten into a staged LAZ with PF6 (no colour) or PF7 (colour), and the
//! normal pipeline converts that file. The staged copy sits next to the
//! scratch files, survives an interrupted run so `--resume` can reuse it, and
//! is removed after a successful conversion.
//!
//! Field mapping (LAS 1.4 R15, "legacy point formats"):
//! * X, Y, Z, intensity, user data and point source ID are copied.
//! * Return number and number of returns (3 bits each) move to 4-bit fields.
//! * Classification (5 bits) becomes the full classification byte. The
//!   synthetic, key-point and withheld bits keep their meaning. Legacy class
//!   12 (overlap) becomes the 1.4 overlap flag with class 1 (unclassified),
//!   as LAS 1.4 reserves class 12 for extended formats.
//! * Scan direction and edge of flight line are copied; scanner channel is 0.
//! * The scan angle rank in whole degrees becomes the signed 16-bit scan angle
//!   in units of 0.006 degrees.
//! * GPS time is copied when present (PF1, 3, 4, 5) and is 0 otherwise. The
//!   GPS time type bit of the global encoding is kept.
//! * RGB is copied (PF2, 3, 5 become PF7). No legacy format has NIR.
//! * Extra bytes are copied unchanged, with their Extra Bytes VLR.
//! * Waveform packets (PF4, 5) are dropped: COPC cannot reference them.
use std::{
    fs::{self, File},
    io::{BufWriter, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
};

use laz::{LazVlr, LazVlrBuilder, ParLasZipCompressor, ParLasZipDecompressor};
use rayon::prelude::*;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

const CHUNK: u32 = 50_000;
/// Record length of each legacy point format without extra bytes.
const BASE: [usize; 6] = [20, 28, 26, 34, 57, 63];

/// What the source header says, read from its raw bytes.
struct Source {
    format: u8,
    record: usize,
    extra: usize,
    count: u64,
    data: u64,
    header: Vec<u8>,
    vlrs: Vec<(Vec<u8>, Vec<u8>)>,
    laz: Option<LazVlr>,
}

impl Source {
    fn read(f: &mut File) -> Result<Option<Self>> {
        let mut h = vec![0u8; 227];
        f.seek(SeekFrom::Start(0))?;
        f.read_exact(&mut h)?;
        if &h[..4] != b"LASF" {
            return Err("not a LAS file".into());
        }
        let (major, minor) = (h[24], h[25]);
        let format = h[104] & 63;
        if major != 1 || minor > 4 {
            return Err(format!("unsupported LAS version {major}.{minor}").into());
        }
        if format >= 6 {
            // Point formats 6 to 10 are LAS 1.4 only and already COPC-shaped.
            return Ok(None);
        }
        let size = u16::from_le_bytes([h[94], h[95]]) as usize;
        let data = u32::from_le_bytes(h[96..100].try_into()?) as u64;
        let nvlr = u32::from_le_bytes(h[100..104].try_into()?);
        let record = u16::from_le_bytes([h[105], h[106]]) as usize;
        let base = BASE[format as usize];
        if size < 227 || data < size as u64 || record < base {
            return Err("corrupt LAS header".into());
        }
        let mut head = vec![0u8; size];
        f.seek(SeekFrom::Start(0))?;
        f.read_exact(&mut head)?;
        let mut count = u32::from_le_bytes(h[107..111].try_into()?) as u64;
        if minor == 4 && size >= 255 {
            let large = u64::from_le_bytes(head[247..255].try_into()?);
            if large != 0 {
                count = large;
            }
        }
        let mut raw = vec![0u8; (data - size as u64) as usize];
        f.read_exact(&mut raw)?;
        let (mut vlrs, mut laz, mut at) = (Vec::new(), None, 0usize);
        for _ in 0..nvlr {
            if at + 54 > raw.len() {
                return Err("VLRs overrun the point data".into());
            }
            let len = u16::from_le_bytes([raw[at + 20], raw[at + 21]]) as usize;
            let end = at + 54 + len;
            if end > raw.len() {
                return Err("VLRs overrun the point data".into());
            }
            let head = raw[at..at + 54].to_vec();
            let body = raw[at + 54..end].to_vec();
            let user = &head[2..18];
            let id = u16::from_le_bytes([head[18], head[19]]);
            if user.starts_with(b"laszip encoded") && id == 22204 {
                laz = Some(LazVlr::read_from(body.as_slice())?);
            } else {
                vlrs.push((head, body));
            }
            at = end;
        }
        if minor == 4 && size >= 255 {
            vlrs.extend(extended_vlrs(f, &head)?);
        }
        Ok(Some(Self {
            format,
            record,
            extra: record - base,
            count,
            data,
            header: head,
            vlrs,
            laz,
        }))
    }

    fn target(&self) -> u8 {
        if matches!(self.format, 2 | 3 | 5) {
            7
        } else {
            6
        }
    }
}

/// EVLRs of a LAS 1.4 legacy-format file, moved into ordinary VLRs where they
/// fit. A WKT CRS stored as an EVLR is the case that matters.
fn extended_vlrs(f: &mut File, head: &[u8]) -> Result<Vec<(Vec<u8>, Vec<u8>)>> {
    let mut start = u64::from_le_bytes(head[235..243].try_into()?);
    let n = u32::from_le_bytes(head[243..247].try_into()?);
    let mut out = Vec::new();
    for _ in 0..n {
        let mut h = [0u8; 60];
        f.seek(SeekFrom::Start(start))?;
        f.read_exact(&mut h)?;
        let len = u64::from_le_bytes(h[20..28].try_into()?);
        start += 60 + len;
        if len > u16::MAX as u64 {
            eprintln!("nivora: dropping a {len}-byte EVLR that does not fit a VLR");
            continue;
        }
        let mut body = vec![0u8; len as usize];
        f.read_exact(&mut body)?;
        let mut v = h[..54].to_vec();
        v[20..22].copy_from_slice(&(len as u16).to_le_bytes());
        v[22..54].copy_from_slice(&h[28..60]);
        out.push((v, body));
    }
    Ok(out)
}

/// Rewrites a legacy input into a staged PF6/PF7 LAZ in `dir`, or returns the
/// staged copy an interrupted run left for the same source.
pub fn stage(input: &Path, dir: &Path, name: &str, threads: usize) -> Result<Option<PathBuf>> {
    let mut f = File::open(input)?;
    let Some(src) = Source::read(&mut f)? else {
        return Ok(None);
    };
    let path = dir.join(format!(".{name}.pf{}.laz", src.target()));
    let marker = path.with_extension("json");
    let key = serde_json::json!({
        "engine": env!("CARGO_PKG_VERSION"),
        "source": crate::reuse::fingerprint(input)?,
    })
    .to_string();
    if path.is_file() && fs::read_to_string(&marker).is_ok_and(|k| k == key) {
        eprintln!("nivora: reusing staged {}", path.display());
        return Ok(Some(path));
    }
    eprintln!(
        "nivora: rewriting LAS point format {} as format {} for COPC ({} points)",
        src.format,
        src.target(),
        src.count
    );
    let part = path.with_extension("part");
    // A local pool: the global one is sized later, once the route is known.
    rayon::ThreadPoolBuilder::new()
        .num_threads(threads)
        .build()?
        .install(|| upgrade(&mut f, &src, &part).map_err(|e| e.to_string()))?;
    fs::rename(&part, &path)?;
    fs::write(&marker, key)?;
    Ok(Some(path))
}

/// Removes a staged copy and its marker.
pub fn discard(path: &Path) {
    let _ = fs::remove_file(path);
    let _ = fs::remove_file(path.with_extension("json"));
}

/// Converts one legacy record into the PF6/PF7 layout of `out`.
fn convert(format: u8, base: usize, rec: &[u8], out: &mut [u8]) {
    out[..14].copy_from_slice(&rec[..14]);
    let bits = rec[14];
    out[14] = (bits & 7) | ((bits >> 3) & 7) << 4;
    let (class, overlap) = match rec[15] & 31 {
        12 => (1, 8),
        c => (c, 0),
    };
    out[15] = (rec[15] >> 5) | overlap | (bits & 0xC0);
    out[16] = class;
    out[17] = rec[17];
    let angle = (rec[16] as i8 as f64 / 0.006).round() as i16;
    out[18..20].copy_from_slice(&angle.to_le_bytes());
    out[20..22].copy_from_slice(&rec[18..20]);
    if matches!(format, 1 | 3 | 4 | 5) {
        out[22..30].copy_from_slice(&rec[20..28]);
    } else {
        out[22..30].fill(0);
    }
    let rgb = match format {
        2 => Some(20),
        3 | 5 => Some(28),
        _ => None,
    };
    let width = if let Some(at) = rgb {
        out[30..36].copy_from_slice(&rec[at..at + 6]);
        36
    } else {
        30
    };
    out[width..].copy_from_slice(&rec[base..]);
}

/// Per-batch statistics for the new header.
#[derive(Clone, Copy)]
struct Stats {
    low: [i32; 3],
    high: [i32; 3],
    returns: [u64; 15],
}

impl Stats {
    const EMPTY: Self = Self {
        low: [i32::MAX; 3],
        high: [i32::MIN; 3],
        returns: [0; 15],
    };
    fn add(mut self, out: &[u8]) -> Self {
        for (k, c) in out[..12].as_chunks::<4>().0.iter().enumerate() {
            let v = i32::from_le_bytes(*c);
            self.low[k] = self.low[k].min(v);
            self.high[k] = self.high[k].max(v);
        }
        let r = (out[14] & 15) as usize;
        if r > 0 {
            self.returns[r - 1] += 1;
        }
        self
    }
    fn merge(mut self, o: Self) -> Self {
        for k in 0..3 {
            self.low[k] = self.low[k].min(o.low[k]);
            self.high[k] = self.high[k].max(o.high[k]);
        }
        for (a, b) in self.returns.iter_mut().zip(o.returns) {
            *a += b;
        }
        self
    }
}

/// Fills a buffer with the next legacy records.
type Fill = dyn FnMut(&mut [u8]) -> Result<()>;

fn upgrade(f: &mut File, src: &Source, part: &Path) -> Result<()> {
    let target = src.target();
    let width = if target == 7 { 36 } else { 30 } + src.extra;
    let base = BASE[src.format as usize];
    let zip = LazVlrBuilder::default()
        .with_point_format(target, src.extra as u16)?
        .with_fixed_chunk_size(CHUNK)
        .build();
    let mut encoded = Vec::new();
    zip.write_to(&mut encoded)?;

    let mut vlrs = Vec::new();
    let mut nvlr = 0u32;
    let mut has_wkt = false;
    for (head, body) in &src.vlrs {
        has_wkt |= head[2..18].starts_with(b"LASF_Projection")
            && u16::from_le_bytes([head[18], head[19]]) == 2112;
        vlrs.extend_from_slice(head);
        vlrs.extend_from_slice(body);
        nvlr += 1;
    }
    let mut zh = [0u8; 54];
    zh[2..16].copy_from_slice(b"laszip encoded");
    zh[18..20].copy_from_slice(&22204u16.to_le_bytes());
    zh[20..22].copy_from_slice(&(encoded.len() as u16).to_le_bytes());
    vlrs.extend_from_slice(&zh);
    vlrs.extend_from_slice(&encoded);
    nvlr += 1;

    let mut head = vec![0u8; 375];
    head[..227].copy_from_slice(&src.header[..227]);
    let encoding = u16::from_le_bytes([head[6], head[7]]) & 1;
    head[6..8].copy_from_slice(&(encoding | if has_wkt { 16 } else { 0 }).to_le_bytes());
    head[24] = 1;
    head[25] = 4;
    head[94..96].copy_from_slice(&375u16.to_le_bytes());
    let data = 375 + vlrs.len() as u64;
    head[96..100].copy_from_slice(&u32::try_from(data)?.to_le_bytes());
    head[100..104].copy_from_slice(&nvlr.to_le_bytes());
    head[104] = target | 128;
    head[105..107].copy_from_slice(&(width as u16).to_le_bytes());
    // Legacy 32-bit counts must be zero for PF6 and above.
    head[107..131].fill(0);

    let mut w = BufWriter::with_capacity(1 << 20, File::create(part)?);
    w.write_all(&head)?;
    w.write_all(&vlrs)?;

    f.seek(SeekFrom::Start(src.data))?;
    let mut reader: Box<Fill> = match &src.laz {
        Some(vlr) => {
            if vlr.items_size() as usize != src.record {
                return Err("LASzip items do not match the record length".into());
            }
            let mut d = ParLasZipDecompressor::new(f.try_clone()?, vlr.clone())?;
            Box::new(move |buf| Ok(d.decompress_many(buf)?))
        }
        None => {
            let mut r = std::io::BufReader::with_capacity(1 << 20, f.try_clone()?);
            Box::new(move |buf| Ok(r.read_exact(buf)?))
        }
    };
    let mut c = ParLasZipCompressor::new(w, zip)?;
    let batch = rayon::current_num_threads().max(1) as u64 * 2 * CHUNK as u64;
    let mut input = Vec::new();
    let mut output = Vec::new();
    let mut stats = Stats::EMPTY;
    let mut left = src.count;
    while left > 0 {
        let n = left.min(batch) as usize;
        input.resize(n * src.record, 0);
        output.resize(n * width, 0);
        reader(&mut input)?;
        let s = output
            .par_chunks_mut(width * 4096)
            .zip(input.par_chunks(src.record * 4096))
            .map(|(o, i)| {
                let mut s = Stats::EMPTY;
                for (o, i) in o.chunks_exact_mut(width).zip(i.chunks_exact(src.record)) {
                    convert(src.format, base, i, o);
                    s = s.add(o);
                }
                s
            })
            .reduce(|| Stats::EMPTY, Stats::merge);
        stats = stats.merge(s);
        c.compress_many(&output)?;
        left -= n as u64;
    }
    c.done()?;
    let mut w = c.into_inner();
    w.flush()?;
    let mut file = w.into_inner().map_err(|e| e.into_error())?;

    let scale: Vec<f64> = (0..3)
        .map(|k| f64::from_le_bytes(head[131 + 8 * k..139 + 8 * k].try_into().unwrap()))
        .collect();
    let offset: Vec<f64> = (0..3)
        .map(|k| f64::from_le_bytes(head[155 + 8 * k..163 + 8 * k].try_into().unwrap()))
        .collect();
    let mut bounds = [0f64; 6];
    for k in 0..3 {
        bounds[2 * k] = stats.high[k] as f64 * scale[k] + offset[k];
        bounds[2 * k + 1] = stats.low[k] as f64 * scale[k] + offset[k];
    }
    let mut tail = Vec::with_capacity(148);
    for b in bounds {
        tail.extend_from_slice(&b.to_le_bytes());
    }
    tail.extend_from_slice(&0u64.to_le_bytes()); // waveform data start
    tail.extend_from_slice(&0u64.to_le_bytes()); // first EVLR
    tail.extend_from_slice(&0u32.to_le_bytes()); // EVLR count
    tail.extend_from_slice(&src.count.to_le_bytes());
    for r in stats.returns {
        tail.extend_from_slice(&r.to_le_bytes());
    }
    file.seek(SeekFrom::Start(179))?;
    file.write_all(&tail)?;
    file.sync_all()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn legacy_record(format: u8) -> Vec<u8> {
        let mut r = vec![0u8; BASE[format as usize] + 2];
        r[0..4].copy_from_slice(&1000i32.to_le_bytes());
        r[4..8].copy_from_slice(&(-2000i32).to_le_bytes());
        r[8..12].copy_from_slice(&300i32.to_le_bytes());
        r[12..14].copy_from_slice(&777u16.to_le_bytes());
        // return 2 of 3, scan direction and edge set
        r[14] = 2 | (3 << 3) | 0x40 | 0x80;
        // class 12 (overlap), withheld
        r[15] = 12 | 0x80;
        r[16] = (-15i8) as u8;
        r[17] = 9;
        r[18..20].copy_from_slice(&4321u16.to_le_bytes());
        if matches!(format, 1 | 3 | 4 | 5) {
            r[20..28].copy_from_slice(&123.5f64.to_le_bytes());
        }
        let rgb = match format {
            2 => Some(20),
            3 | 5 => Some(28),
            _ => None,
        };
        if let Some(at) = rgb {
            for (k, v) in [100u16, 200, 300].iter().enumerate() {
                r[at + 2 * k..at + 2 * k + 2].copy_from_slice(&v.to_le_bytes());
            }
        }
        let n = r.len();
        r[n - 2] = 0xAB;
        r[n - 1] = 0xCD;
        r
    }

    #[test]
    fn maps_every_legacy_field() {
        for format in 0..6u8 {
            let rec = legacy_record(format);
            let rgb = matches!(format, 2 | 3 | 5);
            let width = if rgb { 36 } else { 30 } + 2;
            let mut out = vec![0xFFu8; width];
            convert(format, BASE[format as usize], &rec, &mut out);
            assert_eq!(out[..14], rec[..14], "xyz and intensity, PF{format}");
            assert_eq!(out[14], 2 | (3 << 4), "returns, PF{format}");
            assert_eq!(out[15], 4 | 8 | 0x40 | 0x80, "flags, PF{format}");
            assert_eq!(out[16], 1, "overlap becomes a flag, PF{format}");
            assert_eq!(out[17], 9);
            assert_eq!(i16::from_le_bytes([out[18], out[19]]), -2500);
            assert_eq!(u16::from_le_bytes([out[20], out[21]]), 4321);
            let gps = f64::from_le_bytes(out[22..30].try_into().unwrap());
            let expected = if matches!(format, 1 | 3 | 4 | 5) {
                123.5
            } else {
                0.0
            };
            assert_eq!(gps, expected, "gps, PF{format}");
            if rgb {
                assert_eq!(u16::from_le_bytes([out[34], out[35]]), 300);
            }
            assert_eq!(out[width - 2..], [0xAB, 0xCD], "extra bytes, PF{format}");
        }
    }

    #[test]
    fn scan_angle_units() {
        let mut rec = legacy_record(0);
        let mut out = vec![0u8; 32];
        for (deg, units) in [(90i8, 15000i16), (-90, -15000), (1, 167), (0, 0)] {
            rec[16] = deg as u8;
            convert(0, 20, &rec, &mut out);
            assert_eq!(i16::from_le_bytes([out[18], out[19]]), units);
        }
    }
}
