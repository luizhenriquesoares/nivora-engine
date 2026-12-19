//! Hierarchy entries of the nodes already written to the output.
//!
//! Every node the second pass writes adds one 32-byte COPC hierarchy entry,
//! and the LAZ chunk table needs its size and point count. Large clouds have
//! millions of nodes: the 80 GB mosaic has about ten million, so keeping the
//! entries and the chunk table in memory cost about 480 MB of a 1 GiB
//! ceiling, and the checkpoint state rewrote all 320 MB of entries at every
//! checkpoint. Here the entries go to an append-only file instead; the state
//! records how many there are and a digest of them, and the chunk table is
//! derived from the file when the output is closed.
use laz::laszip::ChunkTableEntry;
use sha2::{Digest, Sha256};
use std::{
    fs::{File, OpenOptions},
    io::{BufReader, BufWriter, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
};

pub(super) const ENTRY: usize = 32;

pub(super) enum Entries {
    Mem(Vec<u8>),
    Log(Log),
}

pub(super) struct Log {
    path: PathBuf,
    w: BufWriter<File>,
    count: u64,
    hash: Sha256,
}

impl Entries {
    /// A new, empty log at `path`.
    pub fn create(path: &Path) -> std::io::Result<Self> {
        let f = OpenOptions::new()
            .create(true)
            .truncate(true)
            .read(true)
            .write(true)
            .open(path)?;
        Ok(Self::Log(Log {
            path: path.to_owned(),
            w: BufWriter::with_capacity(1 << 20, f),
            count: 0,
            hash: Sha256::new(),
        }))
    }
    /// Reopen the log a checkpoint described: its first `count` entries must
    /// hash to `digest`; anything after them came from later work and is cut.
    pub fn reopen(path: &Path, count: u64, digest: &[u8; 32]) -> std::io::Result<Self> {
        let invalid = || std::io::Error::new(std::io::ErrorKind::InvalidData, "entry log");
        let mut f = OpenOptions::new().read(true).write(true).open(path)?;
        let want = count * ENTRY as u64;
        if f.metadata()?.len() < want {
            return Err(invalid());
        }
        let mut hash = Sha256::new();
        let mut r = BufReader::with_capacity(1 << 20, (&mut f).take(want));
        std::io::copy(&mut r, &mut HashWriter(&mut hash))?;
        drop(r);
        if hash.clone().finalize().as_slice() != digest {
            return Err(invalid());
        }
        f.set_len(want)?;
        f.seek(SeekFrom::Start(want))?;
        Ok(Self::Log(Log {
            path: path.to_owned(),
            w: BufWriter::with_capacity(1 << 20, f),
            count,
            hash,
        }))
    }
    pub fn push(&mut self, e: &[u8; ENTRY]) -> std::io::Result<()> {
        match self {
            Self::Mem(v) => v.extend_from_slice(e),
            Self::Log(l) => {
                l.w.write_all(e)?;
                l.hash.update(e);
                l.count += 1;
            }
        }
        Ok(())
    }
    pub fn count(&self) -> u64 {
        match self {
            Self::Mem(v) => (v.len() / ENTRY) as u64,
            Self::Log(l) => l.count,
        }
    }
    /// Digest of every entry so far.
    pub fn digest(&self) -> [u8; 32] {
        match self {
            Self::Mem(v) => Sha256::digest(v).into(),
            Self::Log(l) => l.hash.clone().finalize().into(),
        }
    }
    /// Make the entries durable before a state that counts them.
    pub fn sync(&mut self) -> std::io::Result<()> {
        if let Self::Log(l) = self {
            l.w.flush()?;
            super::fsync(l.w.get_ref())?;
        }
        Ok(())
    }
    /// Visit every entry in order.
    pub fn for_each(
        &mut self,
        mut f: impl FnMut(&[u8; ENTRY]) -> std::io::Result<()>,
    ) -> std::io::Result<()> {
        match self {
            Self::Mem(v) => {
                for e in v.as_chunks::<ENTRY>().0 {
                    f(e)?;
                }
            }
            Self::Log(l) => {
                l.w.flush()?;
                let mut r = BufReader::with_capacity(1 << 20, File::open(&l.path)?);
                let mut e = [0u8; ENTRY];
                for _ in 0..l.count {
                    r.read_exact(&mut e)?;
                    f(&e)?;
                }
            }
        }
        Ok(())
    }
    /// Chunk table rows, one per entry, read in order without holding them.
    pub fn rows(
        &mut self,
    ) -> std::io::Result<Box<dyn Iterator<Item = std::io::Result<ChunkTableEntry>> + '_>> {
        Ok(match self {
            Self::Mem(v) => Box::new(v.as_chunks::<ENTRY>().0.iter().map(|e| Ok(row(e)))),
            Self::Log(l) => {
                l.w.flush()?;
                let mut r = BufReader::with_capacity(1 << 20, File::open(&l.path)?);
                Box::new((0..l.count).map(move |_| {
                    let mut e = [0u8; ENTRY];
                    r.read_exact(&mut e)?;
                    Ok(row(&e))
                }))
            }
        })
    }
    /// Copy every entry to `w`.
    pub fn copy_to(&mut self, w: &mut impl Write) -> std::io::Result<()> {
        self.for_each(|e| w.write_all(e))
    }
}

/// Size and point count of the chunk an entry describes.
pub(super) fn row(e: &[u8; ENTRY]) -> ChunkTableEntry {
    ChunkTableEntry {
        byte_count: i32::from_le_bytes(e[24..28].try_into().unwrap()) as u64,
        point_count: i32::from_le_bytes(e[28..32].try_into().unwrap()) as u64,
    }
}

struct HashWriter<'a>(&'a mut Sha256);
impl Write for HashWriter<'_> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.update(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(i: u64) -> [u8; ENTRY] {
        let mut e = [0u8; ENTRY];
        e[..8].copy_from_slice(&i.to_le_bytes());
        e[24..28].copy_from_slice(&((i * 7 + 1) as i32).to_le_bytes());
        e[28..32].copy_from_slice(&((i * 3 + 2) as i32).to_le_bytes());
        e
    }

    #[test]
    fn log_matches_memory_and_reopens_at_a_checkpoint() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("entries");
        let mut mem = Entries::Mem(Vec::new());
        let mut log = Entries::create(&path).unwrap();
        for i in 0..1000 {
            mem.push(&entry(i)).unwrap();
            log.push(&entry(i)).unwrap();
        }
        assert_eq!(mem.digest(), log.digest());
        log.sync().unwrap();
        let (count, digest) = (log.count(), log.digest());
        // Work after the checkpoint, then a crash.
        for i in 1000..1300 {
            log.push(&entry(i)).unwrap();
        }
        log.sync().unwrap();
        drop(log);
        let mut back = Entries::reopen(&path, count, &digest).unwrap();
        assert_eq!(back.count(), 1000);
        let (mut a, mut b) = (Vec::new(), Vec::new());
        mem.copy_to(&mut a).unwrap();
        back.copy_to(&mut b).unwrap();
        assert_eq!(a, b);
        // It keeps appending where the checkpoint left off.
        back.push(&entry(1000)).unwrap();
        mem.push(&entry(1000)).unwrap();
        assert_eq!(back.digest(), mem.digest());
        assert_eq!(back.rows().unwrap().count(), 1001);
        // A wrong digest is refused.
        drop(back);
        assert!(Entries::reopen(&path, 1000, &[0; 32]).is_err());
    }
}
