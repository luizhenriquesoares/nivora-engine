//! Single-pass adaptive partitioning with a fixed buffer budget.
//!
//! Every point is decoded once and routed to the deepest open partition.
//! A partition that outgrows the subtree budget becomes an inner node:
//! its stored prefix is replayed once through the same first-in-cell rule
//! and later arrivals go straight to its children. Records wait in a shared
//! buffer pool and leave it as compressed column blocks. The second pass
//! loads one bounded partition at a time and emits nodes in tree order,
//! so the result matches the other routes byte for byte.
use super::entries::Entries;
use super::store::{Dirs, Extent, Ranges, Store};
use super::*;
use sha2::{Digest, Sha256};
use std::{
    io::Read,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU32, Ordering::Relaxed},
    },
    time::{Duration, Instant},
};

/// Most records of a scratch block. Above the leaf limit, so a planned split
/// usually replays from memory. Small ceilings use smaller blocks.
const FLUSH: usize = 131_072;
const NONE: u32 = u32::MAX;
/// Ranges of a group closer than this are read in one request, gap included:
/// a hard drive reads this much in about the time one jump costs.
const GAP: u64 = 256 << 10;
/// Groups whose scratch exceeds this stream partition by partition: their
/// compressed bytes would sit in memory beside the decoded points, and
/// large partitions gain little since their ranges are large already.
const GATHER_MAX: u64 = 16 << 20;
// 07: occupancy grids may lie in the log.
// 06: segments may live on a second, faster drive. 05: hierarchy entries
// in their own append-only log, counted and hashed here. 04: one log of segments instead of a file per partition. A state
// of an older format starts over.
const MAGIC: &[u8; 8] = b"NIVSPL07";
/// zstd level of scratch blocks. On real tiles level 3 is 3–4% smaller than
/// level 1 and no slower, because less data reaches the disk.
const LEVEL: i32 = 3;

pub struct Config {
    /// Directory that holds the partition files.
    pub dir: PathBuf,
    /// A directory on a faster drive for the first scratch segments, and
    /// how many bytes it may hold (`--fast-spill-dir`, `--fast-spill-gib`).
    pub fast: Option<(PathBuf, u64)>,
    /// State file. When set, partitions and progress survive a crash.
    pub state: Option<PathBuf>,
    pub signature: [u8; 32],
    pub budgets: Budgets,
    pub interval: Duration,
    /// Resident memory ceiling in bytes (`--ram-mib`). When set, the first
    /// pass reads the process's resident size after every batch and shrinks
    /// the buffer pool before the ceiling is reached.
    pub ram: Option<usize>,
}

/// How the partition route divides its memory. Nothing here changes the output.
#[derive(Clone, Copy, Debug)]
pub struct Budgets {
    /// Bytes of records that may wait in memory during the first pass.
    pub pool: usize,
    /// Largest partition, in points, that the second pass loads at once.
    pub part: usize,
    /// Records of a full scratch block.
    pub flush: usize,
    /// Batches being decoded ahead of the router, 1 or 2.
    pub lanes: usize,
    /// Scratch blocks decoded at once when a partition is read back.
    pub batch: usize,
    /// Points sampled to predict dense regions.
    pub sample: usize,
    /// Batches an occupancy grid stays in memory after its last visit.
    pub idle: usize,
}

/// Memory of one worker on this route: a decoded block being routed, another
/// being decoded, their routing keys and the compression buffers.
fn lane_mib(width: usize, limit: usize) -> usize {
    8 + (width * BLOCK).div_ceil(1 << 20) + (width * limit).div_ceil(1 << 20)
}

/// Workers that fit in a quarter of the ceiling. `Budgets` leaves half of it
/// free, but a worker really holds up to one and a half times `lane_mib`, so
/// filling that half reaches the ceiling. Up to four workers may still use the
/// whole half, or small ceilings would leave most cores idle.
pub fn workers(ram: u64, width: usize, limit: usize) -> usize {
    let fit = |mib: usize| mib / lane_mib(width, limit);
    let ram = ram as usize;
    fit(ram / 4).max(fit(ram / 2).min(4)).max(1)
}

impl Budgets {
    pub fn new(ram: Option<u64>, width: usize, limit: usize, threads: usize) -> Self {
        let mib = ram.unwrap_or(1024).clamp(128, 4096) as usize;
        let spare = mib - (mib / 2).min(300);
        let pool = spare * 3 / 10 * 1024 * 1024;
        // Two partitions are alive at once: one being indexed, one being encoded.
        let part = (spare * 28 / 100 * 1024 * 1024 / (width + 12)).max(limit * 4);
        let ahead = threads * (lane_mib(width, limit) + (width * BLOCK).div_ceil(1 << 20) + 1);
        Self {
            part,
            lanes: if mib / 2 >= ahead { 2 } else { 1 },
            sample: (mib * 2048).min(2_000_000),
            ..Self::blocks(pool, width, threads)
        }
    }
    /// Block sizes that follow from the pool: about sixteen full blocks fit in
    /// it, and reading a partition back never decodes more than a pool.
    fn blocks(pool: usize, width: usize, threads: usize) -> Self {
        let fit = (pool / (16 * width)).max(1);
        let flush = (1usize << fit.ilog2()).clamp(16_384, FLUSH);
        Self {
            pool,
            part: 0,
            flush,
            lanes: 1,
            batch: (pool / (flush * (width + 8))).clamp(1, threads.clamp(1, 16)),
            sample: 0,
            idle: 8,
        }
    }
}

/// Occupancy of one node's 128³ cells. Scans fill thin sheets of the cube, so
/// it is kept as 16³ lazily allocated chunks of 8³ bits instead of a flat
/// 256 KiB bitmap: memory follows the occupied surface, not the volume.
struct Grid {
    index: Box<[u16; 4096]>,
    chunks: Vec<[u64; 8]>,
}

impl Grid {
    const BASE: usize = 4096 * 2;
    fn new() -> Self {
        Self {
            index: Box::new([0; 4096]),
            chunks: Vec::new(),
        }
    }
    #[inline]
    fn locate(cell: usize) -> (usize, usize) {
        let (x, y, z) = (cell >> 14, cell >> 7 & 127, cell & 127);
        (
            (x >> 3) << 8 | (y >> 3) << 4 | z >> 3,
            (x & 7) << 6 | (y & 7) << 3 | (z & 7),
        )
    }
    #[inline]
    fn get(&self, cell: usize) -> bool {
        let (chunk, bit) = Self::locate(cell);
        match self.index[chunk] {
            0 => false,
            at => self.chunks[at as usize - 1][bit / 64] & 1 << (bit % 64) != 0,
        }
    }
    /// Sets the cell and returns the bytes allocated for it.
    #[inline]
    fn set(&mut self, cell: usize) -> usize {
        let (chunk, bit) = Self::locate(cell);
        let mut grown = 0;
        if self.index[chunk] == 0 {
            self.chunks.push([0; 8]);
            self.index[chunk] = self.chunks.len() as u16;
            grown = 64;
        }
        self.chunks[self.index[chunk] as usize - 1][bit / 64] |= 1 << (bit % 64);
        grown
    }
    fn bytes(&self) -> usize {
        Self::BASE + self.chunks.len() * 64
    }
    /// The occupied chunks, compressed, behind a hash of the compressed bytes.
    fn pack(&self) -> std::io::Result<Vec<u8>> {
        let used = || self.index.iter().enumerate().filter(|(_, at)| **at != 0);
        let mut raw = Vec::with_capacity(self.chunks.len() * 66);
        for (chunk, _) in used() {
            raw.extend_from_slice(&(chunk as u16).to_le_bytes());
        }
        for (_, &at) in used() {
            for word in self.chunks[at as usize - 1] {
                raw.extend_from_slice(&word.to_le_bytes());
            }
        }
        let body = zstd::bulk::compress(&raw, 1)?;
        let mut out = hash(&body).to_le_bytes().to_vec();
        out.extend_from_slice(&body);
        Ok(out)
    }
    fn unpack(bytes: &[u8]) -> Result<Self> {
        let (sum, body) = bytes.split_at_checked(8).ok_or("damaged grid")?;
        if hash(body).to_le_bytes() != sum {
            return Err("damaged grid".into());
        }
        let raw = zstd::bulk::decompress(body, 4096 * 66)?;
        let n = raw.len() / 66;
        let mut grid = Self::new();
        grid.chunks.reserve_exact(n);
        for (k, words) in raw[2 * n..].chunks_exact(64).enumerate() {
            let chunk = u16::from_le_bytes([raw[2 * k], raw[2 * k + 1]]) as usize;
            if chunk >= 4096 || grid.index[chunk] != 0 {
                return Err("damaged grid".into());
            }
            grid.chunks
                .push(std::array::from_fn(|i| get64(words, 8 * i)));
            grid.index[chunk] = k as u16 + 1;
        }
        Ok(grid)
    }
}

/// What an inner node still knows about its cells.
enum Cells {
    /// It holds all the representatives it may keep: it only forwards.
    Full,
    Hot(Grid),
    /// No point came by for a while: the grid lies in the log as `file`.
    /// Scanners and tiles sweep the ground, so nearly every grid is idle at
    /// any time, and they are the one structure that grows with the cloud.
    Cold {
        file: u32,
        len: u32,
    },
}

/// Small open-addressing set of non-negative keys, sized for one block.
struct Seen {
    table: Vec<u64>,
    mask: usize,
}

impl Seen {
    fn new(items: usize) -> Self {
        let size = (items * 2).next_power_of_two().max(1024);
        Self {
            table: vec![0; size],
            mask: size - 1,
        }
    }
    /// Returns true when the key was not present. The table never fills: it
    /// holds at most one key per point of the block.
    #[inline]
    fn insert(&mut self, key: u64) -> bool {
        let stored = key + 1;
        let mut at = (key.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 40) as usize & self.mask;
        loop {
            match self.table[at] {
                0 => {
                    self.table[at] = stored;
                    return true;
                }
                found if found == stored => return false,
                _ => at = (at + 1) & self.mask,
            }
        }
    }
}

struct Inner {
    cells: Cells,
    /// Last batch in which a point looked at the grid.
    seen: AtomicU32,
    children: [u32; 8],
}
struct Slot {
    // The sample predicts an oversized partition: split at the leaf limit.
    planned: bool,
    // Some records already left the buffer for the write stage or disk.
    flushed: bool,
    // Waiting for the next batch boundary to be split.
    queued: bool,
    // Point count above which the partition must be looked at for a split.
    trigger: u64,
    key: VoxelKey,
    count: u64,
    buf: Vec<u8>,
    disk: u64,
    file: u32,
    inner: Option<Inner>,
}
pub(super) struct Router {
    cfg: Config,
    width: usize,
    codec: Codec,
    limit: usize,
    slots: Vec<Slot>,
    pending: usize,
    /// Retired buffers not yet on disk count against the pool as well:
    /// waiting (`queued`), grouped into jobs (`staged`) or being written.
    queued: usize,
    staged_bytes: usize,
    writing: usize,
    /// Share of the pool the governor currently allows, 1/2 to 1.
    squeeze: f64,
    squeeze_min: f64,
    rss_peak: usize,
    ready: Vec<(usize, Vec<u8>)>,
    staged: Vec<Job>,
    todo: Vec<usize>,
    next_file: u32,
    /// Where the blocks of every partition live. Shared with the writer
    /// that runs next to routing.
    store: Arc<Mutex<Store>>,
    live: u64,
    peak: u64,
    written: u64,
    replayed: u64,
    points: u64,
    seen: u64,
    plan: Vec<u64>,
    scale: f64,
    replay_time: Duration,
    /// Bytes of the grids in memory.
    grids: usize,
    grid_peak: usize,
    /// Batches routed so far, the clock idle grids are measured by.
    epoch: u32,
    stored_grids: u64,
    loaded_grids: u64,
    /// Time the last checkpoint took. Checkpoints wait at least ten times
    /// that, so they never take more than a tenth of the run.
    save_cost: Duration,
}

fn spread(v: u64) -> u64 {
    let mut x = v & 0x1F_FFFF;
    x = (x | x << 32) & 0x001F_0000_0000_FFFF;
    x = (x | x << 16) & 0x001F_0000_FF00_00FF;
    x = (x | x << 8) & 0x100F_00F0_0F00_F00F;
    x = (x | x << 4) & 0x10C3_0C30_C30C_30C3;
    (x | x << 2) & 0x1249_2492_4924_9249
}
fn morton(x: u64, y: u64, z: u64) -> u64 {
    spread(x) << 2 | spread(y) << 1 | spread(z)
}
fn hash(data: &[u8]) -> u64 {
    let mut h = 0x9E37_79B9_7F4A_7C15u64 ^ data.len() as u64;
    let mut words = data.chunks_exact(8);
    for w in &mut words {
        h = (h ^ u64::from_le_bytes(w.try_into().unwrap())).wrapping_mul(0xFF51_AFD7_ED55_8CCD);
        h ^= h >> 29;
    }
    for &b in words.remainder() {
        h = (h ^ b as u64).wrapping_mul(0x0000_0100_0000_01B3);
    }
    h ^ (h >> 32)
}

/// Record layout as the scratch codec sees it: the width, and where the
/// RGB channels are when the format has them.
#[derive(Clone, Copy, Debug)]
pub(super) struct Codec {
    w: usize,
    gps: Option<usize>,
    color: Option<usize>,
}
impl Codec {
    pub(super) fn of(h: &las::Header) -> Self {
        let f = h.point_format();
        Self {
            w: f.len() as usize,
            // Formats 6 and up keep GPS time at 22 and, in PF7/PF8, RGB
            // right after the 30 common bytes.
            gps: f.is_extended.then_some(22),
            color: (f.is_extended && f.has_color).then_some(30),
        }
    }
}

// Colour channels as wrapping deltas from the previous record, green and
// blue relative to red: neighbours share colour, and channels move together.
#[inline]
fn color_forward(p: &[u8], at: usize, prev: &mut [u16; 3]) -> [u8; 6] {
    let mut d = [0u16; 3];
    for (ch, v) in d.iter_mut().enumerate() {
        let x = u16::from_le_bytes([p[at + 2 * ch], p[at + 2 * ch + 1]]);
        *v = x.wrapping_sub(prev[ch]);
        prev[ch] = x;
    }
    let (r, g, b) = (d[0], d[1].wrapping_sub(d[0]), d[2].wrapping_sub(d[0]));
    let mut out = [0u8; 6];
    out[..2].copy_from_slice(&r.to_le_bytes());
    out[2..4].copy_from_slice(&g.to_le_bytes());
    out[4..].copy_from_slice(&b.to_le_bytes());
    out
}
#[inline]
fn color_inverse(p: &mut [u8], at: usize, prev: &mut [u16; 3]) {
    let c = |k: usize| u16::from_le_bytes([p[at + 2 * k], p[at + 2 * k + 1]]);
    let r = c(0);
    let d = [r, c(1).wrapping_add(r), c(2).wrapping_add(r)];
    for ch in 0..3 {
        prev[ch] = prev[ch].wrapping_add(d[ch]);
        p[at + 2 * ch..at + 2 * ch + 2].copy_from_slice(&prev[ch].to_le_bytes());
    }
}

// 8x8 byte transpose of eight little-endian words: byte b of word a becomes
// byte a of word b. Three rounds of masked swaps (blocks of 4, 2, 1 bytes),
// all in general registers, so it runs the same on ARM and x86.
#[inline(always)]
fn transpose8(r: &mut [u64; 8]) {
    const M: [(usize, u64); 3] = [
        (4, 0x0000_0000_FFFF_FFFF),
        (2, 0x0000_FFFF_0000_FFFF),
        (1, 0x00FF_00FF_00FF_00FF),
    ];
    for (s, mask) in M {
        for a in 0..8 {
            if a & s == 0 {
                let t = ((r[a] >> (8 * s)) ^ r[a + s]) & mask;
                r[a + s] ^= t;
                r[a] ^= t << (8 * s);
            }
        }
    }
}

// 16x16 byte transpose in NEON registers: four rounds of TRN1/TRN2 at
// element widths of 1, 2, 4 and 8 bytes. Row b of the input ends up as
// column b of the output.
#[cfg(target_arch = "aarch64")]
mod neon {
    use core::arch::aarch64::*;
    #[inline(always)]
    unsafe fn transpose16(r: &mut [uint8x16_t; 16]) {
        unsafe {
            for a in (0..16).step_by(2) {
                let (x, y) = (r[a], r[a + 1]);
                r[a] = vtrn1q_u8(x, y);
                r[a + 1] = vtrn2q_u8(x, y);
            }
            for a in (0..16).filter(|a| a & 2 == 0) {
                let (x, y) = (vreinterpretq_u16_u8(r[a]), vreinterpretq_u16_u8(r[a + 2]));
                r[a] = vreinterpretq_u8_u16(vtrn1q_u16(x, y));
                r[a + 2] = vreinterpretq_u8_u16(vtrn2q_u16(x, y));
            }
            for a in (0..16).filter(|a| a & 4 == 0) {
                let (x, y) = (vreinterpretq_u32_u8(r[a]), vreinterpretq_u32_u8(r[a + 4]));
                r[a] = vreinterpretq_u8_u32(vtrn1q_u32(x, y));
                r[a + 4] = vreinterpretq_u8_u32(vtrn2q_u32(x, y));
            }
            for a in 0..8 {
                let (x, y) = (vreinterpretq_u64_u8(r[a]), vreinterpretq_u64_u8(r[a + 8]));
                r[a] = vreinterpretq_u8_u64(vtrn1q_u64(x, y));
                r[a + 8] = vreinterpretq_u8_u64(vtrn2q_u64(x, y));
            }
        }
    }
    /// Sixteen rows of `src`, `pitch_src` apart, to sixteen rows of `dst`,
    /// `pitch_dst` apart, transposed. Both ranges are checked first.
    #[inline(always)]
    pub(super) fn tile(src: &[u8], s0: usize, ps: usize, dst: &mut [u8], d0: usize, pd: usize) {
        assert!(s0 + 15 * ps + 16 <= src.len() && d0 + 15 * pd + 16 <= dst.len());
        // SAFETY: the assert covers every load and store below, and NEON is
        // part of the aarch64 baseline.
        unsafe {
            let mut r = [vdupq_n_u8(0); 16];
            for (k, v) in r.iter_mut().enumerate() {
                *v = vld1q_u8(src.as_ptr().add(s0 + k * ps));
            }
            transpose16(&mut r);
            for (k, v) in r.iter().enumerate() {
                vst1q_u8(dst.as_mut_ptr().add(d0 + k * pd), *v);
            }
        }
    }
}

/// Eight rows of `src` to eight rows of `dst`, transposed, as words.
#[inline(always)]
fn tile8(src: &[u8], s0: usize, ps: usize, dst: &mut [u8], d0: usize, pd: usize) {
    let mut r = [0u64; 8];
    for (k, v) in r.iter_mut().enumerate() {
        *v = get64(src, s0 + k * ps);
    }
    transpose8(&mut r);
    for (k, v) in r.iter().enumerate() {
        dst[d0 + k * pd..d0 + k * pd + 8].copy_from_slice(&v.to_le_bytes());
    }
}

/// Moves bytes between records (`rows`, `w` bytes each, the first being
/// record `i`) and planes (`t`, `w` planes of `n` bytes). `to` picks the
/// direction. Tiles of 16x16 bytes in NEON, then 8x8 in words, then bytes.
#[inline(always)]
fn shuffle(rows: &mut [u8], t: &mut [u8], i: usize, n: usize, w: usize, to: bool) {
    let m = rows.len() / w;
    let mut b = 0;
    while b < m {
        let g = if cfg!(target_arch = "aarch64") && m - b >= 16 {
            16
        } else if m - b >= 8 {
            8
        } else {
            1
        };
        let mut j = 0;
        #[cfg(target_arch = "aarch64")]
        if g == 16 {
            while j + 16 <= w {
                if to {
                    neon::tile(rows, b * w + j, w, t, j * n + i + b, n);
                } else {
                    neon::tile(t, j * n + i + b, n, rows, b * w + j, w);
                }
                j += 16;
            }
        }
        if g >= 8 {
            while j + 8 <= w {
                for h in (0..g).step_by(8) {
                    if to {
                        tile8(rows, (b + h) * w + j, w, t, j * n + i + b + h, n);
                    } else {
                        tile8(t, j * n + i + b + h, n, rows, (b + h) * w + j, w);
                    }
                }
                j += 8;
            }
        }
        for j in j..w {
            for h in 0..g {
                if to {
                    t[j * n + i + b + h] = rows[(b + h) * w + j];
                } else {
                    rows[(b + h) * w + j] = t[j * n + i + b + h];
                }
            }
        }
        b += g;
    }
}

#[inline(always)]
fn zig32(d: i32) -> u32 {
    ((d << 1) ^ (d >> 31)) as u32
}
#[inline(always)]
fn unzig32(z: u32) -> i32 {
    ((z >> 1) as i32) ^ -((z & 1) as i32)
}
#[inline(always)]
fn get32(p: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(p[at..at + 4].try_into().unwrap())
}
#[inline(always)]
fn get64(p: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(p[at..at + 8].try_into().unwrap())
}

// Columns compress far better than interleaved records. Coordinates and GPS
// time are stored as zigzag differences (GPS as its bit pattern), colour as
// differences between channels and records (see `color_forward`), every
// other byte position as its own plane. Plane j holds byte j of every
// transformed record, so the codec is a per-record transform plus a byte
// transpose (`shuffle`), done sixteen records at a time while they are
// still in L1.
fn encode_block(raw: &[u8], codec: Codec) -> std::io::Result<Vec<u8>> {
    let w = codec.w;
    let n = raw.len() / w;
    let mut t = vec![0u8; raw.len()];
    // Sixteen transformed records at a time, transposed while still in L1.
    let mut x = vec![0u8; 16 * w];
    let mut prev = [0i32; 3];
    let mut gps = 0u64;
    let mut rgb = [0u16; 3];
    for (g, rows) in raw.chunks(16 * w).enumerate() {
        let x = &mut x[..rows.len()];
        x.copy_from_slice(rows);
        for (p, q) in rows.chunks_exact(w).zip(x.chunks_exact_mut(w)) {
            for k in 0..3 {
                let v = get32(p, 4 * k) as i32;
                q[4 * k..4 * k + 4].copy_from_slice(&zig32(v.wrapping_sub(prev[k])).to_le_bytes());
                prev[k] = v;
            }
            if let Some(at) = codec.gps {
                let v = get64(p, at);
                let d = v.wrapping_sub(gps) as i64;
                gps = v;
                q[at..at + 8].copy_from_slice(&(((d << 1) ^ (d >> 63)) as u64).to_le_bytes());
            }
            if let Some(at) = codec.color {
                q[at..at + 6].copy_from_slice(&color_forward(p, at, &mut rgb));
            }
        }
        shuffle(x, &mut t, 16 * g, n, w, true);
    }
    // Compress straight behind the 16-byte header: no second copy of the body.
    let mut out = vec![0u8; 16 + zstd::zstd_safe::compress_bound(t.len())];
    let len = zstd::bulk::compress_to_buffer(&t, &mut out[16..], LEVEL)?;
    drop(t);
    out.truncate(16 + len);
    let sum = hash(&out[16..]);
    out[..4].copy_from_slice(&(n as u32).to_le_bytes());
    out[4..8].copy_from_slice(&(len as u32).to_le_bytes());
    out[8..16].copy_from_slice(&sum.to_le_bytes());
    Ok(out)
}
fn decode_block(body: &[u8], n: usize, codec: Codec) -> std::io::Result<Vec<u8>> {
    let w = codec.w;
    let t = zstd::bulk::decompress(body, n * w)?;
    if t.len() != n * w {
        return Err(std::io::ErrorKind::InvalidData.into());
    }
    let mut raw = vec![0u8; n * w];
    let mut t = t;
    shuffle(&mut raw, &mut t, 0, n, w, false);
    drop(t);
    let mut prev = [0i32; 3];
    let mut gps = 0u64;
    let mut rgb = [0u16; 3];
    for p in raw.chunks_exact_mut(w) {
        for k in 0..3 {
            prev[k] = prev[k].wrapping_add(unzig32(get32(p, 4 * k)));
            p[4 * k..4 * k + 4].copy_from_slice(&prev[k].to_le_bytes());
        }
        if let Some(at) = codec.gps {
            let z = get64(p, at);
            let d = ((z >> 1) as i64) ^ -((z & 1) as i64);
            gps = gps.wrapping_add(d as u64);
            p[at..at + 8].copy_from_slice(&gps.to_le_bytes());
        }
        if let Some(at) = codec.color {
            color_inverse(p, at, &mut rgb);
        }
    }
    Ok(raw)
}

struct Blocks {
    r: Box<dyn Read + Send>,
    left: u64,
}
impl Blocks {
    fn new(dirs: Dirs, extents: Vec<Extent>, len: u64) -> Self {
        Self {
            r: Box::new(Ranges::new(dirs, extents)),
            left: len,
        }
    }
    /// Blocks of a partition whose bytes were already gathered.
    fn of(bytes: Vec<u8>) -> Self {
        Self {
            left: bytes.len() as u64,
            r: Box::new(std::io::Cursor::new(bytes)),
        }
    }
    fn next(&mut self) -> Result<Option<(usize, Vec<u8>)>> {
        if self.left == 0 {
            return Ok(None);
        }
        let mut head = [0u8; 16];
        self.r.read_exact(&mut head)?;
        let n = u32::from_le_bytes(head[..4].try_into()?) as usize;
        let len = u32::from_le_bytes(head[4..8].try_into()?) as u64;
        if n == 0 || len + 16 > self.left {
            return Err("damaged partition file".into());
        }
        let mut body = vec![0; len as usize];
        self.r.read_exact(&mut body)?;
        if hash(&body).to_le_bytes() != head[8..] {
            return Err("damaged partition block".into());
        }
        self.left -= len + 16;
        Ok(Some((n, body)))
    }
}

// Blocks of one partition, in arrival order, waiting to be compressed and appended.
/// Buffered file writer that hashes what goes through it, after a prefix.
/// `finish` appends the SHA-256 of prefix and content, unhashed, and returns
/// the file. Mirrors the `Vec` calls the state writer uses.
struct Hashed {
    w: BufWriter<File>,
    hash: Sha256,
    error: Option<std::io::Error>,
}
impl Hashed {
    fn new(f: File, prefix: &[u8]) -> Self {
        Self {
            w: BufWriter::with_capacity(1 << 20, f),
            hash: Sha256::new().chain_update(prefix),
            error: None,
        }
    }
    fn extend_from_slice(&mut self, bytes: &[u8]) {
        if self.error.is_none() {
            self.hash.update(bytes);
            if let Err(e) = self.w.write_all(bytes) {
                self.error = Some(e);
            }
        }
    }
    fn push(&mut self, byte: u8) {
        self.extend_from_slice(&[byte]);
    }
    fn finish(mut self) -> std::io::Result<File> {
        if let Some(e) = self.error.take() {
            return Err(e);
        }
        let sum = self.hash.finalize_reset();
        self.w.write_all(&sum)?;
        self.w.into_inner().map_err(|e| e.into_error())
    }
}

#[test]
fn hashed_writer_matches_a_buffered_state() -> std::io::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("state");
    let mut h = Hashed::new(File::create(&path)?, b"signature");
    let mut v = Vec::new();
    for i in 0..300_000u32 {
        h.extend_from_slice(&i.to_le_bytes());
        h.push(i as u8);
        v.extend_from_slice(&i.to_le_bytes());
        v.push(i as u8);
    }
    drop(h.finish()?);
    let sum = Sha256::new()
        .chain_update(b"signature")
        .chain_update(&v)
        .finalize();
    v.extend_from_slice(&sum);
    assert_eq!(std::fs::read(&path)?, v);
    Ok(())
}

struct Job {
    slot: usize,
    file: u32,
    blocks: Vec<Vec<u8>>,
}
/// Compress the jobs in parallel, then append them to the log one after the
/// other: the drive sees one sequential stream.
fn write_jobs(
    jobs: &[Job],
    codec: Codec,
    store: &Mutex<Store>,
) -> std::result::Result<Vec<(usize, u64)>, String> {
    let encoded: Vec<Vec<u8>> = jobs
        .par_iter()
        .map(|job| {
            let mut out = Vec::new();
            for raw in &job.blocks {
                out.extend_from_slice(&encode_block(raw, codec)?);
            }
            Ok(out)
        })
        .collect::<std::io::Result<_>>()
        .map_err(|e| e.to_string())?;
    let mut store = store.lock().unwrap();
    let written = jobs
        .iter()
        .zip(encoded)
        .map(|(job, bytes)| {
            store.append(job.file, &bytes).map_err(|e| e.to_string())?;
            Ok((job.slot, bytes.len() as u64))
        })
        .collect::<std::result::Result<Vec<_>, String>>()?;
    // The appends of one batch leave as a few large writes. Readers open
    // the segments themselves, so nothing stays in the write buffer.
    store.flush().map_err(|e| e.to_string())?;
    Ok(written)
}

// Load one partition as packed blocks of exactly BLOCK records.
fn load(
    mut blocks: Blocks,
    count: u64,
    w: usize,
    h: &las::Header,
    at_once: usize,
) -> Result<Vec<las::PointData>> {
    let mut left = usize::try_from(count)?;
    let mut out = Vec::with_capacity(left.div_ceil(BLOCK));
    let mut cur = Vec::with_capacity(left.min(BLOCK) * w);
    let codec = Codec::of(h);
    loop {
        let mut batch = Vec::new();
        while batch.len() < at_once {
            match blocks.next()? {
                Some(b) => batch.push(b),
                None => break,
            }
        }
        if batch.is_empty() {
            break;
        }
        let raw = batch
            .par_iter()
            .map(|(n, body)| decode_block(body, *n, codec).map_err(|e| e.to_string()))
            .collect::<std::result::Result<Vec<_>, _>>()?;
        for block in raw {
            let mut bytes = block.as_slice();
            while !bytes.is_empty() {
                let take = bytes.len().min(BLOCK * w - cur.len());
                cur.extend_from_slice(&bytes[..take]);
                bytes = &bytes[take..];
                left = left
                    .checked_sub(take / w)
                    .ok_or("partition holds more points than recorded")?;
                if cur.len() == BLOCK * w {
                    let next = Vec::with_capacity(left.min(BLOCK) * w);
                    out.push(stream::packed(h, std::mem::replace(&mut cur, next))?);
                }
            }
        }
    }
    if left != 0 {
        return Err("partition holds fewer points than recorded".into());
    }
    if !cur.is_empty() {
        out.push(stream::packed(h, cur)?);
    }
    Ok(out)
}

/// What the second pass has already committed to the output.
pub(super) struct Progress {
    pub units: u64,
    pub base: u64,
    pub pos: u64,
    pub total: u64,
    /// SHA-256 of the first `base` entries of the entry log.
    pub digest: [u8; 32],
}
pub(super) struct Resume {
    pub next_block: usize,
    pub times: (f64, f64),
    pub counts: [u64; 15],
    pub progress: Option<Progress>,
}

impl Router {
    /// Where the second pass logs hierarchy entries: next to the state, so a
    /// checkpoint and its entries live and go together.
    fn entry_log(&self) -> PathBuf {
        match &self.cfg.state {
            Some(state) => state.with_file_name("entries"),
            None => self.cfg.dir.join("entries"),
        }
    }
    fn blocks(&self, file: u32, disk: u64) -> Blocks {
        let store = self.store.lock().unwrap();
        Blocks::new(store.dirs(), store.extents(file), disk)
    }
    // Estimated points inside a node, from the sorted sample of Morton codes.
    fn estimate(&self, key: VoxelKey) -> f64 {
        if key.level == 0 {
            return self.points as f64;
        }
        if key.level > DEEP || self.plan.is_empty() {
            return 0.;
        }
        let bits = 3 * key.level as u32;
        let prefix = morton(key.x as u64, key.y as u64, key.z as u64);
        let low = prefix << (63 - bits);
        let high = low + (1u64 << (63 - bits));
        let a = self.plan.partition_point(|&c| c < low);
        let b = self.plan.partition_point(|&c| c < high);
        (b - a) as f64 * self.scale
    }
    fn slot(&mut self, key: VoxelKey) -> u32 {
        let planned = key.level < 30 && self.estimate(key) > self.cfg.budgets.part as f64 * 0.75;
        self.slots.push(Slot {
            planned,
            flushed: false,
            queued: false,
            trigger: if planned {
                self.limit
            } else {
                self.cfg.budgets.part
            } as u64,
            key,
            count: 0,
            buf: Vec::new(),
            disk: 0,
            file: self.next_file,
            inner: None,
        });
        self.next_file += 1;
        (self.slots.len() - 1) as u32
    }
    pub(super) fn open(
        cfg: Config,
        codec: Codec,
        limit: usize,
        points: u64,
    ) -> Result<(Self, Option<Resume>)> {
        let cfg_dir = cfg.dir.clone();
        let cfg_fast = cfg.fast.clone();
        let mut r = Self {
            cfg,
            width: codec.w,
            codec,
            limit,
            slots: Vec::new(),
            pending: 0,
            queued: 0,
            staged_bytes: 0,
            writing: 0,
            squeeze: 1.0,
            squeeze_min: 1.0,
            rss_peak: 0,
            ready: Vec::new(),
            staged: Vec::new(),
            todo: Vec::new(),
            next_file: 0,
            store: Arc::new(Mutex::new(Store::new(cfg_dir.clone(), cfg_fast))),
            live: 0,
            peak: 0,
            written: 0,
            replayed: 0,
            points,
            seen: 0,
            plan: Vec::new(),
            scale: 0.,
            replay_time: Duration::ZERO,
            grids: 0,
            grid_peak: 0,
            epoch: 0,
            stored_grids: 0,
            loaded_grids: 0,
            save_cost: Duration::ZERO,
        };
        r.store.lock().unwrap().ephemeral = r.cfg.state.is_none();
        let resume = r.restore()?;
        if resume.is_none() {
            r.slots.clear();
            r.next_file = 0;
            r.live = 0;
            let mut fresh = Store::new(cfg_dir, r.cfg.fast.clone());
            fresh.ephemeral = r.cfg.state.is_none();
            *r.store.lock().unwrap() = fresh;
            r.sweep()?;
            r.slot(VoxelKey::root());
        }
        Ok((r, resume))
    }
    // Remove scratch files that the current state does not reference: log
    // segments it does not know and per-partition files of older versions.
    fn sweep(&self) -> Result<()> {
        for entry in std::fs::read_dir(&self.cfg.dir)? {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if name
                .strip_prefix("s-")
                .is_some_and(|s| s.parse::<u32>().is_ok())
            {
                std::fs::remove_file(entry.path())?;
            }
        }
        self.store.lock().unwrap().sweep()?;
        Ok(())
    }
    #[inline]
    fn push(&mut self, c: &Cloud, i: usize, p: &[u8]) -> Result<()> {
        let s = &mut self.slots[i];
        // Common case: room in the buffer and no split due.
        if s.buf.len() + 2 * p.len() <= s.buf.capacity() {
            s.buf.extend_from_slice(p);
            s.count += 1;
        } else {
            self.store(i, p);
        }
        if self.slots[i].count > self.slots[i].trigger {
            return self.grow(c, i);
        }
        Ok(())
    }
    // Append whole records to a partition buffer, retiring it whenever it fills.
    fn store(&mut self, i: usize, mut bytes: &[u8]) {
        let w = self.width;
        let full = self.cfg.budgets.flush * w;
        while !bytes.is_empty() {
            let s = &mut self.slots[i];
            let take = bytes.len().min(full - s.buf.len());
            let need = s.buf.len() + take;
            if need > s.buf.capacity() {
                let old = s.buf.capacity();
                let goal = need.max(old * 2).clamp(64 * w, full);
                s.buf.reserve_exact(goal - s.buf.len());
                self.pending += s.buf.capacity() - old;
            }
            s.buf.extend_from_slice(&bytes[..take]);
            s.count += (take / w) as u64;
            bytes = &bytes[take..];
            if s.buf.len() == full {
                self.retire(i);
            }
        }
        if self.pending > self.room() {
            self.evict();
        }
    }
    fn grow(&mut self, c: &Cloud, i: usize) -> Result<()> {
        let s = &self.slots[i];
        if s.inner.is_some() || s.queued {
            return Ok(());
        }
        // Any node above the leaf limit is an inner node of the final tree,
        // so splitting early is always valid. Do it where the sample predicts
        // an oversized partition: the replayed prefix stays short.
        let over = s.count > self.cfg.budgets.part as u64;
        if !over && !(s.planned && s.count > self.limit as u64) {
            return Ok(());
        }
        if s.key.level >= 30 {
            return Err("too many coincident points".into());
        }
        if s.flushed {
            // Its earlier records may still be in the write stage. Split at
            // the batch boundary, once everything is on disk.
            self.slots[i].queued = true;
            self.slots[i].trigger = u64::MAX;
            self.todo.push(i);
            return Ok(());
        }
        let now = Instant::now();
        let buf = std::mem::take(&mut self.slots[i].buf);
        self.pending -= buf.capacity();
        self.begin_inner(i);
        for p in buf.chunks_exact(self.width) {
            self.route(c, i, p, c.code(p), false)?;
        }
        self.replay_time += now.elapsed();
        Ok(())
    }
    fn begin_inner(&mut self, i: usize) {
        let s = &mut self.slots[i];
        self.replayed += s.count;
        s.count = 0;
        s.disk = 0;
        s.flushed = false;
        s.queued = false;
        s.trigger = u64::MAX;
        s.file = self.next_file;
        s.inner = Some(Inner {
            cells: Cells::Hot(Grid::new()),
            seen: AtomicU32::new(self.epoch),
            children: [NONE; 8],
        });
        self.next_file += 1;
        self.grids += Grid::BASE;
        self.grid_peak = self.grid_peak.max(self.grids);
    }
    /// Buffer bytes allowed once the occupancy grids have taken their share.
    fn room(&self) -> usize {
        let pool = (self.cfg.budgets.pool as f64 * self.squeeze) as usize;
        let held = self.grids + self.queued + self.staged_bytes + self.writing;
        pool.saturating_sub(held).max(pool / 8)
    }
    fn retire(&mut self, i: usize) {
        let buf = std::mem::take(&mut self.slots[i].buf);
        self.pending -= buf.capacity();
        if !buf.is_empty() {
            self.slots[i].flushed = true;
            self.queued += buf.capacity();
            self.ready.push((i, buf));
        }
    }
    // Largest buffers leave first, so hot partitions keep large blocks.
    fn evict(&mut self) {
        let mut order: Vec<(usize, usize)> = self
            .slots
            .iter()
            .enumerate()
            .filter(|(_, s)| s.buf.capacity() > 0)
            .map(|(i, s)| (s.buf.capacity(), i))
            .collect();
        order.sort_unstable_by(|a, b| b.cmp(a));
        for (_, i) in order {
            if self.pending <= self.room() / 8 * 7 {
                break;
            }
            self.retire(i);
        }
    }
    // Hand retired buffers to the write stage, grouped by partition in order.
    fn stage(&mut self) {
        // A partition must never have two jobs: they would append concurrently.
        let mut at: std::collections::HashMap<usize, usize> = self
            .staged
            .iter()
            .enumerate()
            .map(|(k, job)| (job.slot, k))
            .collect();
        self.staged_bytes += std::mem::take(&mut self.queued);
        for (i, raw) in std::mem::take(&mut self.ready) {
            let k = *at.entry(i).or_insert_with(|| {
                self.staged.push(Job {
                    slot: i,
                    file: self.slots[i].file,
                    blocks: Vec::new(),
                });
                self.staged.len() - 1
            });
            self.staged[k].blocks.push(raw);
        }
    }
    fn settle(&mut self, written: Vec<(usize, u64)>) {
        self.writing = 0;
        for (i, bytes) in written {
            let s = &mut self.slots[i];
            s.disk += bytes;
            self.live += bytes;
            self.written += bytes;
        }
        self.peak = self.peak.max(self.live);
    }
    // Synchronous flush of everything retired so far. Batch boundaries only.
    fn write_ready(&mut self) -> Result<()> {
        self.stage();
        let jobs = self.take_staged();
        let written = write_jobs(&jobs, self.codec, &self.store)?;
        self.settle(written);
        Ok(())
    }
    fn discard(&mut self, file: u32, bytes: u64) -> Result<()> {
        self.live -= bytes;
        if bytes == 0 {
            return Ok(());
        }
        let mut store = self.store.lock().unwrap();
        store.remove(file);
        // With a state, segments go only after the next state no longer
        // needs them.
        if self.cfg.state.is_none() {
            store.collect()?;
        }
        Ok(())
    }
    // Turn a full partition into an inner node and replay its prefix in order.
    fn convert(&mut self, c: &Cloud, i: usize) -> Result<()> {
        let now = Instant::now();
        self.retire(i);
        self.write_ready()?;
        let (file, disk) = (self.slots[i].file, self.slots[i].disk);
        self.begin_inner(i);
        let mut blocks = self.blocks(file, disk);
        let (w, codec) = (self.width, self.codec);
        loop {
            let mut batch = Vec::new();
            while batch.len() < self.cfg.budgets.batch {
                match blocks.next()? {
                    Some(b) => batch.push(b),
                    None => break,
                }
            }
            if batch.is_empty() {
                break;
            }
            let raw = batch
                .par_iter()
                .map(|(n, body)| {
                    let block = decode_block(body, *n, codec).map_err(|e| e.to_string())?;
                    let codes: Vec<u64> = block.chunks_exact(w).map(|p| c.code(p)).collect();
                    Ok((block, codes))
                })
                .collect::<std::result::Result<Vec<_>, String>>()?;
            for (block, codes) in raw {
                for (p, &code) in block.chunks_exact(w).zip(&codes) {
                    self.route(c, i, p, code, false)?;
                }
            }
        }
        drop(blocks);
        self.replay_time += now.elapsed();
        self.discard(file, disk)
    }
    // Split every partition that asked for it during the batch.
    fn boundary(&mut self, c: &Cloud) -> Result<()> {
        while let Some(i) = self.todo.pop() {
            self.convert(c, i)?;
        }
        Ok(())
    }
    // With `defer`, a point that reaches a partition is not appended: the
    // partition is returned so the caller can append it in bulk, in order.
    fn route(
        &mut self,
        c: &Cloud,
        mut i: usize,
        p: &[u8],
        code: u64,
        defer: bool,
    ) -> Result<Option<u32>> {
        loop {
            let limit = self.limit as u64;
            if let Some(Inner {
                cells: Cells::Cold { file, len },
                ..
            }) = self.slots[i].inner
            {
                self.load_grid(i, file, len)?;
            }
            let s = &mut self.slots[i];
            let Some(inner) = &mut s.inner else {
                if defer {
                    return Ok(Some(i as u32));
                }
                self.push(c, i, p)?;
                return Ok(None);
            };
            let cell = if s.key.level <= DEEP {
                let shift = (DEEP - s.key.level) as u32;
                let axis = |at: u32| ((code >> at >> shift) & 127) as usize;
                (axis(42) * GRID + axis(21)) * GRID + axis(0)
            } else {
                c.cell(s.key, p)
            };
            if let Cells::Hot(grid) = &mut inner.cells {
                *inner.seen.get_mut() = self.epoch;
                if !grid.get(cell) {
                    self.grids += grid.set(cell);
                    if s.count + 1 == limit {
                        self.grids -= grid.bytes();
                        inner.cells = Cells::Full;
                    }
                    self.grid_peak = self.grid_peak.max(self.grids);
                    self.store(i, p);
                    return Ok(None);
                }
            }
            let oct = (cell >> 20) | ((cell >> 12) & 2) | ((cell >> 4) & 4);
            let mut child = inner.children[oct];
            if child == NONE {
                let key = s.key.child(oct as u8)?;
                child = self.slot(key);
                self.slots[i].inner.as_mut().unwrap().children[oct] = child;
            }
            i = child as usize;
        }
    }
    // Read-only descent, safe to run in parallel before the serial pass.
    // A saturated node only forwards. A node that still picks representatives
    // forwards every point whose cell is already taken: bits are never cleared,
    // so that outcome cannot change. The result is a prefix of the final path.
    //
    // `seen` holds the (node, cell) pairs where an earlier point of the same
    // piece of a block stopped. Once that earlier point has been routed, the cell is
    // taken or the node is saturated, so a later point is forwarded either
    // way: only the first point per free cell needs the serial path.
    //
    // The second value is the number of leading bits per axis that decided
    // the outcome when the point was forwarded all the way to a partition:
    // any later point of the piece with the same leading bits ends in the
    // same partition. It is zero when the point stopped at an inner node.
    fn walk(&self, code: u64, seen: &mut Seen) -> (u32, u32) {
        let mut i = 0usize;
        let mut bits = 0;
        loop {
            let s = &self.slots[i];
            let Some(inner) = &s.inner else {
                return (i as u32, bits.max(s.key.level as u32));
            };
            if s.key.level > DEEP {
                return (i as u32, 0);
            }
            let shift = (DEEP - s.key.level) as u32;
            let axis = |at: u32| ((code >> at >> shift) & 127) as usize;
            let (x, y, z) = (axis(42), axis(21), axis(0));
            if let Cells::Cold { .. } = inner.cells {
                // The serial path brings the grid back.
                return (i as u32, 0);
            }
            if let Cells::Hot(grid) = &inner.cells {
                if inner.seen.load(Relaxed) != self.epoch {
                    inner.seen.store(self.epoch, Relaxed);
                }
                let cell = (x * GRID + y) * GRID + z;
                if !grid.get(cell) && seen.insert((i as u64) << 21 | cell as u64) {
                    return (i as u32, 0);
                }
                bits = s.key.level as u32 + 7;
            }
            let child = inner.children[x >> 6 | (y >> 6) << 1 | (z >> 6) << 2];
            if child == NONE {
                return (i as u32, 0);
            }
            i = child as usize;
        }
    }
    /// Route one batch of decoded blocks.
    ///
    /// Only points that may still be picked as a representative by an inner
    /// node need the serial, order-dependent path. Every other point already
    /// knows its partition from the read-only descent, so the appends, which
    /// are most of the work, run in parallel with one task per partition.
    /// Each partition still receives its points in stream order, and inner
    /// nodes still see theirs in stream order, so the result is the same as
    /// routing point by point.
    pub(super) fn feed(&mut self, c: &Cloud, blocks: &[(&[u8], &[u64])]) -> Result<()> {
        let w = self.width;
        let full = self.cfg.budgets.flush * w;
        let frozen = &*self;
        // Key = partition << 32 | index in block. `serial` holds the points
        // that stopped at an inner node, with that node.
        // Pieces are much smaller than a block so that fast cores take more
        // of them than slow cores.
        const PIECE: usize = 16_384;
        let mut walked: Vec<(Vec<u64>, Vec<(u32, u32)>)> = blocks
            .par_iter()
            .map(|(_, codes)| {
                let pieces: Vec<(Vec<u64>, Vec<(u32, u32)>)> = codes
                    .par_chunks(PIECE)
                    .enumerate()
                    .map(|(n, codes)| {
                        let mut keys = Vec::with_capacity(codes.len());
                        let mut serial = Vec::new();
                        let mut seen = Seen::new(codes.len());
                        // Scanners emit neighbours together: remember the
                        // last partition and the code bits that led to it.
                        let (mut last, mut mask, mut part) = (0u64, 0u64, 0u32);
                        for (k, &code) in codes.iter().enumerate() {
                            let k = n * PIECE + k;
                            if mask != 0 && (code ^ last) & mask == 0 {
                                keys.push((part as u64) << 32 | k as u64);
                                continue;
                            }
                            let (at, bits) = frozen.walk(code, &mut seen);
                            if bits == 0 {
                                mask = 0;
                                serial.push((k as u32, at));
                            } else {
                                let top = ((1u64 << bits) - 1) << (21 - bits);
                                (last, mask, part) = (code, top << 42 | top << 21 | top, at);
                                keys.push((at as u64) << 32 | k as u64);
                            }
                        }
                        (keys, serial)
                    })
                    .collect();
                let mut keys = Vec::with_capacity(codes.len());
                let mut serial = Vec::new();
                for (k, s) in pieces {
                    keys.extend(k);
                    serial.extend(s);
                }
                (keys, serial)
            })
            .collect();
        for ((bytes, codes), (keys, serial)) in blocks.iter().zip(&mut walked) {
            for &(k, at) in serial.iter() {
                let k = k as usize;
                let p = &bytes[k * w..(k + 1) * w];
                if let Some(part) = self.route(c, at as usize, p, codes[k], true)? {
                    keys.push((part as u64) << 32 | k as u64);
                }
            }
            self.seen += codes.len() as u64;
        }
        // Group each block by partition; within a partition, block order.
        let runs: Vec<Vec<(u32, u32, u32)>> = walked
            .par_iter_mut()
            .map(|(keys, _)| {
                keys.sort_unstable();
                let mut runs = Vec::new();
                let mut from = 0;
                while from < keys.len() {
                    let part = (keys[from] >> 32) as u32;
                    let to = from + keys[from..].partition_point(|&k| (k >> 32) as u32 == part);
                    runs.push((part, from as u32, to as u32));
                    from = to;
                }
                runs
            })
            .collect();
        let mut all: Vec<(u32, u32, u32, u32)> = runs
            .iter()
            .enumerate()
            .flat_map(|(b, runs)| {
                runs.iter()
                    .map(move |&(part, from, to)| (part, b as u32, from, to))
            })
            .collect();
        all.sort_unstable();
        let mut tasks: Vec<(usize, &mut Slot, &[(u32, u32, u32, u32)])> = Vec::new();
        let mut rest = all.as_slice();
        for (i, slot) in self.slots.iter_mut().enumerate() {
            if rest.is_empty() {
                break;
            }
            if rest[0].0 as usize != i {
                continue;
            }
            let n = rest.partition_point(|r| r.0 as usize == i);
            tasks.push((i, slot, &rest[..n]));
            rest = &rest[n..];
        }
        let walked = &walked;
        let done: Vec<(usize, isize, Vec<Vec<u8>>)> = tasks
            .into_par_iter()
            .map(|(i, s, runs)| {
                let mut delta = 0isize;
                let mut retired = Vec::new();
                for &(_, b, from, to) in runs {
                    let bytes = blocks[b as usize].0;
                    let keys = &walked[b as usize].0[from as usize..to as usize];
                    for &key in keys {
                        let k = key as u32 as usize;
                        if s.buf.len() + w > s.buf.capacity() {
                            let old = s.buf.capacity();
                            let goal = (s.buf.len() + w).max(old * 2).clamp(64 * w, full);
                            s.buf.reserve_exact(goal - s.buf.len());
                            delta += (s.buf.capacity() - old) as isize;
                        }
                        s.buf.extend_from_slice(&bytes[k * w..(k + 1) * w]);
                        if s.buf.len() >= full {
                            delta -= s.buf.capacity() as isize;
                            retired.push(std::mem::take(&mut s.buf));
                            s.flushed = true;
                        }
                    }
                    s.count += keys.len() as u64;
                }
                (i, delta, retired)
            })
            .collect();
        for (i, delta, retired) in &done {
            self.pending = (self.pending as isize + delta) as usize;
            let _ = (i, retired);
        }
        let mut due = Vec::new();
        for (i, _, retired) in done {
            for buf in retired {
                self.queued += buf.capacity();
                self.ready.push((i, buf));
            }
            if self.slots[i].count > self.slots[i].trigger {
                due.push(i);
            }
        }
        if self.pending > self.room() {
            self.evict();
        }
        // Splits wait for the end of the batch. The partition replays its
        // records in order through the new inner node, so nothing changes.
        for i in due {
            self.grow(c, i)?;
        }
        Ok(())
    }
    /// Occupancy grids only choose which points stay in inner nodes while
    /// routing. Once every point is routed, the second pass never reads
    /// them: drop them, so they neither hold memory nor fill every state.
    fn drop_grids(&mut self) -> Result<()> {
        let mut store = self.store.lock().unwrap();
        for s in &mut self.slots {
            if let Some(inner) = &mut s.inner
                && let Cells::Cold { file, .. } = std::mem::replace(&mut inner.cells, Cells::Full)
            {
                store.remove(file);
            }
        }
        if self.cfg.state.is_none() {
            store.collect()?;
        }
        self.grids = 0;
        Ok(())
    }
    /// Move the grids no point has visited for a while to the log, once they
    /// take a real share of the pool. A grid that is needed again comes back
    /// with `load_grid`. Input without any spatial order visits every grid in
    /// every batch: then they all stay here, as nothing would be gained.
    fn store_idle_grids(&mut self) -> Result<()> {
        self.epoch += 1;
        if self.grids <= self.cfg.budgets.pool / 16 {
            return Ok(());
        }
        let mut store = self.store.lock().unwrap();
        for s in &mut self.slots {
            let Some(inner) = &mut s.inner else { continue };
            let Cells::Hot(grid) = &inner.cells else {
                continue;
            };
            if self.epoch - inner.seen.load(Relaxed) <= self.cfg.budgets.idle as u32 {
                continue;
            }
            let bytes = grid.pack()?;
            let file = self.next_file;
            self.next_file += 1;
            store.append(file, &bytes)?;
            self.grids -= grid.bytes();
            self.stored_grids += 1;
            inner.cells = Cells::Cold {
                file,
                len: bytes.len() as u32,
            };
        }
        store.flush()?;
        Ok(())
    }
    fn load_grid(&mut self, i: usize, file: u32, len: u32) -> Result<()> {
        let mut store = self.store.lock().unwrap();
        let mut bytes = vec![0; len as usize];
        Ranges::new(store.dirs(), store.extents(file)).read_exact(&mut bytes)?;
        let grid = Grid::unpack(&bytes)?;
        // As in `discard`: the last state may still point at these bytes.
        store.remove(file);
        if self.cfg.state.is_none() {
            store.collect()?;
        }
        drop(store);
        self.grids += grid.bytes();
        self.grid_peak = self.grid_peak.max(self.grids);
        self.loaded_grids += 1;
        let inner = self.slots[i].inner.as_mut().expect("an inner node");
        *inner.seen.get_mut() = self.epoch;
        inner.cells = Cells::Hot(grid);
        Ok(())
    }
    fn flush_all(&mut self) -> Result<()> {
        for i in 0..self.slots.len() {
            self.retire(i);
        }
        self.write_ready()
    }
    /// Keep resident memory under the ceiling. Called between batches, when
    /// nothing is being written: above 85% of the ceiling the pool shrinks to
    /// half at most, the buffers leave for disk at once and free pages go
    /// back to the system; below 70% the pool grows back slowly. Shrinking
    /// further only fragments scratch: decode buffers, not the pool, dominate
    /// at that point, and the thread count already accounts for them.
    /// Only block sizes on scratch change, never the output.
    fn govern(&mut self) -> Result<()> {
        let Some(ram) = self.cfg.ram else {
            return Ok(());
        };
        let rss = current_rss() as usize;
        self.rss_peak = self.rss_peak.max(rss);
        if rss == 0 {
            return Ok(());
        }
        if rss > ram / 100 * 85 {
            self.squeeze = (self.squeeze * 0.7).max(0.5);
            self.squeeze_min = self.squeeze_min.min(self.squeeze);
            if self.pending > self.room() {
                self.evict();
            }
            self.write_ready()?;
            release_unused();
        } else if rss < ram / 100 * 70 {
            self.squeeze = (self.squeeze * 1.15).min(1.0);
        }
        Ok(())
    }
    fn take_staged(&mut self) -> Vec<Job> {
        self.writing += std::mem::take(&mut self.staged_bytes);
        std::mem::take(&mut self.staged)
    }
    fn save(
        &mut self,
        phase: u8,
        next_block: usize,
        times: (f64, f64),
        counts: &[u64; 15],
        progress: Option<(u64, u64, u64, u64, [u8; 32])>,
    ) -> Result<()> {
        let Some(path) = self.cfg.state.clone() else {
            return Ok(());
        };
        let started = Instant::now();
        self.store.lock().unwrap().sync()?;
        // The state streams to disk through the hash: it holds every grid, and
        // on large clouds a buffer of it would take hundreds of MiB.
        let tmp = path.with_extension("tmp");
        let mut b = Hashed::new(File::create(&tmp)?, &self.cfg.signature);
        b.extend_from_slice(MAGIC);
        b.push(phase);
        b.extend_from_slice(&(next_block as u64).to_le_bytes());
        b.extend_from_slice(&times.0.to_le_bytes());
        b.extend_from_slice(&times.1.to_le_bytes());
        for c in counts {
            b.extend_from_slice(&c.to_le_bytes());
        }
        b.extend_from_slice(&self.next_file.to_le_bytes());
        b.extend_from_slice(&self.written.to_le_bytes());
        b.extend_from_slice(&self.peak.to_le_bytes());
        b.extend_from_slice(&self.replayed.to_le_bytes());
        b.extend_from_slice(&(self.slots.len() as u32).to_le_bytes());
        for s in &self.slots {
            for v in [s.key.level, s.key.x, s.key.y, s.key.z] {
                b.extend_from_slice(&v.to_le_bytes());
            }
            b.extend_from_slice(&s.count.to_le_bytes());
            b.extend_from_slice(&s.disk.to_le_bytes());
            b.extend_from_slice(&s.file.to_le_bytes());
            match &s.inner {
                None => b.push(0),
                Some(inner) => {
                    b.push(match inner.cells {
                        Cells::Full => 1,
                        Cells::Hot(_) => 2,
                        Cells::Cold { .. } => 3,
                    });
                    for c in inner.children {
                        b.extend_from_slice(&c.to_le_bytes());
                    }
                    if let Cells::Cold { file, len } = inner.cells {
                        b.extend_from_slice(&file.to_le_bytes());
                        b.extend_from_slice(&len.to_le_bytes());
                    }
                    if let Cells::Hot(grid) = &inner.cells {
                        b.extend_from_slice(&(grid.chunks.len() as u16).to_le_bytes());
                        for (chunk, &at) in grid.index.iter().enumerate() {
                            if at != 0 {
                                b.extend_from_slice(&(chunk as u16).to_le_bytes());
                                for word in grid.chunks[at as usize - 1] {
                                    b.extend_from_slice(&word.to_le_bytes());
                                }
                            }
                        }
                    }
                }
            }
        }
        self.store
            .lock()
            .unwrap()
            .write_state(|bytes| b.extend_from_slice(bytes));
        let (units, base, pos, total, digest) = progress.unwrap_or((0, 0, 0, 0, [0; 32]));
        for v in [units, base, pos, total] {
            b.extend_from_slice(&v.to_le_bytes());
        }
        b.extend_from_slice(&digest);
        let f = b.finish()?;
        fsync(&f)?;
        drop(f);
        std::fs::rename(&tmp, &path)?;
        if let Some(dir) = path.parent() {
            sync_dir(dir)?;
        }
        // Only now is it safe to drop segments the previous state referenced.
        self.store.lock().unwrap().collect()?;
        self.save_cost = started.elapsed();
        Ok(())
    }
    fn checkpoint_due(&self, since: Instant, interval: Duration) -> bool {
        self.cfg.state.is_some() && since.elapsed() >= interval.max(self.save_cost * 10)
    }
    fn restore(&mut self) -> Result<Option<Resume>> {
        let Some(path) = &self.cfg.state else {
            return Ok(None);
        };
        let data = match std::fs::read(path) {
            Ok(d) => d,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        let parsed = self.parse(&data);
        match parsed {
            Ok(r) => Ok(Some(r)),
            Err(e) => {
                eprintln!("invalid partition state ({e}), starting over");
                Ok(None)
            }
        }
    }
    fn parse(&mut self, data: &[u8]) -> Result<Resume> {
        if data.len() < 40 || &data[..8] != MAGIC {
            return Err("unknown format".into());
        }
        let (body, sum) = data.split_at(data.len() - 32);
        let expected = Sha256::new()
            .chain_update(self.cfg.signature)
            .chain_update(body)
            .finalize();
        if expected.as_slice() != sum {
            return Err("checksum mismatch".into());
        }
        let mut at = 8usize;
        let mut take = |n: usize| -> Result<&[u8]> {
            let s = body.get(at..at + n).ok_or("truncated state")?;
            at += n;
            Ok(s)
        };
        let phase = take(1)?[0];
        let next_block = u64::from_le_bytes(take(8)?.try_into()?) as usize;
        let times = (
            f64::from_le_bytes(take(8)?.try_into()?),
            f64::from_le_bytes(take(8)?.try_into()?),
        );
        let mut counts = [0u64; 15];
        for c in &mut counts {
            *c = u64::from_le_bytes(take(8)?.try_into()?);
        }
        self.next_file = u32::from_le_bytes(take(4)?.try_into()?);
        self.written = u64::from_le_bytes(take(8)?.try_into()?);
        self.peak = u64::from_le_bytes(take(8)?.try_into()?);
        self.replayed = u64::from_le_bytes(take(8)?.try_into()?);
        let n = u32::from_le_bytes(take(4)?.try_into()?);
        let mut slots = Vec::new();
        let mut live = 0u64;
        let mut grids = 0usize;
        for _ in 0..n {
            let mut k = [0i32; 4];
            for v in &mut k {
                *v = i32::from_le_bytes(take(4)?.try_into()?);
            }
            let count = u64::from_le_bytes(take(8)?.try_into()?);
            let disk = u64::from_le_bytes(take(8)?.try_into()?);
            let file = u32::from_le_bytes(take(4)?.try_into()?);
            let kind = take(1)?[0];
            let inner = if kind == 0 {
                None
            } else {
                let mut children = [NONE; 8];
                for c in &mut children {
                    *c = u32::from_le_bytes(take(4)?.try_into()?);
                    if *c != NONE && *c >= n {
                        return Err("invalid child".into());
                    }
                }
                let cells = if kind == 2 {
                    let mut grid = Grid::new();
                    for _ in 0..u16::from_le_bytes(take(2)?.try_into()?) {
                        let chunk = u16::from_le_bytes(take(2)?.try_into()?) as usize;
                        if chunk >= 4096 || grid.index[chunk] != 0 {
                            return Err("invalid grid".into());
                        }
                        let mut words = [0u64; 8];
                        for (w, raw) in words.iter_mut().zip(take(64)?.chunks_exact(8)) {
                            *w = u64::from_le_bytes(raw.try_into().unwrap());
                        }
                        grid.chunks.push(words);
                        grid.index[chunk] = grid.chunks.len() as u16;
                    }
                    grids += grid.bytes();
                    Cells::Hot(grid)
                } else if kind == 3 {
                    Cells::Cold {
                        file: u32::from_le_bytes(take(4)?.try_into()?),
                        len: u32::from_le_bytes(take(4)?.try_into()?),
                    }
                } else {
                    Cells::Full
                };
                Some(Inner {
                    cells,
                    seen: AtomicU32::new(0),
                    children,
                })
            };
            live += disk;
            slots.push(Slot {
                planned: false,
                flushed: disk > 0,
                queued: false,
                trigger: if kind == 0 {
                    self.cfg.budgets.part as u64
                } else {
                    u64::MAX
                },
                key: VoxelKey {
                    level: k[0],
                    x: k[1],
                    y: k[2],
                    z: k[3],
                },
                count,
                buf: Vec::new(),
                disk,
                file,
                inner,
            });
        }
        // Segments are cut back to the state here; later appends vanish.
        let mut store = Store::new(self.cfg.dir.clone(), self.cfg.fast.clone());
        store.read_state(&mut |n| take(n).map(<[u8]>::to_vec).map_err(|e| e.to_string()))?;
        for s in &slots {
            let held: u64 = store.extents(s.file).iter().map(|e| e.len).sum();
            if held != s.disk {
                return Err("partition ranges do not match the recorded size".into());
            }
            if let Some(Inner {
                cells: Cells::Cold { file, len },
                ..
            }) = s.inner
                && store.extents(file).iter().map(|e| e.len).sum::<u64>() != len as u64
            {
                return Err("grid ranges do not match the recorded size".into());
            }
        }
        let mut v = [0u64; 4];
        for x in &mut v {
            *x = u64::from_le_bytes(take(8)?.try_into()?);
        }
        let digest: [u8; 32] = take(32)?.try_into()?;
        if slots.is_empty() || !matches!(phase, 1 | 2) {
            return Err("empty state".into());
        }
        self.slots = slots;
        self.live = live;
        self.grids = grids;
        self.grid_peak = grids;
        // Units the second pass committed before this state are done.
        let skip = if phase == 2 {
            self.consumed(v[0])
        } else {
            Default::default()
        };
        for &i in &skip {
            store.remove(self.slots[i].file);
            self.live -= self.slots[i].disk;
            self.slots[i].disk = 0;
        }
        store.collect()?;
        *self.store.lock().unwrap() = store;
        self.sweep()?;
        Ok(Resume {
            next_block,
            times,
            counts,
            progress: (phase == 2).then_some(Progress {
                units: v[0],
                base: v[1],
                pos: v[2],
                total: v[3],
                digest,
            }),
        })
    }
    fn order(&self) -> Vec<usize> {
        let mut order = Vec::with_capacity(self.slots.len());
        let mut stack = vec![0usize];
        while let Some(i) = stack.pop() {
            order.push(i);
            if let Some(inner) = &self.slots[i].inner {
                for &c in inner.children.iter().rev() {
                    if c != NONE {
                        stack.push(c as usize);
                    }
                }
            }
        }
        order
    }
    fn consumed(&self, units: u64) -> std::collections::HashSet<usize> {
        self.order().into_iter().take(units as usize).collect()
    }

    pub(super) fn finish(&self) {
        // One lock: a second one inside the same expression would deadlock.
        let (fast_bytes, disk_peak) = {
            let store = self.store.lock().unwrap();
            (store.fast_bytes().1, store.disk().1)
        };
        let inner = self.slots.iter().filter(|s| s.inner.is_some()).count();
        eprintln!(
            "scratch_fast_peak_bytes={} scratch_peak_bytes={} scratch_live_peak_bytes={} scratch_written_bytes={} scratch_read_bytes={} scratch_gather_requests={} scratch_streamed_ranges={} partitions={} inner_partitions={} grid_peak_bytes={} grids_stored={} grids_loaded={} replayed_points={} replay_ms={} governor_min_share={:.3} sampled_rss_peak_mib={}",
            fast_bytes,
            disk_peak,
            self.peak,
            self.written,
            super::store::fetched(),
            super::store::gathers(),
            super::store::streamed(),
            self.slots.len(),
            inner,
            self.grid_peak,
            self.stored_grids,
            self.loaded_grids,
            self.replayed,
            self.replay_time.as_millis(),
            self.squeeze_min,
            self.rss_peak >> 20
        );
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn run<W: Durable>(
    cfg: Config,
    cloud: &mut Cloud,
    h: &las::Header,
    blocks: usize,
    stride: usize,
    read: &(impl Fn(Vec<usize>) -> Result<Vec<Part>> + Sync),
    em: &mut Emitter<W>,
    times: &mut (f64, f64),
    counts: &mut [u64; 15],
    read_time: &mut Duration,
    split_time: &mut Duration,
) -> Result<()> {
    let interval = cfg.interval;
    let codec = Codec::of(h);
    if codec.w != cloud.width {
        return Err("record width does not match the point format".into());
    }
    let (mut router, resume) = Router::open(cfg, codec, cloud.limit, h.number_of_points())?;
    let mut first = 0;
    let mut progress = None;
    if let Some(r) = resume {
        first = r.next_block;
        *times = r.times;
        *counts = r.counts;
        progress = r.progress;
        eprintln!(
            "resumed blocks={}/{} committed_units={}",
            first.min(blocks),
            blocks,
            progress.as_ref().map_or(0, |p| p.units)
        );
    }
    let mut last = Instant::now();
    let pass = Instant::now();
    if progress.is_none() {
        em.rewind_to_start()?;
        em.entries = Entries::create(&router.entry_log())?;
        let shared: &Cloud = cloud;
        let width = shared.width;
        // Decode a thin, evenly spaced sample to learn where the cloud is dense.
        // The estimate only decides when to split. It never changes the result.
        if h.number_of_points() > router.cfg.budgets.part as u64 && blocks >= 64 {
            let now = Instant::now();
            let step = (blocks / 4096).max(16);
            let picks: Vec<usize> = (step / 2..blocks).step_by(step).collect();
            let thin = (picks.len() * BLOCK / router.cfg.budgets.sample).max(16);
            let mut codes = Vec::new();
            let mut sampled = 0u64;
            for group in picks.chunks(stride) {
                for (b, _, _) in read(group.to_vec())? {
                    sampled += b.len() as u64;
                    codes.extend(b.raw_bytes().chunks_exact(width).step_by(thin).map(|p| {
                        let c = shared.code(p);
                        morton(c >> 42, (c >> 21) & 0x1F_FFFF, c & 0x1F_FFFF)
                    }));
                }
            }
            codes.par_sort_unstable();
            router.scale = h.number_of_points() as f64 / codes.len().max(1) as f64;
            router.plan = codes;
            for i in 0..router.slots.len() {
                let key = router.slots[i].key;
                let planned =
                    key.level < 30 && router.estimate(key) > router.cfg.budgets.part as f64 * 0.75;
                let s = &mut router.slots[i];
                s.planned = planned;
                if s.inner.is_none() && !s.queued {
                    s.trigger = if planned {
                        router.limit
                    } else {
                        router.cfg.budgets.part
                    } as u64;
                }
            }
            *read_time += now.elapsed();
            eprintln!(
                "sampled_points={sampled} sample_ms={}",
                now.elapsed().as_millis()
            );
            trace!("sampled");
        }
        // One block per worker in each batch.
        let stride = stride.min(rayon::current_num_threads()).max(1);
        let load = |from: usize| -> std::result::Result<Vec<(Part, Vec<u64>)>, String> {
            let parts =
                read((from..(from + stride).min(blocks)).collect()).map_err(|e| e.to_string())?;
            Ok(parts
                .into_par_iter()
                .map(|part| {
                    let codes = part
                        .0
                        .raw_bytes()
                        .chunks_exact(width)
                        .map(|p| shared.code(p))
                        .collect();
                    (part, codes)
                })
                .collect())
        };
        // The reader runs ahead on its own thread: one batch being decoded and
        // one waiting. Decoding therefore continues through the serial
        // stretches of routing, and a slow router or disk stops the reader
        // after two batches instead of growing memory.
        // Two readers take alternate batches, so two batches are always being
        // decoded: a worker on a fast core that finishes its block finds
        // another one instead of waiting for the slow cores at a barrier.
        //
        // Decoding has its own pool. Its tasks are long, and in a shared pool
        // they left the router, which has many short tasks, running on little
        // more than one thread while finished readers waited for it.
        let decoders = rayon::ThreadPoolBuilder::new()
            .num_threads(rayon::current_num_threads())
            .build()
            .map_err(|e| e.to_string())?;
        let decoders = &decoders;
        let load = &load;
        let start = first;
        std::thread::scope(|scope| -> Result<()> {
            let lanes = router.cfg.budgets.lanes;
            let mut rx = Vec::new();
            for lane in 0..lanes {
                let (tx, lane_rx) = std::sync::mpsc::sync_channel(0);
                rx.push(lane_rx);
                scope.spawn(move || {
                    for from in (start..blocks).step_by(stride).skip(lane).step_by(lanes) {
                        let batch = decoders.install(|| load(from));
                        if tx.send(batch).is_err() {
                            break;
                        }
                    }
                });
            }
            // Dropping the receivers on any exit unblocks and ends the readers.
            let rx = rx;
            let mut turn = 0;
            while first < blocks {
                let now = Instant::now();
                let current = rx[turn % lanes].recv().map_err(|_| "reader stopped")??;
                turn += 1;
                *read_time += now.elapsed();
                let now = Instant::now();
                for ((_, t, c), _) in &current {
                    *times = (times.0.min(t.0), times.1.max(t.1));
                    for i in 0..15 {
                        counts[i] += c[i]
                    }
                }
                let jobs = router.take_staged();
                let store = router.store.clone();
                // Compressing what the previous batch retired overlaps with
                // routing the current batch.
                let (written, fed) = rayon::join(
                    || write_jobs(&jobs, codec, &store),
                    || -> std::result::Result<(), String> {
                        let views: Vec<(&[u8], &[u64])> = current
                            .iter()
                            .map(|((b, _, _), codes)| (b.raw_bytes(), codes.as_slice()))
                            .collect();
                        router.feed(shared, &views).map_err(|e| e.to_string())
                    },
                );
                router.settle(written?);
                drop(jobs);
                fed?;
                router.boundary(shared)?;
                router.stage();
                router.store_idle_grids()?;
                router.govern()?;
                *split_time += now.elapsed();
                first = (first + stride).min(blocks);
                if router.checkpoint_due(last, interval) && first < blocks {
                    router.flush_all()?;
                    router.save(1, first, *times, counts, None)?;
                    eprintln!("checkpoint blocks={}/{}", first.min(blocks), blocks);
                    last = Instant::now();
                }
            }
            Ok(())
        })?;
        // Free the whole buffer pool and the routing grids before the second
        // pass needs their memory.
        router.flush_all()?;
        router.drop_grids()?;
        if router.cfg.state.is_some() {
            em.entries.sync()?;
            let empty = em.entries.digest();
            router.save(2, blocks, *times, counts, Some((0, 0, em.pos, 0, empty)))?;
            eprintln!("checkpoint partitions sealed");
        }
        router.plan = Vec::new();
        trace!("first pass end");
        release_unused();
        trace!("after release");
        eprintln!(
            "first_pass_ms={} first_pass_peak_rss_mib={}",
            pass.elapsed().as_millis(),
            peak_rss() >> 20
        );
    } else if let Some(p) = &progress {
        em.entries = Entries::reopen(&router.entry_log(), p.base, &p.digest)?;
        em.restore(p)?;
    }
    let done = progress.map_or(0, |p| p.units) as usize;
    struct Unit {
        slot: usize,
        key: VoxelKey,
        count: u64,
        disk: u64,
        file: u32,
        extents: Vec<Extent>,
        inner: bool,
    }
    let units: Vec<Unit> = router
        .order()
        .into_iter()
        .map(|i| {
            let s = &router.slots[i];
            Unit {
                slot: i,
                key: s.key,
                count: s.count,
                disk: s.disk,
                file: s.file,
                extents: router.store.lock().unwrap().extents(s.file),
                inner: s.inner.is_some(),
            }
        })
        .collect();
    // Each range is one jump on the drive: on a hard drive the second pass
    // can be bound by their count rather than by the bytes.
    let left = &units[done.min(units.len())..];
    eprintln!(
        "second_pass_units={} second_pass_ranges={} second_pass_scratch_bytes={}",
        left.len(),
        left.iter().map(|u| u.extents.len()).sum::<usize>(),
        left.iter().map(|u| u.disk).sum::<u64>()
    );
    let template: &Cloud = cloud;
    let dirs = router.store.lock().unwrap().dirs();
    // One partition is loaded and indexed while the previous one is encoded.
    // The rendezvous channel keeps at most two partitions in memory.
    type Built = (Cloud, Vec<Node>, Duration);
    let at_once = router.cfg.budgets.batch;
    let build = |u: &Unit, blocks: Blocks| -> std::result::Result<Built, String> {
        let now = Instant::now();
        let len = u32::try_from(u.count).map_err(|e| e.to_string())?;
        if len == 0 {
            return Err("invalid partition cardinality".into());
        }
        let c = Cloud {
            pool: Pool::default(),
            blocks: load(blocks, u.count, template.width, h, at_once).map_err(|e| e.to_string())?,
            width: template.width,
            low: template.low,
            scale: template.scale,
            offset: template.offset,
            side: template.side,
            limit: template.limit,
        };
        let mut nodes = Vec::new();
        if u.inner {
            nodes.push(Node {
                key: u.key,
                ids: (0..len).collect(),
            });
        } else {
            c.split(u.key, len as usize, 0..len, &mut nodes, true)
                .map_err(|e| e.to_string())?;
            c.pool.lock().unwrap().clear();
        }
        Ok((c, nodes, now.elapsed()))
    };
    // Consecutive small partitions travel together, up to one partition budget.
    let mut groups: Vec<std::ops::Range<usize>> = Vec::new();
    let mut at = done.min(units.len());
    while at < units.len() {
        let mut end = at + 1;
        let mut points = units[at].count;
        while end < units.len() && points + units[end].count <= router.cfg.budgets.part as u64 {
            points += units[end].count;
            end += 1;
        }
        groups.push(at..end);
        at = end;
    }
    let (tx, rx) = std::sync::mpsc::sync_channel::<std::result::Result<Vec<Built>, String>>(0);
    let (units, groups, dirs) = (&units, &groups, &dirs);
    std::thread::scope(|scope| -> Result<()> {
        scope.spawn(move || {
            for g in groups {
                let group = &units[g.clone()];
                // Several small partitions: one sweep over the log fetches
                // their ranges in disk order, merging those that lie close
                // together, instead of a jump per range from as many threads
                // at once. A lone partition streams, so its compressed bytes
                // never sit in memory beside the decoded points.
                let built: std::result::Result<Vec<Built>, String> = if group.len() > 1
                    && group.iter().map(|u| u.disk).sum::<u64>() <= GATHER_MAX
                {
                    let lists: Vec<Vec<Extent>> = group.iter().map(|u| u.extents.clone()).collect();
                    match super::store::gather(dirs, &lists, GAP) {
                        Ok(all) => group
                            .par_iter()
                            .zip(all)
                            .map(|(u, b)| build(u, Blocks::of(b)))
                            .collect(),
                        Err(e) => Err(e.to_string()),
                    }
                } else {
                    group
                        .iter()
                        .map(|u| build(u, Blocks::new(dirs.clone(), u.extents.clone(), u.disk)))
                        .collect()
                };
                let failed = built.is_err();
                if tx.send(built).is_err() || failed {
                    break;
                }
            }
        });
        for g in groups {
            let built = rx.recv().map_err(|_| "partition loader stopped")??;
            let mut large = false;
            let refs: Vec<(&Cloud, &[Node])> = built
                .iter()
                .map(|(c, nodes, spent)| {
                    *split_time += *spent;
                    (c, nodes.as_slice())
                })
                .collect();
            em.emit_groups(&refs)?;
            drop(refs);
            drop(built);
            for u in &units[g.clone()] {
                large |= u.count as usize > template.limit * 8;
                router.slots[u.slot].disk = 0;
                router.discard(u.file, u.disk)?;
            }
            if large {
                release_unused();
            }
            if router.checkpoint_due(last, interval) && g.end < units.len() {
                em.sync()?;
                router.save(
                    2,
                    blocks,
                    *times,
                    counts,
                    Some((
                        g.end as u64,
                        em.base as u64,
                        em.pos,
                        em.total,
                        em.entries.digest(),
                    )),
                )?;
                eprintln!("checkpoint units={}/{}", g.end, units.len());
                last = Instant::now();
            }
        }
        Ok(())
    })?;
    router.finish();
    Ok(())
}

#[cfg(test)]
mod reference {
    //! The previous plane-by-plane codec, kept to prove the fast one
    //! writes and reads the same bytes.
    use super::*;
    // Columns compress far better than interleaved records. Coordinates and GPS
    // time are stored as zigzag differences (GPS as its bit pattern), colour as
    // differences between channels and records (see `color_forward`), every
    // other byte position as its own plane.
    pub(super) fn encode_block_ref(raw: &[u8], codec: Codec) -> std::io::Result<Vec<u8>> {
        let w = codec.w;
        let n = raw.len() / w;
        let mut t = vec![0u8; raw.len()];
        for k in 0..3 {
            let mut prev = 0i32;
            let (a, rest) = t[4 * k * n..].split_at_mut(n);
            let (b, rest) = rest.split_at_mut(n);
            let (c, rest) = rest.split_at_mut(n);
            let d = &mut rest[..n];
            for (i, p) in raw.chunks_exact(w).enumerate() {
                let v = i32::from_le_bytes(p[4 * k..4 * k + 4].try_into().unwrap());
                let delta = v.wrapping_sub(prev);
                prev = v;
                let z = ((delta << 1) ^ (delta >> 31)) as u32;
                a[i] = z as u8;
                b[i] = (z >> 8) as u8;
                c[i] = (z >> 16) as u8;
                d[i] = (z >> 24) as u8;
            }
        }
        for (j, plane) in t[12 * n..].chunks_exact_mut(n.max(1)).enumerate() {
            for (dst, p) in plane.iter_mut().zip(raw.chunks_exact(w)) {
                *dst = p[12 + j];
            }
        }
        if let Some(at) = codec.gps {
            let mut prev = 0u64;
            for (i, p) in raw.chunks_exact(w).enumerate() {
                let v = u64::from_le_bytes(p[at..at + 8].try_into().unwrap());
                let d = v.wrapping_sub(prev) as i64;
                prev = v;
                let z = ((d << 1) ^ (d >> 63)) as u64;
                for k in 0..8 {
                    t[(at + k) * n + i] = (z >> (8 * k)) as u8;
                }
            }
        }
        if let Some(at) = codec.color {
            let mut prev = [0u16; 3];
            for (i, p) in raw.chunks_exact(w).enumerate() {
                for (k, byte) in color_forward(p, at, &mut prev).into_iter().enumerate() {
                    t[(at + k) * n + i] = byte;
                }
            }
        }
        // Compress straight behind the 16-byte header: no second copy of the body.
        let mut out = vec![0u8; 16 + zstd::zstd_safe::compress_bound(t.len())];
        let len = zstd::bulk::compress_to_buffer(&t, &mut out[16..], LEVEL)?;
        drop(t);
        out.truncate(16 + len);
        let sum = hash(&out[16..]);
        out[..4].copy_from_slice(&(n as u32).to_le_bytes());
        out[4..8].copy_from_slice(&(len as u32).to_le_bytes());
        out[8..16].copy_from_slice(&sum.to_le_bytes());
        Ok(out)
    }
    pub(super) fn decode_block_ref(
        body: &[u8],
        n: usize,
        codec: Codec,
    ) -> std::io::Result<Vec<u8>> {
        let w = codec.w;
        let t = zstd::bulk::decompress(body, n * w)?;
        if t.len() != n * w {
            return Err(std::io::ErrorKind::InvalidData.into());
        }
        let mut raw = vec![0u8; n * w];
        for k in 0..3 {
            let mut prev = 0i32;
            let planes = &t[4 * k * n..4 * (k + 1) * n];
            for (i, p) in raw.chunks_exact_mut(w).enumerate() {
                let z = u32::from_le_bytes([
                    planes[i],
                    planes[n + i],
                    planes[2 * n + i],
                    planes[3 * n + i],
                ]);
                let delta = ((z >> 1) as i32) ^ -((z & 1) as i32);
                prev = prev.wrapping_add(delta);
                p[4 * k..4 * k + 4].copy_from_slice(&prev.to_le_bytes());
            }
        }
        for (j, plane) in t[12 * n..].chunks_exact(n.max(1)).enumerate() {
            for (src, p) in plane.iter().zip(raw.chunks_exact_mut(w)) {
                p[12 + j] = *src;
            }
        }
        if let Some(at) = codec.gps {
            let mut prev = 0u64;
            for p in raw.chunks_exact_mut(w) {
                let z = u64::from_le_bytes(p[at..at + 8].try_into().unwrap());
                let d = ((z >> 1) as i64) ^ -((z & 1) as i64);
                prev = prev.wrapping_add(d as u64);
                p[at..at + 8].copy_from_slice(&prev.to_le_bytes());
            }
        }
        if let Some(at) = codec.color {
            let mut prev = [0u16; 3];
            for p in raw.chunks_exact_mut(w) {
                color_inverse(p, at, &mut prev);
            }
        }
        Ok(raw)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn block_codec_roundtrip() {
        for (n, w) in [(1usize, 30usize), (7, 36), (4097, 42), (300, 80)] {
            let mut raw = vec![0u8; n * w];
            let mut state = 0x1234_5678_9ABC_DEF0u64;
            for (i, b) in raw.iter_mut().enumerate() {
                state = state
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                *b = if i % w < 12 {
                    (state >> 60) as u8
                } else {
                    (state >> 56) as u8
                };
            }
            raw[..4].copy_from_slice(&i32::MIN.to_le_bytes());
            // Raw, then GPS at 22 and RGB at 30 as in PF7/PF8, extremes too.
            if w >= 36 {
                raw[22..30].copy_from_slice(&u64::MAX.to_le_bytes());
                raw[30..36].copy_from_slice(&[0xFF; 6]);
            }
            let layouts = [(None, None), (Some(22), Some(30))];
            for (gps, color) in layouts.into_iter().filter(|l| l.0.is_none() || w >= 36) {
                let codec = Codec { w, gps, color };
                let block = encode_block(&raw, codec).unwrap();
                assert_eq!(
                    u32::from_le_bytes(block[..4].try_into().unwrap()) as usize,
                    n
                );
                assert_eq!(hash(&block[16..]).to_le_bytes(), block[8..16]);
                assert_eq!(decode_block(&block[16..], n, codec).unwrap(), raw);
            }
        }
    }
    // Pseudo-random records that still look like a point cloud: slowly
    // drifting coordinates, GPS and colour, noisy remaining bytes.
    fn cloud_block(n: usize, w: usize, seed: u64) -> Vec<u8> {
        let mut state = seed | 1;
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        let mut raw = vec![0u8; n * w];
        let mut xyz = [0i32; 3];
        let mut gps = 1.0e9f64;
        for p in raw.chunks_exact_mut(w) {
            for (k, v) in xyz.iter_mut().enumerate() {
                *v = v.wrapping_add((next() % 2001) as i32 - 1000);
                p[4 * k..4 * k + 4].copy_from_slice(&v.to_le_bytes());
            }
            for b in &mut p[12..] {
                *b = next() as u8;
            }
            if w >= 38 {
                gps += (next() % 100) as f64 * 1e-6;
                p[22..30].copy_from_slice(&gps.to_bits().to_le_bytes());
            }
        }
        raw
    }

    #[test]
    fn codec_matches_reference_bytes() {
        for w in [12, 20, 26, 30, 34, 36, 38, 42, 64] {
            for n in [1, 5, 7, 8, 9, 63, 64, 100, 1000, 4099] {
                let raw = cloud_block(n, w, (w * 7919 + n) as u64);
                let layouts = [(None, None), (Some(22), Some(30))];
                for (gps, color) in layouts.into_iter().filter(|l| l.0.is_none() || w >= 36) {
                    let codec = Codec { w, gps, color };
                    let new = encode_block(&raw, codec).unwrap();
                    let old = reference::encode_block_ref(&raw, codec).unwrap();
                    assert_eq!(new, old, "w={w} n={n}");
                    assert_eq!(
                        decode_block(&new[16..], n, codec).unwrap(),
                        raw,
                        "w={w} n={n}"
                    );
                }
            }
        }
    }

    #[test]
    fn transpose8_is_a_transpose() {
        let mut r = [0u64; 8];
        for (a, v) in r.iter_mut().enumerate() {
            *v = u64::from_le_bytes(core::array::from_fn(|b| (a * 8 + b) as u8));
        }
        transpose8(&mut r);
        for (b, v) in r.iter().enumerate() {
            assert_eq!(
                v.to_le_bytes(),
                core::array::from_fn::<u8, 8, _>(|a| (a * 8 + b) as u8)
            );
        }
    }

    /// Codec speed, old against new: `cargo test --release codec_speed -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn codec_speed() {
        let (n, w) = (100_000, 42);
        let raw = cloud_block(n, w, 42);
        let codec = Codec {
            w,
            gps: Some(22),
            color: Some(30),
        };
        let block = encode_block(&raw, codec).unwrap();
        let t = zstd::bulk::decompress(&block[16..], n * w).unwrap();
        let reps = 200;
        let time = |name: &str, f: &mut dyn FnMut()| {
            f();
            let now = std::time::Instant::now();
            for _ in 0..reps {
                f();
            }
            let s = now.elapsed().as_secs_f64();
            println!("{name:>22}: {:7.0} MB/s", (reps * n * w) as f64 / s / 1e6);
        };
        time("encode new", &mut || {
            drop(std::hint::black_box(encode_block(&raw, codec).unwrap()))
        });
        time("encode old", &mut || {
            drop(std::hint::black_box(
                reference::encode_block_ref(&raw, codec).unwrap(),
            ))
        });
        time("decode new", &mut || {
            drop(std::hint::black_box(
                decode_block(&block[16..], n, codec).unwrap(),
            ))
        });
        time("decode old", &mut || {
            drop(std::hint::black_box(
                reference::decode_block_ref(&block[16..], n, codec).unwrap(),
            ))
        });
        time("zstd decompress only", &mut || {
            drop(std::hint::black_box(
                zstd::bulk::decompress(&block[16..], n * w).unwrap(),
            ))
        });
        let mut out = vec![0u8; n * w];
        let mut t = t;
        time("planes to records only", &mut || {
            shuffle(&mut out, &mut t, 0, n, w, false);
            std::hint::black_box(&out);
        });
    }

    #[test]
    fn budgets_stay_inside_hint() {
        for (ram, threads) in [
            (128, 4),
            (256, 4),
            (256, 8),
            (512, 10),
            (1024, 10),
            (4096, 32),
        ] {
            let b = Budgets::new(Some(ram), 36, 100_000, threads);
            let half = (ram as usize) << 19;
            assert!(b.pool <= half * 6 / 10 + half, "{b:?}");
            assert!(2 * b.part * 48 <= (ram as usize) << 20, "{b:?}");
            assert!(b.part >= 400_000 && b.batch >= 1 && b.lanes >= 1);
            assert!(b.batch * b.flush * 44 <= b.pool.max(b.flush * 44), "{b:?}");
        }
        assert_eq!(Budgets::new(Some(512), 1024, 60_000, 4).part, 240_000);
        assert_eq!(workers(128, 36, 100_000), 4);
        assert_eq!(workers(256, 36, 100_000), 4);
        assert_eq!(workers(512, 36, 100_000), 8);
        assert_eq!(workers(1024, 36, 100_000), 16);
        assert_eq!(workers(128, 300, 100_000), 1);
    }

    #[test]
    fn grids_survive_the_log() {
        let mut grid = Grid::new();
        let cells: Vec<usize> = (0..5000).map(|i| i * 7919 % GRID.pow(3)).collect();
        for &c in &cells {
            grid.set(c);
        }
        let bytes = grid.pack().unwrap();
        let back = Grid::unpack(&bytes).unwrap();
        assert_eq!(back.bytes(), grid.bytes());
        assert!((0..GRID.pow(3)).all(|c| back.get(c) == grid.get(c)));
        let mut bad = bytes.clone();
        *bad.last_mut().unwrap() ^= 1;
        assert!(Grid::unpack(&bad).is_err());
        assert!(Grid::unpack(&bytes[..5]).is_err());
        let empty = Grid::unpack(&Grid::new().pack().unwrap()).unwrap();
        assert_eq!(empty.bytes(), Grid::BASE);
    }
}
