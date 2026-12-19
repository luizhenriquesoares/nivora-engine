//! Log-structured scratch for the partition route.
//!
//! The first pass used to keep one file per partition and append to tens of
//! thousands of them in turn. On USB drives and exFAT every such append also
//! rewrites allocation and directory metadata, and the first pass ran at a
//! seventh of the drive's sequential speed. Here every block goes to the end
//! of one segment file, so writes are sequential whatever the partition
//! count, and each partition keeps the list of byte ranges it owns. A
//! segment is deleted once nothing in it is referenced. Reading a partition
//! back follows its ranges; the bytes are the same blocks as before.
//!
//! Both directions move large requests. Appends gather in a buffer and
//! reach the file a few megabytes at a time, not one write per partition.
//! A reader fetches exactly the bytes of its ranges: they lie far apart in
//! the log, and anything read past the end of one is thrown away.
use std::{
    collections::{BTreeMap, HashMap},
    fs::{File, OpenOptions},
    io::{BufWriter, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering::Relaxed},
};

/// Segments roll over at this size, so space comes back in pieces.
const SEGMENT: u64 = 256 << 20;
/// Appends reach the file in pieces of this size.
const WRITE: usize = 4 << 20;
/// Most bytes of a range that one read fetches.
const WINDOW: usize = 1 << 20;
/// Most bytes one gathering request spans.
const GATHER: u64 = 32 << 20;

/// Bytes every finished reader of this process fetched from segments.
static FETCHED: AtomicU64 = AtomicU64::new(0);
/// Requests gathering reads made, each one jump on the drive.
static GATHERS: AtomicU64 = AtomicU64::new(0);
pub(super) fn gathers() -> u64 {
    GATHERS.load(Relaxed)
}
/// Ranges streamed one by one through [`Ranges`], each also one jump.
static STREAMED: AtomicU64 = AtomicU64::new(0);
pub(super) fn streamed() -> u64 {
    STREAMED.load(Relaxed)
}
/// Scratch bytes read back so far, for the run's statistics.
pub(super) fn fetched() -> u64 {
    FETCHED.load(Relaxed)
}

/// A byte range of one segment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Extent {
    pub seg: u32,
    pub off: u64,
    pub len: u64,
}

#[derive(Clone, Copy, Debug, Default)]
struct Segment {
    len: u64,
    live: u64,
}

pub(super) struct Store {
    dir: PathBuf,
    limit: u64,
    segs: BTreeMap<u32, Segment>,
    active: Option<(u32, BufWriter<File>)>,
    /// Segments written since the last `sync`.
    unsynced: Vec<u32>,
    files: HashMap<u32, Vec<Extent>>,
    next_seg: u32,
    /// Segments with nothing referenced, deleted at the next `collect`.
    dead: Vec<u32>,
    disk: u64,
    disk_peak: u64,
}

pub(super) fn segment_name(seg: u32) -> String {
    format!("l-{seg}")
}

impl Store {
    pub fn new(dir: PathBuf) -> Self {
        Self::with_limit(dir, SEGMENT)
    }
    fn with_limit(dir: PathBuf, limit: u64) -> Self {
        Self {
            dir,
            limit,
            segs: BTreeMap::new(),
            active: None,
            unsynced: Vec::new(),
            files: HashMap::new(),
            next_seg: 0,
            dead: Vec::new(),
            disk: 0,
            disk_peak: 0,
        }
    }
    fn path(&self, seg: u32) -> PathBuf {
        self.dir.join(segment_name(seg))
    }
    /// Bytes of segments on disk now, and at most so far.
    pub fn disk(&self) -> (u64, u64) {
        (self.disk, self.disk_peak)
    }
    /// The ranges of `file`. Readers open segments on their own, so `flush`
    /// comes first.
    pub fn extents(&self, file: u32) -> Vec<Extent> {
        debug_assert!(
            self.active
                .as_ref()
                .is_none_or(|(_, f)| f.buffer().is_empty()),
            "flush before reading the log back"
        );
        self.files.get(&file).cloned().unwrap_or_default()
    }
    /// Append `bytes` to the end of the log on behalf of `file`. They may
    /// wait in the write buffer until `flush`.
    pub fn append(&mut self, file: u32, bytes: &[u8]) -> std::io::Result<()> {
        if bytes.is_empty() {
            return Ok(());
        }
        let full = self
            .active
            .as_ref()
            .is_some_and(|(seg, _)| self.segs[seg].len + bytes.len() as u64 > self.limit);
        if full {
            self.close_active()?;
        }
        if self.active.is_none() {
            let seg = self.next_seg;
            self.next_seg += 1;
            let f = OpenOptions::new()
                .create(true)
                .truncate(true)
                .write(true)
                .open(self.path(seg))?;
            self.segs.insert(seg, Segment::default());
            self.active = Some((seg, BufWriter::with_capacity(WRITE, f)));
        }
        let (seg, f) = self.active.as_mut().unwrap();
        let seg = *seg;
        f.write_all(bytes)?;
        let s = self.segs.get_mut(&seg).unwrap();
        let off = s.len;
        s.len += bytes.len() as u64;
        s.live += bytes.len() as u64;
        self.disk += bytes.len() as u64;
        self.disk_peak = self.disk_peak.max(self.disk);
        if self.unsynced.last() != Some(&seg) {
            self.unsynced.push(seg);
        }
        let list = self.files.entry(file).or_default();
        match list.last_mut() {
            Some(e) if e.seg == seg && e.off + e.len == off => e.len += bytes.len() as u64,
            _ => list.push(Extent {
                seg,
                off,
                len: bytes.len() as u64,
            }),
        }
        Ok(())
    }
    fn close_active(&mut self) -> std::io::Result<()> {
        if let Some((seg, mut f)) = self.active.take() {
            f.flush()?;
            if self.segs[&seg].live == 0 {
                self.dead.push(seg);
            }
        }
        Ok(())
    }
    /// Hand every appended byte to its segment file.
    pub fn flush(&mut self) -> std::io::Result<()> {
        match &mut self.active {
            Some((_, f)) => f.flush(),
            None => Ok(()),
        }
    }
    /// Forget `file`. Its segments go once nothing else lives in them.
    pub fn remove(&mut self, file: u32) {
        for e in self.files.remove(&file).unwrap_or_default() {
            let s = self
                .segs
                .get_mut(&e.seg)
                .expect("extent of a known segment");
            s.live -= e.len;
            let active = self.active.as_ref().is_some_and(|(a, _)| *a == e.seg);
            if s.live == 0 && !active {
                self.dead.push(e.seg);
            }
        }
    }
    /// Make every byte appended so far durable.
    pub fn sync(&mut self) -> std::io::Result<()> {
        self.flush()?;
        for seg in std::mem::take(&mut self.unsynced) {
            match &self.active {
                Some((a, f)) if *a == seg => super::fsync(f.get_ref())?,
                _ => {
                    if let Ok(f) = OpenOptions::new().write(true).open(self.path(seg)) {
                        super::fsync(&f)?;
                    }
                }
            }
        }
        Ok(())
    }
    /// Delete segments that nothing references any more.
    pub fn collect(&mut self) -> std::io::Result<()> {
        for seg in std::mem::take(&mut self.dead) {
            // A dead segment can come back to life only if it is the active
            // one, and the active one is never marked dead.
            if let Some(s) = self.segs.remove(&seg) {
                self.disk -= s.len;
                match std::fs::remove_file(self.path(seg)) {
                    Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
                    _ => (),
                }
            }
        }
        Ok(())
    }

    /// Persist segment lengths and every file's ranges.
    pub fn write_state(&self, mut put: impl FnMut(&[u8])) {
        put(&self.next_seg.to_le_bytes());
        put(&(self.segs.len() as u32).to_le_bytes());
        for (seg, s) in &self.segs {
            put(&seg.to_le_bytes());
            put(&s.len.to_le_bytes());
        }
        let mut files: Vec<_> = self.files.iter().collect();
        files.sort_unstable_by_key(|(f, _)| **f);
        put(&(files.len() as u32).to_le_bytes());
        for (file, list) in files {
            put(&file.to_le_bytes());
            put(&(list.len() as u32).to_le_bytes());
            for e in list {
                put(&e.seg.to_le_bytes());
                put(&e.off.to_le_bytes());
                put(&e.len.to_le_bytes());
            }
        }
    }
    /// Rebuild from a saved state: segments are cut back to their saved
    /// length and segments the state does not know are deleted.
    pub fn read_state(
        &mut self,
        take: &mut impl FnMut(usize) -> Result<Vec<u8>, String>,
    ) -> Result<(), String> {
        let u32_ = |b: Vec<u8>| u32::from_le_bytes(b.try_into().unwrap());
        let u64_ = |b: Vec<u8>| u64::from_le_bytes(b.try_into().unwrap());
        self.next_seg = u32_(take(4)?);
        let mut segs = BTreeMap::new();
        for _ in 0..u32_(take(4)?) {
            let seg = u32_(take(4)?);
            let len = u64_(take(8)?);
            if seg >= self.next_seg {
                return Err("invalid segment".into());
            }
            segs.insert(seg, Segment { len, live: 0 });
        }
        let mut files = HashMap::new();
        for _ in 0..u32_(take(4)?) {
            let file = u32_(take(4)?);
            let mut list = Vec::new();
            for _ in 0..u32_(take(4)?) {
                let e = Extent {
                    seg: u32_(take(4)?),
                    off: u64_(take(8)?),
                    len: u64_(take(8)?),
                };
                let s: &mut Segment = segs.get_mut(&e.seg).ok_or("extent of unknown segment")?;
                if e.off.checked_add(e.len).is_none_or(|end| end > s.len) {
                    return Err("extent past its segment".into());
                }
                s.live += e.len;
                list.push(e);
            }
            files.insert(file, list);
        }
        self.segs = segs;
        self.files = files;
        self.active = None;
        self.unsynced.clear();
        self.dead = self
            .segs
            .iter()
            .filter(|(_, s)| s.live == 0)
            .map(|(&seg, _)| seg)
            .collect();
        self.disk = 0;
        for (&seg, s) in &self.segs {
            let f = OpenOptions::new()
                .write(true)
                .open(self.dir.join(segment_name(seg)))
                .map_err(|e| format!("segment {seg}: {e}"))?;
            let len = f.metadata().map_err(|e| e.to_string())?.len();
            if len < s.len {
                return Err("segment is shorter than recorded".into());
            }
            if len > s.len {
                f.set_len(s.len).map_err(|e| e.to_string())?;
            }
            self.disk += s.len;
        }
        self.disk_peak = self.disk;
        Ok(())
    }
    /// Delete segment files the store does not know.
    pub fn sweep(&self) -> std::io::Result<()> {
        for entry in std::fs::read_dir(&self.dir)? {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if let Some(seg) = name.strip_prefix("l-").and_then(|s| s.parse::<u32>().ok())
                && !self.segs.contains_key(&seg)
            {
                std::fs::remove_file(entry.path())?;
            }
        }
        Ok(())
    }
}

/// Sequential reader over one file's ranges.
///
/// It fetches exactly the bytes of each range, at most a window per read.
/// A buffered reader refills its whole buffer after every jump, and the
/// ranges of one file are far apart: with many small ranges the second pass
/// read several times the scratch it used.
pub(super) struct Ranges {
    dir: PathBuf,
    list: std::vec::IntoIter<Extent>,
    /// The open segment and where its cursor is.
    open: Option<(u32, File, u64)>,
    window: Vec<u8>,
    at: usize,
    /// Where the rest of the current range starts, and its length.
    off: u64,
    left: u64,
    fetched: u64,
}
impl Ranges {
    pub fn new(dir: &Path, list: Vec<Extent>) -> Self {
        Self {
            dir: dir.to_owned(),
            list: list.into_iter(),
            open: None,
            window: Vec::new(),
            at: 0,
            off: 0,
            left: 0,
            fetched: 0,
        }
    }
}
impl Drop for Ranges {
    fn drop(&mut self) {
        FETCHED.fetch_add(self.fetched, Relaxed);
    }
}
impl Read for Ranges {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        if self.at == self.window.len() {
            while self.left == 0 {
                let Some(e) = self.list.next() else {
                    return Ok(0);
                };
                if !matches!(&self.open, Some((seg, ..)) if *seg == e.seg) {
                    let f = File::open(self.dir.join(segment_name(e.seg)))?;
                    self.open = Some((e.seg, f, 0));
                }
                (self.off, self.left) = (e.off, e.len);
                STREAMED.fetch_add(1, Relaxed);
            }
            let (_, f, cursor) = self.open.as_mut().unwrap();
            if *cursor != self.off {
                f.seek(SeekFrom::Start(self.off))?;
            }
            // A large request takes its bytes straight from the segment.
            let direct = buf.len() >= WINDOW;
            let want =
                self.left
                    .min(if direct { buf.len() } else { WINDOW } as u64) as usize;
            *cursor = u64::MAX;
            if direct {
                f.read_exact(&mut buf[..want])?;
            } else {
                self.window.resize(want, 0);
                self.at = 0;
                if let Err(e) = f.read_exact(&mut self.window) {
                    self.window.clear();
                    return Err(e);
                }
            }
            *cursor = self.off + want as u64;
            self.off += want as u64;
            self.left -= want as u64;
            self.fetched += want as u64;
            if direct {
                return Ok(want);
            }
        }
        let n = buf.len().min(self.window.len() - self.at);
        buf[..n].copy_from_slice(&self.window[self.at..self.at + n]);
        self.at += n;
        Ok(n)
    }
}

/// Read the ranges of several files in one sweep over the log.
///
/// Every range of every list is visited in log order, and ranges that lie
/// within `gap` bytes of each other come in one request, gap included: on a
/// hard drive a jump costs as much as reading a few hundred kilobytes. Each
/// list gets its bytes back in its own order, exactly as [`Ranges`] would
/// give them, so callers see no difference but fewer, larger reads.
pub(super) fn gather(dir: &Path, lists: &[Vec<Extent>], gap: u64) -> std::io::Result<Vec<Vec<u8>>> {
    // (extent, list, where its bytes go in that list's output)
    let mut all: Vec<(Extent, usize, usize)> = Vec::new();
    let mut out: Vec<Vec<u8>> = Vec::with_capacity(lists.len());
    for (k, list) in lists.iter().enumerate() {
        let mut at = 0usize;
        for e in list {
            all.push((*e, k, at));
            at += usize::try_from(e.len).map_err(std::io::Error::other)?;
        }
        out.push(vec![0u8; at]);
    }
    all.sort_unstable_by_key(|(e, ..)| (e.seg, e.off));
    let mut open: Option<(u32, File)> = None;
    let mut buf = Vec::new();
    let mut fetched = 0u64;
    let mut i = 0;
    while i < all.len() {
        // One request: ranges of one segment, close together, bounded size.
        let (first, ..) = all[i];
        let (start, mut end) = (first.off, first.off + first.len);
        let mut j = i + 1;
        while j < all.len() {
            let e = all[j].0;
            if e.seg != first.seg || e.off > end + gap || e.off + e.len - start > GATHER {
                break;
            }
            end = end.max(e.off + e.len);
            j += 1;
        }
        if !matches!(&open, Some((seg, _)) if *seg == first.seg) {
            open = Some((first.seg, File::open(dir.join(segment_name(first.seg)))?));
        }
        let f = &mut open.as_mut().unwrap().1;
        f.seek(SeekFrom::Start(start))?;
        buf.resize((end - start) as usize, 0);
        f.read_exact(&mut buf)?;
        fetched += end - start;
        GATHERS.fetch_add(1, Relaxed);
        for &(e, k, at) in &all[i..j] {
            let from = (e.off - start) as usize;
            out[k][at..at + e.len as usize].copy_from_slice(&buf[from..from + e.len as usize]);
        }
        i = j;
    }
    FETCHED.fetch_add(fetched, Relaxed);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read_all(dir: &Path, list: Vec<Extent>) -> Vec<u8> {
        let mut out = Vec::new();
        Ranges::new(dir, list).read_to_end(&mut out).unwrap();
        out
    }

    #[test]
    fn appends_wait_for_flush_and_readers_fetch_only_their_ranges() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Store::new(dir.path().to_owned());
        // Two files take turns, so every range of one is followed by bytes
        // of the other; file 1 also gets ranges larger than a window.
        let mut expect: [Vec<u8>; 2] = [Vec::new(), Vec::new()];
        for i in 0..300usize {
            let file = i % 2;
            let len = if file == 1 && i % 50 == 1 {
                WINDOW * 2 + 12_345
            } else {
                1 + i * 37 % 5000
            };
            let bytes: Vec<u8> = (0..len).map(|k| (i * 131 + k * 7) as u8).collect();
            s.append(file as u32, &bytes).unwrap();
            expect[file].extend(&bytes);
        }
        // Nothing larger than the write buffer has reached the file yet.
        let on_disk = std::fs::metadata(dir.path().join(segment_name(0)))
            .unwrap()
            .len();
        assert!(on_disk < s.disk().0);
        s.flush().unwrap();
        let on_disk = std::fs::metadata(dir.path().join(segment_name(0)))
            .unwrap()
            .len();
        assert_eq!(on_disk, s.disk().0);
        for file in 0..2u32 {
            let list = s.extents(file);
            let total: u64 = list.iter().map(|e| e.len).sum();
            assert!(list.len() > 100);
            // Small requests go through the window.
            let mut r = Ranges::new(dir.path(), list.clone());
            let mut out = Vec::new();
            let mut piece = [0u8; 700];
            loop {
                let n = r.read(&mut piece).unwrap();
                if n == 0 {
                    break;
                }
                out.extend_from_slice(&piece[..n]);
            }
            assert!(out == expect[file as usize]);
            assert_eq!(r.fetched, total, "read past the ranges of file {file}");
            // Large requests bypass it.
            let mut r = Ranges::new(dir.path(), list);
            let mut out = vec![0u8; total as usize];
            r.read_exact(&mut out).unwrap();
            assert!(out == expect[file as usize]);
            assert_eq!(r.fetched, total);
            assert_eq!(r.read(&mut piece).unwrap(), 0);
        }
    }

    #[test]
    fn files_read_back_across_segments_and_space_returns() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Store::with_limit(dir.path().to_owned(), 100);
        let mut expect: HashMap<u32, Vec<u8>> = HashMap::new();
        for i in 0..200u32 {
            let file = i % 7;
            let bytes: Vec<u8> = (0..(i % 37 + 1)).map(|k| (i * 31 + k) as u8).collect();
            s.append(file, &bytes).unwrap();
            expect.entry(file).or_default().extend(&bytes);
        }
        s.flush().unwrap();
        for (file, bytes) in &expect {
            assert_eq!(&read_all(dir.path(), s.extents(*file)), bytes);
        }
        let on_disk = |d: &Path| std::fs::read_dir(d).unwrap().count();
        assert!(on_disk(dir.path()) > 10);
        for file in 0..7 {
            s.remove(file);
        }
        s.collect().unwrap();
        // Only the active segment stays.
        assert_eq!(on_disk(dir.path()), 1);
        assert_eq!(s.disk().0, s.segs.values().map(|g| g.len).sum::<u64>());
    }

    #[test]
    fn state_cuts_later_appends() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Store::with_limit(dir.path().to_owned(), 64);
        for i in 0..40u32 {
            s.append(i % 3, &[i as u8; 10]).unwrap();
        }
        s.sync().unwrap();
        let mut state = Vec::new();
        s.write_state(|b| state.extend_from_slice(b));
        let saved: Vec<Vec<u8>> = (0..3).map(|f| read_all(dir.path(), s.extents(f))).collect();
        // Work after the state: more appends and a removal.
        for i in 0..25u32 {
            s.append(i % 4, &[0xEE; 9]).unwrap();
        }
        s.remove(1);
        drop(s);
        let mut r = Store::with_limit(dir.path().to_owned(), 64);
        let mut at = 0;
        r.read_state(&mut |n| {
            let b = state[at..at + n].to_vec();
            at += n;
            Ok(b)
        })
        .unwrap();
        assert_eq!(at, state.len());
        r.sweep().unwrap();
        for f in 0..3 {
            assert_eq!(read_all(dir.path(), r.extents(f)), saved[f as usize]);
        }
        assert!(r.extents(3).is_empty());
    }

    #[test]
    fn gathering_gives_each_list_what_its_ranges_hold() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Store::with_limit(dir.path().to_owned(), 50_000);
        let mut expect: Vec<Vec<u8>> = vec![Vec::new(); 5];
        for i in 0..400usize {
            let file = i * 7 % 5;
            let bytes: Vec<u8> = (0..(1 + i * 53 % 900))
                .map(|k| (i * 17 + k) as u8)
                .collect();
            s.append(file as u32, &bytes).unwrap();
            expect[file].extend(&bytes);
        }
        s.flush().unwrap();
        let lists: Vec<Vec<Extent>> = (0..5u32).map(|f| s.extents(f)).collect();
        for gap in [0, 100, 1 << 20] {
            let got = gather(dir.path(), &lists, gap).unwrap();
            assert_eq!(got, expect, "gap {gap}");
        }
        // A subset, out of order, also comes back whole.
        let some = vec![lists[3].clone(), lists[0].clone()];
        let got = gather(dir.path(), &some, 4096).unwrap();
        assert_eq!(got, vec![expect[3].clone(), expect[0].clone()]);
        assert!(gather(dir.path(), &[], 0).unwrap().is_empty());
    }
}
