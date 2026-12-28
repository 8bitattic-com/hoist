//! Code in RAM as it is compiled on the consoles with little of it: a
//! [`Routine`] at a time. A routine runs only where RAM holds its bytes. The
//! dispatcher compares them each time it enters one, so a write from anywhere
//! else (other code, DMA, a bank switch) needs no watching for. While it runs,
//! the routine's own stores look whether they hit it ([`Routine::has`]), and
//! go back to the dispatcher if so.

/// The bytes a routine was compiled from.
pub struct Routine {
    /// Where it starts, as the CPU runs it.
    pub addr: u32,
    pub bytes: &'static [u8],
    /// `0xFF` for each byte that has to be there, and 0 for those the code
    /// reads as it runs, such as operands it patches.
    pub checked: &'static [u8],
}

impl Routine {
    /// Whether `ram`, the memory the routine is in, holds it.
    #[inline]
    pub fn is_in(&self, ram: &[u8]) -> bool {
        // All bytes of a block at once, with SIMD.
        const BLOCK: usize = 64;
        ram.len() == self.bytes.len()
            && ram
                .chunks(BLOCK)
                .zip(self.bytes.chunks(BLOCK))
                .zip(self.checked.chunks(BLOCK))
                .all(|((ram, bytes), checked)| {
                    let differ = ram.iter().zip(bytes).zip(checked);
                    differ.fold(0, |d, ((a, b), c)| d | (a ^ b) & c) == 0
                })
    }

    /// As [`Routine::is_in`], for memory not all in one piece: `peek` reads
    /// the CPU's addresses.
    #[inline(never)]
    pub fn is_at(&self, peek: impl Fn(u32) -> u8) -> bool {
        (self.addr..)
            .zip(self.bytes.iter().zip(self.checked))
            .all(|(a, (b, c))| (peek(a) ^ b) & c == 0)
    }

    /// Whether the byte `offset` bytes into it is one that has to be there.
    #[inline]
    pub fn has(&self, offset: u32) -> bool {
        self.checked.get(offset as usize).is_some_and(|&c| c != 0)
    }

    /// Whether any of it is in `from..to`.
    #[inline]
    pub fn touches(&self, from: u32, to: u32) -> bool {
        self.addr < to && from < self.addr + self.bytes.len() as u32
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_its_checked_bytes_count() {
        const LEN: usize = 150;
        static BYTES: [u8; LEN] = [7; LEN];
        static CHECKED: [u8; LEN] = {
            let mut c = [0xFF; LEN];
            c[1] = 0;
            c[LEN - 2] = 0;
            c
        };
        let r = Routine {
            addr: 0xC010,
            bytes: &BYTES,
            checked: &CHECKED,
        };
        assert!(!r.is_in(&BYTES[1..]));
        for i in 0..LEN {
            let mut ram = BYTES;
            ram[i] = 6;
            let same = CHECKED[i] == 0;
            assert_eq!(r.is_in(&ram), same, "{i}");
            assert_eq!(r.is_at(|a| ram[a as usize - 0xC010]), same, "{i}");
            assert_eq!(r.has(i as u32), !same, "{i}");
        }
        assert!(!r.has(LEN as u32) && !r.has(u32::MAX));
        assert!(r.touches(0, 0xC011) && !r.touches(0, 0xC010));
        let end = 0xC010 + LEN as u32;
        assert!(r.touches(end - 1, end) && !r.touches(end, end + 1));
    }
}
