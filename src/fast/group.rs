//! Merge monotone ordinal streams by source block, not by point.
//! Keep output partitions separate to preserve depth-first COPC ordering.
use super::*;

pub(super) type Child = (VoxelKey, u64, u64, File);

pub(super) fn fanout(counts: impl Iterator<Item = u64>, budget: usize, width: usize) -> usize {
    let mut space = (budget / (width + 8)) as u64;
    let mut n = 0;
    for count in counts {
        if count > space {
            break;
        }
        space -= count;
        n += 1;
    }
    n
}

struct Lane {
    key: VoxelKey,
    ids: Vec<u64>,
    cursor: usize,
    blocks: Vec<las::PointData>,
    tail: Vec<u8>,
}
impl Lane {
    fn head(&self) -> Option<u64> {
        self.ids.get(self.cursor).map(|id| id / BLOCK as u64)
    }
}

pub(super) fn gather(
    children: impl Iterator<Item = Child>,
    h: &las::Header,
    width: usize,
    stride: usize,
    load: &impl Fn(Vec<usize>) -> Result<Vec<las::PointData>>,
    stats: &mut stream::Stats,
) -> Result<Vec<(VoxelKey, usize, Vec<las::PointData>)>> {
    let mut lanes = Vec::new();
    for (key, count, size, file) in children {
        let ids = refs::ordinals(file, count, h.number_of_points())?;
        stats.live -= size;
        lanes.push(Lane {
            key,
            ids,
            cursor: 0,
            blocks: vec![],
            tail: vec![],
        });
    }
    loop {
        let mut batch = Vec::with_capacity(stride);
        let mut spans = Vec::new();
        while batch.len() < stride {
            let Some(block) = lanes.iter().filter_map(Lane::head).min() else {
                break;
            };
            for (i, lane) in lanes.iter_mut().enumerate() {
                if lane.head() != Some(block) {
                    continue;
                }
                let start = lane.cursor;
                lane.cursor += lane.ids[start..].partition_point(|id| id / BLOCK as u64 == block);
                spans.push((i, batch.len(), start..lane.cursor));
            }
            batch.push(usize::try_from(block)?);
        }
        if batch.is_empty() {
            break;
        }
        stats.reread += batch.len() as u64;
        let parts = load(batch)?;
        for (i, slot, range) in spans {
            let lane = &mut lanes[i];
            let src = parts.get(slot).ok_or("missing source block")?.raw_bytes();
            for id in &lane.ids[range] {
                if lane.tail.is_empty() {
                    let remaining = lane.ids.len() - lane.blocks.len() * BLOCK;
                    lane.tail.reserve_exact(BLOCK.min(remaining) * width);
                }
                let off = (*id % BLOCK as u64) as usize * width;
                lane.tail
                    .extend_from_slice(src.get(off..off + width).ok_or("short source block")?);
                if lane.tail.len() == BLOCK * width {
                    lane.blocks
                        .push(stream::packed(h, std::mem::take(&mut lane.tail))?);
                }
            }
        }
    }
    lanes
        .into_iter()
        .map(|mut lane| {
            if !lane.tail.is_empty() {
                lane.blocks.push(stream::packed(h, lane.tail)?);
            }
            Ok((lane.key, lane.ids.len(), lane.blocks))
        })
        .collect()
}

#[test]
fn respects_ordinal_cost_and_order() {
    assert_eq!(fanout([2, 3, 6, 1].into_iter(), 220, 36), 2);
    assert_eq!(fanout([6, 1].into_iter(), 220, 36), 0);
    assert_eq!(fanout([2, 3].into_iter(), 219, 36), 1);
}
