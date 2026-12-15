//! Sparse certificates may refer to more successors than fit in a single
//! frame. Stage complete blocks in scratch space until publication wins.
//! Smaller proofs and all v1 dense proofs keep their dependencies inline.
use super::{
    codec::*,
    store::{scratch, Store},
    *,
};
use std::{
    fs::File,
    io::{Read, Seek, Write},
};

const BLOCK: usize = 8192;
const EVIDENCE: u32 = 9;

#[derive(Default)]
pub(super) struct Dependencies {
    buffer: Encoder,
    spill: Option<File>,
    bytes: u64,
}

impl Dependencies {
    pub fn push(&mut self, id: ProofId) -> Result<()> {
        if self.buffer.0.len() == BLOCK {
            if self.spill.is_none() {
                self.spill = Some(scratch()?);
            }
            self.spill.as_mut().unwrap().write_all(&self.buffer.0)?;
            self.buffer.0.clear();
        }
        self.buffer.u64(id.0);
        self.bytes += 8;
        Ok(())
    }

    pub fn publish(self, store: &mut Store, e: &mut Encoder) -> Result<()> {
        e.u64(self.bytes);
        if let Some(mut file) = self.spill {
            file.rewind()?;
            let mut block = [0; BLOCK];
            for _ in 0..(self.bytes - 1) / BLOCK as u64 {
                file.read_exact(&mut block)?;
                e.reference(store.append(EVIDENCE, &block)?);
            }
        }
        e.0.extend(self.buffer.0);
        Ok(())
    }
}

pub(super) struct Reader<'a> {
    data: Decoder<'a>,
    remaining: u64,
    block: Box<[u8]>,
    pos: usize,
    sparse: bool,
}

impl<'a> Reader<'a> {
    pub fn new(mut data: Decoder<'a>, sparse: bool) -> Result<Self> {
        let bytes = if sparse {
            data.u64()?
        } else {
            data.0.len() as u64
        };
        if !bytes.is_multiple_of(8) {
            return Err(Error::Corrupt("proof references"));
        }
        Ok(Self {
            data,
            remaining: bytes,
            block: Box::default(),
            pos: 0,
            sparse,
        })
    }

    pub fn next(&mut self, store: &mut Store) -> Result<ProofId> {
        if self.remaining == 0 {
            return Err(Error::Corrupt("short dependency list"));
        }
        if self.sparse && self.pos == self.block.len() && self.remaining > BLOCK as u64 {
            let r = self.data.reference()?;
            if r.len as usize != BLOCK + 16 {
                return Err(Error::Corrupt("evidence block size"));
            }
            self.block = store.payload(EVIDENCE, r)?;
            self.pos = 0;
        }
        self.remaining -= 8;
        if self.pos < self.block.len() {
            let id = Decoder(&self.block[self.pos..]).u64()?;
            self.pos += 8;
            Ok(ProofId(id))
        } else {
            Ok(ProofId(self.data.u64()?))
        }
    }

    pub fn end(self) -> Result<()> {
        if self.remaining != 0 || self.pos != self.block.len() {
            return Err(Error::Corrupt("extra dependencies"));
        }
        self.data.end()
    }
}
