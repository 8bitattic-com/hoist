//! Where code is, and what runtimes record about the code a game runs.

use std::collections::HashSet;
use std::fmt;
use std::hash::{BuildHasher, BuildHasherDefault, Hasher};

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

/// A runtime's trace: where each instruction its interpreter ran was.
pub type Trace = HashSet<Loc, LocHash>;

/// Hashes where code is, for the tables interpreters look in at every
/// instruction: much quicker than the default, which guards against keys
/// chosen to collide.
pub type LocHash = BuildHasherDefault<LocHasher>;

#[derive(Default)]
pub struct LocHasher(u64);

impl Hasher for LocHasher {
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.write_u32(b as u32);
        }
    }

    fn write_u16(&mut self, v: u16) {
        self.write_u32(v as u32);
    }

    fn write_u32(&mut self, v: u32) {
        self.0 = (self.0.rotate_left(16) ^ v as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    }

    fn finish(&self) -> u64 {
        // The table looks at the lowest bits, and the product's best are high.
        self.0 ^ self.0 >> 32
    }
}

/// A runtime's trace of instructions run, sorted, as [`crate::GameCore::misses`]
/// returns it.
pub fn sorted<S: BuildHasher>(trace: Option<&HashSet<Loc, S>>) -> Vec<Loc> {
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
}
