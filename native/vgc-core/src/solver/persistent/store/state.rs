//! The high bit of the region tag marks an encoded payload. Raw records
//! remain readable and incompressible states never grow.
use super::*;

const PACKED: u8 = 0x80;

pub(super) fn encode(region: &Region) -> Result<Vec<u8>> {
    let src = &region.canonical;
    if src.len() > MAX_RECORD - 17 {
        return Err(Error::Invalid("state size"));
    }
    let tag = region.kind as u8;
    let mut data = vec![tag | PACKED];
    data.extend((src.len() as u32).to_le_bytes());
    // Each control byte describes 0..15 zeros followed by 0..15 literals.
    let mut i = 0;
    while i < src.len() {
        let start = i;
        while i < src.len() && i - start < 15 && src[i] == 0 {
            i += 1;
        }
        let mid = i;
        while i < src.len() && i - mid < 15 && src[i] != 0 {
            i += 1;
        }
        data.push((((mid - start) << 4) | (i - mid)) as u8);
        data.extend_from_slice(&src[mid..i]);
    }
    if data.len() > src.len() {
        data.clear();
        data.push(tag);
        data.extend_from_slice(src);
    }
    Ok(data)
}

pub(super) fn decode(data: &[u8]) -> Result<Region> {
    let (&tag, body) = data.split_first().ok_or(Error::Corrupt("empty state"))?;
    if tag & !PACKED != RegionKind::Exact as u8 {
        return Err(Error::Corrupt("region tag"));
    }
    if tag & PACKED == 0 {
        return Ok(Region::exact(body));
    }
    let mut d = Decoder(body);
    let len = d.u32()? as usize;
    if len > MAX_RECORD - 17 || len > d.0.len() * 15 {
        return Err(Error::Corrupt("state size"));
    }
    let mut out = Vec::with_capacity(len);
    let mut rest = d.0;
    while let Some((&byte, tail)) = rest.split_first() {
        let (zeros, literals) = ((byte >> 4) as usize, (byte & 15) as usize);
        if byte == 0 || literals > tail.len() || out.len() + zeros + literals > len {
            return Err(Error::Corrupt("state run"));
        }
        out.resize(out.len() + zeros, 0);
        out.extend_from_slice(&tail[..literals]);
        rest = &tail[literals..];
    }
    if out.len() != len {
        return Err(Error::Corrupt("short state"));
    }
    Ok(Region::exact(out))
}

#[test]
fn sparse_states_round_trip_and_incompressible_states_stay_raw() -> Result<()> {
    let mut bytes = vec![0; 836];
    for chunk in bytes.chunks_exact_mut(46) {
        chunk[4..14].fill(17);
    }
    let sparse = Region::exact(bytes);
    let packed = encode(&sparse)?;
    assert!(packed.len() * 3 < sparse.canonical.len());
    assert_eq!(decode(&packed)?, sparse);
    assert!(decode(&packed[..packed.len() - 1]).is_err());
    for bytes in [vec![], vec![3; 836], vec![0; 4097], (0..=255).collect()] {
        let region = Region::exact(bytes);
        let data = encode(&region)?;
        assert!(data.len() <= region.canonical.len() + 1);
        assert_eq!(decode(&data)?, region);
    }
    Ok(())
}
