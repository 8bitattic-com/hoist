//! Where code is, and what runtimes record about the code a game runs.

use std::collections::HashSet;
use std::fmt;

/// The space (bank) of code that runs from RAM, in traces, misses and labels.
pub const RAM_SPACE: u16 = 0xFFFF;

/// A code location: an address within a memory space (a ROM bank, or
/// [`RAM_SPACE`]; a console whose addresses include the bank uses the space
/// for what else tells code apart). Written `space:address` in hex, as in
/// labels and misses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Loc {
    pub space: u16,
    pub addr: u32,
}

impl Loc {
    /// Read `space:address` in hex.
    pub fn parse(s: &str) -> Option<Loc> {
        let (space, addr) = s.split_once(':')?;
        Some(Loc {
            space: u16::from_str_radix(space, 16).ok()?,
            addr: u32::from_str_radix(addr, 16).ok()?,
        })
    }
}

impl fmt::Display for Loc {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Four digits, or six for an address with a bank.
        let width = if self.addr > 0xFFFF { 6 } else { 4 };
        write!(f, "{:02x}:{:0width$x}", self.space, self.addr)
    }
}

/// 16-bit values a game read from ROM as data, as `(where, value)`: pairs
/// of consecutive bytes read in a row. Builds look for jump tables in them.
#[derive(Default)]
pub struct RomReads {
    last: Option<(Loc, u8)>,
    pub pairs: HashSet<(Loc, u16)>,
}

impl RomReads {
    /// The game read `v` at `at`.
    pub fn note(&mut self, at: Loc, v: u8) {
        if let Some((prev, lo)) = self.last
            && prev.space == at.space
            && prev.addr + 1 == at.addr
        {
            self.pairs.insert((prev, u16::from_le_bytes([lo, v])));
        }
        self.last = Some((at, v));
    }
}

/// A runtime's trace of instructions run, sorted, as [`crate::GameCore::misses`]
/// returns it.
pub fn sorted(trace: Option<&HashSet<Loc>>) -> Vec<Loc> {
    let mut v: Vec<Loc> = trace.into_iter().flatten().copied().collect();
    v.sort_unstable();
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_and_reads_locations() {
        let at = Loc {
            space: 0x1f,
            addr: 0x44ce,
        };
        assert_eq!(at.to_string(), "1f:44ce");
        assert_eq!(Loc::parse("1f:44ce"), Some(at));
        assert_eq!(Loc::parse("zz:1"), None);
        let banked = Loc {
            space: 3,
            addr: 0x01_98d0,
        };
        assert_eq!(banked.to_string(), "03:0198d0");
        assert_eq!(Loc::parse("03:0198d0"), Some(banked));
    }

    #[test]
    fn pairs_consecutive_reads() {
        let mut r = RomReads::default();
        let at = |addr| Loc { space: 3, addr };
        r.note(at(0x4000), 0x34);
        r.note(at(0x4001), 0x12);
        r.note(at(0x5000), 0xFF);
        assert_eq!(r.pairs, HashSet::from([(at(0x4000), 0x1234)]));
    }
}
