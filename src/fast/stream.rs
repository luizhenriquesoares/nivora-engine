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
    // Only the root may fuse its children. No per-level memory multiplier.
    fused: Option<Box<[Split<'a>; 8]>>,
    deferred: Vec<u64>,
}

pub(super) fn packed(h: &las::Header, bytes: Vec<u8>) -> Result<las::PointData> {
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
            fused: None,
            deferred: Vec::new(),
            runs: std::array::from_fn(|_| None),
        }
    }
    pub(super) fn fuse_root(&mut self, c: &Cloud, subtree: usize) -> Result<()> {
        // For large compact jobs avoid materializing and rereading the entire first level.
        // Bound sibling buffers independently of total point count.
        if self.compact
            && self.key.level == 0
            && subtree >= 192 << 20
            && self.count > 8 * (subtree / c.width) as u64
            && c.limit * (c.width + 8) <= 6 << 20
        {
            let mut children: Vec<Self> = Vec::with_capacity(8);
            for i in 0..8 {
                let mut child = Self::new(self.dir, self.key.child(i)?, 0, true);
                child.keep.reserve_exact(c.width * c.limit);
                child.deferred.reserve_exact(c.limit);
                children.push(child);
            }
            self.fused = Some(
                children
                    .into_boxed_slice()
                    .try_into()
                    .map_err(|_| "invalid fanout")?,
            );
        }
        Ok(())
    }
    // A small leaf must keep all points, even when they collide. Defer the
    // decision until the first overflow, then replay its prefix exactly once.
    fn push_unknown(&mut self, c: &Cloud, point: &[u8], id: u64) -> Result<()> {
        self.count += 1;
        if self.count <= c.limit as u64 {
            self.keep.extend_from_slice(point);
            self.deferred.push(id);
            return Ok(());
        }
        if !self.deferred.is_empty() {
            let prefix = std::mem::replace(&mut self.keep, Vec::with_capacity(c.width * c.limit));
            let ordinals = std::mem::take(&mut self.deferred);
            self.feed(c, &prefix, ordinals.into_iter())?;
        }
        self.feed(c, point, std::iter::once(id))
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
                if let Some(children) = &mut self.fused {
                    children[oct].push_unknown(c, point, id)?;
                    continue;
                }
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
        subtree: usize,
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
            fused,
            deferred,
        } = self;
        drop(deferred);
        drop(grid);
        let kept = keep.len() / c.width;
        let fused_count = fused
            .as_ref()
            .map_or(0, |v| v.iter().map(|s| s.count).sum::<u64>());
        if kept == 0
            || kept as u64 + fused_count + runs.iter().flatten().map(|r| r.count).sum::<u64>()
                != count
        {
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
        if let Some(children) = fused {
            let mut occupied = [0u64; 8];
            let mut children = *children;
            for (i, s) in children.iter_mut().enumerate() {
                for r in s.runs.iter_mut().flatten() {
                    occupied[i] += r.file.stream_position()?;
                }
                stats.live += occupied[i];
            }
            stats.peak = stats.peak.max(stats.live);
            for (s, bytes) in children.into_iter().zip(occupied) {
                if s.count == 0 {
                    continue;
                }
                stats.live -= bytes; // The child accounts for these files on entry.
                s.drain(c, h, emit, elapsed, stride, load, stats, subtree)?;
            }
            return Ok(());
        }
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
        let mut children = children.into_iter();
        while !children.as_slice().is_empty() {
            if compact {
                let n = group::fanout(children.as_slice().iter().map(|x| x.1), subtree, c.width);
                if n >= 2 {
                    let start = Instant::now();
                    let groups =
                        group::gather(children.by_ref().take(n), h, c.width, stride, load, stats)?;
                    *elapsed += start.elapsed();
                    for (child, len, blocks) in groups {
                        let start = Instant::now();
                        c.blocks = blocks;
                        let mut nodes = Vec::new();
                        c.split(child, len, 0..u32::try_from(len)?, &mut nodes, true)?;
                        *elapsed += start.elapsed();
                        c.pool.lock().unwrap().clear();
                        emit(c, &nodes)?;
                        c.blocks.clear();
                    }
                    continue;
                }
            }
            let (child, len, size, mut file) = children.next().unwrap();
            let start = Instant::now();
            let mut next =
                (len > (subtree / c.width) as u64).then(|| Self::new(dir, child, len, compact));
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
                split.drain(c, h, emit, elapsed, stride, load, stats, subtree)?;
            } else {
                let local = u32::try_from(len)?;
                let mut nodes = Vec::new();
                c.split(child, local as usize, 0..local, &mut nodes, true)?;
                *elapsed += start.elapsed();
                c.pool.lock().unwrap().clear();
                emit(c, &nodes)?;
                c.blocks.clear();
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn fused_branch_defers_leaf_and_preserves_ordinals() -> Result<()> {
        let c = Cloud {
            pool: Pool::default(),
            blocks: vec![],
            width: 36,
            low: [0.; 3],
            scale: [1.; 3],
            offset: [0.; 3],
            side: 128.,
            limit: 3,
        };
        let dir = tempfile::tempdir()?;
        let mut root = Split::new(dir.path(), VoxelKey::root(), 6_000_000_000, true);
        root.fuse_root(&c, 480 << 20)?;
        let first = (1u64 << 32) + 7;
        let mut bytes = vec![0; 4 * c.width];
        for (i, p) in bytes.chunks_exact_mut(c.width).enumerate() {
            p[14] = i as u8;
        }
        root.feed(&c, &bytes, first..)?;
        let leaf = &root.fused.as_ref().unwrap()[0];
        assert_eq!(leaf.keep, &bytes[c.width..]);
        assert!(leaf.runs.iter().all(Option::is_none));
        root.feed(&c, &bytes[..c.width], first + 4..)?;
        let child = &mut root.fused.as_mut().unwrap()[0];
        assert_eq!(child.keep, &bytes[c.width..2 * c.width]);
        assert!(child.deferred.is_empty());
        let run = child.runs[0].take().unwrap();
        assert_eq!(run.count, 3);
        let mut encoded = Vec::new();
        let mut prev = 0;
        for i in first + 2..=first + 4 {
            refs::put(&mut encoded, &mut prev, i)?;
        }
        assert_eq!(encoded, run.file.buffer());
        Ok(())
    }
    #[test]
    fn subtree_budget_caps() {
        assert_eq!(subtree_bytes(Some(1228), 42, 100000), 480 << 20);
        assert!(subtree_bytes(Some(512), 36, 100000) < 192 << 20);
        assert_eq!(subtree_bytes(Some(1228), 80, 100000), 192 << 20);
    }
}
