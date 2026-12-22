//! Single-file COPC output. Global counts/offsets are u64. IDs are local to a bounded subtree.
use super::Result;
mod entries;
mod group;
mod refs;
pub mod spill;
mod store;
mod stream;
// Budget for packed leaves only. Leave room for index pages, the emitter,
// decoder windows, OS allocator overhead and concurrent encoder state.
pub fn subtree_bytes(ram: Option<u64>, width: usize, limit: usize) -> usize {
    let mib = ram.unwrap_or(1024).min(1228) as usize;
    let target = (mib.saturating_sub(320) * 55 / 100).clamp(96, 480);
    let target = if width > 64 || limit > 100_000 {
        target.min(192)
    } else {
        target
    };
    target * 1024 * 1024
}
use copc_core::{CopcInfo, Entry, VoxelKey};
use las::raw::{Header, header::Evlr};
use laz::{LasZipCompressor, LazVlr, LazVlrBuilder, laszip::ChunkTable};
use rayon::prelude::*;
use std::{
    fs::File,
    io::{BufWriter, Cursor, Seek, SeekFrom, Write},
    path::Path,
};

const BLOCK: usize = 100_000;
const GRID: usize = 128;
const DEEP: i32 = 14;
// Consume pages incrementally during recursion instead of doubling large vectors.
type Pool = std::sync::Mutex<Vec<Vec<u32>>>;
#[derive(Default)]
struct Pages {
    parts: Vec<Vec<u32>>,
    len: usize,
}
impl Pages {
    fn push(&mut self, id: u32, pool: &Pool) {
        if self.len % 4096 == 0 {
            self.parts.push(
                pool.lock()
                    .unwrap()
                    .pop()
                    .unwrap_or_else(|| Vec::with_capacity(4096)),
            )
        }
        self.parts.last_mut().unwrap().push(id);
        self.len += 1;
    }
    fn is_empty(&self) -> bool {
        self.len == 0
    }
    fn ids(self, pool: &Pool) -> impl Iterator<Item = u32> {
        // Return each exhausted page to a shared free list, even when a different
        // worker consumes it. Only lock once per page, never per point.
        let mut pages = self.parts.into_iter();
        let mut page = Vec::new();
        let mut index = 0;
        std::iter::from_fn(move || {
            if index == page.len() {
                if index != 0 {
                    page.clear();
                    pool.lock().unwrap().push(std::mem::take(&mut page));
                }
                index = 0;
                page = pages.next()?;
            }
            index += 1;
            Some(page[index - 1])
        })
    }
}
struct Node {
    key: VoxelKey,
    ids: Vec<u32>,
}
struct Cloud {
    pool: Pool,
    blocks: Vec<las::PointData>,
    width: usize,
    low: [f64; 3],
    scale: [f64; 3],
    offset: [f64; 3],
    side: f64,
    limit: usize,
}
impl Cloud {
    #[inline]
    fn record(&self, i: u32) -> &[u8] {
        let i = i as usize;
        let start = i % BLOCK * self.width;
        &self.blocks[i / BLOCK].raw_bytes()[start..start + self.width]
    }
    fn cell(&self, key: VoxelKey, b: &[u8]) -> usize {
        let factor = (1u64 << key.level) as f64 * GRID as f64 / self.side;
        let origin = [key.x, key.y, key.z];

        let axis = |k: usize| {
            let raw = i32::from_le_bytes(b[4 * k..4 * k + 4].try_into().unwrap());
            let x = (raw as f64 * self.scale[k] + self.offset[k] - self.low[k]) * factor;
            ((x - origin[k] as f64 * GRID as f64) as usize).min(GRID - 1)
        };
        let (x, y, z) = (axis(0), axis(1), axis(2));
        (x * GRID + y) * GRID + z
    }
    // Position on a 2^21 lattice per axis: the cell of every level up to 14
    // is a shift away, so routing needs no floating point per level.
    fn code(&self, b: &[u8]) -> u64 {
        let factor = (1u64 << DEEP) as f64 * GRID as f64 / self.side;
        let axis = |k: usize| {
            let raw = i32::from_le_bytes(b[4 * k..4 * k + 4].try_into().unwrap());
            let x = (raw as f64 * self.scale[k] + self.offset[k] - self.low[k]) * factor;
            (x as u64).min(((GRID as u64) << DEEP) - 1)
        };
        (axis(0) << 42) | (axis(1) << 21) | axis(2)
    }
    // Keep one representative per grid cell. Send every other point to exactly one child.
    fn split(
        &self,
        key: VoxelKey,
        len: usize,
        ids: impl Iterator<Item = u32>,
        nodes: &mut Vec<Node>,
        dense: bool,
    ) -> Result<()> {
        if len <= self.limit {
            let mut leaf = Vec::with_capacity(len);
            leaf.extend(ids);
            nodes.push(Node { key, ids: leaf });
            return Ok(());
        }
        if key.level >= 30 {
            return Err("too many coincident points".into());
        }
        let mut used = vec![0u64; GRID.pow(3) / 64];
        let mut children: [Pages; 8] = std::array::from_fn(|_| Pages::default());
        let mut keep = Vec::with_capacity(self.limit.min(16384));
        let classify = |b: &[u8]| self.cell(key, b);
        let mut assign = |id: u32, cell: usize| {
            let bit = 1u64 << (cell % 64);
            if keep.len() < self.limit && used[cell / 64] & bit == 0 {
                used[cell / 64] |= bit;
                keep.push(id);
            } else {
                let oct = (cell >> 20) | ((cell >> 12) & 2) | ((cell >> 4) & 4);
                children[oct].push(id, &self.pool);
            }
        };
        // Calculate grid coordinates in parallel but settle collisions in input order.
        // Bound the temporary keys by processing at most 32 blocks at a time.
        if dense && len >= 500_000 {
            let mut keys = vec![0u32; len.min(32 * BLOCK)];
            let mut id = 0;
            for batch in self.blocks.chunks(32) {
                let active = (len - id).min(keys.len());
                keys[..active]
                    .par_chunks_mut(BLOCK)
                    .zip(batch.par_iter())
                    .for_each(|(dest, block)| {
                        for (dst, p) in dest
                            .iter_mut()
                            .zip(block.raw_bytes().chunks_exact(self.width))
                        {
                            *dst = classify(p) as u32;
                        }
                    });
                for &cell in &keys[..active] {
                    assign(id as u32, cell as usize);
                    id += 1;
                }
            }
        } else {
            for id in ids {
                assign(id, classify(self.record(id)));
            }
        }
        drop(used);
        keep.shrink_to_fit();
        nodes.push(Node { key, ids: keep });
        // A parent has already decided every representative. Children now
        // own disjoint ID streams. Indexed collection preserves DFS order.
        if key.level == 0 && len >= 500_000 {
            release_unused();
        }
        let work: usize = children.iter().map(|c| c.len).sum();
        if work >= 500_000 && children.iter().filter(|v| !v.is_empty()).count() > 1 {
            let branches = children
                .into_par_iter()
                .enumerate()
                .map(|(i, c)| -> std::result::Result<Vec<Node>, String> {
                    let mut branch = Vec::new();
                    if !c.is_empty() {
                        let child = key.child(i as u8).map_err(|e| e.to_string())?;
                        self.split(child, c.len, c.ids(&self.pool), &mut branch, false)
                            .map_err(|e| e.to_string())?;
                    }
                    Ok(branch)
                })
                .collect::<std::result::Result<Vec<_>, _>>()?;
            nodes.extend(branches.into_iter().flatten());
        } else {
            for (i, c) in children.into_iter().enumerate() {
                if !c.is_empty() {
                    self.split(key.child(i as u8)?, c.len, c.ids(&self.pool), nodes, false)?
                }
            }
        }
        Ok(())
    }
    fn compress(&self, node: &Node, vlr: &LazVlr) -> std::result::Result<Vec<u8>, String> {
        if self.width == 42
            && vlr.items()
                == LazVlrBuilder::default()
                    .with_point_format(8, 4)
                    .unwrap()
                    .build()
                    .items()
        {
            return crate::layered::encode(node.ids.iter().map(|&i| self.record(i)))
                .map_err(|e| e.to_string());
        }
        let mut data = Vec::with_capacity(self.width * 2048.min(node.ids.len()));
        let mut buf = Cursor::new(Vec::new());
        {
            let mut c = LasZipCompressor::new(&mut buf, vlr.clone()).map_err(|e| e.to_string())?;
            for batch in node.ids.chunks(2048) {
                data.clear();
                for &i in batch {
                    data.extend_from_slice(self.record(i))
                }
                c.compress_many(&data).map_err(|e| e.to_string())?;
            }
            c.done().map_err(|e| e.to_string())?;
        }
        let mut bytes = buf.into_inner();
        // Each LAZ stream starts with an eight-byte pointer to its chunk table.
        // Keep the compressed payload only, then build one shared table below.
        let end = u64::from_le_bytes(bytes[..8].try_into().unwrap()) as usize;
        if !(9..=bytes.len()).contains(&end) {
            return Err("invalid chunk".into());
        }
        bytes.truncate(end);
        Ok(bytes)
    }
}
/// Octree cube for the given bounds.
///
/// Every node boundary down to level `k` falls half a coordinate quantum away
/// from any point a LAS file can store, so no point sits on a boundary and
/// every reader that recomputes node bounds in floating point agrees on which
/// node holds it. The side is a multiple of `quantum * 2^k`, where `k` is the
/// deepest level that grows the side by at most 1 %. Inputs whose scales are
/// not integer multiples of each other keep the plain bounding cube.
pub(crate) fn cube(
    min: [f64; 3],
    max: [f64; 3],
    scale: [f64; 3],
    offset: [f64; 3],
) -> ([f64; 3], f64) {
    let extent = (0..3).map(|k| max[k] - min[k]).fold(0.001, f64::max);
    let plain = || {
        let low = std::array::from_fn(|k| (min[k] + max[k]) / 2. - extent / 2.);
        (low, extent)
    };
    let q = scale.iter().copied().fold(0., f64::max);
    let aligned = scale.iter().all(|&s| {
        let r = q / s;
        s > 0. && (r - r.round()).abs() < 1e-9
    });
    if !aligned || !extent.is_finite() || !q.is_finite() {
        return plain();
    }
    // One extra quantum keeps the shifted bounds inside the cube.
    let need = extent + 4. * q;
    let mut k = 0;
    while k < 30 && q * (1u64 << (k + 1)) as f64 <= need * 0.01 {
        k += 1;
    }
    let step = q * (1u64 << k) as f64;
    let side = (need / step).ceil() * step;
    let low = std::array::from_fn(|i| {
        let s = scale[i];
        // Lattice point (in this axis' units) at or below the centred corner,
        // then half a quantum lower: no stored coordinate lands on it.
        let corner = (min[i] + max[i]) / 2. - side / 2.;
        let units = ((corner - offset[i]) / s)
            .floor()
            .min((min[i] - offset[i]) / s - 1.)
            .floor();
        offset[i] + units * s - s / 2.
    });
    if (0..3).any(|i| low[i] > min[i] || low[i] + side < max[i]) {
        return plain();
    }
    (low, side)
}

fn vlr(w: &mut impl Write, user: &str, id: u16, payload: &[u8], extended: bool) -> Result<()> {
    vlr_header(w, user, id, payload.len() as u64, extended)?;
    w.write_all(payload)?;
    Ok(())
}
// The header of a VLR or EVLR whose payload of `len` bytes follows.
fn vlr_header(w: &mut impl Write, user: &str, id: u16, len: u64, extended: bool) -> Result<()> {
    let mut head = [0u8; 60];
    head[2..2 + user.len()].copy_from_slice(user.as_bytes());
    head[18..20].copy_from_slice(&id.to_le_bytes());
    if extended {
        head[20..28].copy_from_slice(&len.to_le_bytes());
        w.write_all(&head)?
    } else {
        head[20..22].copy_from_slice(&u16::try_from(len)?.to_le_bytes());
        w.write_all(&head[..54])?
    }
    Ok(())
}
pub fn convert(
    input: &Path,
    out: impl Durable,
    h: &las::Header,
    wkt: &str,
    limit: usize,
    cache: Option<&crate::checkpoint::Cache>,
    disk: Option<&Path>,
    shift: f64,
    compact: bool,
    subtree: usize,
    spill: Option<spill::Config>,
) -> Result<()> {
    let n = h.number_of_points();
    let width = h.point_format().len() as usize;
    let start = std::time::Instant::now();
    let direct = crate::layered::Index::open(input, h)?;
    let read_batch = |range: Vec<usize>| -> Result<_> {
        let cache = if compact { None } else { cache };
        let parts = range
            .into_par_iter()
            .with_min_len(1)
            .map_init(
                || {
                    (
                        None::<(las::Reader, usize)>,
                        None::<std::io::BufReader<File>>,
                    )
                },
                |(state, file), j| -> std::result::Result<_, String> {
                    let offset = j * BLOCK;
                    let len = (n as usize - offset).min(BLOCK) as u64;
                    let name = format!("block-{j}");
                    let saved = cache
                        .map(|c| c.load(&name))
                        .transpose()
                        .map_err(|e| e.to_string())?
                        .flatten();
                    let b = if let Some(bytes) = saved {
                        las::PointDataBuilder::new()
                            .for_header(h)
                            .build_from_bytes(bytes)
                            .map_err(|e| e.to_string())?
                    } else {
                        if let Some(idx) = &direct {
                            if file.is_none() {
                                *file = Some(std::io::BufReader::new(
                                    File::open(input).map_err(|e| e.to_string())?,
                                ));
                            }
                            let bytes = idx
                                .read(file.as_mut().unwrap(), offset, len as usize)
                                .map_err(|e| e.to_string())?;
                            if let Some(c) = cache {
                                c.save(&name, &bytes).map_err(|e| e.to_string())?;
                            }
                            las::PointDataBuilder::new()
                                .for_header(h)
                                .build_from_bytes(bytes)
                                .map_err(|e| e.to_string())?
                        } else {
                            if state.is_none() {
                                *state = Some((
                                    las::Reader::from_path(input).map_err(|e| e.to_string())?,
                                    0,
                                ));
                            }
                            let (r, next) = state.as_mut().unwrap();
                            if offset != *next {
                                r.seek(offset as u64).map_err(|e| e.to_string())?
                            }
                            let mut b = las::PointDataBuilder::new().for_header(r.header()).build();
                            if r.fill_points(len, &mut b).map_err(|e| e.to_string())? != len
                                || b.record_len() != width
                            {
                                return Err("short or inconsistent input".into());
                            }
                            *next = offset + len as usize;
                            if let Some(c) = cache {
                                c.save(&name, b.raw_bytes()).map_err(|e| e.to_string())?;
                            }
                            b
                        }
                    };
                    if b.len() as u64 != len {
                        return Err("wrong checkpoint length".into());
                    }
                    let mut times = (f64::INFINITY, f64::NEG_INFINITY);
                    let mut counts = [0u64; 15];
                    let mut min = [i32::MAX; 3];
                    let mut max = [i32::MIN; 3];
                    for p in b.raw_bytes().chunks_exact(width) {
                        for k in 0..3 {
                            let q = i32::from_le_bytes(p[k * 4..k * 4 + 4].try_into().unwrap());
                            min[k] = min[k].min(q);
                            max[k] = max[k].max(q);
                        }
                        let gps = f64::from_le_bytes(p[22..30].try_into().unwrap());
                        if !gps.is_finite() {
                            return Err("invalid GPS time".into());
                        }
                        times = (times.0.min(gps), times.1.max(gps));
                        let ret = (p[14] & 15) as usize;
                        if ret > 0 {
                            counts[ret - 1] += 1
                        }
                    }
                    let bounds = h.bounds();
                    let t = h.transforms();
                    for (k, (axis, lo, hi)) in [
                        (&t.x, bounds.min.x, bounds.max.x),
                        (&t.y, bounds.min.y, bounds.max.y),
                        (&t.z, bounds.min.z, bounds.max.z),
                    ]
                    .into_iter()
                    .enumerate()
                    {
                        if !lo.is_finite()
                            || !hi.is_finite()
                            || !(axis.scale > 0.0
                                && axis.scale.is_finite()
                                && axis.offset.is_finite())
                            || axis.direct(min[k]) < lo - 1e-7
                            || axis.direct(max[k]) > hi + 1e-7
                        {
                            return Err("invalid LAS bounds or transform".into());
                        }
                    }
                    Ok((b, times, counts))
                },
            )
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(parts)
    };
    let mut times = (f64::INFINITY, f64::NEG_INFINITY);
    let mut counts = [0u64; 15];
    let mut head = Header::read_from(File::open(input)?)?;
    head.x_offset += shift;
    head.min_x += shift;
    head.max_x += shift;
    let (low, side) = cube(
        [head.min_x, head.min_y, head.min_z],
        [head.max_x, head.max_y, head.max_z],
        [
            head.x_scale_factor,
            head.y_scale_factor,
            head.z_scale_factor,
        ],
        [head.x_offset, head.y_offset, head.z_offset],
    );
    let half = side / 2.;
    let center = (low[0] + half, low[1] + half, low[2] + half);
    let mut cloud = Cloud {
        pool: Pool::default(),
        blocks: Vec::new(),
        width,
        low,
        scale: [
            head.x_scale_factor,
            head.y_scale_factor,
            head.z_scale_factor,
        ],
        offset: [head.x_offset, head.y_offset, head.z_offset],
        side,
        limit,
    };
    let format = head.point_data_record_format & 63;
    let zip = LazVlrBuilder::default()
        .with_point_format(format, h.point_format().extra_bytes)?
        .with_variable_chunk_size()
        .build();
    let mut encoded = Vec::new();
    zip.write_to(&mut encoded)?;
    let mut headers = Vec::new();
    vlr(&mut headers, "copc", 1, &[0; 160], false)?;
    vlr(&mut headers, "laszip encoded", 22204, &encoded, false)?;
    vlr(
        &mut headers,
        "LASF_Projection",
        2112,
        format!("{wkt}\0").as_bytes(),
        false,
    )?;
    head.number_of_variable_length_records = 3;
    for v in h
        .vlrs()
        .iter()
        .filter(|v| v.user_id == "LASF_Spec" && v.record_id == 4)
    {
        vlr(&mut headers, "LASF_Spec", 4, &v.data, false)?;
        head.number_of_variable_length_records += 1;
    }
    head.padding.clear();
    head.header_size = 375;
    head.global_encoding |= 16;
    head.generating_software = [0; 32];
    let name = concat!("Nivora Engine ", env!("CARGO_PKG_VERSION")).as_bytes();
    head.generating_software[..name.len()].copy_from_slice(name);
    head.point_data_record_format = format | 128;
    head.number_of_point_records = 0;
    head.number_of_points_by_return = [0; 5];
    head.large_file = Some(las::raw::header::LargeFile {
        number_of_point_records: n,
        number_of_points_by_return: counts,
    });
    head.offset_to_point_data = u32::try_from(375 + headers.len())?;
    // Node chunks leave in large sequential writes, not one write each.
    let mut w = BufWriter::with_capacity(4 << 20, out);
    head.write_to(&mut w)?;
    w.write_all(&headers)?;
    let ptr = w.stream_position()?;
    if ptr != head.offset_to_point_data as u64 {
        return Err("header size mismatch".into());
    }
    w.write_all(&[0; 8])?;
    let mut em = Emitter {
        w,
        zip: &zip,
        entries: entries::Entries::Mem(Vec::new()),
        pos: ptr + 8,
        total: 0,
        base: 0,
        cache: if spill.is_some() { None } else { cache },
        disk: disk.is_some(),
        width,
    };
    let mut read_time = std::time::Duration::ZERO;
    let mut split_time = std::time::Duration::ZERO;
    let blocks = usize::try_from(n)?.div_ceil(BLOCK);
    let stride = if disk.is_some() {
        (64 * 1024 * 1024 / (width * BLOCK))
            .clamp(1, 16)
            .min(rayon::current_num_threads().saturating_mul(2))
    } else {
        blocks
    };
    if let Some(cfg) = spill {
        spill::run(
            cfg,
            &mut cloud,
            h,
            blocks,
            stride,
            &read_batch,
            &mut em,
            &mut times,
            &mut counts,
            &mut read_time,
            &mut split_time,
        )?;
        return em.close(
            head, n, counts, times, center, half, side, ptr, start, read_time, split_time,
        );
    }
    let mut emit = |cloud: &Cloud, nodes: &[Node]| em.emit(cloud, nodes);
    let mut root = disk.map(|dir| stream::Split::new(dir, VoxelKey::root(), n, compact));
    if let Some(tree) = root.as_mut() {
        tree.fuse_root(&cloud, subtree)?;
    }
    for first in (0..blocks).step_by(stride) {
        let now = std::time::Instant::now();
        let data = read_batch((first..(first + stride).min(blocks)).collect())?;
        read_time += now.elapsed();
        let now = std::time::Instant::now();
        for (i, (b, t, c)) in data.into_iter().enumerate() {
            times = (times.0.min(t.0), times.1.max(t.1));
            for i in 0..15 {
                counts[i] += c[i]
            }
            if let Some(tree) = root.as_mut() {
                tree.feed(&cloud, b.raw_bytes(), ((first + i) * BLOCK) as u64..)?;
            } else {
                cloud.blocks.push(b)
            }
        }
        split_time += now.elapsed();
    }
    if let Some(tree) = root {
        let mut stats = stream::Stats::default();
        tree.drain(
            &mut cloud,
            h,
            &mut emit,
            &mut split_time,
            stride,
            &|indices| {
                Ok(read_batch(indices)?
                    .into_iter()
                    .map(|(b, _, _)| b)
                    .collect())
            },
            &mut stats,
            subtree,
        )?;
        eprintln!(
            "scratch_peak_bytes={} scratch_written_bytes={} reread_blocks={}",
            stats.peak, stats.written, stats.reread
        );
    } else {
        let now = std::time::Instant::now();
        let mut nodes = Vec::new();
        cloud.split(VoxelKey::root(), n as usize, 0..n as u32, &mut nodes, true)?;
        cloud.pool.lock().unwrap().clear();
        release_unused();
        split_time += now.elapsed();
        emit(&cloud, &nodes)?;
    }
    em.close(
        head, n, counts, times, center, half, side, ptr, start, read_time, split_time,
    )
}

pub trait Durable: Write + Seek {
    fn sync(&mut self) -> std::io::Result<()> {
        Ok(())
    }
    fn truncate(&mut self, _len: u64) -> std::io::Result<()> {
        Ok(())
    }
}
impl Durable for File {
    fn sync(&mut self) -> std::io::Result<()> {
        fsync(self)
    }
    fn truncate(&mut self, len: u64) -> std::io::Result<()> {
        self.set_len(len)
    }
}
impl Durable for &mut crate::replay::Counter {}

// Plain fsync. On macOS the standard library escalates to F_FULLFSYNC,
// which is far slower and not needed to survive a killed process.
pub fn fsync(f: &File) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::fd::AsRawFd;
        unsafe extern "C" {
            fn fsync(fd: i32) -> i32;
        }
        // SAFETY: the descriptor is open for the lifetime of the borrow.
        if unsafe { fsync(f.as_raw_fd()) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }
    #[cfg(not(unix))]
    {
        f.sync_data()
    }
}

/// Make a rename inside `dir` durable. Unix syncs the directory entry;
/// Windows cannot open a directory as a file and commits renames itself.
pub fn sync_dir(dir: &std::path::Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        fsync(&File::open(dir)?)
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
        Ok(())
    }
}

type Part = (las::PointData, (f64, f64), [u64; 15]);

// Owns everything that is appended to the output in tree order.
struct Emitter<'a, W: Durable> {
    w: BufWriter<W>,
    zip: &'a LazVlr,
    entries: entries::Entries,
    pos: u64,
    total: u64,
    base: usize,
    cache: Option<&'a crate::checkpoint::Cache>,
    disk: bool,
    width: usize,
}
impl<W: Durable> Emitter<'_, W> {
    fn emit(&mut self, cloud: &Cloud, nodes: &[Node]) -> Result<()> {
        self.emit_groups(&[(cloud, nodes)])
    }
    // Encode the nodes of several partitions as one ordered stream, so small
    // partitions still fill every worker.
    fn emit_groups(&mut self, groups: &[(&Cloud, &[Node])]) -> Result<()> {
        let Self {
            w,
            zip,
            entries,
            pos,
            total,
            base,
            cache,
            disk,
            width,
        } = self;
        let flat: Vec<(&Cloud, &Node)> = groups
            .iter()
            .flat_map(|(c, nodes)| nodes.iter().map(move |n| (*c, n)))
            .collect();
        let weights: Vec<usize> = flat.iter().map(|(_, n)| n.ids.len()).collect();
        let origin = *base;
        let zip_ref: &LazVlr = zip;
        let cache = *cache;
        let encode = |i: usize| -> std::result::Result<Vec<u8>, String> {
            let (cloud, node) = flat[i];
            let Some(c) = cache else {
                return cloud.compress(node, zip_ref);
            };
            let name = format!("node-{}", origin + i);
            if let Some(data) = c.load(&name).map_err(|e| e.to_string())? {
                return Ok(data);
            }
            let data = cloud.compress(node, zip_ref)?;
            c.save(&name, &data).map_err(|e| e.to_string())?;
            Ok(data)
        };
        let budget = rayon::current_num_threads().min(12) * 7 * 1024 * 1024 / *width;
        ordered(&weights, budget, encode, |index, bytes| {
            let node = flat[index].1;
            if cache.is_some() {
                if *disk {
                    eprintln!("checkpoint cached_nodes={}", origin + index + 1)
                } else {
                    eprintln!("checkpoint nodes={}/{}", index + 1, flat.len())
                }
            }
            let payload = &bytes[8..];
            let count = node.ids.len();
            let entry = Entry {
                key: node.key,
                offset: *pos,
                byte_size: payload.len().try_into()?,
                point_count: count.try_into()?,
            };
            let mut buf = [0; 32];
            entry.write_le(&mut buf)?;
            entries.push(&buf)?;
            w.write_all(payload)?;
            (*pos, *total) = advance(*pos, *total, payload.len(), count)?;
            Ok(())
        })?;
        *base += flat.len();
        Ok(())
    }
    fn sync(&mut self) -> Result<()> {
        self.w.flush()?;
        self.w.get_mut().sync()?;
        self.entries.sync()?;
        Ok(())
    }
    // Drop anything a previous attempt appended after the committed position.
    fn rewind_to_start(&mut self) -> Result<()> {
        self.w.flush()?;
        self.w.get_mut().truncate(self.pos)?;
        self.w.seek(SeekFrom::Start(self.pos))?;
        Ok(())
    }
    // Continue after a checkpoint. `entries` already holds what it counted.
    fn restore(&mut self, p: &spill::Progress) -> Result<()> {
        if self.entries.count() != p.base || p.pos < self.pos {
            return Err("invalid output checkpoint".into());
        }
        let (mut at, mut total) = (self.pos, 0u64);
        let mut chained = true;
        self.entries.for_each(|e| {
            let r = entries::row(e);
            chained &= u64::from_le_bytes(e[16..24].try_into().unwrap()) == at;
            at += r.byte_count;
            total += r.point_count;
            Ok(())
        })?;
        if !chained || at != p.pos || total != p.total {
            return Err("invalid output checkpoint".into());
        }
        self.base = p.base as usize;
        self.pos = p.pos;
        self.total = p.total;
        self.rewind_to_start()
    }
    #[allow(clippy::too_many_arguments)]
    fn close(
        mut self,
        mut head: Header,
        n: u64,
        counts: [u64; 15],
        times: (f64, f64),
        center: (f64, f64, f64),
        half: f64,
        side: f64,
        ptr: u64,
        start: std::time::Instant,
        read_time: std::time::Duration,
        split_time: std::time::Duration,
    ) -> Result<()> {
        if self.total != n {
            return Err("partition lost points".into());
        }
        let w = &mut self.w;
        head.large_file.as_mut().unwrap().number_of_points_by_return = counts;
        let chunks = self.entries.count() as usize;
        ChunkTable::write_entries_to(&mut *w, self.zip, chunks, self.entries.rows()?)?;
        let evlr = w.stream_position()?;
        let hier = self.entries.count() * entries::ENTRY as u64;
        vlr_header(&mut *w, "copc", 1000, hier, true)?;
        self.entries.copy_to(&mut *w)?;
        let end = w.stream_position()?;
        head.evlr = Some(Evlr {
            start_of_first_evlr: evlr,
            number_of_evlrs: 1,
        });
        w.rewind()?;
        head.write_to(&mut *w)?;
        let info = CopcInfo {
            center,
            halfsize: half,
            spacing: side / GRID as f64,
            root_hier_offset: evlr + 60,
            root_hier_size: hier,
            gpstime_min: times.0,
            gpstime_max: times.1,
        };
        w.seek(SeekFrom::Start(375 + 54))?;
        w.write_all(&info.write_le_bytes()?)?;
        w.seek(SeekFrom::Start(ptr))?;
        w.write_all(&self.pos.to_le_bytes())?;
        w.flush()?;
        w.get_mut().truncate(end)?;
        eprintln!(
            "read {:?}, index {:?}, encode {:?}, {} nodes",
            read_time,
            split_time,
            start.elapsed().saturating_sub(read_time + split_time),
            self.base
        );
        Ok(())
    }
}

// A single writer drains slots in tree order while Rayon compresses later nodes.
// Do not wait for the slowest lane of an entire batch before feeding new work.
fn ordered(
    nodes: &[usize],
    budget: usize,
    encode: impl Fn(usize) -> std::result::Result<Vec<u8>, String> + Sync,
    mut write: impl FnMut(usize, Vec<u8>) -> Result<()>,
) -> Result<()> {
    let encode = &encode;
    rayon::in_place_scope_fifo(|scope| -> Result<()> {
        let mut pending = std::collections::VecDeque::new();
        let mut used = 0;
        let mut next = 0;
        for (i, node) in nodes.iter().enumerate() {
            while next < nodes.len() && pending.len() < 128 {
                let j = next;
                let weight = nodes[j];
                if !pending.is_empty() && used + weight > budget {
                    break;
                }
                used += weight;
                next += 1;
                let (tx, rx) = std::sync::mpsc::sync_channel(1);
                pending.push_back(rx);
                scope.spawn_fifo(move |_| {
                    let _ = tx.send(encode(j));
                });
            }
            let bytes = pending.pop_front().unwrap().recv()??;
            write(i, bytes)?;
            used -= *node;
        }
        Ok(())
    })
}
// Highest resident set size of this process so far, in bytes. Zero if unknown.
pub fn peak_rss() -> u64 {
    #[cfg(unix)]
    {
        // struct rusage: two timevals, then ru_maxrss as the first long.
        let mut usage = [0i64; 18];
        unsafe extern "C" {
            fn getrusage(who: i32, usage: *mut i64) -> i32;
        }
        // SAFETY: the buffer is at least as large as struct rusage on 64-bit Unix.
        if unsafe { getrusage(0, usage.as_mut_ptr()) } != 0 {
            return 0;
        }
        let rss = usage[4].max(0) as u64;
        if cfg!(target_os = "macos") {
            rss
        } else {
            rss * 1024
        }
    }
    #[cfg(windows)]
    {
        win::memory().map_or(0, |m| m.peak_working_set_size as u64)
    }
    #[cfg(not(any(unix, windows)))]
    {
        0
    }
}
#[cfg(windows)]
pub(crate) mod win {
    /// PROCESS_MEMORY_COUNTERS from psapi.h.
    #[repr(C)]
    #[derive(Default)]
    pub struct Counters {
        pub cb: u32,
        pub page_fault_count: u32,
        pub peak_working_set_size: usize,
        pub working_set_size: usize,
        pub quota_peak_paged_pool_usage: usize,
        pub quota_paged_pool_usage: usize,
        pub quota_peak_non_paged_pool_usage: usize,
        pub quota_non_paged_pool_usage: usize,
        pub pagefile_usage: usize,
        pub peak_pagefile_usage: usize,
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcess() -> isize;
        fn K32GetProcessMemoryInfo(process: isize, counters: *mut Counters, cb: u32) -> i32;
    }
    /// Memory counters of a process handle (this process when None).
    pub fn memory_of(handle: Option<isize>) -> Option<Counters> {
        let mut c = Counters {
            cb: std::mem::size_of::<Counters>() as u32,
            ..Default::default()
        };
        // SAFETY: the pseudo-handle or caller's handle is valid; c has the declared size.
        let ok = unsafe {
            K32GetProcessMemoryInfo(handle.unwrap_or_else(|| GetCurrentProcess()), &mut c, c.cb)
        };
        (ok != 0).then_some(c)
    }
    pub fn memory() -> Option<Counters> {
        memory_of(None)
    }
}
// Resident set size of this process now, in bytes. Zero if unknown.
pub fn current_rss() -> u64 {
    #[cfg(target_os = "macos")]
    {
        // mach_task_basic_info: virtual_size, resident_size, resident_size_max,
        // user_time, system_time (two u32 each), policy, suspend_count.
        #[repr(C)]
        struct Info {
            virtual_size: u64,
            resident_size: u64,
            resident_size_max: u64,
            times: [u32; 4],
            policy: i32,
            suspend_count: i32,
        }
        unsafe extern "C" {
            static mach_task_self_: u32;
            fn task_info(task: u32, flavor: i32, info: *mut Info, count: *mut u32) -> i32;
        }
        const MACH_TASK_BASIC_INFO: i32 = 20;
        let mut info = std::mem::MaybeUninit::<Info>::zeroed();
        let mut count = (std::mem::size_of::<Info>() / 4) as u32;
        // SAFETY: the buffer matches mach_task_basic_info and count is in u32 units.
        let ok = unsafe {
            task_info(
                mach_task_self_,
                MACH_TASK_BASIC_INFO,
                info.as_mut_ptr(),
                &mut count,
            )
        };
        if ok != 0 {
            return 0;
        }
        // SAFETY: task_info succeeded and filled the structure.
        unsafe { info.assume_init() }.resident_size
    }
    #[cfg(target_os = "linux")]
    {
        // Second field of statm: resident pages.
        std::fs::read_to_string("/proc/self/statm")
            .ok()
            .and_then(|s| s.split_whitespace().nth(1)?.parse::<u64>().ok())
            .map_or(0, |pages| pages * 4096)
    }
    #[cfg(windows)]
    {
        win::memory().map_or(0, |m| m.working_set_size as u64)
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
    {
        0
    }
}
/// glibc gives every thread its own heap and keeps what each one frees. With
/// this program's steady churn of multi-megabyte buffers that held about
/// 50 MiB more at no gain in speed, so a run with a ceiling uses one heap.
/// MALLOC_ARENA_MAX in the environment wins.
pub(crate) fn one_heap() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    if std::env::var_os("MALLOC_ARENA_MAX").is_none() {
        // SAFETY: plain call; it only sets a limit of the allocator.
        unsafe { libc::mallopt(libc::M_ARENA_MAX, 1) };
    }
}
pub(crate) fn release_unused() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    // SAFETY: only returns free pages to the system.
    unsafe {
        libc::malloc_trim(0);
    }
    #[cfg(target_os = "macos")]
    {
        // Return free pages held by the macOS allocator between disjoint phases.
        unsafe extern "C" {
            fn malloc_zone_pressure_relief(zone: *mut std::ffi::c_void, goal: usize) -> usize;
        }
        // SAFETY: null selects all zones and zero requests release of unused memory only.
        unsafe {
            malloc_zone_pressure_relief(std::ptr::null_mut(), 0);
        }
    }
}

fn advance(pos: u64, total: u64, bytes: usize, count: usize) -> Result<(u64, u64)> {
    Ok((
        pos.checked_add(bytes as u64)
            .ok_or("COPC byte offset overflow")?,
        total
            .checked_add(count as u64)
            .ok_or("point count overflow")?,
    ))
}

#[test]
fn large_stream_accounting() {
    let (mut offset, mut points) = (0, 0);
    let goal = 5_487_049_547u64;
    while points < goal {
        let n = (goal - points).min(100_000) as usize;
        (offset, points) = advance(offset, points, n * 15, n).unwrap();
    }
    assert_eq!((offset, points), (goal * 15, goal));
    let entry = Entry {
        key: VoxelKey::root(),
        offset,
        byte_size: 123,
        point_count: 8,
    };
    let mut buf = [0; 32];
    entry.write_le(&mut buf).unwrap();
    assert_eq!(u64::from_le_bytes(buf[16..24].try_into().unwrap()), offset);
    assert!(advance(u64::MAX, 0, 1, 1).is_err());
    assert!(advance(0, u64::MAX, 1, 1).is_err());
}

#[test]
fn ordered_writes_survive_out_of_order_completion() -> Result<()> {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let nodes: Vec<usize> = (0..300).map(|i| if i == 155 { 30 } else { 1 }).collect();
    let live = AtomicUsize::new(0);
    let mut committed = 0;
    ordered(
        &nodes,
        12,
        |i| {
            let n = live.fetch_add(nodes[i], Ordering::SeqCst) + nodes[i];
            assert!(n <= 12 || (i == 155 && n == 30));
            if i % 7 == 0 {
                std::thread::yield_now()
            }
            Ok(i.to_le_bytes().to_vec())
        },
        |i, bytes| {
            assert_eq!(i, committed);
            assert_eq!(bytes, i.to_le_bytes());
            live.fetch_sub(nodes[i], Ordering::SeqCst);
            committed += 1;
            Ok(())
        },
    )?;
    assert_eq!(committed, nodes.len());
    let mut written = 0;
    assert!(
        ordered(
            &nodes,
            12,
            |i| if i == 5 {
                Err("interrupted".to_owned())
            } else {
                Ok(vec![])
            },
            |_, _| {
                written += 1;
                Ok(())
            }
        )
        .is_err()
    );
    assert_eq!(written, 5);
    Ok(())
}

// Exercise the actual variable-size LASzip table codec at multi-billion
// point cardinality. No point payload is encoded in this test.
#[test]
fn large_table_roundtrip() -> Result<()> {
    for gb in [80u64, 100] {
        let n = gb * 1_000_000_000 * 89_231_518 / 1_300_976_304;
        let mut table = ChunkTable::default();
        let mut points = 0u64;
        let mut offset = 0u64;
        let mut entries = Vec::new();
        while points < n {
            let count = (n - points).min(10_000 + points % 7919);
            let bytes = count * 16;
            let e = Entry {
                key: VoxelKey::root(),
                offset,
                byte_size: bytes as i32,
                point_count: count as i32,
            };
            let mut buf = [0u8; 32];
            e.write_le(&mut buf)?;
            entries.extend_from_slice(&buf);
            table.push(laz::laszip::ChunkTableEntry {
                point_count: count,
                byte_count: bytes,
            });
            (offset, points) = advance(offset, points, bytes as usize, count as usize)?;
        }
        let vlr = LazVlrBuilder::default()
            .with_point_format(8, 4)?
            .with_variable_chunk_size()
            .build();
        let mut buf = Vec::new();
        table.write_to(&mut buf, &vlr)?;
        let restored = ChunkTable::read(&mut Cursor::new(buf), true)?;
        assert_eq!(restored.len(), table.len());
        let mut pos = 0;
        let mut total = 0;
        for (i, entry) in entries.chunks_exact(32).enumerate() {
            assert_eq!(u64::from_le_bytes(entry[16..24].try_into()?), pos);
            pos += restored[i].byte_count;
            total += restored[i].point_count;
        }
        assert_eq!((total, pos), (n, n * 16));
        assert!(total > u32::MAX as u64);
        println!(
            "metadata only: {gb} GB estimate, {n} points, {} entries, {pos} logical bytes",
            table.len()
        );
    }
    Ok(())
}

#[test]
fn cube_boundaries_avoid_the_coordinate_lattice() {
    let (scale, offset) = ([0.001, 0.001, 0.01], [583500.0, 4794500.91, 0.0]);
    let (min, max) = (
        [583065.146, 4794841.085, -4.03],
        [584210.098, 4794922.376, 11.53],
    );
    let (low, side) = cube(min, max, scale, offset);
    let extent = 584210.098 - 583065.146;
    assert!(side >= extent && side <= extent * 1.011, "side {side}");
    for k in 0..3 {
        assert!(low[k] <= min[k] && low[k] + side >= max[k]);
        // Every boundary to level 10 is half a quantum off the lattice.
        for level in 0..=10u32 {
            let size = side / (1u64 << level) as f64;
            for i in [0u64, 1, (1 << level) / 2, (1 << level) - 1] {
                let edge = (low[k] + i as f64 * size - offset[k]) / scale[k];
                let frac = edge - edge.floor();
                assert!((frac - 0.5).abs() < 1e-3, "axis {k} level {level}: {frac}");
            }
        }
    }
}
