//! A sequential append tail, also visible to random reads before flush.
//! Dropping a writer deliberately discards uncommitted buffered bytes.
use super::*;

pub(super) struct Stream {
    pub file: File,
    tail: Vec<u8>,
    base: u64,
}

impl Stream {
    pub fn new(file: File, capacity: usize) -> Result<Self> {
        let base = file.metadata()?.len();
        Ok(Self {
            file,
            base,
            tail: Vec::with_capacity(capacity),
        })
    }
    pub fn capacity(&self) -> usize {
        self.tail.capacity()
    }
    pub fn len(&self) -> u64 {
        self.base + self.tail.len() as u64
    }
    pub fn reset(&mut self, end: u64) -> Result<()> {
        if self.file.metadata()?.len() != end {
            self.file.set_len(end)?;
        }
        self.tail.clear();
        self.base = end;
        Ok(())
    }
    fn flush(&mut self, written: &mut u64) -> Result<()> {
        if !self.tail.is_empty() {
            write_at(&mut self.file, self.base, &self.tail)?;
            self.base += self.tail.len() as u64;
            *written += self.tail.len() as u64;
            self.tail.clear();
        }
        Ok(())
    }
    pub fn sync(&mut self, written: &mut u64) -> Result<()> {
        self.flush(written)?;
        self.file.sync_all()?;
        Ok(())
    }
    pub fn append(&mut self, offset: u64, mut data: &[u8], written: &mut u64) -> Result<()> {
        if offset != self.len() {
            return Err(Error::Corrupt("nonsequential append"));
        }
        let cap = self.tail.capacity();
        while !data.is_empty() {
            if self.tail.is_empty() && data.len() >= cap {
                write_at(&mut self.file, self.base, data)?;
                *written += data.len() as u64;
                self.base += data.len() as u64;
                break;
            }
            let n = data.len().min(cap - self.tail.len());
            self.tail.extend_from_slice(&data[..n]);
            data = &data[n..];
            if self.tail.len() == cap {
                self.flush(written)?;
            }
        }
        Ok(())
    }
    pub fn read(&mut self, offset: u64, buf: &mut [u8]) -> Result<()> {
        let n = self.base.saturating_sub(offset).min(buf.len() as u64) as usize;
        if n > 0 {
            read_at(&mut self.file, offset, &mut buf[..n])?;
        }
        if n < buf.len() {
            let i = offset.saturating_sub(self.base) as usize;
            let tail = self
                .tail
                .get(i..)
                .and_then(|s| s.get(..buf.len() - n))
                .ok_or(Error::Corrupt("stream extent"))?;
            buf[n..].copy_from_slice(tail);
        }
        Ok(())
    }
}

#[test]
fn reads_straddle_a_flush_without_draining_the_tail() -> Result<()> {
    let mut s = Stream::new(scratch()?, 8)?;
    let mut written = 0;
    s.append(0, b"abcdef", &mut written)?;
    assert_eq!(written, 0);
    s.append(6, b"ghijk", &mut written)?;
    let mut bytes = [0; 7];
    s.read(4, &mut bytes)?;
    assert_eq!(&bytes, b"efghijk");
    assert_eq!(written, 8);
    s.sync(&mut written)?;
    assert_eq!(written, 11);
    Ok(())
}
