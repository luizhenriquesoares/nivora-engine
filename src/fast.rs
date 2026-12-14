//! Fast path for LAS 1.4 tiles. Retain packed records and partition only u32 indices.
use super::Result;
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
struct Node {
    key: VoxelKey,
    ids: Vec<u32>,
}
struct Cloud {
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
    // Keep one representative per grid cell. Send every other point to exactly one child.
    fn split(
        &self,
        key: VoxelKey,
        ids: impl ExactSizeIterator<Item = u32>,
        nodes: &mut Vec<Node>,
    ) -> Result<()> {
        if ids.len() <= self.limit {
            nodes.push(Node {
                key,
                ids: ids.collect(),
            });
            return Ok(());
        }
        if key.level >= 30 {
            return Err("too many coincident points".into());
        }
        let mut used = vec![0u64; GRID.pow(3) / 64];
        let mut children: [Vec<u32>; 8] = std::array::from_fn(|_| Vec::new());
        let mut keep = Vec::new();
        let factor = (1u64 << key.level) as f64 * GRID as f64 / self.side;
        let origin = [key.x, key.y, key.z];
        for id in ids {
            let b = self.record(id);
            let axis = |k: usize| {
                let raw = i32::from_le_bytes(b[4 * k..4 * k + 4].try_into().unwrap());
                let x = (raw as f64 * self.scale[k] + self.offset[k] - self.low[k]) * factor;
                ((x - origin[k] as f64 * GRID as f64) as usize).min(GRID - 1)
            };
            let (x, y, z) = (axis(0), axis(1), axis(2));
            let cell = (x * GRID + y) * GRID + z;
            let bit = 1u64 << (cell % 64);
            if keep.len() < self.limit && used[cell / 64] & bit == 0 {
                used[cell / 64] |= bit;
                keep.push(id);
            } else {
                let oct = (x >> 6) | ((y >> 6) << 1) | ((z >> 6) << 2);
                children[oct].push(id);
            }
        }
        drop(used);
        nodes.push(Node { key, ids: keep });
        for (i, c) in children.into_iter().enumerate() {
            if !c.is_empty() {
                self.split(key.child(i as u8)?, c.into_iter(), nodes)?
            }
        }
        Ok(())
    }
    fn compress(&self, node: &Node, vlr: &LazVlr) -> std::result::Result<Vec<u8>, String> {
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
    out: &Path,
    h: &las::Header,
    wkt: &str,
    limit: usize,
    cache: Option<&crate::checkpoint::Cache>,
) -> Result<()> {
    let n = u32::try_from(h.number_of_points())?;
    let width = h.point_format().len() as usize;
    let start = std::time::Instant::now();
    let parts = (0..(n as usize).div_ceil(BLOCK))
        .into_par_iter()
        .map(|j| -> std::result::Result<_, String> {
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
                let mut r = las::Reader::from_path(input).map_err(|e| e.to_string())?;
                if offset > 0 {
                    r.seek(offset as u64).map_err(|e| e.to_string())?
                }
                let mut b = las::PointDataBuilder::new().for_header(r.header()).build();
                if r.fill_points(len, &mut b).map_err(|e| e.to_string())? != len
                    || b.record_len() != width
                {
                    return Err("short or inconsistent input".into());
                }
                if let Some(c) = cache {
                    c.save(&name, b.raw_bytes()).map_err(|e| e.to_string())?;
                }
                b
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
                    || !(axis.scale > 0.0 && axis.scale.is_finite() && axis.offset.is_finite())
                    || axis.direct(min[k]) < lo - 1e-7
                    || axis.direct(max[k]) > hi + 1e-7
                {
                    return Err("invalid LAS bounds or transform".into());
                }
            }
            Ok((b, times, counts))
        })
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let mut times = (f64::INFINITY, f64::NEG_INFINITY);
    let mut counts = [0u64; 15];
    let mut blocks = Vec::new();
    for (b, t, c) in parts {
        blocks.push(b);
        times = (times.0.min(t.0), times.1.max(t.1));
        for i in 0..15 {
            counts[i] += c[i]
        }
    }
    let read = start.elapsed();
    let mut head = Header::read_from(File::open(input)?)?;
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
    let cloud = Cloud {
        blocks,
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
    let mut nodes = Vec::new();
    cloud.split(VoxelKey::root(), 0..n, &mut nodes)?;
    let built = start.elapsed();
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
        number_of_point_records: n.into(),
        number_of_points_by_return: counts,
    });
    head.offset_to_point_data = u32::try_from(375 + headers.len())?;
    let mut w = BufWriter::new(File::create(out)?);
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
    let mut total = 0usize;
    // Bound active buffers, serialize chunks in tree order independent of scheduling.
    let mut index = 0usize;
    for group in nodes.chunks(rayon::current_num_threads().min(10) * 2) {
        let compressed = group
            .par_iter()
            .enumerate()
            .map(|(i, node)| {
                let Some(c) = cache else {
                    return cloud.compress(node, &zip);
                };
                let name = format!("node-{}", index + i);
                if let Some(data) = c.load(&name).map_err(|e| e.to_string())? {
                    return Ok(data);
                }
                let data = cloud.compress(node, &zip)?;
                c.save(&name, &data).map_err(|e| e.to_string())?;
                Ok(data)
            })
            .collect::<std::result::Result<Vec<_>, _>>()?;
        index += group.len();
        if cache.is_some() {
            eprintln!("checkpoint nodes={index}/{}", nodes.len())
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
            pos += payload.len() as u64;
            total += count;
        }
    }
    if total != n as usize {
        return Err("partition lost points".into());
    }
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
        read,
        built - read,
        start.elapsed() - built,
        nodes.len()
    );
    Ok(())
}
