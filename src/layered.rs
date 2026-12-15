//! Read independent LASzip v3 chunks directly into final packed records.
//! Specialize format 8 + four extra bytes. Other layouts use las::Reader.
use crate::Result;

// Keep each layer hot while retaining the per-point scanner channel.
const LAYER_BATCH: usize = 256;
use laz::{LazVlrBuilder, las::v3::*, laszip::ChunkTable, record::LayeredFieldDecompressor};
use std::{
    fs::File,
    io::{BufReader, Read, Seek, SeekFrom},
    path::Path,
};

pub struct Index(Vec<u64>);
impl Index {
    pub fn open(path: &Path, h: &las::Header) -> Result<Option<Self>> {
        let fmt = h.point_format();
        if !fmt.is_compressed || fmt.len() != 42 || fmt.extra_bytes != 4 {
            return Ok(None);
        }
        let v = h.laz_vlr()?;
        if v.chunk_size() != 50000
            || v.items()
                != LazVlrBuilder::default()
                    .with_point_format(8, 4)?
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
        Ok(Some(Self(offsets)))
    }
    pub fn read(&self, file: &mut BufReader<File>, start: usize, len: usize) -> Result<Vec<u8>> {
        let mut bytes = vec![0; len * 42];
        file.seek(SeekFrom::Start(self.0[start / 50000]))?;
        for (j, out) in bytes.chunks_mut(50000 * 42).enumerate() {
            let i = start / 50000 + j;
            let chunk = &mut *file;
            decode(&mut *chunk, out)?;
            if chunk.stream_position()? != self.0[i + 1] {
                return Err("LAZ chunk boundary mismatch".into());
            }
        }
        Ok(bytes)
    }
}
fn decode<R: Read + Seek>(src: &mut R, out: &mut [u8]) -> Result<()> {
    let mut xyz = LasPoint6Decompressor::default();
    let mut rgb = LasRGBDecompressor::default();
    let mut nir = LasNIRDecompressor::default();
    let mut extra = LasExtraByteDecompressor::new(4);
    let mut ctx = 0;
    xyz.init_first_point(src, &mut out[..30], &mut ctx)?;
    rgb.init_first_point(src, &mut out[30..36], &mut ctx)?;
    nir.init_first_point(src, &mut out[36..38], &mut ctx)?;
    extra.init_first_point(src, &mut out[38..42], &mut ctx)?;
    let mut n = [0; 4];
    src.read_exact(&mut n)?;
    if u32::from_le_bytes(n) as usize != out.len() / 42 {
        return Err("LAZ point count mismatch".into());
    }
    xyz.read_layers_sizes(src)?;
    rgb.read_layers_sizes(src)?;
    nir.read_layers_sizes(src)?;
    extra.read_layers_sizes(src)?;
    xyz.read_layers(src)?;
    rgb.read_layers(src)?;
    nir.read_layers(src)?;
    extra.read_layers(src)?;
    for block in out[42..].chunks_mut(42 * LAYER_BATCH) {
        let mut contexts = [0usize; LAYER_BATCH];
        for (p, ctx) in block.chunks_exact_mut(42).zip(&mut contexts) {
            LayeredFieldDecompressor::<R>::decompress_field_with(&mut xyz, &mut p[..30], ctx)?;
        }
        for (p, ctx) in block.chunks_exact_mut(42).zip(&mut contexts) {
            LayeredFieldDecompressor::<R>::decompress_field_with(&mut rgb, &mut p[30..36], ctx)?;
        }
        for (p, ctx) in block.chunks_exact_mut(42).zip(&mut contexts) {
            LayeredFieldDecompressor::<R>::decompress_field_with(&mut nir, &mut p[36..38], ctx)?;
            LayeredFieldDecompressor::<R>::decompress_field_with(&mut extra, &mut p[38..], ctx)?;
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
