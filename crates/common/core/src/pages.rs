//! Pages of RAM that code ran from, as they were then, for consoles with an
//! address space of up to 24 bits. A module keeps them for the code its interpreter
//! runs and reports them with its misses ([`crate::GameCore::miss_pages`]),
//! so a build can compile that code from their bytes.

use crate::files::CodePage;
use std::collections::{HashMap, HashSet};

/// Code is kept in pages of this many bytes: small, as these consoles' RAM
/// is, and so that a page of high RAM holds little else.
pub const PAGE: u32 = 0x100;

/// Bytes kept past a page's end, for an instruction that starts on the
/// page and runs past it: the longest instruction, less one.
pub const TAIL: u32 = 3;

/// Pages of RAM code ran from. A page is kept again when code runs from
/// it whose bytes differ from the last copy's (other code loaded there), up
/// to [`PageLog::COPIES`] copies of a page: code that keeps rewriting
/// itself, such as a counter in an instruction's operand, stays on the
/// interpreter rather than being compiled once for every value.
#[derive(Default)]
pub struct PageLog {
    pub pages: Vec<CodePage>,
    /// What each kept page's `ran` holds, to keep each once.
    seen: Vec<HashSet<u32>>,
    /// The latest copy of each page, and how many it has, by its address.
    latest: HashMap<u32, (usize, usize)>,
    /// Pages kept and instructions noted so far: a cheap sign of change.
    pub changes: u64,
}

impl PageLog {
    /// Most pages kept: 1 MiB of copies.
    const LIMIT: usize = 4096;
    /// Most copies kept of one page.
    pub const COPIES: usize = 16;

    /// An instruction ran at `pc`, in RAM that `peek` reads without side
    /// effects (wrapping addresses as the console does); `len` of its bytes
    /// decide the code a build compiles from it (all of them, unless a build
    /// reads some as the code runs, such as patched operands). `at`
    /// is what the page's `ran` notes for it: `pc`, or on a console whose
    /// code decodes by the CPU's mode, the mode above `pc`'s 24 bits.
    pub fn note(&mut self, pc: u32, at: u32, len: u32, peek: impl Fn(u32) -> u8) {
        let base = pc & !(PAGE - 1);
        let off = (pc - base) as usize;
        let same =
            |p: &CodePage| (0..len).all(|i| p.bytes.get(off + i as usize) == Some(&peek(pc + i)));
        let latest = self.latest.get(&base).copied();
        let i = match latest {
            Some((i, _)) if same(&self.pages[i]) => i,
            _ => {
                let copies = latest.map_or(0, |(_, n)| n);
                if self.pages.len() >= Self::LIMIT || copies >= Self::COPIES {
                    return;
                }
                let bytes = (0..PAGE + TAIL).map(|k| peek(base + k)).collect();
                self.pages.push(CodePage {
                    addr: base,
                    bytes,
                    ran: Vec::new(),
                });
                self.seen.push(HashSet::new());
                self.latest.insert(base, (self.pages.len() - 1, copies + 1));
                self.changes += 1;
                self.pages.len() - 1
            }
        };
        if self.seen[i].insert(at) {
            self.pages[i].ran.push(at);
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
        log.note(0xC010, 0xC010, 3, |a| ram[a as usize & 0xFFFF]);
        log.note(0xC010, 0xC010, 3, |a| ram[a as usize & 0xFFFF]);
        // Data elsewhere on the page changes: still the same code.
        ram[0xC080] = 9;
        log.note(0xC013, 0xC013, 1, |a| ram[a as usize & 0xFFFF]);
        assert_eq!(log.pages.len(), 1);
        assert_eq!(log.pages[0].addr, 0xC000);
        assert_eq!(log.pages[0].bytes.len(), (PAGE + TAIL) as usize);
        assert_eq!(log.pages[0].ran, [0xC010, 0xC013]);
        // The code itself changes: a second copy.
        ram[0xC011] = 7;
        log.note(0xC010, 0xC010, 3, |a| ram[a as usize & 0xFFFF]);
        assert_eq!(log.pages.len(), 2);
        assert_eq!(log.pages[1].bytes[0x11], 7);
        assert_eq!(log.pages[1].ran, [0xC010]);
    }

    #[test]
    fn keeps_few_copies_of_code_that_rewrites_itself() {
        let mut ram = vec![0u8; 0x10000];
        let mut log = PageLog::default();
        for v in 0..=255u8 {
            ram[0xC011] = v;
            log.note(0xC010, 0xC010, 2, |a| ram[a as usize & 0xFFFF]);
        }
        assert_eq!(log.pages.len(), PageLog::COPIES);
        // Only the bytes that decide the code count.
        let mut log = PageLog::default();
        for v in 0..=255u8 {
            ram[0xC011] = v;
            log.note(0xC010, 0xC010, 1, |a| ram[a as usize & 0xFFFF]);
        }
        assert_eq!(log.pages.len(), 1);
    }

    #[test]
    fn notes_each_mode_code_ran_in() {
        let ram = vec![0xEAu8; 0x1000];
        let mut log = PageLog::default();
        for mode in [0, 1, 0] {
            log.note(0x7E_0010, mode << 24 | 0x7E_0010, 1, |a| {
                ram[a as usize & 0xFFF]
            });
        }
        assert_eq!(log.pages.len(), 1);
        assert_eq!(log.pages[0].addr, 0x7E_0000);
        assert_eq!(log.pages[0].ran, [0x7E_0010, 0x017E_0010]);
    }

    #[test]
    fn high_ram_wraps() {
        let ram = vec![0xAAu8; 0x10000];
        let mut log = PageLog::default();
        log.note(0xFFFE, 0xFFFE, 1, |a| ram[a as usize & 0xFFFF]);
        assert_eq!(log.pages[0].addr, 0xFF00);
        assert_eq!(log.pages[0].bytes.len(), (PAGE + TAIL) as usize);
    }
}
