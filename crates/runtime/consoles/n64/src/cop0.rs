//! Coprocessor 0: exceptions, interrupts, the timer and the TLB.
//!
//! The lifted code reaches it through calls (see `hoist-isa-vr4300`). The
//! timer is kept lazily: `Count` is worked out from the clock when read.

use hoist_isa_vr4300::{cop0 as reg, exc};
use std::cell::Cell;

/// Status register bits.
pub mod status {
    pub const IE: u64 = 1 << 0;
    pub const EXL: u64 = 1 << 1;
    pub const ERL: u64 = 1 << 2;
    /// Interrupt masks, one per cause bit.
    pub const IM: u64 = 0xFF << 8;
    /// Exception vectors in the boot ROM.
    pub const BEV: u64 = 1 << 22;
    /// 32 64-bit FPU registers, rather than 16 pairs.
    pub const FR: u64 = 1 << 26;
    /// The FPU may be used. libultra clears it for a new thread and sets
    /// it when the thread first uses the FPU, which is when it starts
    /// saving the thread's FPU registers.
    pub const CU1: u64 = 1 << 29;
}

/// Cause register bits.
pub mod cause {
    /// The RCP's interrupt line (MI).
    pub const IP2: u64 = 1 << 10;
    /// The timer (`Count` reached `Compare`).
    pub const IP7: u64 = 1 << 15;
    /// Software interrupts, which the CPU may write.
    pub const SOFT: u64 = 3 << 8;
    /// The coprocessor a coprocessor-unusable exception was for; others clear it.
    pub const CE: u64 = 3 << 28;
    pub const BD: u64 = 1 << 31;
}

/// One TLB entry.
#[derive(Debug, Clone, Copy, Default)]
pub struct Entry {
    pub page_mask: u32,
    pub entry_hi: u64,
    pub lo: [u32; 2],
}

impl Entry {
    fn global(&self) -> bool {
        self.lo[0] & self.lo[1] & 1 != 0
    }
}

/// Pages the TLB was lately found to map, so that running code there
/// doesn't search it at every jump: `(key, physical page)` in the slot the
/// virtual page's low bits pick, with a key of the virtual page, the address
/// space it was looked up in, and a 1. Good until the TLB is written.
#[derive(Debug, Clone, Default)]
struct Recent([Cell<(u32, u32)>; Recent::SLOTS]);

impl Recent {
    const SLOTS: usize = 32;

    fn slot(&self, vaddr: u32, asid: u8) -> (&Cell<(u32, u32)>, u32) {
        let page = vaddr >> 12;
        let key = page << 9 | (asid as u32) << 1 | 1;
        (&self.0[page as usize % Self::SLOTS], key)
    }
}

#[derive(Debug, Clone)]
pub struct Cop0 {
    /// The registers, by number. `Count` and `Random` are worked out when read.
    pub r: [u64; 32],
    tlb: [Entry; 32],
    recent: Recent,
    /// `Count` was `count_base` at clock `count_clock`.
    count_base: u32,
    count_clock: u64,
    /// The clock `Wired` was last written at, from which `Random` counts down.
    random_clock: u64,
}

impl Default for Cop0 {
    fn default() -> Self {
        Cop0::new()
    }
}

/// Writable bits of each register (64-bit ones are written whole).
fn write_mask(n: u32) -> u64 {
    match n {
        reg::INDEX => 0x8000_003F,
        reg::ENTRY_LO0 | reg::ENTRY_LO1 => 0x3FFF_FFFF,
        reg::CONTEXT => !0x7F_FFFF,
        reg::PAGE_MASK => 0x01FF_E000,
        reg::WIRED => 0x3F,
        reg::ENTRY_HI => 0xC000_00FF_FFFF_E0FF,
        reg::STATUS => 0xFF57_FFFF,
        reg::CAUSE => cause::SOFT,
        reg::CONFIG => 0x0F00_800F,
        reg::LL_ADDR => 0xFFFF_FFFF,
        reg::WATCH_LO => 0xFFFF_FFFB,
        reg::WATCH_HI => 0xF,
        reg::XCONTEXT => !0x1_FFFF_FFFF,
        reg::PARITY_ERROR => 0xFF,
        reg::TAG_LO => 0x0FFF_FFC0,
        reg::EPC | reg::ERROR_EPC => u64::MAX,
        _ => 0,
    }
}

impl Cop0 {
    pub fn new() -> Cop0 {
        let mut r = [0u64; 32];
        r[reg::RANDOM as usize] = 31;
        r[reg::PRID as usize] = 0x0B22;
        r[reg::CONFIG as usize] = 0x7006_E463;
        r[reg::STATUS as usize] = 0x3400_0000;
        r[reg::LL_ADDR as usize] = 0xFFFF_FFFF;
        Cop0 {
            r,
            tlb: [Entry::default(); 32],
            recent: Recent::default(),
            count_base: 0,
            count_clock: 0,
            random_clock: 0,
        }
    }

    /// The registers and the TLB. `Count` and `Random` are as last written.
    pub fn state(&self) -> impl Iterator<Item = u64> {
        let tlb = self.tlb.iter().flat_map(|e| {
            let [lo0, lo1] = e.lo.map(u64::from);
            [e.page_mask.into(), e.entry_hi, lo0, lo1]
        });
        self.r.into_iter().chain(tlb)
    }

    pub fn status(&self) -> u64 {
        self.r[reg::STATUS as usize]
    }

    /// `Count` at `clock`: it ticks every other CPU cycle.
    pub fn count(&self, clock: u64) -> u32 {
        self.count_base
            .wrapping_add(((clock - self.count_clock) / 2) as u32)
    }

    /// The clock at which `Count` next equals `Compare`, after `clock`.
    pub fn compare_due(&self, clock: u64) -> u64 {
        let compare = self.r[reg::COMPARE as usize] as u32;
        let ticks = compare.wrapping_sub(self.count(clock));
        let ticks = if ticks == 0 { 1 << 32 } else { ticks as u64 };
        // The tick that makes Count equal Compare: from the next even cycle.
        let base = clock - (clock - self.count_clock) % 2;
        base + ticks * 2
    }

    /// `Random`: it counts down from 31 to `Wired` and wraps, once an
    /// instruction (here, a cycle, so compiled code and the interpreter agree).
    fn random(&self, clock: u64) -> u64 {
        let wired = self.r[reg::WIRED as usize] & 31;
        if wired >= 31 {
            return 31;
        }
        let span = 32 - wired;
        31 - (clock.wrapping_sub(self.random_clock) % span)
    }

    /// Read register `n` at `clock`.
    pub fn read(&self, n: u32, clock: u64) -> u64 {
        match n {
            reg::COUNT => self.count(clock) as u64,
            reg::RANDOM => self.random(clock),
            _ => self.r[n as usize & 31],
        }
    }

    /// Write register `n` at `clock`.
    pub fn write(&mut self, n: u32, v: u64, clock: u64) {
        let i = n as usize & 31;
        match n {
            reg::COUNT => {
                self.count_base = v as u32;
                self.count_clock = clock;
            }
            reg::COMPARE => {
                self.r[i] = v as u32 as u64;
                self.r[reg::CAUSE as usize] &= !cause::IP7;
            }
            reg::WIRED => {
                self.r[i] = v & 0x3F;
                self.random_clock = clock;
            }
            _ => {
                let mask = write_mask(n);
                self.r[i] = (self.r[i] & !mask) | (v & mask);
            }
        }
    }

    /// Take exception `code` at `pc`, giving the vector. In a delay slot,
    /// `pc` is the branch's and `delay` is set.
    pub fn exception(&mut self, code: u32, pc: u32, delay: bool) -> u32 {
        let st = self.status();
        let mut c =
            self.r[reg::CAUSE as usize] & !(cause::BD | cause::CE | 0x7C) | (code as u64) << 2;
        if st & status::EXL == 0 {
            self.r[reg::EPC as usize] = pc as i32 as u64;
            if delay {
                c |= cause::BD;
            }
        }
        self.r[reg::CAUSE as usize] = c;
        self.r[reg::STATUS as usize] |= status::EXL;
        if st & status::BEV != 0 {
            0xBFC0_0380
        } else {
            0x8000_0180
        }
    }

    /// A coprocessor-unusable exception for coprocessor `cop`, otherwise
    /// as [`Cop0::exception`].
    pub fn unusable(&mut self, cop: u32, pc: u32, delay: bool) -> u32 {
        let vector = self.exception(hoist_isa_vr4300::exc::UNUSABLE, pc, delay);
        self.r[reg::CAUSE as usize] |= ((cop & 3) as u64) << 28;
        vector
    }

    /// The exception for code at `vaddr` the TLB doesn't map, giving the
    /// vector: the refill's when no entry matches, for the game to write
    /// one. In a delay slot, `pc` is the branch's.
    pub fn fetch_miss(&mut self, vaddr: u32, pc: u32) -> u32 {
        let refill = self.entry(vaddr).is_none() && self.status() & status::EXL == 0;
        let v = vaddr as i32 as u64;
        let mut set = |n: u32, bits: u64, v: u64| {
            let r = &mut self.r[n as usize];
            *r = *r & !bits | v & bits;
        };
        set(reg::BAD_VADDR, u64::MAX, v);
        set(reg::ENTRY_HI, 0xC000_00FF_FFFF_E000, v);
        set(reg::CONTEXT, 0x7F_FFF0, v >> 9);
        // The page, and the region (bits 62 and 63) above it.
        set(reg::XCONTEXT, 0x7FFF_FFF0, v >> 9);
        set(reg::XCONTEXT, 3 << 31, v >> 31);
        let vector = self.exception(exc::TLB_LOAD, pc, vaddr != pc);
        vector - if refill { 0x180 } else { 0 }
    }

    /// Whether the FPU may be used.
    pub fn fpu_usable(&self) -> bool {
        self.status() & status::CU1 != 0
    }

    /// `ERET`: where to go back to.
    pub fn eret(&mut self) -> u32 {
        let st = &mut self.r[reg::STATUS as usize];
        if *st & status::ERL != 0 {
            *st &= !status::ERL;
            self.r[reg::ERROR_EPC as usize] as u32
        } else {
            *st &= !status::EXL;
            self.r[reg::EPC as usize] as u32
        }
    }

    /// Show the RCP's interrupt line in the cause register. Returns whether
    /// an interrupt is now taken.
    pub fn pending(&mut self, rcp: bool) -> bool {
        let c = &mut self.r[reg::CAUSE as usize];
        if rcp {
            *c |= cause::IP2;
        } else {
            *c &= !cause::IP2;
        }
        let c = *c;
        let st = self.status();
        st & status::IE != 0 && st & (status::EXL | status::ERL) == 0 && st & c & status::IM != 0
    }

    /// The timer reached `Compare`.
    pub fn timer(&mut self) {
        self.r[reg::CAUSE as usize] |= cause::IP7;
    }

    /// An interrupt at `pc`, giving the vector.
    pub fn interrupt(&mut self, pc: u32) -> u32 {
        self.exception(exc::INTERRUPT, pc, false)
    }

    /// A TLB command (`hoist_isa_vr4300::tlb`) at `clock`.
    pub fn tlb_command(&mut self, cmd: u32, clock: u64) {
        use hoist_isa_vr4300::tlb;
        let index = (self.r[reg::INDEX as usize] & 31) as usize;
        match cmd {
            tlb::READ => {
                let e = self.tlb[index];
                let g = e.global() as u32;
                self.r[reg::PAGE_MASK as usize] = e.page_mask as u64;
                self.r[reg::ENTRY_HI as usize] = e.entry_hi;
                self.r[reg::ENTRY_LO0 as usize] = (e.lo[0] & !1 | g) as u64;
                self.r[reg::ENTRY_LO1 as usize] = (e.lo[1] & !1 | g) as u64;
            }
            tlb::WRITE_INDEXED | tlb::WRITE_RANDOM => {
                let i = if cmd == tlb::WRITE_RANDOM {
                    self.random(clock) as usize
                } else {
                    index
                };
                let mask = self.r[reg::PAGE_MASK as usize] as u32;
                let g = self.r[reg::ENTRY_LO0 as usize] & self.r[reg::ENTRY_LO1 as usize] & 1;
                let lo = |n: u32| (self.r[n as usize] as u32 & !1) | g as u32;
                self.recent = Recent::default();
                self.tlb[i] = Entry {
                    page_mask: mask,
                    entry_hi: self.r[reg::ENTRY_HI as usize]
                        & !(mask as u64)
                        & 0xC000_00FF_FFFF_E0FF,
                    lo: [lo(reg::ENTRY_LO0), lo(reg::ENTRY_LO1)],
                };
            }
            _ => {
                let hi = self.r[reg::ENTRY_HI as usize];
                let found = self.tlb.iter().position(|e| {
                    let mask = !(e.page_mask as u64 | 0x1FFF) & 0xC000_00FF_FFFF_FFFF;
                    (e.entry_hi & mask) == (hi & mask)
                        && (e.global() || e.entry_hi & 0xFF == hi & 0xFF)
                });
                self.r[reg::INDEX as usize] = match found {
                    Some(i) => i as u64,
                    None => 0x8000_0000,
                };
            }
        }
    }

    /// The TLB entry for `vaddr`, which may still not map it.
    fn entry(&self, vaddr: u32) -> Option<&Entry> {
        let asid = self.r[reg::ENTRY_HI as usize] & 0xFF;
        let v = vaddr as i32 as u64;
        self.tlb.iter().find(|e| {
            let page = !(e.page_mask as u64 | 0x1FFF) & 0xFF_FFFF_E000;
            e.entry_hi & page == v & page && (e.global() || e.entry_hi & 0xFF == asid)
        })
    }

    /// The physical address the TLB maps `vaddr` to, if it does.
    #[inline]
    pub fn translate(&self, vaddr: u32) -> Option<u32> {
        let asid = self.r[reg::ENTRY_HI as usize] as u8;
        let (slot, key) = self.recent.slot(vaddr, asid);
        let (found, page) = slot.get();
        if found == key {
            return Some(page | vaddr & 0xFFF);
        }
        let p = self.search(vaddr)?;
        slot.set((key, p & !0xFFF));
        Some(p)
    }

    /// [`Cop0::translate`], from the TLB itself.
    #[inline(never)]
    fn search(&self, vaddr: u32) -> Option<u32> {
        let e = self.entry(vaddr)?;
        let page = (e.page_mask | 0x1FFF).div_ceil(2);
        let lo = e.lo[(vaddr & page != 0) as usize];
        let frame = ((lo >> 6) & 0xF_FFFF) << 12;
        (lo & 2 != 0).then(|| frame.wrapping_add(vaddr & (page - 1)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timer() {
        let mut c = Cop0::new();
        c.write(reg::COUNT, 10, 100);
        assert_eq!(c.count(104), 12);
        c.write(reg::COMPARE, 20, 104);
        assert_eq!(c.compare_due(104), 104 + 16);
        assert_eq!(c.count(120), 20);
    }

    #[test]
    fn exceptions_and_eret() {
        let mut c = Cop0::new();
        c.write(reg::STATUS, 0x3400_0001, 0);
        let v = c.exception(exc::SYSCALL, 0x8000_1234, false);
        assert_eq!(v, 0x8000_0180);
        assert_eq!(c.read(reg::EPC, 0), 0xFFFF_FFFF_8000_1234);
        assert_eq!((c.read(reg::CAUSE, 0) >> 2) & 31, exc::SYSCALL as u64);
        assert!(!c.pending(true));
        assert_eq!(c.eret(), 0x8000_1234);
        c.write(reg::STATUS, 0x3400_0401, 0);
        assert!(c.pending(true));
    }

    #[test]
    fn tlb_maps_pages() {
        let mut c = Cop0::new();
        // A pair of 4 KiB pages at 0x00400000 -> 0x00100000 and 0x00200000.
        c.write(reg::INDEX, 3, 0);
        c.write(reg::PAGE_MASK, 0, 0);
        c.write(reg::ENTRY_HI, 0x0040_0000, 0);
        c.write(reg::ENTRY_LO0, (0x100 << 6) | 2 | 1, 0);
        c.write(reg::ENTRY_LO1, (0x200 << 6) | 2 | 1, 0);
        c.tlb_command(hoist_isa_vr4300::tlb::WRITE_INDEXED, 0);
        assert_eq!(c.translate(0x0040_0123), Some(0x0010_0123));
        assert_eq!(c.translate(0x0040_1FFC), Some(0x0020_0FFC));
        assert_eq!(c.translate(0x0040_2000), None);
        // Mapped elsewhere since it was last looked up.
        c.write(reg::ENTRY_LO0, (0x300 << 6) | 2, 0);
        c.tlb_command(hoist_isa_vr4300::tlb::WRITE_INDEXED, 0);
        assert_eq!(c.translate(0x0040_0123), Some(0x0030_0123));
        // Not every address space's now: this is another.
        c.write(reg::ENTRY_HI, 0x0040_0001, 0);
        assert_eq!(c.translate(0x0040_0123), None);
        c.write(reg::ENTRY_HI, 0x0040_1000, 0);
        c.tlb_command(hoist_isa_vr4300::tlb::PROBE, 0);
        assert_eq!(c.read(reg::INDEX, 0), 3);
    }

    /// GoldenEye loads the page of code it jumped to in its handler.
    #[test]
    fn code_the_tlb_does_not_map_raises_an_exception() {
        let mut c = Cop0::new();
        c.write(reg::STATUS, 0x3400_0001, 0);
        c.write(reg::ENTRY_HI, 0x12, 0);
        c.write(reg::CONTEXT, 0x8000_0000, 0);
        // No entry: a refill.
        assert_eq!(c.fetch_miss(0x7F0D_0A3C, 0x7F0D_0A3C), 0x8000_0000);
        assert_eq!(c.read(reg::BAD_VADDR, 0), 0x7F0D_0A3C);
        assert_eq!(c.read(reg::EPC, 0), 0x7F0D_0A3C);
        assert_eq!(c.read(reg::ENTRY_HI, 0), 0x7F0D_0012);
        assert_eq!(
            c.read(reg::CONTEXT, 0),
            0x8000_0000 | (0x7F0D_0A3C >> 13) << 4
        );
        assert_eq!(c.read(reg::XCONTEXT, 0), (0x7F0D_0A3C >> 13) << 4);
        assert_eq!((c.read(reg::CAUSE, 0) >> 2) & 31, exc::TLB_LOAD as u64);
        // Another in the handler: the common vector, and EPC stays.
        assert_eq!(c.fetch_miss(0x7F00_0000, 0x7F00_0000), 0x8000_0180);
        assert_eq!(c.eret(), 0x7F0D_0A3C);
        // An entry that isn't valid, reached in a delay slot.
        c.write(reg::ENTRY_HI, 0x7F0D_0012, 0);
        c.tlb_command(hoist_isa_vr4300::tlb::WRITE_INDEXED, 0);
        assert_eq!(c.fetch_miss(0x7F0D_1000, 0x7F0D_0FFC), 0x8000_0180);
        assert_eq!(c.read(reg::BAD_VADDR, 0), 0x7F0D_1000);
        assert_eq!(c.read(reg::EPC, 0), 0x7F0D_0FFC);
        assert_ne!(c.read(reg::CAUSE, 0) & cause::BD, 0);
    }
}
