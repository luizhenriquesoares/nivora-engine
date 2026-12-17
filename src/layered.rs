//! Read independent LASzip v3 chunks directly into final packed records.
//! Share a single offset index across windows for standard 50k layered chunks.
use crate::Result;

// Keep each layer hot while retaining the per-point scanner channel.
const LAYER_BATCH: usize = 256;
use laz::{LazVlrBuilder, las::v3::*, laszip::ChunkTable, record::LayeredFieldDecompressor};
use std::{
    fs::File,
    io::{BufReader, Read, Seek, SeekFrom},
    path::Path,
};

pub struct Index(Vec<u64>, usize, usize);
impl Index {
    pub fn open(path: &Path, h: &las::Header) -> Result<Option<Self>> {
        let fmt = h.point_format();
        if !fmt.is_compressed || !matches!((fmt.to_u8()?, fmt.extra_bytes), (6..=8, 0) | (8, 4)) {
            return Ok(None);
        }
        let v = h.laz_vlr()?;
        if v.chunk_size() != 50000
            || v.items()
                != LazVlrBuilder::default()
                    .with_point_format(fmt.to_u8()?, fmt.extra_bytes)?
                    .build()
                    .items()
        {
            return Ok(None);
        }
        let mut f = BufReader::new(File::open(path)?);
        let raw = las::raw::Header::read_from(&mut f)?;
        f.seek(SeekFrom::Start(raw.offset_to_point_data as u64))?;
        let table = ChunkTable::read_from(&mut f, &v)?;
        if table.len() as u64 != h.number_of_points().div_ceil(50000) {
            return Ok(None);
        }
        let mut pos = f.stream_position()?;
        let mut offsets = vec![pos];
        for i in 0..table.len() {
            pos = pos
                .checked_add(table[i].byte_count)
                .ok_or("chunk offset overflow")?;
            offsets.push(pos);
        }
        if pos > f.get_ref().metadata()?.len() {
            return Err("truncated LAZ".into());
        }
        Ok(Some(Self(
            offsets,
            fmt.len() as usize,
            fmt.extra_bytes as usize,
        )))
    }
    pub fn read(&self, file: &mut BufReader<File>, start: usize, len: usize) -> Result<Vec<u8>> {
        let mut bytes = vec![0; len * self.1];
        file.seek(SeekFrom::Start(self.0[start / 50000]))?;
        for (j, out) in bytes.chunks_mut(50000 * self.1).enumerate() {
            let i = start / 50000 + j;
            let chunk = &mut *file;
            match (self.1, self.2) {
                (30, 0) => decode::<_, 30>(&mut *chunk, out)?,
                (36, 0) => decode::<_, 36>(&mut *chunk, out)?,
                (38, 0) => decode::<_, 38>(&mut *chunk, out)?,
                (42, 4) => decode::<_, 42>(&mut *chunk, out)?,
                _ => unreachable!(),
            }
            if chunk.stream_position()? != self.0[i + 1] {
                return Err("LAZ chunk boundary mismatch".into());
            }
        }
        Ok(bytes)
    }
}
fn decode<R: Read + Seek, const W: usize>(src: &mut R, out: &mut [u8]) -> Result<()> {
    let mut xyz = LasPoint6Decompressor::default();
    let mut rgb = LasRGBDecompressor::default();
    let mut nir = LasNIRDecompressor::default();
    let mut extra = LasExtraByteDecompressor::new(4);
    let mut ctx = 0;
    xyz.init_first_point(src, &mut out[..30], &mut ctx)?;
    if W >= 36 {
        rgb.init_first_point(src, &mut out[30..36], &mut ctx)?;
    }
    if W >= 38 {
        nir.init_first_point(src, &mut out[36..38], &mut ctx)?;
    }
    if W >= 42 {
        extra.init_first_point(src, &mut out[38..42], &mut ctx)?;
    }
    let mut n = [0; 4];
    src.read_exact(&mut n)?;
    if u32::from_le_bytes(n) as usize != out.len() / W {
        return Err("LAZ point count mismatch".into());
    }
    xyz.read_layers_sizes(src)?;
    if W >= 36 {
        rgb.read_layers_sizes(src)?;
    }
    if W >= 38 {
        nir.read_layers_sizes(src)?;
    }
    if W >= 42 {
        extra.read_layers_sizes(src)?;
    }
    xyz.read_layers(src)?;
    if W >= 36 {
        rgb.read_layers(src)?;
    }
    if W >= 38 {
        nir.read_layers(src)?;
    }
    if W >= 42 {
        extra.read_layers(src)?;
    }
    for block in out[W..].chunks_mut(W * LAYER_BATCH) {
        let mut contexts = [0usize; LAYER_BATCH];
        for (p, ctx) in block.chunks_exact_mut(W).zip(&mut contexts) {
            LayeredFieldDecompressor::<R>::decompress_field_with(&mut xyz, &mut p[..30], ctx)?;
        }
        for (p, ctx) in block.chunks_exact_mut(W).zip(&mut contexts) {
            if W >= 36 {
                LayeredFieldDecompressor::<R>::decompress_field_with(
                    &mut rgb,
                    &mut p[30..36],
                    ctx,
                )?;
            }
        }
        for (p, ctx) in block.chunks_exact_mut(W).zip(&mut contexts) {
            if W >= 38 {
                LayeredFieldDecompressor::<R>::decompress_field_with(
                    &mut nir,
                    &mut p[36..38],
                    ctx,
                )?;
            }
            if W >= 42 {
                LayeredFieldDecompressor::<R>::decompress_field_with(
                    &mut extra,
                    &mut p[38..],
                    ctx,
                )?;
            }
        }
    }
    Ok(())
}

// Encode from scattered records without a gather buffer or per-field dynamic dispatch.
pub fn encode<'a>(mut points: impl ExactSizeIterator<Item = &'a [u8]>) -> std::io::Result<Vec<u8>> {
    use laz::record::LayeredFieldCompressor;
    let n = points.len();
    let mut out = Vec::with_capacity(n * 17 + 128);
    out.extend_from_slice(&[0; 8]);
    let mut xyz = LasPoint6Compressor::default();
    let mut rgb = LasRGBCompressor::default();
    let mut nir = LasNIRCompressor::default();
    let mut extra = LasExtraByteCompressor::new(4);
    let mut ctx = 0;
    let first = points.next().ok_or(std::io::ErrorKind::InvalidData)?;
    xyz.init_first_point(&mut out, &first[..30], &mut ctx)?;
    rgb.init_first_point(&mut out, &first[30..36], &mut ctx)?;
    nir.init_first_point(&mut out, &first[36..38], &mut ctx)?;
    extra.init_first_point(&mut out, &first[38..], &mut ctx)?;
    let mut batch = Vec::with_capacity(LAYER_BATCH);
    while points.len() > 0 {
        batch.clear();
        batch.extend(points.by_ref().take(LAYER_BATCH).map(|p| (p, 0usize)));
        for (p, ctx) in &mut batch {
            LayeredFieldCompressor::<Vec<u8>>::compress_field_with(&mut xyz, &p[..30], ctx)?;
        }
        for (p, ctx) in &mut batch {
            LayeredFieldCompressor::<Vec<u8>>::compress_field_with(&mut rgb, &p[30..36], ctx)?;
        }
        for (p, ctx) in &mut batch {
            LayeredFieldCompressor::<Vec<u8>>::compress_field_with(&mut nir, &p[36..38], ctx)?;
            LayeredFieldCompressor::<Vec<u8>>::compress_field_with(&mut extra, &p[38..], ctx)?;
        }
    }
    out.extend_from_slice(&(n as u32).to_le_bytes());
    xyz.write_layers_sizes(&mut out)?;
    rgb.write_layers_sizes(&mut out)?;
    nir.write_layers_sizes(&mut out)?;
    extra.write_layers_sizes(&mut out)?;
    xyz.write_layers(&mut out)?;
    rgb.write_layers(&mut out)?;
    nir.write_layers(&mut out)?;
    extra.write_layers(&mut out)?;
    let end = out.len() as u64;
    out[..8].copy_from_slice(&end.to_le_bytes());
    Ok(out)
}
