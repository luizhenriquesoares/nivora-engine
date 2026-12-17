//! Strictly increasing original point ordinals per octant. Small gaps need one byte.
//! Expand only the source blocks referenced by the current bounded window.
use super::*;
use std::io::{BufReader, Read};

pub(super) fn put(w: &mut impl Write, prev: &mut u64, id: u64) -> Result<()> {
    let mut delta = id.checked_sub(*prev).ok_or("unordered source IDs")?;
    *prev = id.checked_add(1).ok_or("source ID overflow")?;
    let mut encoded = [0u8; 10];
    let mut n = 0;
    while delta >= 128 {
        encoded[n] = (delta as u8) | 128;
        n += 1;
        delta >>= 7;
    }
    encoded[n] = delta as u8;
    w.write_all(&encoded[..=n])?;
    Ok(())
}
fn get(r: &mut impl Read, prev: &mut u64) -> Result<u64> {
    let mut delta = 0u64;
    for shift in (0..64).step_by(7) {
        let mut byte = [0];
        r.read_exact(&mut byte)?;
        if shift == 63 && byte[0] > 1 {
            return Err("invalid ordinal".into());
        }
        delta |= ((byte[0] & 127) as u64) << shift;
        if byte[0] < 128 {
            let id = prev.checked_add(delta).ok_or("source ID overflow")?;
            *prev = id.checked_add(1).ok_or("source ID overflow")?;
            return Ok(id);
        }
    }
    Err("invalid ordinal".into())
}

pub(super) struct Window {
    r: BufReader<File>,
    prev: u64,
    remaining: u64,
    pending: Option<u64>,
}
impl Window {
    pub fn new(file: File, remaining: u64) -> Self {
        Self {
            r: BufReader::with_capacity(256 * 1024, file),
            prev: 0,
            remaining,
            pending: None,
        }
    }
    pub fn next(
        &mut self,
        limit: u64,
        stride: usize,
        load: &impl Fn(Vec<usize>) -> Result<Vec<las::PointData>>,
        width: usize,
    ) -> Result<Option<(Vec<u64>, Vec<u8>)>> {
        let mut ids = Vec::new();
        let mut blocks = Vec::new();
        while self.remaining > 0 {
            let id = match self.pending.take() {
                Some(v) => v,
                None => get(&mut self.r, &mut self.prev)?,
            };
            if id >= limit {
                return Err("invalid source reference".into());
            }
            let block = usize::try_from(id)? / BLOCK;
            if blocks.last() != Some(&block) {
                if blocks.len() == stride {
                    self.pending = Some(id);
                    break;
                }
                blocks.push(block);
            }
            ids.push(id);
            self.remaining -= 1;
        }
        if ids.is_empty() {
            return Ok(None);
        }
        let parts = load(blocks.clone())?;
        let mut data = Vec::with_capacity(ids.len() * width);
        let mut j = 0;
        for &id in &ids {
            let index = id as usize;
            if index / BLOCK != blocks[j] {
                j += 1
            }
            let offset = (index % BLOCK) * width;
            data.extend_from_slice(&parts[j].raw_bytes()[offset..offset + width]);
        }
        Ok(Some((ids, data)))
    }
}
#[test]
fn ordinal_boundaries() -> Result<()> {
    let mut bytes = Vec::new();
    let mut last = 0;
    let ids = [0, 1, 129, 258, 1 << 32, 5_487_049_547, u64::MAX - 1];
    for id in ids {
        put(&mut bytes, &mut last, id)?
    }
    let mut r = bytes.as_slice();
    last = 0;
    for expected in ids {
        assert_eq!(get(&mut r, &mut last)?, expected)
    }
    assert!(get(&mut &[128u8; 10][..], &mut 0).is_err());
    assert!(get(&mut &[128u8][..], &mut 0).is_err());
    assert!(put(&mut bytes, &mut last, 0).is_err());
    Ok(())
}

// Materialize only the ordinals charged to the current sibling group.
pub(super) fn ordinals(file: File, count: u64, limit: u64) -> Result<Vec<u64>> {
    let mut r = BufReader::with_capacity(256 * 1024, file);
    let mut prev = 0;
    let mut ids = Vec::with_capacity(usize::try_from(count)?);
    for _ in 0..count {
        let id = get(&mut r, &mut prev)?;
        if id >= limit {
            return Err("invalid source reference".into());
        }
        ids.push(id);
    }
    Ok(ids)
}
