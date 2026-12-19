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
use std::{
    collections::{BTreeMap, HashMap},
    fs::{File, OpenOptions},
    io::{BufReader, Read, Seek, Write},
    path::{Path, PathBuf},
};

/// Segments roll over at this size, so space comes back in pieces.
const SEGMENT: u64 = 256 << 20;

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
    active: Option<(u32, File)>,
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
    pub fn extents(&self, file: u32) -> Vec<Extent> {
        self.files.get(&file).cloned().unwrap_or_default()
    }
    /// Append `bytes` to the end of the log on behalf of `file`.
    pub fn append(&mut self, file: u32, bytes: &[u8]) -> std::io::Result<()> {
        if bytes.is_empty() {
            return Ok(());
        }
        let full = self
            .active
            .as_ref()
            .is_some_and(|(seg, _)| self.segs[seg].len + bytes.len() as u64 > self.limit);
        if full {
            self.close_active();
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
            self.active = Some((seg, f));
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
    fn close_active(&mut self) {
        if let Some((seg, _)) = self.active.take()
            && self.segs[&seg].live == 0
        {
            self.dead.push(seg);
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
        for seg in std::mem::take(&mut self.unsynced) {
            match &self.active {
                Some((a, f)) if *a == seg => super::fsync(f)?,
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
pub(super) struct Ranges {
    dir: PathBuf,
    list: std::vec::IntoIter<Extent>,
    open: Option<(u32, BufReader<File>)>,
    left: u64,
}
impl Ranges {
    pub fn new(dir: &Path, list: Vec<Extent>) -> Self {
        Self {
            dir: dir.to_owned(),
            list: list.into_iter(),
            open: None,
            left: 0,
        }
    }
}
impl Read for Ranges {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        while self.left == 0 {
            let Some(e) = self.list.next() else {
                return Ok(0);
            };
            let reuse = matches!(&self.open, Some((seg, _)) if *seg == e.seg);
            if !reuse {
                let f = File::open(self.dir.join(segment_name(e.seg)))?;
                self.open = Some((e.seg, BufReader::with_capacity(1 << 20, f)));
            }
            let r = &mut self.open.as_mut().unwrap().1;
            // Ranges of one file are in write order, so a seek is usually a
            // short step forward inside the buffer.
            let at = r.stream_position()?;
            if at != e.off {
                r.seek_relative(e.off as i64 - at as i64)?;
            }
            self.left = e.len;
        }
        let want = buf.len().min(self.left as usize);
        let n = self.open.as_mut().unwrap().1.read(&mut buf[..want])?;
        if n == 0 {
            return Err(std::io::ErrorKind::UnexpectedEof.into());
        }
        self.left -= n as u64;
        Ok(n)
    }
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
}
