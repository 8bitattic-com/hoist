//! The R3000A (lifted by `hoist-isa-r3000`) on the PlayStation: what
//! fetching costs, interrupts, the interpreter, and loading a program
//! (`PS-X EXE`) straight into RAM for tests.

use crate::machine::{Machine, PAGE, RAM_SIZE};
use hoist_core::files::CodePage;
use hoist_core::pages::Copies;
use hoist_core::{Loc, RAM_SPACE};
use hoist_interp::{Event, Registers, Scratch, execute};
use hoist_ir::{Inst, Isa, Reg};
use hoist_isa_r3000::{self as isa, R3000};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

/// Where the BIOS's shell starts. A program loaded for a test starts there instead.
pub const SHELL: u32 = 0x8003_0000;

/// Extra cycles fetching an instruction costs at `pc`: nothing from the
/// cache (code in KUSEG and KSEG0), more from uncached RAM and ROM.
pub fn fetch_cost(pc: u32) -> u32 {
    match (pc >> 29, is_bios(pc)) {
        (5, true) => 12,
        (5, false) => 4,
        _ => 0,
    }
}

pub fn is_bios(pc: u32) -> bool {
    (0x1FC0_0000..0x1FC8_0000).contains(&(pc & 0x1FFF_FFFF))
}

/// Whether `pc` runs from RAM.
pub fn is_ram(pc: u32) -> bool {
    pc & 0x1FFF_FFFF < (RAM_SIZE * 4) as u32
}

/// Lift the instruction at `pc`, with what fetching it costs.
pub fn lift(pc: u32, fetch: &mut dyn FnMut(u32) -> u8) -> Inst {
    let mut inst = R3000.lift(pc, fetch);
    inst.cycles += fetch_cost(pc) * (inst.len / 4);
    inst
}

/// Where code at `pc` is, in traces, misses and labels: space 0 for the
/// BIOS, [`RAM_SPACE`] for RAM; the address is the CPU's.
pub fn loc(pc: u32) -> Loc {
    Loc {
        space: if is_bios(pc) { 0 } else { RAM_SPACE },
        addr: pc,
    }
}

/// Register access shared by the interpreter's registers and compiled code's array.
pub trait RegFile {
    fn get(&self, r: Reg) -> u32;
    fn set(&mut self, r: Reg, v: u32);
}

impl RegFile for Registers {
    fn get(&self, r: Reg) -> u32 {
        Registers::get(self, r)
    }
    fn set(&mut self, r: Reg, v: u32) {
        Registers::set(self, r, v)
    }
}

impl<const N: usize> RegFile for [u32; N] {
    fn get(&self, r: Reg) -> u32 {
        self[r.0 as usize]
    }
    fn set(&mut self, r: Reg, v: u32) {
        self[r.0 as usize] = v;
    }
}

/// At an instruction boundary: show the interrupt line in the cause
/// register, and take the interrupt if it is enabled. Returns where the CPU
/// goes, if it does.
pub fn interrupt(regs: &mut impl RegFile, m: &mut Machine, pc: u32) -> Option<u32> {
    let mut cause = regs.get(isa::CAUSE) & !isa::cause::IP_HW;
    if m.irq_line() {
        cause |= isa::cause::IP_HW;
    }
    regs.set(isa::CAUSE, cause);
    let sr = regs.get(isa::SR);
    if sr & isa::sr::IEC == 0 || sr & cause & 0x700 == 0 {
        return None;
    }
    // A GTE command about to run does run: the BIOS's handler skips it on
    // the way back.
    let w = u32::from_le_bytes([0, 1, 2, 3].map(|i| m.peek(pc.wrapping_add(i))));
    if isa::is_gte_command(w) {
        m.gte.command(w & 0x01FF_FFFF);
        m.clock += isa::gte_cycles(w) as u64;
    }
    regs.set(isa::EPC, pc);
    regs.set(isa::CAUSE, isa::raise_cause(cause, isa::exc::INTERRUPT));
    regs.set(isa::SR, isa::enter_exception(sr));
    Some(isa::vector(sr))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CpuError {
    Illegal { pc: u32, word: u32 },
}

impl std::fmt::Display for CpuError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CpuError::Illegal { pc, word } => {
                write!(f, "illegal instruction {word:#010x} at {pc:#010x}")
            }
        }
    }
}

/// How far a call to run a frame got.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Progress {
    Frame,
    /// Stopped to wait for disc sectors from the host.
    Media,
}

/// A `PS-X EXE` program.
#[derive(Clone)]
pub struct Exe {
    pub pc: u32,
    pub gp: u32,
    pub addr: u32,
    pub data: Vec<u8>,
    pub bss: (u32, u32),
    pub stack: u32,
}

impl Exe {
    pub fn parse(bytes: &[u8]) -> Option<Exe> {
        if !bytes.starts_with(b"PS-X EXE") || bytes.len() < 0x800 {
            return None;
        }
        let w = |o: usize| u32::from_le_bytes(bytes[o..o + 4].try_into().unwrap_or_default());
        let size = w(0x1C) as usize;
        let data = bytes
            .get(0x800..0x800 + size)
            .unwrap_or(&bytes[0x800..])
            .to_vec();
        let stack = if w(0x30) != 0 {
            w(0x30).wrapping_add(w(0x34))
        } else {
            0
        };
        Some(Exe {
            pc: w(0x10),
            gp: w(0x14),
            addr: w(0x18),
            data,
            bss: (w(0x28), w(0x2C)),
            stack,
        })
    }
}

/// RAM as it was while code ran, for a build: a new snapshot is taken
/// whenever code runs whose bytes differ from the last one's.
#[derive(Default)]
pub struct CodeLog {
    pub images: Vec<Vec<u8>>,
    /// Instructions run in RAM while each image was current.
    pub ran: Vec<HashSet<u32>>,
    /// Most images kept; past it, code is noted against the last.
    pub limit: usize,
}

impl CodeLog {
    fn note(&mut self, m: &Machine, pc: u32, len: u32) {
        let fresh = match self.images.last() {
            None => true,
            Some(img) => (0..len).step_by(4).any(|o| {
                let a = (pc.wrapping_add(o) & 0x1F_FFFC) as usize;
                img[a..a + 4] != m.ram[a..a + 4]
            }),
        };
        if fresh && self.images.len() < self.limit.max(1) {
            self.images.push(m.ram.clone());
            self.ran.push(HashSet::new());
        }
        if let Some(r) = self.ran.last_mut() {
            r.insert(pc);
        }
    }
}

/// Pages of RAM that code ran from, as they were then: a module keeps them
/// for the code its interpreter runs, so a build can compile that code.
pub struct PageLog {
    copies: Copies,
    /// Which words of each kept page ran, a bit each, so `ran` lists each once.
    seen: Vec<[u64; 16]>,
    /// Pages kept and instructions noted so far: a cheap sign of change.
    pub changes: u64,
}

impl Default for PageLog {
    fn default() -> Self {
        PageLog {
            copies: Copies::new(Self::LIMIT, Self::COPIES),
            seen: Vec::new(),
            changes: 0,
        }
    }
}

impl PageLog {
    /// Most pages kept: 4 MiB, twice RAM.
    const LIMIT: usize = 1024;
    /// Most copies kept of one page.
    const COPIES: usize = 32;

    pub fn pages(&self) -> &[CodePage] {
        &self.copies.pages
    }

    fn note(&mut self, m: &Machine, pc: u32, len: u32) {
        let here = len.min(PAGE - (pc & (PAGE - 1)));
        let Some(i) = self.keep(m, pc, here) else {
            return;
        };
        // A delay slot on the next page: keep that page too.
        let last = pc.wrapping_add(len - 4);
        if (last ^ pc) & !(PAGE - 1) != 0 && self.keep(m, last, 4).is_none() {
            return;
        }
        let w = ((pc & (PAGE - 1)) >> 2) as usize;
        let bits = &mut self.seen[i][w >> 6];
        if *bits >> (w & 63) & 1 == 0 {
            *bits |= 1 << (w & 63);
            self.copies.pages[i].ran.push(pc);
            self.changes += 1;
        }
    }

    /// The copy of the page holding the `len` bytes of code at `addr`, by
    /// where it is in RAM. `None` once there are too many.
    fn keep(&mut self, m: &Machine, addr: u32, len: u32) -> Option<usize> {
        let phys = (addr as usize & (RAM_SIZE - 1)) & !3;
        let base = phys & !(PAGE as usize - 1);
        let bytes = &m.ram[base..base + PAGE as usize];
        let page = || CodePage {
            addr: addr & !(PAGE - 1),
            bytes: bytes.to_vec(),
            ran: Vec::new(),
        };
        let off = phys - base;
        if let Some(code) = bytes.get(off..off + len as usize)
            && let Some(i) = self.copies.last(base as u32, off, code)
        {
            return Some(i);
        }
        let now = |b: usize| bytes.get(b).copied();
        let i = self
            .copies
            .copy(base as u32, off, len as usize, now, page)?;
        if i == self.seen.len() {
            self.seen.push([0; 16]);
            self.changes += 1;
        }
        Some(i)
    }
}

/// The console with an interpreting CPU.
pub struct Ps1 {
    pub machine: Machine,
    pub regs: Registers,
    pub pc: u32,
    cache: HashMap<u32, (u64, Rc<Inst>)>,
    scratch: Scratch,
    /// Every instruction the interpreter ran, when set.
    pub trace: Option<HashSet<Loc>>,
    /// RAM snapshots for a build, when set.
    pub code_log: Option<CodeLog>,
    /// Pages of the RAM code the interpreter ran, when set.
    pub page_log: Option<PageLog>,
    /// A program to start in place of the BIOS's shell.
    pub exe: Option<Exe>,
    /// Copy what the game prints through the BIOS to `machine.tty`.
    pub tty: bool,
}

impl Ps1 {
    pub fn new(machine: Machine) -> Ps1 {
        let mut regs = Registers::new(isa::REGISTERS);
        regs.set(isa::SR, isa::sr::BEV);
        Ps1 {
            machine,
            regs,
            pc: isa::RESET,
            cache: HashMap::new(),
            scratch: Scratch::default(),
            trace: None,
            code_log: None,
            page_log: None,
            exe: None,
            tty: false,
        }
    }

    fn words(&self, pc: u32) -> u64 {
        let w =
            |a: u32| u32::from_le_bytes([0, 1, 2, 3].map(|i| self.machine.peek(a.wrapping_add(i))));
        w(pc) as u64 | (w(pc.wrapping_add(4)) as u64) << 32
    }

    fn lifted(&mut self, pc: u32) -> Rc<Inst> {
        let key = self.words(pc);
        if let Some((k, inst)) = self.cache.get(&pc)
            && *k == key
        {
            return inst.clone();
        }
        let m = &self.machine;
        let inst = Rc::new(lift(pc, &mut |a| m.peek(a)));
        self.cache.insert(pc, (key, inst.clone()));
        inst
    }

    /// Start the waiting program, if the BIOS has reached its shell.
    fn start_exe(&mut self) {
        if self.pc != SHELL {
            return;
        }
        let Some(exe) = self.exe.take() else { return };
        let m = &mut self.machine;
        for (i, b) in exe.data.iter().enumerate() {
            let a = (exe.addr as usize + i) & (RAM_SIZE - 1);
            m.ram[a] = *b;
        }
        for i in 0..exe.bss.1 {
            m.ram[(exe.bss.0.wrapping_add(i)) as usize & (RAM_SIZE - 1)] = 0;
        }
        self.regs.set(isa::gpr(28), exe.gp);
        if exe.stack != 0 {
            self.regs.set(isa::SP, exe.stack);
            self.regs.set(isa::gpr(30), exe.stack);
        }
        self.pc = exe.pc;
    }

    /// Note what the game prints through the BIOS's `putchar`.
    fn print(&mut self) {
        let f = self.regs.get(isa::gpr(9));
        if (self.pc == 0xA0 && f == 0x3C) || (self.pc == 0xB0 && f == 0x3D) {
            let c = self.regs.get(isa::gpr(4)) as u8;
            self.machine.tty.push(c);
        }
    }

    /// Run one instruction (a branch with its delay slot).
    pub fn step(&mut self) -> Result<(), CpuError> {
        self.start_exe();
        if self.tty {
            self.print();
        }
        self.machine.isolated = self.regs.get(isa::SR) & isa::sr::ISC != 0;
        let pc = self.pc;
        let inst = self.lifted(pc);
        if let Some(t) = &mut self.trace {
            t.insert(loc(pc));
        }
        if let Some(log) = &mut self.code_log
            && is_ram(pc)
        {
            log.note(&self.machine, pc, inst.len);
        }
        if let Some(log) = &mut self.page_log
            && is_ram(pc)
        {
            log.note(&self.machine, pc, inst.len);
        }
        self.machine.clock += inst.cycles as u64;
        let modes = (self.regs.get(isa::SR), self.regs.get(isa::CAUSE));
        let out = execute(&inst, &mut self.regs, &mut self.machine, &mut self.scratch);
        if (self.regs.get(isa::SR), self.regs.get(isa::CAUSE)) != modes {
            // Interrupts may now be taken.
            self.machine.replan = true;
        }
        if out.event == Event::Illegal {
            let word = self.words(pc) as u32;
            return Err(CpuError::Illegal { pc, word });
        }
        self.pc = out.next_pc;
        Ok(())
    }

    /// Run until the frame is done (a vertical blank), or the drive waits
    /// for the host.
    pub fn run_frame(&mut self) -> Result<Progress, CpuError> {
        self.machine.frame_done = false;
        let mut budget = 0;
        loop {
            if self.machine.clock >= budget || self.machine.replan {
                self.machine.replan = false;
                self.machine.sync();
                if self.machine.media_wait() {
                    return Ok(Progress::Media);
                }
                if self.machine.frame_done {
                    return Ok(Progress::Frame);
                }
                if let Some(pc) = interrupt(&mut self.regs, &mut self.machine, self.pc) {
                    self.pc = pc;
                }
                budget = self.machine.due();
            }
            self.step()?;
        }
    }
}
