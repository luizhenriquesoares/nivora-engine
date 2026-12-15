//! Seekable output counter for benchmarks only. Never creates a COPC file.
use std::io::{self, Seek, SeekFrom, Write};
#[derive(Default)]
pub struct Counter {
    pos: u64,
    pub len: u64,
}
impl Write for Counter {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        std::hint::black_box(b);
        self.pos = self
            .pos
            .checked_add(b.len() as u64)
            .ok_or(io::ErrorKind::InvalidInput)?;
        self.len = self.len.max(self.pos);
        Ok(b.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
impl Seek for Counter {
    fn seek(&mut self, s: SeekFrom) -> io::Result<u64> {
        self.pos = match s {
            SeekFrom::Start(n) => Some(n),
            SeekFrom::Current(n) => self.pos.checked_add_signed(n),
            SeekFrom::End(n) => self.len.checked_add_signed(n),
        }
        .ok_or(io::ErrorKind::InvalidInput)?;
        Ok(self.pos)
    }
}

#[test]
fn rewrites_do_not_inflate_output_size() -> io::Result<()> {
    let mut counter = Counter::default();
    counter.write_all(&[0; 375])?;
    counter.seek(SeekFrom::Start(1 << 33))?;
    counter.write_all(&[0; 32])?;
    counter.rewind()?;
    counter.write_all(&[0; 375])?;
    assert_eq!(counter.len, (1 << 33) + 32);
    assert!(counter.seek(SeekFrom::Current(-376)).is_err());
    Ok(())
}
