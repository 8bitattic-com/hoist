//! Pages of RAM that code ran from, as they were then. A module keeps them
//! for the code its interpreter runs and reports them with its misses
//! ([`crate::Misses`]), so a build can compile that code from
//! their bytes. [`Copies`] decides when a page is kept again, for every
//! console; [`PageLog`] is the rest, for those with little RAM.

use crate::files::CodePage;
use crate::misses::Pages;
use std::collections::HashMap;

/// Code is kept in pages of this many bytes: small, as these consoles' RAM
/// is, and so that a page of high RAM holds little else.
pub const PAGE: u32 = 0x100;

/// Bytes kept past a page's end, for an instruction that starts on the
/// page and runs past it, unless a console's are longer ([`PageLog::new`]):
/// the longest instruction, less one.
pub const TAIL: u32 = 3;

/// Whether two copies of a page hold one piece of code that rewrites itself,
/// such as a counter in an instruction's operand, rather than other code
/// loaded there: only a few of the instructions they have at the same places
/// (`differ` of `both`) aren't the same.
pub fn rewrites_itself(differ: usize, both: usize) -> bool {
    differ > 0 && differ <= (both / 16).max(4) && differ * 2 <= both
}

/// The copies kept of pages code ran from. A page is kept again when code
/// runs from it that no copy of it holds (other code loaded there), up to
/// a number of copies of each page: code that keeps rewriting itself, such
/// as a counter in an instruction's operand, stays on the interpreter
/// rather than being compiled once for every value, and leaves room for
/// other pages.
pub struct Copies {
    pub pages: Vec<CodePage>,
    /// Which bytes of each copy are the code noted in it, a bit each.
    code: Vec<Vec<u64>>,
    /// Each page's copies, the one code last ran from at the end.
    of: HashMap<u32, Vec<usize>>,
    /// The page code last ran from, and its copy: most code runs on in it.
    last: Option<(u32, usize)>,
    /// How often a page's code has changed to another copy.
    turns: u64,
    /// Most pages kept, and most copies of one.
    limit: usize,
    each: usize,
}

impl Copies {
    pub fn new(limit: usize, each: usize) -> Copies {
        Copies {
            pages: Vec::new(),
            code: Vec::new(),
            of: HashMap::new(),
            last: None,
            turns: 0,
            limit,
            each,
        }
    }

    /// The copy code last ran from, if that was in `page` and the bytes
    /// `code` have been noted in it at offset `off`: what [`Copies::copy`]
    /// gives for them, but quicker.
    #[inline]
    pub fn last(&self, page: u32, off: usize, code: &[u8]) -> Option<usize> {
        let (p, i) = self.last?;
        let held = p == page
            && self.pages[i].bytes.get(off..off + code.len()) == Some(code)
            && self.code[i][off >> 6] >> (off & 63) & 1 != 0;
        held.then_some(i)
    }

    /// The copy for the `len` bytes of code at offset `off` of `page` (any
    /// number for it), which now holds `now`'s bytes by offset: the copy
    /// code last ran from there if it has these, else one whose code is
    /// all there now, else a new one from `take`. `None` once there are too many.
    pub fn copy(
        &mut self,
        page: u32,
        off: usize,
        len: usize,
        now: impl Fn(usize) -> Option<u8>,
        take: impl FnOnce() -> CodePage,
    ) -> Option<usize> {
        let latest = match self.last {
            Some((p, i)) if p == page => Some(i),
            _ => self.of.get(&page).and_then(|c| c.last().copied()),
        };
        let same = |p: &CodePage| (off..off + len).all(|b| p.bytes.get(b).copied() == now(b));
        let i = match latest {
            Some(i) if same(&self.pages[i]) => i,
            _ => {
                let copies = self.of.entry(page).or_default();
                let held = copies.iter().rposition(|&i| {
                    let bytes = &self.pages[i].bytes;
                    same(&self.pages[i])
                        && self.code[i].iter().enumerate().all(|(w, &bits)| {
                            (0..64)
                                .filter(|b| bits >> b & 1 != 0)
                                .all(|b| bytes.get(w * 64 + b).copied() == now(w * 64 + b))
                        })
                });
                let i = match held {
                    Some(at) => copies.remove(at),
                    None if copies.len() >= self.each || self.pages.len() >= self.limit => {
                        return None;
                    }
                    None => {
                        let page = take();
                        self.code.push(vec![0; page.bytes.len().div_ceil(64)]);
                        self.pages.push(page);
                        self.pages.len() - 1
                    }
                };
                copies.push(i);
                self.turns += 1;
                i
            }
        };
        self.last = Some((page, i));
        for b in off..off + len {
            if let Some(w) = self.code[i].get_mut(b >> 6) {
                *w |= 1 << (b & 63);
            }
        }
        Some(i)
    }
}

/// Pages of RAM code ran from ([`Copies`]).
pub struct PageLog {
    copies: Copies,
    /// Bytes kept past a page's end.
    tail: u32,
    /// What each kept page's `ran` holds, to keep each once: a bit for each
    /// low byte, by what is above it (which differs only by the mode).
    seen: Vec<Vec<(u32, [u64; PAGE as usize / 64])>>,
    /// [`Pages::changes`].
    changes: u64,
}

impl Default for PageLog {
    fn default() -> Self {
        PageLog::new(TAIL)
    }
}

impl PageLog {
    /// Most pages kept: 1 MiB of copies.
    const LIMIT: usize = 4096;
    /// Most copies kept of one page.
    pub const COPIES: usize = 16;

    /// Keeps `tail` bytes past a page's end: the console's longest
    /// instruction, less the least it can have on the page.
    pub fn new(tail: u32) -> PageLog {
        PageLog {
            copies: Copies::new(Self::LIMIT, Self::COPIES),
            tail,
            seen: Vec::new(),
            changes: 0,
        }
    }

    /// How often a page's code has changed to another copy. Until it does
    /// again, there is no need to note an instruction a second time, if RAM
    /// holds the same bytes for it.
    pub fn turns(&self) -> u64 {
        self.copies.turns
    }

    /// An instruction ran at `pc`, in RAM that `peek` reads without side
    /// effects (wrapping addresses as the console does); `len` of its bytes
    /// decide the code a build compiles from it (all of them, unless a build
    /// reads some as the code runs, such as patched operands). `at`
    /// is what the page's `ran` notes for it: `pc`, or on a console whose
    /// code decodes by the CPU's mode, the mode above `pc`'s 24 bits. Returns
    /// whether it is kept: not if there are too many copies.
    pub fn note(&mut self, pc: u32, at: u32, len: u32, peek: impl Fn(u32) -> u8) -> bool {
        let base = pc & !(PAGE - 1);
        let off = (pc - base) as usize;
        let page = || CodePage {
            addr: base,
            bytes: (0..PAGE + self.tail).map(|k| peek(base + k)).collect(),
            ran: Vec::new(),
        };
        let now = |b: usize| Some(peek(base + b as u32));
        let Some(i) = self.copies.copy(base, off, len as usize, now, page) else {
            return false;
        };
        if i == self.seen.len() {
            self.seen.push(Vec::new());
            self.changes += 1;
        }
        let seen = &mut self.seen[i];
        let above = at & !(PAGE - 1);
        let k = seen.iter().position(|s| s.0 == above).unwrap_or_else(|| {
            seen.push((above, Default::default()));
            seen.len() - 1
        });
        let word = &mut seen[k].1[(at % PAGE) as usize >> 6];
        if *word >> (at & 63) & 1 == 0 {
            *word |= 1 << (at & 63);
            self.copies.pages[i].ran.push(at);
            self.changes += 1;
        }
        true
    }
}

impl Pages for PageLog {
    fn pages(&self) -> &[CodePage] {
        &self.copies.pages
    }

    fn changes(&self) -> u64 {
        self.changes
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
        assert_eq!(log.pages().len(), 1);
        assert_eq!(log.pages()[0].addr, 0xC000);
        assert_eq!(log.pages()[0].bytes.len(), (PAGE + TAIL) as usize);
        assert_eq!(log.pages()[0].ran, [0xC010, 0xC013]);
        // The code itself changes: a second copy.
        ram[0xC011] = 7;
        log.note(0xC010, 0xC010, 3, |a| ram[a as usize & 0xFFFF]);
        assert_eq!(log.pages().len(), 2);
        assert_eq!(log.pages()[1].bytes[0x11], 7);
        assert_eq!(log.pages()[1].ran, [0xC010]);
    }

    /// Two overlays that take turns are kept once each, however often they
    /// swap and whatever the data beside them does.
    #[test]
    fn overlays_that_alternate_are_kept_once() {
        let mut ram = vec![0u8; 0x10000];
        let mut log = PageLog::default();
        for turn in 0..100u8 {
            let code = [[1, 2, 3, 9], [1, 5, 6, 9]][turn as usize & 1];
            ram[0xC010..0xC014].copy_from_slice(&code);
            ram[0xC080] = turn;
            for pc in 0xC010..0xC014 {
                log.note(pc, pc, 1, |a| ram[a as usize & 0xFFFF]);
            }
        }
        assert_eq!(log.pages().len(), 2);
        assert_eq!(log.turns(), 100);
        assert_eq!(log.pages()[0].ran, [0xC010, 0xC011, 0xC012, 0xC013]);
        assert_eq!(log.pages()[1].bytes[0x10..0x14], [1, 5, 6, 9]);
        assert!(log.pages()[1].ran.contains(&0xC013));
        // There is room for a third.
        ram[0xC010] = 7;
        log.note(0xC010, 0xC010, 1, |a| ram[a as usize & 0xFFFF]);
        assert_eq!(log.pages().len(), 3);
    }

    #[test]
    fn keeps_few_copies_of_code_that_rewrites_itself() {
        let mut ram = vec![0u8; 0x10000];
        let mut log = PageLog::default();
        for v in 0..=255u8 {
            ram[0xC011] = v;
            log.note(0xC010, 0xC010, 2, |a| ram[a as usize & 0xFFFF]);
        }
        assert_eq!(log.pages().len(), PageLog::COPIES);
        // Only the bytes that decide the code count.
        let mut log = PageLog::default();
        for v in 0..=255u8 {
            ram[0xC011] = v;
            log.note(0xC010, 0xC010, 1, |a| ram[a as usize & 0xFFFF]);
        }
        assert_eq!(log.pages().len(), 1);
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
        assert_eq!(log.pages().len(), 1);
        assert_eq!(log.pages()[0].addr, 0x7E_0000);
        assert_eq!(log.pages()[0].ran, [0x7E_0010, 0x017E_0010]);
    }

    #[test]
    fn high_ram_wraps() {
        let ram = vec![0xAAu8; 0x10000];
        let mut log = PageLog::default();
        log.note(0xFFFE, 0xFFFE, 1, |a| ram[a as usize & 0xFFFF]);
        assert_eq!(log.pages()[0].addr, 0xFF00);
        assert_eq!(log.pages()[0].bytes.len(), (PAGE + TAIL) as usize);
    }
}
