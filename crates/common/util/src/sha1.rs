//! SHA-1 (FIPS 180-4), for naming ROM images. Not for security.

/// The SHA-1 digest of `data`, as lowercase hex.
pub fn hex_digest(data: &[u8]) -> String {
    digest(data).iter().map(|b| format!("{b:02x}")).collect()
}

/// The SHA-1 digest of `data`.
pub fn digest(data: &[u8]) -> [u8; 20] {
    digest_parts([data])
}

/// The SHA-1 digest of `parts`, end to end.
pub fn digest_parts<'a>(parts: impl IntoIterator<Item = &'a [u8]>) -> [u8; 20] {
    let mut h: [u32; 5] = [
        0x6745_2301,
        0xEFCD_AB89,
        0x98BA_DCFE,
        0x1032_5476,
        0xC3D2_E1F0,
    ];
    // The bytes of a block not yet whole, and how many there have been.
    let mut last = [0u8; 128];
    let (mut held, mut total) = (0, 0u64);
    for mut part in parts {
        total += part.len() as u64;
        if held > 0 {
            let n = part.len().min(64 - held);
            last[held..held + n].copy_from_slice(&part[..n]);
            (held, part) = (held + n, &part[n..]);
            if held < 64 {
                continue;
            }
            compress(&mut h, last.first_chunk().expect("64 bytes"));
        }
        let (blocks, tail) = part.as_chunks::<64>();
        for block in blocks {
            compress(&mut h, block);
        }
        last[..tail.len()].copy_from_slice(tail);
        held = tail.len();
    }
    // The tail, a 1 bit, zeros, and the length in bits: one or two blocks.
    last[held..].fill(0);
    last[held] = 0x80;
    let len = if held < 56 { 64 } else { 128 };
    last[len - 8..len].copy_from_slice(&total.wrapping_mul(8).to_be_bytes());
    for block in last[..len].as_chunks::<64>().0 {
        compress(&mut h, block);
    }
    let mut out = [0u8; 20];
    for (o, v) in out.as_chunks_mut::<4>().0.iter_mut().zip(h) {
        *o = v.to_be_bytes();
    }
    out
}

fn compress(h: &mut [u32; 5], block: &[u8; 64]) {
    let mut w = [0u32; 80];
    for (w, b) in w.iter_mut().zip(block.as_chunks::<4>().0) {
        *w = u32::from_be_bytes(*b);
    }
    for t in 16..80 {
        w[t] = (w[t - 3] ^ w[t - 8] ^ w[t - 14] ^ w[t - 16]).rotate_left(1);
    }
    let [mut a, mut b, mut c, mut d, mut e] = *h;
    for (t, &wt) in w.iter().enumerate() {
        let (f, k) = match t {
            0..=19 => ((b & c) | (!b & d), 0x5A82_7999),
            20..=39 => (b ^ c ^ d, 0x6ED9_EBA1),
            40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDC),
            _ => (b ^ c ^ d, 0xCA62_C1D6),
        };
        let temp = a
            .rotate_left(5)
            .wrapping_add(f)
            .wrapping_add(e)
            .wrapping_add(k)
            .wrapping_add(wt);
        e = d;
        d = c;
        c = b.rotate_left(30);
        b = a;
        a = temp;
    }
    for (h, v) in h.iter_mut().zip([a, b, c, d, e]) {
        *h = h.wrapping_add(v);
    }
}

#[cfg(test)]
mod tests {
    use super::{digest, digest_parts, hex_digest};

    #[test]
    fn known_digests() {
        assert_eq!(hex_digest(b""), "da39a3ee5e6b4b0d3255bfef95601890afd80709");
        assert_eq!(
            hex_digest(b"abc"),
            "a9993e364706816aba3e25717850c26c9cd0d89d"
        );
        // 56 bytes: the length no longer fits in the tail's block.
        assert_eq!(
            hex_digest(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "84983e441c3bd26ebaae4aa1f95129e5e54670f1"
        );
        assert_eq!(
            hex_digest(&vec![b'a'; 1_000_000]),
            "34aa973cd4c4daa4f61eeb2bdbad27316534016f"
        );
    }

    #[test]
    fn parts_are_the_same_as_the_whole() {
        let data: Vec<u8> = (0..700u32).map(|i| (i * 7) as u8).collect();
        for size in [1, 3, 63, 64, 65, 200, 700] {
            assert_eq!(digest_parts(data.chunks(size)), digest(&data), "{size}");
        }
        assert_eq!(digest_parts([]), digest(b""));
        assert_eq!(digest_parts([&data[..], &[], &[]]), digest(&data));
    }
}
