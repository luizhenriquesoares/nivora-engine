//! Single-file COPC output. Global counts/offsets are u64. IDs are local to a bounded subtree.
use super::Result;
mod refs;
mod stream;
pub const SUBTREE: usize = 192 * 1024 * 1024;
use copc_core::{CopcInfo, Entry, VoxelKey};
use las::raw::{Header, header::Evlr};
use laz::{
    LasZipCompressor, LazVlr, LazVlrBuilder,
    laszip::{ChunkTable, ChunkTableEntry},
};
use rayon::prelude::*;
use std::{
    fs::File,
    io::{BufWriter, Cursor, Seek, SeekFrom, Write},
    path::Path,
};

const BLOCK: usize = 100_000;
const GRID: usize = 128;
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
    // Keep one representative per grid cell. Send every other point to exactly one child.
    fn split(
        &self,
        key: VoxelKey,
        len: usize,
        ids: impl Iterator<Item = u32>,
        nodes: &mut Vec<Node>,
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
        if key.level == 0 && len >= 500_000 {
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
                        self.split(child, c.len, c.ids(&self.pool), &mut branch)
                            .map_err(|e| e.to_string())?;
                    }
                    Ok(branch)
                })
                .collect::<std::result::Result<Vec<_>, _>>()?;
            nodes.extend(branches.into_iter().flatten());
        } else {
            for (i, c) in children.into_iter().enumerate() {
                if !c.is_empty() {
                    self.split(key.child(i as u8)?, c.len, c.ids(&self.pool), nodes)?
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
fn vlr(w: &mut impl Write, user: &str, id: u16, payload: &[u8], extended: bool) -> Result<()> {
    let mut head = [0u8; 60];
    head[2..2 + user.len()].copy_from_slice(user.as_bytes());
    head[18..20].copy_from_slice(&id.to_le_bytes());
    if extended {
        head[20..28].copy_from_slice(&(payload.len() as u64).to_le_bytes());
        w.write_all(&head)?
    } else {
        head[20..22].copy_from_slice(&u16::try_from(payload.len())?.to_le_bytes());
        w.write_all(&head[..54])?
    }
    w.write_all(payload)?;
    Ok(())
}
pub fn convert(
    input: &Path,
    out: impl Write + Seek,
    h: &las::Header,
    wkt: &str,
    limit: usize,
    cache: Option<&crate::checkpoint::Cache>,
    disk: Option<&Path>,
    shift: f64,
    compact: bool,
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
    let center = (
        (head.min_x + head.max_x) / 2.,
        (head.min_y + head.max_y) / 2.,
        (head.min_z + head.max_z) / 2.,
    );
    let side = (head.max_x - head.min_x)
        .max(head.max_y - head.min_y)
        .max(head.max_z - head.min_z)
        .max(0.001);
    let half = side / 2.;
    let mut cloud = Cloud {
        pool: Pool::default(),
        blocks: Vec::new(),
        width,
        low: [center.0 - half, center.1 - half, center.2 - half],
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
    let mut w = BufWriter::new(out);
    head.write_to(&mut w)?;
    w.write_all(&headers)?;
    let ptr = w.stream_position()?;
    if ptr != head.offset_to_point_data as u64 {
        return Err("header size mismatch".into());
    }
    w.write_all(&[0; 8])?;
    let mut table = ChunkTable::default();
    let mut entries = Vec::new();
    let mut pos = ptr + 8;
    let mut total = 0u64;
    let mut base = 0usize;
    let mut emit = |cloud: &Cloud, nodes: &[Node]| -> Result<()> {
        // Schedule by estimated work, commit by canonical tree position.
        let mut index = 0;
        let weights: Vec<_> = nodes.iter().map(|n| n.ids.len()).collect();
        let ends = plan(&weights, width, rayon::current_num_threads());
        for end in ends {
            let group = &nodes[index..end];
            let mut order: Vec<usize> = (0..group.len()).collect();
            order.sort_unstable_by_key(|&i| std::cmp::Reverse(group[i].ids.len()));
            let cursor = std::sync::atomic::AtomicUsize::new(0);
            let workers = rayon::current_num_threads().min(group.len());
            let encode = |i: usize| -> std::result::Result<Vec<u8>, String> {
                let node = &group[i];
                let Some(c) = cache else {
                    return cloud.compress(node, &zip);
                };
                let name = format!("node-{}", base + index + i);
                if let Some(data) = c.load(&name).map_err(|e| e.to_string())? {
                    return Ok(data);
                }
                let data = cloud.compress(node, &zip)?;
                c.save(&name, &data).map_err(|e| e.to_string())?;
                Ok(data)
            };
            let lanes = (0..workers)
                .into_par_iter()
                .map(|_| {
                    let mut chunks = Vec::new();
                    while let Some(&i) =
                        order.get(cursor.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
                    {
                        chunks.push((i, encode(i)?));
                    }
                    Ok(chunks)
                })
                .collect::<std::result::Result<Vec<_>, String>>()?;
            let mut compressed = vec![Vec::new(); group.len()];
            for (i, bytes) in lanes.into_iter().flatten() {
                compressed[i] = bytes
            }
            index += group.len();
            if cache.is_some() {
                if disk.is_some() {
                    eprintln!("checkpoint cached_nodes={}", base + index)
                } else {
                    eprintln!("checkpoint nodes={index}/{}", nodes.len())
                }
            }
            for (node, bytes) in group.iter().zip(compressed) {
                let payload = &bytes[8..];
                let count = node.ids.len();
                let entry = Entry {
                    key: node.key,
                    offset: pos,
                    byte_size: payload.len().try_into()?,
                    point_count: count.try_into()?,
                };
                let mut buf = [0; 32];
                entry.write_le(&mut buf)?;
                entries.extend_from_slice(&buf);
                w.write_all(payload)?;
                table.push(ChunkTableEntry {
                    point_count: count as u64,
                    byte_count: payload.len() as u64,
                });
                (pos, total) = advance(pos, total, payload.len(), count)?;
            }
        }
        base += nodes.len();
        Ok(())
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
    let mut root = disk.map(|dir| stream::Split::new(dir, VoxelKey::root(), n, compact));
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
        )?;
        eprintln!(
            "scratch_peak_bytes={} scratch_written_bytes={} reread_blocks={}",
            stats.peak, stats.written, stats.reread
        );
    } else {
        let now = std::time::Instant::now();
        let mut nodes = Vec::new();
        cloud.split(VoxelKey::root(), n as usize, 0..n as u32, &mut nodes)?;
        cloud.pool.lock().unwrap().clear();
        release_unused();
        split_time += now.elapsed();
        emit(&cloud, &nodes)?;
    }
    if total != n {
        return Err("partition lost points".into());
    }
    head.large_file.as_mut().unwrap().number_of_points_by_return = counts;
    table.write_to(&mut w, &zip)?;
    let evlr = w.stream_position()?;
    vlr(&mut w, "copc", 1000, &entries, true)?;
    head.evlr = Some(Evlr {
        start_of_first_evlr: evlr,
        number_of_evlrs: 1,
    });
    w.rewind()?;
    head.write_to(&mut w)?;
    let info = CopcInfo {
        center,
        halfsize: half,
        spacing: side / GRID as f64,
        root_hier_offset: evlr + 60,
        root_hier_size: entries.len() as u64,
        gpstime_min: times.0,
        gpstime_max: times.1,
    };
    w.seek(SeekFrom::Start(375 + 54))?;
    w.write_all(&info.write_le_bytes()?)?;
    w.seek(SeekFrom::Start(ptr))?;
    w.write_all(&pos.to_le_bytes())?;
    w.flush()?;
    eprintln!(
        "read {:?}, index {:?}, encode {:?}, {} nodes",
        read_time,
        split_time,
        start.elapsed().saturating_sub(read_time + split_time),
        base
    );
    Ok(())
}

// Shortest path on the sequence of COPC node boundaries. An edge represents
// one bounded reorder window. Model its cost by list-scheduling the largest
// nodes first on identical lanes, plus per-node setup and a barrier penalty.
// This optimizes the model, not the actual OS scheduling or the LAZ codec.
fn plan(sizes: &[usize], width: usize, threads: usize) -> Vec<usize> {
    let lanes = threads.clamp(1, 32);
    let budget = (lanes.min(12) * 6 * 1024 * 1024) / width;
    let mut scores = vec![u64::MAX; sizes.len() + 1];
    let mut next = vec![0; sizes.len()];
    scores[sizes.len()] = 0;
    let mut sorted = Vec::new();
    let mut load = vec![0u64; lanes];
    for start in (0..sizes.len()).rev() {
        let mut points = 0;
        sorted.clear();
        for end in start..(start + (lanes * 10).min(96)).min(sizes.len()) {
            points += sizes[end];
            if points > budget && end > start {
                break;
            }
            let at = sorted.partition_point(|&n| n > sizes[end]);
            sorted.insert(at, sizes[end]);
            load.fill(0);
            for &n in &sorted {
                let slot = load.iter_mut().min().unwrap();
                *slot += n as u64 + 512;
            }
            let score = load.iter().max().unwrap() + 2048 + scores[end + 1];
            if score <= scores[start] {
                scores[start] = score;
                next[start] = end + 1
            }
        }
    }
    let mut i = 0;
    let mut ends = Vec::new();
    while i < sizes.len() {
        i = next[i];
        ends.push(i)
    }
    ends
}

#[cfg(test)]
mod tests {
    use super::plan;
    #[test]
    fn windows_cover_every_node_and_bound_reordering() {
        for threads in [1, 2, 6, 10, 32] {
            for sizes in [
                vec![],
                vec![5_000_000],
                vec![100; 300],
                (1..200).map(|i| (i * 7919) % 100000 + 1).collect(),
            ] {
                let mut start = 0;
                for end in plan(&sizes, 42, threads) {
                    assert!(end > start && end <= sizes.len());
                    assert!(
                        end == start + 1
                            || sizes[start..end].iter().sum::<usize>() * 42
                                <= threads.min(12) * 8 * 1024 * 1024
                    );
                    start = end;
                }
                assert_eq!(start, sizes.len());
            }
        }
    }
}

fn release_unused() {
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
