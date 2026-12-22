//! Pages of RAM that code ran from, as they were then, for consoles with a
//! 16-bit address space. A module keeps them for the code its interpreter
//! runs and reports them with its misses ([`crate::GameCore::miss_pages`]),
//! so a build can compile that code from their bytes.

use crate::files::CodePage;
use std::collections::HashMap;

/// Code is kept in pages of this many bytes: small, as these consoles' RAM
/// is, and so that a page of high RAM holds little else.
pub const PAGE: u32 = 0x100;

/// Bytes kept past a page's end, for an instruction that starts on the
/// page and runs past it: the longest instruction, less one.
pub const TAIL: u32 = 3;

/// Pages of RAM code ran from. A page is kept again when code runs from
/// it whose bytes differ from the last copy's (other code loaded there).
#[derive(Default)]
pub struct PageLog {
    pub pages: Vec<CodePage>,
    /// Which bytes of each kept page started an instruction that ran.
    seen: Vec<[u64; 4]>,
    /// The latest copy of each page, by its address.
    latest: HashMap<u32, usize>,
    /// Pages kept and instructions noted so far: a cheap sign of change.
    pub changes: u64,
}

impl PageLog {
    /// Most pages kept: 1 MiB of copies.
    const LIMIT: usize = 4096;

    /// An instruction of `len` bytes ran at `pc`, in RAM that `peek` reads
    /// without side effects.
    pub fn note(&mut self, pc: u16, len: u32, peek: impl Fn(u16) -> u8) {
        let base = pc as u32 & !(PAGE - 1);
        let off = (pc as u32 - base) as usize;
        let same = |p: &CodePage| {
            (0..len as usize)
                .all(|i| p.bytes.get(off + i) == Some(&peek(pc.wrapping_add(i as u16))))
        };
        let i = match self.latest.get(&base) {
            Some(&i) if same(&self.pages[i]) => i,
            _ => {
                if self.pages.len() >= Self::LIMIT {
                    return;
                }
                let bytes = (0..PAGE + TAIL).map(|k| peek((base + k) as u16)).collect();
                self.pages.push(CodePage {
                    addr: base,
                    bytes,
                    ran: Vec::new(),
                });
                self.seen.push([0; 4]);
                self.latest.insert(base, self.pages.len() - 1);
                self.changes += 1;
                self.pages.len() - 1
            }
        };
        let bits = &mut self.seen[i][off >> 6];
        if *bits >> (off & 63) & 1 == 0 {
            *bits |= 1 << (off & 63);
            self.pages[i].ran.push(pc as u32);
            self.changes += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_a_page_again_when_its_code_changes() {
        let mut ram = vec![0u8; 0x10000];
        ram[0xC010..0xC013].copy_from_slice(&[1, 2, 3]);
        let mut log = PageLog::default();
        log.note(0xC010, 3, |a| ram[a as usize]);
        log.note(0xC010, 3, |a| ram[a as usize]);
        // Data elsewhere on the page changes: still the same code.
        ram[0xC080] = 9;
        log.note(0xC013, 1, |a| ram[a as usize]);
        assert_eq!(log.pages.len(), 1);
        assert_eq!(log.pages[0].addr, 0xC000);
        assert_eq!(log.pages[0].bytes.len(), (PAGE + TAIL) as usize);
        assert_eq!(log.pages[0].ran, [0xC010, 0xC013]);
        // The code itself changes: a second copy.
        ram[0xC011] = 7;
        log.note(0xC010, 3, |a| ram[a as usize]);
        assert_eq!(log.pages.len(), 2);
        assert_eq!(log.pages[1].bytes[0x11], 7);
        assert_eq!(log.pages[1].ran, [0xC010]);
    }

    #[test]
    fn high_ram_wraps() {
        let ram = vec![0xAAu8; 0x10000];
        let mut log = PageLog::default();
        log.note(0xFFFE, 1, |a| ram[a as usize]);
        assert_eq!(log.pages[0].addr, 0xFF00);
        assert_eq!(log.pages[0].bytes.len(), (PAGE + TAIL) as usize);
    }
}
