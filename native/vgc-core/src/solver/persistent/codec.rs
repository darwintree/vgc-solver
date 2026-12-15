//! Format v1. Integers are little endian. Frames include the header in
//! their CRC. No Rust layout, native pointer width or padding is serialized.
use super::{Error, Interval, RecordRef, Result, Score};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};

pub(super) const MAX_RECORD: usize = 16 << 20;
pub(super) const PAGE: usize = 128;

const fn crc_table() -> [u32; 256] {
    let mut table = [0; 256];
    let mut i = 0;
    while i < 256 {
        let mut c = i as u32;
        let mut k = 0;
        while k < 8 {
            c = (c >> 1) ^ ((c & 1).wrapping_neg() & 0xedb88320);
            k += 1;
        }
        table[i] = c;
        i += 1;
    }
    table
}

pub(super) fn crc(bytes: &[u8]) -> u32 {
    const TABLE: [u32; 256] = crc_table();
    !bytes
        .iter()
        .fold(!0u32, |c, &b| (c >> 8) ^ TABLE[((c as u8) ^ b) as usize])
}

#[derive(Default)]
pub(super) struct Encoder(pub Vec<u8>);
impl Encoder {
    pub fn frame(tag: u32) -> Self {
        let mut e = Self(b"VPG\x01".to_vec());
        e.u32(tag);
        e
    }

    pub fn u32(&mut self, v: u32) {
        self.0.extend(v.to_le_bytes());
    }
    pub fn u64(&mut self, v: u64) {
        self.0.extend(v.to_le_bytes());
    }
    pub fn count(&mut self, n: usize) -> Result<()> {
        self.u32(n.try_into().map_err(|_| Error::Invalid("count"))?);
        Ok(())
    }
    pub fn bounds(&mut self, b: Interval) {
        self.u64(b.lower.ticks());
        self.u64(b.upper.ticks());
    }
    pub fn reference(&mut self, r: RecordRef) {
        self.u32(r.segment);
        self.u64(r.offset);
        self.u32(r.len);
    }
    pub fn finish(mut self) -> Vec<u8> {
        self.u32(crc(&self.0));
        self.0
    }
    pub fn page(mut self) -> Vec<u8> {
        assert!(self.0.len() <= PAGE - 4);
        self.0.resize(PAGE - 4, 0);
        self.finish()
    }
}

pub(super) struct Decoder<'a>(pub &'a [u8]);
impl<'a> Decoder<'a> {
    pub fn checked(bytes: &'a [u8]) -> Result<Self> {
        let (data, sum) = bytes.split_at(
            bytes
                .len()
                .checked_sub(4)
                .ok_or(Error::Corrupt("short CRC"))?,
        );
        if crc(data).to_le_bytes() != sum {
            return Err(Error::Corrupt("CRC"));
        }
        Ok(Self(data))
    }
    pub fn tag(&mut self) -> Result<u32> {
        if &self.take::<4>()? != b"VPG\x01" {
            return Err(Error::Corrupt("version"));
        }
        self.u32()
    }
    pub fn bytes(&mut self) -> Result<&'a [u8]> {
        let len = self.count(1)?;
        let (head, tail) = self.0.split_at(len);
        self.0 = tail;
        Ok(head)
    }
    pub fn end(self) -> Result<()> {
        if !self.0.is_empty() {
            return Err(Error::Corrupt("trailing bytes"));
        }
        Ok(())
    }
    fn take<const N: usize>(&mut self) -> Result<[u8; N]> {
        let (v, rest) = self
            .0
            .split_first_chunk()
            .ok_or(Error::Corrupt("short record"))?;
        self.0 = rest;
        Ok(*v)
    }
    pub fn u8(&mut self) -> Result<u8> {
        Ok(self.take::<1>()?[0])
    }
    pub fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(self.take()?))
    }
    pub fn u64(&mut self) -> Result<u64> {
        Ok(u64::from_le_bytes(self.take()?))
    }
    pub fn count(&mut self, width: usize) -> Result<usize> {
        let n = self.u32()? as usize;
        if n > self.0.len() / width {
            return Err(Error::Corrupt("count"));
        }
        Ok(n)
    }
    pub fn score(&mut self) -> Result<Score> {
        Score::new(self.u64()?)
    }
    pub fn bounds(&mut self) -> Result<Interval> {
        Interval::new(self.score()?, self.score()?)
    }
    pub fn reference(&mut self) -> Result<RecordRef> {
        Ok(RecordRef {
            segment: self.u32()?,
            offset: self.u64()?,
            len: self.u32()?,
        })
    }
}

pub(super) fn read_at(file: &mut File, at: u64, buf: &mut [u8]) -> Result<()> {
    file.seek(SeekFrom::Start(at))?;
    file.read_exact(buf)?;
    Ok(())
}

pub(super) fn write_at(file: &mut File, at: u64, data: &[u8]) -> Result<()> {
    file.seek(SeekFrom::Start(at))?;
    file.write_all(data)?;
    Ok(())
}
