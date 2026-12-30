//! Keeping track of code in RDRAM: which words compiled code was compiled
//! from ([`CodeWatch`]), and the pages of RDRAM code ran from, and of IMEM,
//! as they were then ([`note`]), which builds compile from.

use crate::machine::RDRAM_SIZE;
use hoist_core::ram_code::{PAGE, PageLog};

/// Whether the TLB maps the CPU's `addr`, rather than it always being the
/// same RDRAM (KSEG0 and KSEG1). A page of such code can be anywhere in
/// RDRAM, and the next one anywhere else, but it always runs at `addr`.
pub fn mapped(addr: u32) -> bool {
    addr >> 30 != 2
}

/// Which RDRAM words hold compiled code.
pub type CodeWatch = hoist_core::ram_code::CodeWatch<RDRAM_SIZE>;

/// Where IMEM's code is kept in a [`PageLog`]: the CPU's address of IMEM,
/// which no RDRAM page has. Its page holds IMEM's 4 KiB, and the RSP's
/// code at offset `pc` is noted at `IMEM_BASE + pc`.
pub const IMEM_BASE: u32 = 0x0400_1000;

/// Note in `log` that the CPU's code of `len` bytes ran at `pc`, at `phys`
/// in `rdram`. Its page is kept with the word after it (a delay slot on the
/// next page), unless the TLB maps it.
pub fn note(log: &mut PageLog, rdram: &[u8], phys: Option<u32>, pc: u32, len: u32) {
    let Some(phys) = phys.filter(|&p| (p as usize) < RDRAM_SIZE) else {
        return;
    };
    let base = (phys & !(PAGE - 1)) as usize;
    let off = phys as usize - base;
    // By the CPU's address: a page the TLB maps can be anywhere in RDRAM.
    // What follows it there isn't the next page of code, and would make
    // each place it is loaded another copy.
    let (after, len) = if mapped(pc) {
        (0, len.min(PAGE - off as u32))
    } else {
        (4, len)
    };
    let bytes = &rdram[base..(base + PAGE as usize + after).min(RDRAM_SIZE)];
    if let Some(i) = log.keep(pc & !(PAGE - 1), bytes, off, pc, len) {
        log.ran(i, pc);
    }
}

/// Note in `log` that the RSP's code of `len` bytes ran at `pc` in `imem`.
/// What it runs none of, such as data loaded after the microcode, can change
/// with every task.
pub fn note_imem(log: &mut PageLog, imem: &[u8], pc: u32, len: u32) {
    let pc = pc & 0xFFC;
    if let Some(i) = log.keep(IMEM_BASE, imem, pc as usize, IMEM_BASE | pc, len) {
        log.ran(i, IMEM_BASE | pc);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hoist_core::Pages;

    #[test]
    fn pages_that_change_back_are_kept_once() {
        let mut rdram = vec![0u8; RDRAM_SIZE];
        let mut log = PageLog::new(RDRAM_SIZE);
        let mut run = |rdram: &[u8], phys: u32, pc| note(&mut log, rdram, Some(phys), pc, 4);
        // Two overlays that take turns.
        for turn in 0..5000 {
            rdram[0x1000] = turn as u8 & 1;
            run(&rdram, 0x1000, 0x8000_1000);
        }
        // A page the TLB maps, loaded in different places.
        for phys in [0x2000, 0x5000, 0x2000, 0x7000] {
            rdram[0x2000..0x8000].fill(0);
            rdram[phys as usize] = 3;
            run(&rdram, phys, 0x7F00_1000);
        }
        // Code that rewrites itself leaves room for the rest.
        for v in 0..100_000u32 {
            rdram[0x9000..0x9004].copy_from_slice(&v.to_be_bytes());
            run(&rdram, 0x9000, 0x8000_9000);
        }
        run(&rdram, 0xA000, 0x8000_A000);
        // A branch at the end of a page the TLB maps, with others after it: its delay
        // slot isn't there.
        for phys in [0x2000, 0x5000, 0x7000] {
            rdram[phys as usize + 0x1000] = phys as u8 | (phys >> 12) as u8;
            note(&mut log, &rdram, Some(phys + 0xFFC), 0x7F00_1FFC, 8);
        }
        // Two tasks' microcode, with other data after it each time.
        let mut imem = vec![0u8; PAGE as usize];
        for task in 0..5000u32 {
            imem[0] = task as u8 & 1;
            imem[0xF00..0xF04].copy_from_slice(&task.to_be_bytes());
            note_imem(&mut log, &imem, 0, 8);
        }
        let copies = |addr| log.pages().iter().filter(|p| p.addr == addr).count();
        assert_eq!(copies(0x8000_1000), 2);
        assert_eq!(copies(0x7F00_1000), 1);
        assert_eq!(copies(0x8000_9000), PageLog::COPIES);
        assert_eq!(copies(0x8000_A000), 1);
        assert_eq!(copies(IMEM_BASE), 2);
    }
}
