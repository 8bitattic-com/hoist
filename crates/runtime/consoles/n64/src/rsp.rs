//! The RSP: its memories, registers and DMA ([`Sp`]), and its core
//! ([`RspCore`]), which runs its code compiled ([`crate::rsp_rec`]) where a
//! build compiled it, and on the interpreter otherwise, with the vector
//! unit ([`crate::vu`]) behind the lifted code's calls.

use crate::code::PageLog;
use crate::rdp::Dp;
use crate::rec::{Words, word_sets};
use crate::rsp_rec::{HALTED, RspCtx, RspProgram};
use crate::vu::Vu;
use hoist_interp::{Bus, Event, Registers, Scratch, execute};
use hoist_ir::{Inst, Isa, Size};
use hoist_isa_rsp::{self as isa, Rsp};
use std::rc::Rc;

/// What a status write asks of the MI's SP interrupt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Irq {
    None,
    Set,
    Clear,
}

pub struct Sp {
    pub dmem: Vec<u8>,
    pub imem: Vec<u8>,
    /// Where the next DMA starts, as written.
    mem_addr: u32,
    dram_addr: u32,
    /// Where the last DMA got to, in the RSP's memory and in RDRAM: what
    /// the address registers read as.
    reached: (u32, u32),
    /// The last DMA's length register, as it reads after the transfer.
    len: u32,
    /// Halt, broke, single step, interrupt on break, and the 8 signals (bits 7 to 14).
    pub status: u32,
    semaphore: bool,
    pub pc: u32,
    /// RDRAM DMA wrote since the console last looked: `(address, length)`.
    pub written: Vec<(u32, u32)>,
    /// How many times IMEM has been written: compiled code checked against
    /// it is good while this is the count it was checked at.
    pub imem_generation: u32,
}

pub mod status {
    pub const HALT: u32 = 1 << 0;
    pub const BROKE: u32 = 1 << 1;
    pub const SSTEP: u32 = 1 << 5;
    pub const INTR_BREAK: u32 = 1 << 6;
}

impl Sp {
    pub fn new() -> Sp {
        Sp {
            dmem: vec![0; 0x1000],
            imem: vec![0; 0x1000],
            mem_addr: 0,
            dram_addr: 0,
            reached: (0, 0),
            len: 0,
            status: status::HALT,
            semaphore: false,
            pc: 0,
            written: Vec::new(),
            imem_generation: 1,
        }
    }

    /// Something wrote IMEM.
    pub fn imem_written(&mut self) {
        self.imem_generation = self.imem_generation.wrapping_add(1).max(1);
    }

    /// The memory at `addr` (in 0x04000000-0x04001FFF): DMEM, then IMEM.
    pub fn mem(&mut self, addr: u32) -> (&mut [u8], usize) {
        let a = (addr & 0xFFF) as usize;
        if addr & 0x1000 == 0 {
            (&mut self.dmem, a)
        } else {
            (&mut self.imem, a)
        }
    }

    pub fn read(&mut self, reg: u32) -> u32 {
        match reg {
            0x00 => self.reached.0,
            0x04 => self.reached.1,
            0x08 | 0x0C => self.len,
            0x10 => self.status,
            0x14 | 0x18 => 0,
            0x1C => {
                let s = self.semaphore as u32;
                self.semaphore = true;
                s
            }
            _ => 0,
        }
    }

    /// Write a register; DMA lengths move the bytes between RDRAM and the
    /// RSP's memory at once. Returns what to do with the SP interrupt.
    pub fn write(&mut self, reg: u32, v: u32, rdram: &mut [u8]) -> Irq {
        match reg {
            0x00 => self.mem_addr = v & 0x1FF8,
            0x04 => self.dram_addr = v & 0xFF_FFF8,
            0x08 => self.dma(v, rdram, true),
            0x0C => self.dma(v, rdram, false),
            0x10 => return self.write_status(v),
            0x1C => self.semaphore = false,
            _ => {}
        }
        Irq::None
    }

    fn write_status(&mut self, v: u32) -> Irq {
        let mut s = self.status;
        let pair = |s: &mut u32, clear: u32, set: u32, bit: u32| {
            if v & clear != 0 && v & set == 0 {
                *s &= !bit;
            }
            if v & set != 0 && v & clear == 0 {
                *s |= bit;
            }
        };
        pair(&mut s, 1 << 0, 1 << 1, status::HALT);
        if v & (1 << 2) != 0 {
            s &= !status::BROKE;
        }
        pair(&mut s, 1 << 5, 1 << 6, status::SSTEP);
        pair(&mut s, 1 << 7, 1 << 8, status::INTR_BREAK);
        for sig in 0..8 {
            pair(
                &mut s,
                1 << (9 + sig * 2),
                1 << (10 + sig * 2),
                1 << (7 + sig),
            );
        }
        self.status = s;
        match (v & (1 << 3) != 0, v & (1 << 4) != 0) {
            (true, false) => Irq::Clear,
            (false, true) => Irq::Set,
            _ => Irq::None,
        }
    }

    /// A DMA of `count` rows of `len` bytes, `skip` bytes apart in RDRAM.
    /// Past the end of RDRAM it reads zeros, and writes nothing.
    fn dma(&mut self, v: u32, rdram: &mut [u8], to_rsp: bool) {
        let len = ((v & 0xFFF) | 7) + 1;
        let count = (v >> 12 & 0xFF) + 1;
        let skip = v >> 20 & 0xFF8;
        let mut mem = self.mem_addr;
        let mut dram = self.dram_addr;
        for row in 0..count {
            for i in (0..len).step_by(8) {
                let m = (mem & 0x1000 | (mem + i) & 0xFFF) as usize & 0x1FFF;
                let d = (dram + i) as usize & 0xFF_FFF8;
                let ram = rdram.get_mut(d..d + 8);
                let (sp, a) = if m & 0x1000 == 0 {
                    (&mut self.dmem, m & 0xFFF)
                } else {
                    (&mut self.imem, m & 0xFFF)
                };
                let sp = &mut sp[a..a + 8];
                match ram {
                    Some(ram) if to_rsp => sp.copy_from_slice(ram),
                    Some(ram) => ram.copy_from_slice(sp),
                    None if to_rsp => sp.fill(0),
                    None => {}
                }
            }
            if !to_rsp {
                self.written.push((dram, len));
            }
            mem = mem & 0x1000 | (mem + len) & 0xFFF;
            // The last row's skip is left out.
            let skip = if row + 1 < count { skip } else { 0 };
            dram = (dram + len + skip) & 0xFF_FFF8;
        }
        if to_rsp && self.mem_addr & 0x1000 != 0 {
            self.imem_written();
        }
        self.reached = (mem, dram);
        // Reads back as the last row's length, with a count of 0, done.
        self.len = 0xFF8 | (skip << 20);
    }
}

impl Default for Sp {
    fn default() -> Self {
        Sp::new()
    }
}

/// What running the RSP did that the rest of the console must see.
#[derive(Debug, Default, Clone, Copy)]
pub struct Events {
    /// Set or clear the SP interrupt.
    pub sp_irq: Option<bool>,
    /// The RDP reached a full sync.
    pub dp_irq: bool,
}

/// The RSP's view of the console while it runs: DMEM through its loads
/// and stores, and the SP's and DP's registers through coprocessor 0.
pub(crate) struct RspBus<'a> {
    pub sp: &'a mut Sp,
    pub dp: &'a mut Dp,
    pub vu: &'a mut Vu,
    pub rdram: &'a mut [u8],
    pub events: &'a mut Events,
}

impl Bus for RspBus<'_> {
    fn read8(&mut self, addr: u32) -> u8 {
        self.sp.dmem[(addr & 0xFFF) as usize]
    }

    fn write8(&mut self, addr: u32, value: u8) {
        self.sp.dmem[(addr & 0xFFF) as usize] = value;
    }

    fn read(&mut self, addr: u32, size: Size) -> u32 {
        (0..size.bytes()).fold(0, |v, i| v << 8 | self.read8(addr.wrapping_add(i)) as u32)
    }

    fn write(&mut self, addr: u32, size: Size, value: u32) {
        let n = size.bytes();
        for i in 0..n {
            self.write8(addr.wrapping_add(i), (value >> (8 * (n - 1 - i))) as u8);
        }
    }

    fn call(&mut self, func: u16, args: &[u32]) -> u32 {
        let arg = |i: usize| args.get(i).copied().unwrap_or(0);
        match func {
            isa::COP0_READ => match arg(0) {
                n @ 0..=7 => self.sp.read(n * 4),
                n => self.dp.read((n - 8) * 4),
            },
            isa::COP0_WRITE => {
                match arg(0) {
                    n @ 0..=7 => match self.sp.write(n * 4, arg(1), self.rdram) {
                        Irq::Set => self.events.sp_irq = Some(true),
                        Irq::Clear => self.events.sp_irq = Some(false),
                        Irq::None => {}
                    },
                    n => {
                        if self
                            .dp
                            .write((n - 8) * 4, arg(1), self.rdram, &self.sp.dmem)
                        {
                            self.events.dp_irq = true;
                        }
                    }
                }
                0
            }
            isa::VU_READ => self.vu.read(arg(0)),
            isa::VU_WRITE => {
                self.vu.write(arg(0), arg(1));
                0
            }
            isa::VU_LOAD => {
                self.vu.load(arg(0), arg(1), &self.sp.dmem);
                0
            }
            isa::VU_STORE => {
                self.vu.store(arg(0), arg(1), &mut self.sp.dmem);
                0
            }
            isa::VU_OP => {
                self.vu.op(arg(0));
                0
            }
            isa::BREAK => {
                halt(self.sp, self.events);
                0
            }
            _ => 0,
        }
    }
}

/// The RSP's core: its registers and vector unit. Its PC is the SP's.
pub struct RspCore {
    pub regs: Registers,
    pub vu: Vu,
    cache: Vec<Option<(u64, Rc<Inst>)>>,
    scratch: Scratch,
    /// The compiled microcode, when a build made some.
    pub program: Option<RspProgram>,
    /// Each compiled variant's words.
    words: Vec<Words>,
    /// The IMEM generation each compiled variant was last found good at (0: never).
    checked: Vec<u32>,
    /// The IMEM generation none was found good at, for each word of IMEM.
    unfound: Vec<u32>,
}

impl Default for RspCore {
    fn default() -> Self {
        RspCore::new()
    }
}

impl RspCore {
    pub fn new() -> RspCore {
        RspCore {
            regs: Registers::new(isa::REGISTERS),
            vu: Vu::default(),
            cache: vec![None; 0x400],
            scratch: Scratch::default(),
            program: None,
            words: Vec::new(),
            checked: Vec::new(),
            unfound: vec![0; 0x400],
        }
    }

    /// Run `program` where it has code for what IMEM holds.
    pub fn set_program(&mut self, program: RspProgram) {
        self.checked = vec![0; program.variants.len()];
        self.unfound = vec![0; 0x400];
        self.words = word_sets(program.variants);
        self.program = Some(program);
    }

    fn lifted(&mut self, imem: &[u8], pc: u32) -> Rc<Inst> {
        let w = |a: u32| {
            let a = (a & 0xFFC) as usize;
            u32::from_be_bytes([imem[a], imem[a + 1], imem[a + 2], imem[a + 3]])
        };
        let key = (w(pc) as u64) << 32 | w(pc + 4) as u64;
        let slot = &mut self.cache[(pc >> 2) as usize & 0x3FF];
        if let Some((k, inst)) = slot
            && *k == key
        {
            return inst.clone();
        }
        let inst = Rc::new(Rsp.lift(pc, &mut |a| imem[(a & 0xFFF) as usize]));
        *slot = Some((key, inst.clone()));
        inst
    }

    /// Run up to `cycles` of the RSP's clock while it isn't halted,
    /// noting what the interpreter runs in `log`. Returns the cycles run.
    pub fn run(
        &mut self,
        sp: &mut Sp,
        dp: &mut Dp,
        rdram: &mut [u8],
        cycles: u64,
        events: &mut Events,
        mut log: Option<&mut PageLog>,
    ) -> u64 {
        let mut ran = 0;
        while ran < cycles && sp.status & status::HALT == 0 {
            if let Some(program) = self.program {
                let pc = sp.pc;
                let mut cx = RspCtx {
                    sp: &mut *sp,
                    dp: &mut *dp,
                    vu: &mut self.vu,
                    rdram: &mut *rdram,
                    events: &mut *events,
                    cycles: ran,
                    budget: cycles,
                    variants: program.variants,
                    words: &self.words,
                    checked: &mut self.checked,
                    unfound: &mut self.unfound,
                };
                let regs: &mut [u32; isa::COUNT] = self
                    .regs
                    .values_mut()
                    .try_into()
                    .expect("the RSP's registers");
                let out = (program.run)(&mut cx, regs, pc);
                let after = cx.cycles;
                if out != pc || after != ran {
                    ran = after;
                    sp.pc = out & 0xFFC;
                    if out & HALTED != 0 {
                        halt(sp, events);
                    }
                    continue;
                }
            }
            ran += self.step(sp, dp, rdram, events, log.as_deref_mut());
        }
        ran
    }

    /// Run one instruction (a branch with its delay slot) on the
    /// interpreter. Returns its cycles.
    fn step(
        &mut self,
        sp: &mut Sp,
        dp: &mut Dp,
        rdram: &mut [u8],
        events: &mut Events,
        log: Option<&mut PageLog>,
    ) -> u64 {
        let pc = sp.pc;
        let inst = self.lifted(&sp.imem, pc);
        if let Some(log) = log {
            log.note_imem(&sp.imem, pc, inst.len);
        }
        let mut bus = RspBus {
            sp: &mut *sp,
            dp: &mut *dp,
            vu: &mut self.vu,
            rdram: &mut *rdram,
            events: &mut *events,
        };
        let out = execute(&inst, &mut self.regs, &mut bus, &mut self.scratch);
        sp.pc = out.next_pc & 0xFFC;
        match out.event {
            Event::None => {}
            Event::Halt => halt(sp, events),
            // An instruction the RSP doesn't have: stop rather than run on.
            Event::Stop | Event::Illegal => sp.status |= status::HALT,
        }
        inst.cycles as u64
    }
}

/// `BREAK`: stop, and say so if asked to.
fn halt(sp: &mut Sp, events: &mut Events) {
    sp.status |= status::HALT | status::BROKE;
    if sp.status & status::INTR_BREAK != 0 {
        events.sp_irq = Some(true);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MEM_ADDR: u32 = 0x00;
    const DRAM_ADDR: u32 = 0x04;
    const TO_RSP: u32 = 0x08;
    const FROM_RSP: u32 = 0x0C;

    #[test]
    fn dma_addresses_read_as_where_it_got_to_and_stay_as_written() {
        let mut ram: Vec<u8> = (0..0x1000u32).map(|i| (i >> 3) as u8).collect();
        let mut sp = Sp::new();
        sp.write(MEM_ADDR, 0x20, &mut ram);
        sp.write(DRAM_ADDR, 0x80, &mut ram);
        // Three rows of 16 bytes, 8 apart.
        let rows = 8 << 20 | 2 << 12 | 15;
        for _ in 0..2 {
            sp.dmem.fill(0);
            sp.write(TO_RSP, rows, &mut ram);
            let got: Vec<u8> = sp.dmem[0x20..0x50].iter().copied().step_by(8).collect();
            assert_eq!(got, [0x10, 0x11, 0x13, 0x14, 0x16, 0x17]);
            // Not counting the last row's skip.
            assert_eq!(sp.read(MEM_ADDR), 0x50);
            assert_eq!(sp.read(DRAM_ADDR), 0x80 + 3 * 16 + 2 * 8);
            assert_eq!(sp.read(TO_RSP), 8 << 20 | 0xFF8);
        }
    }

    #[test]
    fn dma_past_the_end_of_rdram_reads_zeros_and_writes_nothing() {
        let mut ram = vec![7; 0x80_0000];
        let mut sp = Sp::new();
        sp.dmem.fill(9);
        sp.write(DRAM_ADDR, 0x7F_FFF8, &mut ram);
        sp.write(TO_RSP, 15, &mut ram);
        assert_eq!(sp.dmem[..8], [7; 8]);
        assert_eq!(sp.dmem[8..16], [0; 8]);
        sp.write(FROM_RSP, 15, &mut ram);
        assert_eq!(sp.read(DRAM_ADDR), 0x80_0008);
        sp.dmem.fill(9);
        sp.write(FROM_RSP, 15, &mut ram);
        assert_eq!(ram[0x7F_FFF8..], [9; 8]);
        assert_eq!(ram[..8], [7; 8], "not the start");
    }

    #[test]
    fn break_in_a_delay_slot_halts_at_the_branchs_target() {
        let mut sp = Sp::new();
        // j 0x100; break
        sp.imem[..8].copy_from_slice(&[0x08, 0, 0, 0x40, 0, 0, 0, 0x0D]);
        sp.status = status::INTR_BREAK;
        let mut events = Events::default();
        let (mut core, mut dp) = (RspCore::new(), Dp::default());
        core.run(&mut sp, &mut dp, &mut [], 100, &mut events, None);
        assert_eq!(sp.status, status::INTR_BREAK | status::HALT | status::BROKE);
        assert_eq!(events.sp_irq, Some(true));
        assert_eq!(sp.pc, 0x100);
    }
}
