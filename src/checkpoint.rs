//! One job per output, guarded by reuse::Job's OS lock.
//! Each artifact is committed by rename only after its checksum and bytes are synced.
use crate::Result;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicUsize, Ordering::Relaxed},
};

pub struct Cache {
    pub dir: PathBuf,
    signature: [u8; 32],
    reads: AtomicUsize,
    nodes: AtomicUsize,
}
impl Cache {
    pub fn open(out: &Path, parent: &Path, key: &Value) -> Result<Self> {
        let dir = out.with_extension("laz.checkpoints");
        let manifest = json!({"schema":1,"job":key});
        let signature = Sha256::digest(serde_json::to_vec(&manifest)?).into();
        if !dir.try_exists()? {
            let tmp = tempfile::Builder::new()
                .prefix(".nivora-init-")
                .tempdir_in(parent)?;
            let mut f = fs::File::create(tmp.path().join("manifest.json"))?;
            serde_json::to_writer(&mut f, &manifest)?;
            f.sync_all()?;
            // Windows refuses to move a directory while a file inside is open.
            drop(f);
            fs::rename(tmp.path(), &dir)?;
        } else {
            if !dir.symlink_metadata()?.is_dir() {
                return Err("invalid checkpoint directory".into());
            }
            let old: Value = serde_json::from_slice(&fs::read(dir.join("manifest.json"))?)?;
            if old != manifest {
                return Err(
                    "checkpoint input, settings or version changed; choose another destination"
                        .into(),
                );
            }
            // Scratch files never act as markers of completed work.
            for entry in fs::read_dir(&dir)? {
                let path = entry?.path();
                if path
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with(".nivora-tmp-")
                    && path.symlink_metadata()?.is_file()
                {
                    fs::remove_file(path)?;
                }
            }
        }
        Ok(Self {
            dir,
            signature,
            reads: AtomicUsize::new(0),
            nodes: AtomicUsize::new(0),
        })
    }
    pub fn signature(&self) -> [u8; 32] {
        self.signature
    }
    fn sum(&self, name: &str, data: &[u8]) -> [u8; 32] {
        Sha256::new()
            .chain_update(self.signature)
            .chain_update(name.as_bytes())
            .chain_update(data)
            .finalize()
            .into()
    }
    pub fn load(&self, name: &str) -> std::io::Result<Option<Vec<u8>>> {
        let mut file = match fs::File::open(self.dir.join(name)) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        let mut header = [0; 32];
        if file.metadata()?.len() < 32 {
            return Ok(None);
        }
        file.read_exact(&mut header)?;
        let mut data = Vec::new();
        file.read_to_end(&mut data)?;
        if self.sum(name, &data) != header {
            eprintln!("invalid checkpoint {name}, rebuilding");
            return Ok(None);
        }
        if name.starts_with("node-") {
            self.nodes.fetch_add(1, Relaxed);
        } else {
            self.reads.fetch_add(1, Relaxed);
        }
        Ok(Some(data))
    }
    pub fn save(&self, name: &str, data: &[u8]) -> std::io::Result<()> {
        let mut f = tempfile::Builder::new()
            .prefix(".nivora-tmp-")
            .tempfile_in(&self.dir)?;
        f.write_all(&self.sum(name, data))?;
        f.write_all(data)?;
        f.as_file().sync_all()?;
        f.persist(self.dir.join(name))?;
        Ok(())
    }
    pub fn finish(&self) {
        eprintln!(
            "recovered blocks={} nodes={}",
            self.reads.load(Relaxed),
            self.nodes.load(Relaxed)
        );
        if let Err(e) = self.cleanup() {
            eprintln!("checkpoint cleanup: {e}")
        }
    }
    fn cleanup(&self) -> std::io::Result<()> {
        for entry in fs::read_dir(&self.dir)? {
            let p = entry?.path();
            let file = p.file_name().unwrap().to_string_lossy();
            if ["node-", "block-"].iter().any(|prefix| {
                file.strip_prefix(prefix)
                    .is_some_and(|s| s.parse::<usize>().is_ok())
            }) || file == "pending.json"
            {
                fs::remove_file(p)?;
            }
        }
        fs::remove_file(self.dir.join("manifest.json"))?;
        fs::remove_dir(&self.dir)
    }
}
