//! What can be left out of a CD's raw 2352-byte sectors and worked out
//! again: the sync pattern, the sector's position, and the error detection
//! (EDC) and correction (ECC) codes, as ECMA-130 and the CD-ROM XA
//! specification define them. A sector that isn't exactly what they give is
//! kept whole.

/// Bytes in a raw sector.
pub const SECTOR: usize = 2352;

const SYNC: [u8; 12] = [0, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 0];
/// Where a sector's own data starts, after the sync pattern, its position
/// (three bytes) and its mode.
const DATA: usize = 16;
/// Where the ECC starts, and its P part's size; the Q part follows.
const ECC: usize = 2076;
const P: usize = 172;

/// What is kept of a sector, by the number that says so in a chunk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Kind {
    /// All of it: CD audio, and anything else.
    Whole = 0,
    /// Mode 1: 2,048 bytes of data.
    Mode1 = 1,
    /// Mode 2, form 1: the subheader (four bytes, there twice) and 2,048
    /// bytes of data.
    Form1 = 2,
    /// Mode 2, form 2: the subheader and 2,324 bytes of data.
    Form2 = 3,
    /// As `Form2`, with no EDC, which is optional there.
    Form2NoEdc = 4,
}

impl Kind {
    const CODED: [Kind; 4] = [Kind::Mode1, Kind::Form1, Kind::Form2, Kind::Form2NoEdc];

    fn of(n: u8) -> Option<Kind> {
        [Kind::Whole]
            .into_iter()
            .chain(Kind::CODED)
            .find(|&k| k as u8 == n)
    }

    /// Bytes kept.
    const fn kept(self) -> usize {
        match self {
            Kind::Whole => SECTOR,
            Kind::Mode1 => 2048,
            Kind::Form1 => 4 + 2048,
            Kind::Form2 | Kind::Form2NoEdc => 4 + 2324,
        }
    }

    /// The bytes to keep of `sector`, if it is of this kind.
    fn keep(self, sector: &[u8; SECTOR]) -> &[u8] {
        match self {
            Kind::Whole => sector,
            Kind::Mode1 => &sector[DATA..DATA + self.kept()],
            // The subheader's second copy, and the data.
            _ => &sector[DATA + 4..DATA + 4 + self.kept()],
        }
    }

    /// Sector `n` of the disc, from what was kept of it.
    fn rebuild(self, kept: &[u8], n: u32) -> [u8; SECTOR] {
        let mut s = [0; SECTOR];
        if self == Kind::Whole {
            s.copy_from_slice(kept);
            return s;
        }
        s[..12].copy_from_slice(&SYNC);
        // The first sector is at two seconds.
        let at = n + 150;
        let bcd = |v: u32| ((v / 10) << 4 | (v % 10)) as u8;
        s[12..15].copy_from_slice(&[bcd(at / 4500), bcd(at / 75 % 60), bcd(at % 75)]);
        let put_edc = |s: &mut [u8; SECTOR], from: usize, to: usize| {
            let edc = edc(&s[from..to]);
            s[to..to + 4].copy_from_slice(&edc.to_le_bytes());
        };
        if self == Kind::Mode1 {
            s[15] = 1;
            s[DATA..DATA + 2048].copy_from_slice(kept);
            put_edc(&mut s, 0, DATA + 2048);
            ecc(&mut s);
            return s;
        }
        s[DATA..DATA + 4].copy_from_slice(&kept[..4]);
        s[DATA + 4..DATA + 4 + kept.len()].copy_from_slice(kept);
        match self {
            Kind::Form1 => {
                put_edc(&mut s, DATA, DATA + 8 + 2048);
                // Made as if the position and the mode were zeros.
                let head = std::mem::take(s[12..16].first_chunk_mut::<4>().expect("4 bytes"));
                ecc(&mut s);
                s[12..16].copy_from_slice(&head);
            }
            Kind::Form2 => put_edc(&mut s, DATA, DATA + 8 + 2324),
            _ => {}
        }
        s[15] = 2;
        s
    }
}

/// The remainder table of the EDC's polynomial.
const EDC: [u32; 256] = {
    let mut table = [0; 256];
    let mut i = 0;
    while i < 256 {
        let mut v = i as u32;
        let mut bit = 0;
        while bit < 8 {
            v = v >> 1 ^ if v & 1 != 0 { 0xD801_8001 } else { 0 };
            bit += 1;
        }
        table[i] = v;
        i += 1;
    }
    table
};

fn edc(bytes: &[u8]) -> u32 {
    bytes
        .iter()
        .fold(0, |v, &b| v >> 8 ^ EDC[(v as u8 ^ b) as usize])
}

/// Twice `v` in the ECC's field, GF(2^8) by x^8 + x^4 + x^3 + x^2 + 1.
const fn twice(v: u8) -> u8 {
    v << 1 ^ if v & 0x80 != 0 { 0x1D } else { 0 }
}

/// `THIRD[twice(v) ^ v]` is `v`.
const THIRD: [u8; 256] = {
    let mut table = [0; 256];
    let mut v = 0;
    while v < 256 {
        table[(twice(v as u8) ^ v as u8) as usize] = v as u8;
        v += 1;
    }
    table
};

/// Fill in a sector's ECC: two bytes for each of 86 columns (P), then two
/// for each of 52 diagonals (Q), which go over P too. They are taken over
/// 16-bit words, whose two bytes are apart.
fn ecc(s: &mut [u8; SECTOR]) {
    let mut part = |to: usize, lines: usize, len: usize, line_step: usize, step: usize| {
        let size = lines * len;
        for line in 0..lines {
            let mut at = (line >> 1) * line_step + (line & 1);
            // The sum, and the sum with each byte times two to the power
            // of how far it is from the end.
            let (mut sum, mut weighted) = (0u8, 0u8);
            for _ in 0..len {
                let b = s[12 + at];
                at = (at + step) % size;
                sum ^= b;
                weighted = twice(weighted) ^ b;
            }
            // The two after it that make both come to zero, them included.
            let first = THIRD[(twice(twice(weighted)) ^ sum) as usize];
            s[to + line] = first;
            s[to + lines + line] = first ^ sum;
        }
    };
    part(ECC, 86, 24, 2, 86);
    part(ECC + P, 52, 43, 86, 88);
}

/// The sectors from number `first` on, coded: each one's kind, then what is
/// kept of each.
pub fn code(sectors: &[u8], first: u32) -> Vec<u8> {
    let sectors = sectors.as_chunks::<SECTOR>().0;
    let mut out = vec![0; sectors.len()];
    for (i, sector) in sectors.iter().enumerate() {
        let n = first + i as u32;
        let kind = Kind::CODED
            .into_iter()
            .find(|k| k.rebuild(k.keep(sector), n) == *sector)
            .unwrap_or(Kind::Whole);
        out[i] = kind as u8;
        out.extend_from_slice(kind.keep(sector));
    }
    out
}

/// The `count` sectors from number `first` on that `coded` holds, or `None`
/// if it is damaged.
pub fn decode(coded: &[u8], first: u32, count: usize) -> Option<Vec<u8>> {
    let (kinds, mut rest) = coded.split_at_checked(count)?;
    let mut out = Vec::with_capacity(count * SECTOR);
    for (n, &kind) in (first..).zip(kinds) {
        let kind = Kind::of(kind)?;
        let (kept, after) = rest.split_at_checked(kind.kept())?;
        rest = after;
        out.extend_from_slice(&kind.rebuild(kept, n));
    }
    rest.is_empty().then_some(out)
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// A sector of `kind` with data made from `seed`.
    pub fn sector(kind: Kind, n: u32, seed: u32) -> [u8; SECTOR] {
        let mut x = seed.wrapping_mul(2_654_435_761) | 1;
        let kept: Vec<u8> = (0..kind.kept())
            .map(|_| {
                x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (x >> 24) as u8
            })
            .collect();
        kind.rebuild(&kept, n)
    }

    #[test]
    fn a_sectors_codes_are_the_standards() {
        // A codeword of the ECC gives zero for both of its sums, and the
        // remainder over data and its EDC is zero.
        let s = sector(Kind::Mode1, 4500 * 12 + 34 * 75 + 56 - 150, 7);
        assert_eq!(s[..16], [&SYNC[..], &[0x12, 0x34, 0x56, 1]].concat());
        assert_eq!(edc(&s[..2068]), 0);
        assert_eq!(s[2068..2076], [0; 8]);
        let zero = |line: &mut dyn Iterator<Item = u8>| {
            let sums = line.fold((0, 0), |(a, b), v| (a ^ v, twice(b) ^ v));
            assert_eq!(sums, (0, 0));
        };
        for column in 0..86 {
            zero(&mut (0..26).map(|row| s[12 + column + 86 * row]));
        }
        for diagonal in 0..52 {
            let at = |i: usize| (diagonal / 2 * 86 + diagonal % 2 + 88 * i) % 2236;
            let q = ECC + P + diagonal;
            zero(&mut (0..43).map(|i| s[12 + at(i)]).chain([s[q], s[q + 52]]));
        }
        // Mode 2's leave out the position, and the ECC the mode too.
        let mut s = sector(Kind::Form1, 1000, 7);
        assert_eq!(edc(&s[16..2076]), 0);
        assert_eq!(s[16..20], s[20..24]);
        s[12..16].fill(0);
        for column in 0..86 {
            zero(&mut (0..26).map(|row| s[12 + column + 86 * row]));
        }
        assert_eq!(edc(&sector(Kind::Form2, 0, 7)[16..]), 0);
    }

    #[test]
    fn sectors_come_back_exactly() {
        let mut sectors = Vec::new();
        let kinds = [
            Kind::Form1,
            Kind::Form2,
            Kind::Form2NoEdc,
            Kind::Mode1,
            Kind::Whole,
        ];
        for (i, kind) in (0..).zip(kinds) {
            sectors.extend_from_slice(&sector(kind, 700 + i, i));
        }
        // One bit wrong anywhere, or another sector's position: kept whole.
        for (i, at) in (5..).zip([0, 13, 15, 17, 100, 2073, 2351]) {
            let mut s = sector(Kind::Form1, 700 + i, i);
            s[at] ^= 1;
            sectors.extend_from_slice(&s);
        }
        sectors.extend_from_slice(&sector(Kind::Form1, 700, 1));
        let coded = code(&sectors, 700);
        assert_eq!(coded[..13], [2, 3, 4, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(decode(&coded, 700, 13), Some(sectors));
        // Damaged.
        assert_eq!(decode(&coded[..coded.len() - 1], 700, 13), None);
        assert_eq!(decode(&coded, 700, 12), None);
        assert_eq!(decode(&[9; 3000], 0, 1), None);
        assert_eq!(decode(&[], 0, 1), None);
    }
}
