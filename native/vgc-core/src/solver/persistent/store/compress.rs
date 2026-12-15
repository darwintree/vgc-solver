//! Independent LZ4-style sequences. Each token carries literal and
//! match lengths, extended by runs of 255. Bit 7 selects a two-byte distance.
//! A final literal-only token (possibly empty) terminates every stream.
use super::{Error, Result};

pub(super) const BLOCK: usize = 1 << 16;

fn extra(out: &mut Vec<u8>, len: usize, base: usize) {
    if len >= base {
        let n = len - base;
        out.resize(out.len() + n / 255, 255);
        out.push((n % 255) as u8);
    }
}

fn literals(out: &mut Vec<u8>, bytes: &[u8], matched: usize, long: bool) {
    out.push((((long as usize) << 7) | (bytes.len().min(7) << 4) | matched.min(15)) as u8);
    extra(out, bytes.len(), 7);
    out.extend_from_slice(bytes);
}

pub(super) fn encode(src: &[u8]) -> Vec<u8> {
    assert!(src.len() <= BLOCK);
    let mut table = vec![[u16::MAX; 4]; 1 << 13];
    let hash = |i: usize| {
        let word = u32::from_le_bytes(src[i..i + 4].try_into().unwrap());
        (word.wrapping_mul(0x9e37_79b1) >> 19) as usize
    };
    // Nearby offsets cost one byte less. Check several recent words
    // because the low bytes of offsets and IDs often follow four zeros.
    let best = |i: usize, bucket: [u16; 4]| {
        let mut best = (0, 0, 0);
        for p in bucket {
            let p = p as usize;
            if p >= i || src[p..p + 4] != src[i..i + 4] {
                continue;
            }
            let mut n = 4;
            while i + n < src.len() && src[p + n] == src[i + n] {
                n += 1;
            }
            let score = n - usize::from(i - p > 255);
            if score > best.0 {
                best = (score, n, i - p);
            }
            if n >= 64 {
                break;
            }
        }
        best
    };
    let mut out = Vec::with_capacity(src.len() + src.len() / 255 + 2);
    let (mut start, mut i) = (0, 0);
    while i + 4 <= src.len() {
        let (score, n, dist) = best(i, table[hash(i)]);
        let skip = n == 0
            || (n < 32 && i + 4 < src.len() && best(i + 1, table[hash(i + 1)]).0 > score + 1);
        let step = if skip { 1 } else { n };
        for p in i..(i + step).min(src.len() - 3) {
            let bucket = &mut table[hash(p)];
            bucket.rotate_right(1);
            bucket[0] = p as u16;
        }
        if !skip {
            literals(&mut out, &src[start..i], n - 4, dist > 255);
            out.push(dist as u8);
            if dist > 255 {
                out.push((dist >> 8) as u8);
            }
            extra(&mut out, n - 4, 15);
            start = i + n;
        }
        i += step;
    }
    literals(&mut out, &src[start..], 0, false);
    out
}

const BAD: Error = Error::Corrupt("compressed block");

fn length(input: &mut &[u8], short: u8, base: usize) -> Result<usize> {
    let mut n = short as usize;
    if n == base {
        loop {
            let (&next, rest) = input.split_first().ok_or(BAD)?;
            *input = rest;
            n += next as usize;
            if n > BLOCK {
                return Err(BAD);
            }
            if next < 255 {
                break;
            }
        }
    }
    Ok(n)
}

pub(super) fn decode(mut input: &[u8], size: usize) -> Result<Vec<u8>> {
    if size > BLOCK {
        return Err(BAD);
    }
    let mut out = Vec::with_capacity(size);
    loop {
        let (&token, rest) = input.split_first().ok_or(BAD)?;
        input = rest;
        let n = length(&mut input, (token >> 4) & 7, 7)?;
        if n > input.len() || n > size - out.len() {
            return Err(BAD);
        }
        out.extend_from_slice(&input[..n]);
        input = &input[n..];
        if input.is_empty() && token & 0x8f == 0 && out.len() == size {
            return Ok(out);
        }
        let distance = if token & 128 == 0 {
            let (&d, rest) = input.split_first().ok_or(BAD)?;
            input = rest;
            d as usize
        } else {
            let (pair, rest) = input.split_first_chunk::<2>().ok_or(BAD)?;
            input = rest;
            u16::from_le_bytes(*pair) as usize
        };
        let mut n = 4 + length(&mut input, token & 15, 15)?;
        if distance == 0 || distance > out.len() || n > size - out.len() {
            return Err(BAD);
        }
        // Doubling copies handle overlapping matches, even distance one.
        let start = out.len() - distance;
        while n != 0 {
            let copy = n.min(out.len() - start);
            out.extend_from_within(start..start + copy);
            n -= copy;
        }
    }
}

#[test]
fn round_trip_and_reject_invalid_lengths_offsets_and_truncation() {
    let mut x = 42u32;
    let random: Vec<_> = (0..BLOCK)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            x as u8
        })
        .collect();
    assert!(encode(&random).len() >= BLOCK);
    assert!(encode(&vec![0; BLOCK]).len() < 300);
    for src in [
        vec![],
        vec![42],
        vec![0; BLOCK],
        b"abcdef".repeat(8000),
        random,
    ] {
        let packed = encode(&src);
        assert_eq!(decode(&packed, src.len()).unwrap(), src);
        for cut in [0, packed.len() / 2, packed.len() - 1] {
            assert!(decode(&packed[..cut], src.len()).is_err());
        }
        assert!(decode(&packed, src.len() + 1).is_err());
    }
    for bad in [
        &[0xf0, 255][..],
        &[0, 0, 0, 0],
        &[0, 1, 0, 0],
        &[0x1f, 0, 1, 0, 255],
        &[0, 0],
    ] {
        assert!(decode(bad, 32).is_err());
    }
}
