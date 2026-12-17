//! Local idempotency for completed jobs. Inputs must stay immutable during conversion.
use super::Result;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs::{File, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
};

fn digest(path: &Path) -> Result<String> {
    let mut file = File::open(path)?;
    let mut hash = Sha256::new();
    let mut buf = vec![0u8; 1024 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hash.update(&buf[..n]);
    }
    Ok(format!("{:x}", hash.finalize()))
}

/// Cheap identity for very large inputs: size, modification time and the
/// SHA-256 of both ends plus 64 evenly spaced 64 KiB samples. It detects a
/// replaced or truncated file without reading every byte before each resume.
pub fn fingerprint(path: &Path) -> Result<String> {
    use std::io::{Seek, SeekFrom};
    let mut file = File::open(path)?;
    let meta = file.metadata()?;
    let len = meta.len();
    let modified = meta
        .modified()?
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let mut hash = Sha256::new();
    hash.update(len.to_le_bytes());
    hash.update(modified.to_le_bytes());
    let mut buf = vec![0u8; 1024 * 1024];
    let mut sample = |at: u64, size: usize, hash: &mut Sha256| -> Result<()> {
        let size = size.min((len - at) as usize);
        file.seek(SeekFrom::Start(at))?;
        file.read_exact(&mut buf[..size])?;
        hash.update(&buf[..size]);
        Ok(())
    };
    sample(0, 1024 * 1024, &mut hash)?;
    sample(len.saturating_sub(1024 * 1024), 1024 * 1024, &mut hash)?;
    for i in 1..=64u64 {
        sample(len / 65 * i, 65536, &mut hash)?;
    }
    Ok(format!("{len}-{modified}-{:x}", hash.finalize()))
}

pub struct Job {
    _lock: File,
    receipt: PathBuf,
    pub(crate) key: Value,
}
impl Job {
    pub fn start(input: &Path, out: &Path, crs: &str, size: u32, route: &str) -> Result<Self> {
        let sidecar = |suffix: &str| {
            let mut p = out.as_os_str().to_owned();
            p.push(suffix);
            PathBuf::from(p)
        };
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(sidecar(".lock"))?;
        lock.try_lock()
            .map_err(|e| format!("cannot lock destination: {e}"))?;
        let key = json!({"engine":env!("CARGO_PKG_VERSION"),"input_sha256":digest(input)?,"wkt_sha256":format!("{:x}",Sha256::digest(crs.as_bytes())),"node_size":size,"route":route});
        Ok(Self {
            _lock: lock,
            receipt: sidecar(".nivora.json"),
            key,
        })
    }
    pub fn receipt_exists(&self) -> Result<bool> {
        Ok(self.receipt.try_exists()?)
    }
    pub fn recover_receipt(&self, out: &Path, pending: &Path, n: u64) -> Result<()> {
        let record: Value = serde_json::from_slice(&std::fs::read(pending)?)?;
        if record["job"] != self.key || record["output_sha256"] != digest(out)? {
            return Err("pending output mismatch".into());
        }
        super::check(out, n)?;
        std::fs::hard_link(pending, &self.receipt)?;
        Ok(())
    }
    pub fn hit(&self, out: &Path) -> Result<bool> {
        if !out.try_exists()? {
            if self.receipt.try_exists()? {
                return Err("receipt exists without output; choose a fresh destination".into());
            }
            return Ok(false);
        }
        let f = File::open(&self.receipt)
            .map_err(|_| "existing output has no readable Nivora receipt")?;
        let receipt: Value = serde_json::from_reader(f.take(16384))?;
        if receipt["job"] != self.key {
            return Err("input, settings or engine changed; choose a fresh destination".into());
        }
        if receipt["output_sha256"] != digest(out)? {
            return Err("output checksum mismatch".into());
        }
        Ok(true)
    }
    pub fn prepare(&self, tmp: &Path, parent: &Path) -> Result<tempfile::NamedTempFile> {
        let mut f = tempfile::NamedTempFile::new_in(parent)?;
        serde_json::to_writer_pretty(
            &mut f,
            &json!({"job":self.key,"output_sha256":digest(tmp)?}),
        )?;
        f.flush()?;
        Ok(f)
    }
    pub fn finish(&self, f: tempfile::NamedTempFile) -> Result<()> {
        f.persist_noclobber(&self.receipt)
            .map_err(|e| format!("output created but receipt could not be published: {e}"))?;
        Ok(())
    }
}
