//! Stable external octree partitioning. Scratch files are anonymous, so even
//! SIGKILL closes them. Only checkpointed blocks and compressed nodes persist.
use super::*;
use std::io::Read;
use std::time::{Duration, Instant};

#[derive(Default)]
pub(super) struct Stats {
    pub live: u64,
    pub peak: u64,
    pub written: u64,
    pub reread: u64,
}
struct Run {
    prev: u64,
    file: BufWriter<File>,
    count: u64,
}
pub(super) struct Split<'a> {
    compact: bool,
    dir: &'a Path,
    key: VoxelKey,
    count: u64,
    grid: Vec<u64>,
    keep: Vec<u8>,
    runs: [Option<Run>; 8],
}

fn packed(h: &las::Header, bytes: Vec<u8>) -> Result<las::PointData> {
    Ok(las::PointDataBuilder::new()
        .for_header(h)
        .build_from_bytes(bytes)?)
}

impl<'a> Split<'a> {
    pub(super) fn new(dir: &'a Path, key: VoxelKey, count: u64, compact: bool) -> Self {
        Self {
            compact,
            dir,
            key,
            count,
            grid: vec![0; GRID.pow(3) / 64],
            keep: vec![],
            runs: std::array::from_fn(|_| None),
        }
    }
    pub(super) fn feed(
        &mut self,
        c: &Cloud,
        bytes: &[u8],
        mut ids: impl Iterator<Item = u64>,
    ) -> Result<()> {
        if self.count <= c.limit as u64 {
            self.keep.extend_from_slice(bytes);
            return Ok(());
        }
        if self.key.level >= 30 {
            return Err("too many coincident points".into());
        }
        for point in bytes.chunks_exact(c.width) {
            let id = ids.next().ok_or("missing source index")?;
            let cell = c.cell(self.key, point);
            let bit = 1u64 << (cell % 64);
            if self.keep.len() < c.limit * c.width && self.grid[cell / 64] & bit == 0 {
                self.grid[cell / 64] |= bit;
                self.keep.extend_from_slice(point);
            } else {
                let oct = (cell >> 20) | ((cell >> 12) & 2) | ((cell >> 4) & 4);
                let slot = &mut self.runs[oct];
                if slot.is_none() {
                    *slot = Some(Run {
                        prev: 0,
                        file: BufWriter::with_capacity(
                            256 * 1024,
                            tempfile::tempfile_in(self.dir)?,
                        ),
                        count: 0,
                    });
                }
                let run = slot.as_mut().unwrap();
                if self.compact {
                    refs::put(&mut run.file, &mut run.prev, id)?
                } else {
                    run.file.write_all(point)?;
                }
                run.count += 1;
            }
        }
        Ok(())
    }
    pub(super) fn drain(
        self,
        c: &mut Cloud,
        h: &las::Header,
        emit: &mut impl FnMut(&Cloud, &[Node]) -> Result<()>,
        elapsed: &mut Duration,
        stride: usize,
        load: &impl Fn(Vec<usize>) -> Result<Vec<las::PointData>>,
        stats: &mut Stats,
    ) -> Result<()> {
        let start = Instant::now();
        let Self {
            compact,
            dir,
            key,
            count,
            grid,
            keep,
            runs,
        } = self;
        drop(grid);
        let kept = keep.len() / c.width;
        if kept == 0 || kept as u64 + runs.iter().flatten().map(|r| r.count).sum::<u64>() != count {
            return Err("invalid partition cardinality".into());
        }
        for block in keep.chunks(BLOCK * c.width) {
            c.blocks.push(packed(h, block.to_vec())?);
        }
        drop(keep);
        *elapsed += start.elapsed();
        emit(
            c,
            &[Node {
                key,
                ids: (0..u32::try_from(kept)?).collect(),
            }],
        )?;
        c.blocks.clear();
        // Seal all siblings before descending. Do not retain write buffers on the stack.
        let mut children = Vec::new();
        for (i, run) in runs.into_iter().enumerate() {
            if let Some(run) = run {
                let mut file = run.file.into_inner().map_err(|e| e.into_error())?;
                let size = file.stream_position()?;
                stats.live += size;
                stats.written += size;
                stats.peak = stats.peak.max(stats.live);
                file.rewind()?;
                children.push((key.child(i as u8)?, run.count, size, file));
            }
        }
        for (child, len, size, mut file) in children {
            let start = Instant::now();
            let mut next =
                (len > (SUBTREE / c.width) as u64).then(|| Self::new(dir, child, len, compact));
            if compact {
                let mut window = refs::Window::new(file, len);
                let mut tail = Vec::new();
                while let Some((ids, data)) = window.next(
                    h.number_of_points(),
                    stride,
                    &|blocks| load(blocks),
                    c.width,
                )? {
                    stats.reread += ids
                        .chunk_by(|a, b| *a / BLOCK as u64 == *b / BLOCK as u64)
                        .count() as u64;
                    if let Some(split) = &mut next {
                        split.feed(c, &data, ids.into_iter())?;
                    } else {
                        let mut bytes = data.as_slice();
                        while !bytes.is_empty() {
                            let take = bytes.len().min(BLOCK * c.width - tail.len());
                            tail.extend_from_slice(&bytes[..take]);
                            bytes = &bytes[take..];
                            if tail.len() == BLOCK * c.width {
                                c.blocks.push(packed(h, std::mem::take(&mut tail))?);
                            }
                        }
                    }
                }
                if !tail.is_empty() {
                    c.blocks.push(packed(h, tail)?)
                }
            } else {
                let mut remaining = len;
                while remaining > 0 {
                    let take = remaining.min(BLOCK as u64);
                    let mut data = vec![0; take as usize * c.width];
                    file.read_exact(&mut data)?;
                    if let Some(split) = &mut next {
                        split.feed(c, &data, std::iter::repeat(0))?;
                    } else {
                        c.blocks.push(packed(h, data)?);
                    }
                    remaining -= take;
                }
                drop(file);
            }
            // Account for simultaneous parent and child files just before parent close.
            if let Some(ref mut split) = next {
                let mut pending = 0u64;
                for child in split.runs.iter_mut().flatten() {
                    pending += child.file.stream_position()?
                }
                stats.peak = stats.peak.max(stats.live + pending);
            }
            stats.live -= size;
            if let Some(split) = next {
                *elapsed += start.elapsed();
                split.drain(c, h, emit, elapsed, stride, load, stats)?;
            } else {
                let local = u32::try_from(len)?;
                let mut nodes = Vec::new();
                c.split(child, local as usize, 0..local, &mut nodes)?;
                *elapsed += start.elapsed();
                emit(c, &nodes)?;
                c.blocks.clear();
            }
        }
        Ok(())
    }
}
