//! Build one synthetic LAZ from translated copies of a survey without recompressing.
//! A layered LAZ chunk stores its first point raw and every later point as a
//! difference, so translating a chunk only changes the first X and Y.
//! Each copy keeps whole 50,000-point chunks only. Benchmark fixture, not a survey.
use laz::laszip::{ChunkTable, ChunkTableEntry};
use std::{
    env,
    fs::File,
    io::{BufWriter, Read, Seek, SeekFrom, Write},
};
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const CHUNK: u64 = 50_000;
fn main() -> Result<()> {
    let a: Vec<String> = env::args().collect();
    if a.len() < 4 {
        return Err("mosaic SOURCE.laz OUTPUT.laz COPIES [COLUMNS]".into());
    }
    let copies: u64 = a[3].parse()?;
    let columns: u64 = a.get(4).map_or(Ok(copies), |v| v.parse())?;
    let mut reader = las::Reader::from_path(&a[1])?;
    let h = reader.header().clone();
    let vlr = h.laz_vlr()?;
    let fmt = *h.point_format();
    if vlr.chunk_size() as u64 != CHUNK || !fmt.is_extended || copies == 0 || columns == 0 {
        return Err("needs LAS 1.4 PF6-8 with 50,000-point chunks".into());
    }
    let chunks = h.number_of_points() / CHUNK;
    let n = chunks * CHUNK;
    let width = fmt.len() as usize;
    let (mut min, mut max) = ([i32::MAX; 3], [i32::MIN; 3]);
    let mut returns = [0u64; 15];
    let mut left = n;
    while left > 0 {
        let mut b = las::PointDataBuilder::new().for_header(&h).build();
        let got = reader.fill_points(left.min(1_000_000), &mut b)?;
        for p in b.raw_bytes().chunks_exact(width) {
            for k in 0..3 {
                let q = i32::from_le_bytes(p[k * 4..k * 4 + 4].try_into()?);
                min[k] = min[k].min(q);
                max[k] = max[k].max(q);
            }
            let r = (p[14] & 15) as usize;
            if r > 0 {
                returns[r - 1] += 1
            }
        }
        left -= got;
    }
    drop(reader);
    let mut src = File::open(&a[1])?;
    let mut head = las::raw::Header::read_from(&mut src)?;
    let start = head.offset_to_point_data as u64;
    let mut prefix = vec![0; (start - head.header_size as u64) as usize];
    src.seek(SeekFrom::Start(head.header_size as u64))?;
    src.read_exact(&mut prefix)?;
    src.seek(SeekFrom::Start(start))?;
    let table = ChunkTable::read_from(&mut src, &vlr)?;
    let first = src.stream_position()?;
    let bytes: u64 = (0..chunks as usize).map(|i| table[i].byte_count).sum();
    let mut body = vec![0; bytes as usize];
    src.seek(SeekFrom::Start(first))?;
    src.read_exact(&mut body)?;
    let step = [
        ((max[0] - min[0]) as f64 + 10. / head.x_scale_factor).ceil() as i64,
        ((max[1] - min[1]) as f64 + 10. / head.y_scale_factor).ceil() as i64,
    ];
    let rows = copies.div_ceil(columns);
    if max[0] as i64 + step[0] * (columns.min(copies) as i64 - 1) > i32::MAX as i64
        || max[1] as i64 + step[1] * (rows as i64 - 1) > i32::MAX as i64
    {
        return Err("extent exceeds 32-bit coordinates".into());
    }
    let mut w = BufWriter::with_capacity(8 << 20, File::create_new(&a[2])?);
    let far = [
        max[0] as i64 + step[0] * (columns.min(copies) as i64 - 1),
        max[1] as i64 + step[1] * (rows as i64 - 1),
    ];
    head.min_x = min[0] as f64 * head.x_scale_factor + head.x_offset;
    head.min_y = min[1] as f64 * head.y_scale_factor + head.y_offset;
    head.min_z = min[2] as f64 * head.z_scale_factor + head.z_offset;
    head.max_x = far[0] as f64 * head.x_scale_factor + head.x_offset;
    head.max_y = far[1] as f64 * head.y_scale_factor + head.y_offset;
    head.max_z = max[2] as f64 * head.z_scale_factor + head.z_offset;
    head.number_of_point_records = 0;
    head.number_of_points_by_return = [0; 5];
    head.evlr = None;
    head.large_file = Some(las::raw::header::LargeFile {
        number_of_point_records: n * copies,
        number_of_points_by_return: returns.map(|c| c * copies),
    });
    head.padding.clear();
    head.write_to(&mut w)?;
    w.write_all(&prefix)?;
    let total = bytes * copies;
    w.write_all(&((start + 8 + total) as i64).to_le_bytes())?;
    let mut out = ChunkTable::default();
    for c in 0..copies {
        let shift = [
            (c % columns) as i64 * step[0],
            (c / columns) as i64 * step[1],
        ];
        let mut pos = 0usize;
        for i in 0..chunks as usize {
            let len = table[i].byte_count as usize;
            let chunk = &body[pos..pos + len];
            for k in 0..2 {
                let q = i32::from_le_bytes(chunk[k * 4..k * 4 + 4].try_into()?) as i64 + shift[k];
                w.write_all(&i32::try_from(q)?.to_le_bytes())?;
            }
            w.write_all(&chunk[8..])?;
            out.push(ChunkTableEntry {
                point_count: CHUNK,
                byte_count: len as u64,
            });
            pos += len;
        }
    }
    out.write_to(&mut w, &vlr)?;
    w.flush()?;
    println!("{} points, {} bytes", n * copies, w.stream_position()?);
    Ok(())
}
