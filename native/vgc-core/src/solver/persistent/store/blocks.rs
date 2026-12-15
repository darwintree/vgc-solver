//! Record references address logical bytes. Only completed blocks enter
//! the segment and its fixed-width index. The manifest selects one of
//! three tail slots: current, predecessor (undo), and writable staging.
use super::{
    compress::{self, BLOCK},
    *,
};
use std::sync::Arc;

const SIZE: u64 = BLOCK as u64;
const ENTRY: u64 = 16;
const HEADER: usize = 32; // Includes trailing CRC of header and payload.
const TAG: u32 = 0x314b4c42;

pub(super) struct Segment {
    data: Stream,
    blocks: Option<Box<Blocks>>,
}

struct Blocks {
    index: File,
    count: u64,
    cache: Lru<u64, Arc<Vec<u8>>>,
    window: usize,
    slots: [File; 3],
    sizes: [u64; 3],
    // Normally the whole tail is resident. Below the two-tail budget,
    // keep only its suffix resident and spill the prefix to staging.
    tail: Vec<u8>,
    prefix: usize,
    source: usize,
    staging: usize,
}

fn tail_len(n: u64) -> u64 {
    if n == 0 {
        0
    } else {
        n + 4
    }
}

fn frame(number: u64, bytes: &[u8]) -> Vec<u8> {
    let packed = compress::encode(bytes);
    let raw = packed.len() >= bytes.len();
    let payload = if raw { bytes } else { &packed };
    let mut e = Encoder::frame(TAG);
    e.0.reserve_exact(payload.len() + HEADER - 8);
    e.u64(number);
    e.u32(bytes.len() as u32);
    e.u32(payload.len() as u32);
    e.u32(raw as u32);
    e.0.extend_from_slice(payload);
    e.finish()
}

fn unpack(number: u64, bytes: &[u8]) -> Result<Vec<u8>> {
    let mut d = Decoder::checked(bytes)?;
    if d.tag()? != TAG || d.u64()? != number || d.u32()? as usize != BLOCK {
        return Err(Error::Corrupt("block identity"));
    }
    let n = d.u32()? as usize;
    let raw = d.u32()?;
    if n != d.0.len() {
        return Err(Error::Corrupt("block length"));
    }
    match raw {
        0 if n < BLOCK => compress::decode(d.0, BLOCK),
        1 if n == BLOCK => Ok(d.0.to_vec()),
        _ => Err(Error::Corrupt("block encoding")),
    }
}

impl Blocks {
    fn entry(&mut self, i: u64) -> Result<(u64, usize)> {
        let mut bytes = [0; ENTRY as usize];
        read_at(&mut self.index, i * ENTRY, &mut bytes)?;
        let mut d = Decoder::checked(&bytes)?;
        let at = d.u64()?;
        let n = d.u32()? as usize;
        if !(HEADER..=HEADER + BLOCK).contains(&n) || at.checked_add(n as u64).is_none() {
            return Err(Error::Corrupt("block extent"));
        }
        Ok((at, n))
    }

    fn end(&mut self, count: u64) -> Result<u64> {
        if count == 0 {
            return Ok(0);
        }
        let (at, n) = self.entry(count - 1)?;
        Ok(at + n as u64)
    }

    fn read_block(
        &mut self,
        data: &mut Stream,
        i: u64,
        start: usize,
        dst: &mut [u8],
    ) -> Result<()> {
        // A tiny verifier cannot retain even one complete block. Keep
        // a small aligned window for adjacent proof and record reads.
        let base = start / self.window * self.window;
        let key = i * SIZE + base as u64;
        let within = start + dst.len() <= base + self.window;
        if within {
            if let Some(hit) = self.cache.get(key) {
                dst.copy_from_slice(&hit[start - base..start - base + dst.len()]);
                return Ok(());
            }
        }
        let (at, n) = self.entry(i)?;
        let mut buf = vec![0; n];
        data.read(at, &mut buf)?;
        let bytes = unpack(i, &buf)?;
        dst.copy_from_slice(&bytes[start..start + dst.len()]);
        if within {
            let cached = if self.window == BLOCK {
                bytes
            } else {
                bytes[base..base + self.window].to_vec()
            };
            self.cache.insert(key, Arc::new(cached), self.window + 48);
        }
        Ok(())
    }

    fn read_tail(&mut self, at: usize, dst: &mut [u8]) -> Result<()> {
        let n = self.prefix.saturating_sub(at).min(dst.len());
        if n > 0 {
            read_at(&mut self.slots[self.source], at as u64, &mut dst[..n])?;
        }
        if n < dst.len() {
            let start = at + n - self.prefix;
            let bytes = self
                .tail
                .get(start..start + dst.len() - n)
                .ok_or(Error::Corrupt("tail extent"))?;
            dst[n..].copy_from_slice(bytes);
        }
        Ok(())
    }

    fn collect_tail(&mut self) -> Result<Vec<u8>> {
        let mut bytes = vec![0; self.prefix + self.tail.len()];
        self.read_tail(0, &mut bytes)?;
        Ok(bytes)
    }

    fn install(&mut self, slot: usize, bytes: &[u8]) {
        self.source = slot;
        self.staging = (slot + 1) % 3;
        self.prefix = bytes.len().saturating_sub(self.tail.capacity());
        self.tail.clear();
        self.tail.extend_from_slice(&bytes[self.prefix..]);
    }

    fn spill(&mut self, written: &mut u64) -> Result<()> {
        // Copy a committed prefix once before extending it in a new slot.
        let mut offset = self.prefix;
        let copy;
        let bytes = if self.source != self.staging && offset != 0 {
            copy = self.collect_tail()?;
            offset = 0;
            &copy
        } else {
            &self.tail
        };
        write_at(&mut self.slots[self.staging], offset as u64, bytes)?;
        *written += bytes.len() as u64;
        self.source = self.staging;
        self.prefix += self.tail.len();
        self.tail.clear();
        self.sizes[self.source] = self.sizes[self.source].max(self.prefix as u64);
        Ok(())
    }

    fn append(&mut self, data: &mut Stream, mut src: &[u8], written: &mut u64) -> Result<()> {
        while !src.is_empty() {
            let space = (BLOCK - self.prefix).min(self.tail.capacity()) - self.tail.len();
            let n = space.min(src.len());
            self.tail.extend_from_slice(&src[..n]);
            src = &src[n..];
            if self.prefix + self.tail.len() == BLOCK {
                let encoded = if self.prefix == 0 {
                    frame(self.count, &self.tail)
                } else {
                    frame(self.count, &self.collect_tail()?)
                };
                let mut entry = Encoder::default();
                entry.u64(data.len());
                entry.u32(encoded.len() as u32);
                data.append(data.len(), &encoded, written)?;
                write_at(&mut self.index, self.count * ENTRY, &entry.finish())?;
                *written += ENTRY;
                self.count += 1;
                self.prefix = 0;
                self.tail.clear();
            } else if self.tail.len() == self.tail.capacity() {
                self.spill(written)?;
            }
        }
        Ok(())
    }
}

impl Segment {
    pub fn new(file: File, capacity: usize) -> Result<Self> {
        Ok(Self {
            data: Stream::new(file, capacity)?,
            blocks: None,
        })
    }

    pub fn enable(
        &mut self,
        path: &Path,
        name: &str,
        read_only: bool,
        tail: usize,
        cache: usize,
    ) -> Result<()> {
        let open = |suffix: &str| {
            File::options()
                .read(true)
                .write(!read_only)
                .create(!read_only)
                .truncate(false)
                .open(path.join(format!("{name}.{suffix}")))
        };
        let slots = [open("tail.0")?, open("tail.1")?, open("tail.2")?];
        let mut sizes = [0; 3];
        for (size, file) in sizes.iter_mut().zip(&slots) {
            *size = file.metadata()?.len();
        }
        let window = if cache > BLOCK + 256 { BLOCK } else { 2048 };
        self.blocks = Some(Box::new(Blocks {
            index: open("blocks")?,
            slots,
            sizes,
            count: 0,
            source: 0,
            staging: 1,
            window,
            cache: Lru::new(cache, window + 48),
            tail: Vec::with_capacity(tail),
            prefix: 0,
        }));
        Ok(())
    }

    pub fn fits(&mut self, end: u64, slot: Option<usize>) -> Result<bool> {
        let Some(slot) = slot else {
            return Ok(self.blocks.is_none() && end <= self.data.len());
        };
        let b = self
            .blocks
            .as_mut()
            .ok_or(Error::Corrupt("segment format"))?;
        let count = end / SIZE;
        let n = end % SIZE;
        Ok(b.index.metadata()?.len() >= count * ENTRY
            && b.end(count)? <= self.data.len()
            && b.sizes[slot] >= tail_len(n))
    }

    pub fn mount(&mut self, end: u64, slot: Option<usize>, read_only: bool) -> Result<()> {
        let mut physical = end;
        if let Some(slot) = slot {
            let b = self
                .blocks
                .as_mut()
                .ok_or(Error::Corrupt("segment format"))?;
            b.count = end / SIZE;
            physical = b.end(b.count)?;
            let len = tail_len(end % SIZE);
            let mut bytes = vec![0; len as usize];
            if !bytes.is_empty() {
                read_at(&mut b.slots[slot], 0, &mut bytes)?;
                Decoder::checked(&bytes)?;
                bytes.truncate(bytes.len() - 4);
            }
            b.install(slot, &bytes);
            if !read_only && b.sizes[slot] != len {
                b.slots[slot].set_len(len)?;
                b.sizes[slot] = len;
            }
            if !read_only && b.index.metadata()?.len() != b.count * ENTRY {
                b.index.set_len(b.count * ENTRY)?;
            }
        }
        if !read_only {
            self.data.reset(physical)?;
        }
        Ok(())
    }

    pub fn sync(&mut self, slot: Option<usize>, written: &mut u64) -> Result<()> {
        self.data.sync(written)?;
        if let Some(b) = &mut self.blocks {
            b.index.sync_all()?;
            if let Some(slot) = slot {
                let bytes = b.collect_tail()?;
                let f = &mut b.slots[slot];
                let len = if bytes.is_empty() {
                    0
                } else {
                    write_at(f, 0, &bytes)?;
                    write_at(f, bytes.len() as u64, &crc(&bytes).to_le_bytes())?;
                    bytes.len() as u64 + 4
                };
                f.set_len(len)?;
                *written += len;
                b.sizes[slot] = len;
                f.sync_all()?;
                b.install(slot, &bytes);
            }
        }
        Ok(())
    }

    pub fn append(&mut self, offset: u64, bytes: &[u8], written: &mut u64) -> Result<()> {
        let Some(b) = &mut self.blocks else {
            return self.data.append(offset, bytes, written);
        };
        if offset != b.count * SIZE + (b.prefix + b.tail.len()) as u64 {
            return Err(Error::Corrupt("logical append"));
        }
        b.append(&mut self.data, bytes, written)
    }

    pub fn read(&mut self, mut offset: u64, mut dst: &mut [u8]) -> Result<()> {
        let Some(b) = &mut self.blocks else {
            return self.data.read(offset, dst);
        };
        while !dst.is_empty() {
            let i = offset / SIZE;
            let start = (offset % SIZE) as usize;
            if i == b.count {
                return b.read_tail(start, dst);
            }
            if i > b.count {
                return Err(Error::Corrupt("block number"));
            }
            let n = dst.len().min(BLOCK - start);
            b.read_block(&mut self.data, i, start, &mut dst[..n])?;
            offset += n as u64;
            dst = &mut dst[n..];
        }
        Ok(())
    }

    pub fn disk_bytes(&self, dirty: bool) -> u64 {
        self.data.len()
            + self.blocks.as_ref().map_or(0, |b| {
                let mut sizes = b.sizes;
                if dirty {
                    // Account for staging growth once, including its CRC.
                    // A reused slot can already be larger than the new tail.
                    let size = tail_len((b.prefix + b.tail.len()) as u64);
                    sizes[b.staging] = sizes[b.staging].max(size);
                }
                b.count * ENTRY + sizes.iter().sum::<u64>()
            })
    }

    pub fn memory(&self) -> usize {
        self.blocks
            .as_ref()
            .map_or(0, |b| b.tail.capacity() + b.cache.used)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raw_fallback_and_checksums_bind_the_logical_block() {
        let mut x = 127u32;
        let data: Vec<_> = (0..BLOCK)
            .map(|_| {
                x = x.wrapping_mul(1664525).wrapping_add(1013904223);
                (x >> 24) as u8
            })
            .collect();
        for (bytes, raw) in [(data, true), (vec![0; BLOCK], false)] {
            let encoded = frame(7, &bytes);
            assert_eq!(encoded.len() == BLOCK + HEADER, raw);
            assert_eq!(unpack(7, &encoded).unwrap(), bytes);
            assert!(unpack(8, &encoded).is_err());
            assert!(unpack(7, &encoded[..encoded.len() - 1]).is_err());
            for at in [4, 16, 24, 30, encoded.len() - 1] {
                let mut broken = encoded.clone();
                broken[at] ^= 1;
                assert!(matches!(unpack(7, &broken), Err(Error::Corrupt("CRC"))));
            }
        }
    }

    #[test]
    fn adjacent_reads_share_a_single_decoded_block() -> Result<()> {
        let path = std::env::temp_dir().join(format!("vgc-block-cache-{}", std::process::id()));
        fs::create_dir(&path)?;
        let mut segment = Segment::new(scratch()?, 1024)?;
        segment.enable(&path, "sample", false, BLOCK, BLOCK * 2)?;
        let mut written = 0;
        segment.append(0, &vec![31; 2 * BLOCK + 73], &mut written)?;
        let mut bytes = [0; 32];
        for offset in 0..100 {
            segment.read(offset, &mut bytes)?;
            assert_eq!(bytes, [31; 32]);
        }
        assert_eq!(segment.blocks.as_ref().unwrap().cache.misses, 1);
        for at in [SIZE - 5, 2 * SIZE - 5] {
            segment.read(at, &mut bytes)?;
            assert_eq!(bytes, [31; 32]);
        }
        assert_eq!(segment.blocks.as_ref().unwrap().cache.misses, 2);
        drop(segment);
        fs::remove_dir_all(&path)?;
        Ok(())
    }
}
