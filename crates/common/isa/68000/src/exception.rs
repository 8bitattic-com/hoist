//! The exceptions that instructions do not raise themselves: interrupts,
//! trace, address errors, and `STOP` in user mode.
//!
//! They work on the register values as an array, so the interpreter's and
//! compiled code's registers do alike.

use crate::{A7, ADDRESS, COUNT, FC, FN, FV, FX, FZ, OSP, SYS, a, d, sys};
use hoist_ir::{Inst, Reg};

/// Cycles each takes.
pub const INTERRUPT_CYCLES: u32 = 44;
pub const TRACE_CYCLES: u32 = 34;
pub const PRIVILEGE_CYCLES: u32 = 34;
/// From the start of the access that failed.
const ADDRESS_ERROR_CYCLES: u32 = 58;

const ADDRESS_ERROR: u32 = 3;
const PRIVILEGE: u32 = 8;
const TRACE: u32 = 9;
const AUTOVECTOR: u32 = 24;

/// Memory, as exceptions use it.
pub trait Memory {
    fn write_word(&mut self, addr: u32, value: u16);
    fn read_word(&mut self, addr: u32) -> u16;
}

fn at(reg: Reg) -> usize {
    reg.0 as usize
}

/// The status register.
pub fn status(regs: &[u32]) -> u16 {
    crate::pack_sr(&|r| regs[at(r)])
}

/// Set the status register, taking the other stack pointer if S changes.
pub fn set_status(regs: &mut [u32], sr: u16) {
    let sr = sr as u32;
    for (i, reg) in [FC, FV, FZ, FN, FX].into_iter().enumerate() {
        regs[at(reg)] = sr >> i & 1;
    }
    set_system(regs, sr >> 8 & sys::MASK);
}

fn set_system(regs: &mut [u32], value: u32) {
    if (regs[at(SYS)] ^ value) & sys::S != 0 {
        regs.swap(at(A7), at(OSP));
    }
    regs[at(SYS)] = value;
}

/// Enter supervisor mode with the interrupt mask at `level`, push the
/// program counter and status, and give the handler's address. `None` when
/// the stack pointer is odd, which stops the CPU for good.
fn enter(
    regs: &mut [u32],
    mem: &mut impl Memory,
    pc: u32,
    vector: u32,
    level: u32,
    more: &[u16],
) -> Option<u32> {
    let sr = status(regs);
    set_system(regs, sys::S | level);
    let sp = &mut regs[at(A7)];
    if *sp & 1 != 0 {
        return None;
    }
    for &word in [pc as u16, (pc >> 16) as u16, sr].iter().chain(more) {
        *sp = sp.wrapping_sub(2);
        mem.write_word(*sp & ADDRESS, word);
    }
    let hi = mem.read_word(vector * 4) as u32;
    let lo = mem.read_word(vector * 4 + 2) as u32;
    Some((hi << 16 | lo) & ADDRESS)
}

/// The interrupt mask now.
fn mask(regs: &[u32]) -> u32 {
    regs[at(SYS)] & sys::IPL
}

/// Whether an interrupt of `level` is taken now.
pub fn takes(regs: &[u32], level: u32) -> bool {
    level > mask(regs) || level == 7
}

/// Take an interrupt of `level` (1 to 7) at `pc`, with the vector the
/// 68000 has for it.
pub fn interrupt(regs: &mut [u32], mem: &mut impl Memory, pc: u32, level: u32) -> Option<u32> {
    enter(regs, mem, pc, AUTOVECTOR + level, level, &[])
}

/// The trace exception, after an instruction that started with T set.
pub fn trace(regs: &mut [u32], mem: &mut impl Memory, pc: u32) -> Option<u32> {
    let level = mask(regs);
    enter(regs, mem, pc, TRACE, level, &[])
}

/// `STOP` at `pc` in user mode: a privilege violation.
pub fn stop(regs: &mut [u32], mem: &mut impl Memory, pc: u32) -> Option<u32> {
    let level = mask(regs);
    enter(regs, mem, pc, PRIVILEGE, level, &[])
}

/// A word access to an odd address, which the 68000 does not make.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fault {
    /// The address, as the bus was given it.
    pub addr: u32,
    pub write: bool,
    /// What it was to write.
    pub value: u32,
}

/// What an address error leaves of the instruction it stopped.
struct Stopped {
    /// The registers it had changed by then.
    regs: [u32; COUNT],
    /// The program counter pushed: how far fetching had got.
    pc: u32,
    /// The instruction register pushed.
    opcode: u16,
    /// The access was to the program: a fetch, or relative to the PC.
    program: bool,
}

/// How much `(An)+` and `-(An)` move their register.
fn step(long: bool) -> u32 {
    if long { 4 } else { 2 }
}

/// The bytes of extension words the operand `mode` and `reg` name, and of
/// them those the program counter has passed when the operand is read.
fn extension(mode: u32, reg: u32, long: bool) -> (u32, u32) {
    match (mode, reg) {
        (5 | 6, _) | (7, 2 | 3) => (2, 0),
        (7, 0) => (2, 2),
        (7, 1) => (4, 4),
        (7, 4) => (step(long), step(long)),
        // Stepping down by a word lets a fetch in first.
        (4, _) if !long => (0, 2),
        _ => (0, 0),
    }
}

/// An access to data stopped the instruction. `before` and `after` are the
/// registers around the whole of it, and `time` is when the access was.
fn stopped_at_data(
    inst: &Inst,
    word: &dyn Fn(u32) -> u16,
    before: &[u32],
    after: &[u32],
    fault: Fault,
    time: u32,
) -> Stopped {
    let Fault { write, value, .. } = fault;
    let pc = inst.addr;
    let opcode = word(pc);
    let op = opcode as u32;
    let (mode, reg) = (op >> 3 & 7, op & 7);
    let line = op >> 12;
    let mut s = Stopped {
        regs: std::array::from_fn(|i| before[i]),
        pc: pc + 2,
        opcode,
        program: mode == 7 && matches!(reg, 2 | 3),
    };
    let an = |n: u32| at(a(n));
    if matches!(line, 1..=3) {
        let long = line == 2;
        let (bytes, passed) = extension(mode, reg, long);
        let source = |regs: &mut [u32; COUNT]| match mode {
            3 => regs[an(reg)] = regs[an(reg)].wrapping_add(step(long)),
            4 => regs[an(reg)] = regs[an(reg)].wrapping_sub(step(long)),
            _ => {}
        };
        if !write {
            if mode != 3 || !long {
                source(&mut s.regs);
            }
            s.pc += passed;
            return s;
        }
        let (to_mode, to_reg) = (op >> 6 & 7, op >> 9 & 7);
        source(&mut s.regs);
        s.program = false;
        let memory = matches!(mode, 2..=6) || (mode == 7 && reg != 4);
        s.pc += 2 + bytes;
        if to_mode == 7 && to_reg == 1 && !memory {
            s.pc += 2;
        }
        if to_mode == 4 && !long {
            s.regs[an(to_reg)] = s.regs[an(to_reg)].wrapping_sub(2);
            s.opcode = word(inst.next_addr());
        }
        // A long's codes are set in two steps, and a value that did not
        // come from memory is written during them.
        let codes = [FN, FZ, FV, FC];
        if !long || memory || matches!(to_mode, 4 | 7) {
            for r in codes {
                s.regs[at(r)] = after[at(r)];
            }
            if long && memory && (matches!(to_mode, 2 | 3) || to_mode == 7 && to_reg == 1) {
                s.regs[at(FN)] = value >> 15 & 1;
                s.regs[at(FZ)] = (value & 0xFFFF == 0) as u32;
            }
        } else if to_mode > 4 {
            let high = match mode {
                0 => before[at(d(reg))] >> 16,
                1 => before[an(reg)] >> 16,
                _ => word(pc + 2) as u32,
            };
            s.regs[at(FN)] = high >> 15;
            s.regs[at(FZ)] = (high == 0) as u32;
        }
        return s;
    }
    let chk = line == 4 && op & 0x1C0 == 0x180;
    let long = (op >> 6 & 3 == 2 && !chk) || (op & 0x1C0 == 0x1C0 && matches!(line, 9 | 0xB | 0xD));
    // Pairs of operands in memory: CMPM, and ADDX and SUBX.
    if matches!(line, 9 | 0xB | 0xD) && op & 0x138 == 0x108 && op >> 6 & 3 != 3 {
        s.pc += 2;
        let other = op >> 9 & 7;
        let first = time == if line == 0xB { 0 } else { 2 };
        let up = |v: u32| v.wrapping_add(step(long));
        let down = |v: u32| v.wrapping_sub(step(long));
        match (line == 0xB, first) {
            (true, true) => s.regs[an(reg)] = s.regs[an(reg)].wrapping_add(2),
            (true, false) => s.regs[an(reg)] = up(s.regs[an(reg)]),
            (false, true) if long => {}
            (false, true) => s.regs[an(reg)] = down(s.regs[an(reg)]),
            (false, false) => {
                s.regs[an(reg)] = down(s.regs[an(reg)]);
                if !long {
                    s.regs[an(other)] = down(s.regs[an(other)]);
                }
            }
        }
        return s;
    }
    if line == 4 && op & 0xB80 == 0x880 && mode > 1 {
        // MOVEM.
        s.pc += 4 + extension(mode, reg, true).0;
        return s;
    }
    if line == 4 && (op & 0xFF8 == 0xE58 || op & 0xFC0 == 0xE40) {
        // UNLK and what else uses the stack.
        s.pc += 2;
        return s;
    }
    if line == 0 {
        // An immediate operand comes first.
        s.pc += step(long);
    }
    s.pc += extension(mode, reg, long).1;
    match mode {
        3 if !long => s.regs[an(reg)] = s.regs[an(reg)].wrapping_add(2),
        4 => s.regs[an(reg)] = s.regs[an(reg)].wrapping_sub(step(long)),
        _ => {}
    }
    s
}

/// How far into a long operand the 68000 starts: the lower word goes first
/// to and from memory below an address register, but for a source's.
fn lower_first(opcode: u16, write: bool) -> u32 {
    let op = opcode as u32;
    let long = match op >> 12 {
        2 => write && op & 0x1C0 == 0x100,
        4 => op & 0xFF8 == 0x8E0,
        9 | 0xD => op & 0x1F8 == 0x188,
        _ => false,
    };
    2 * long as u32
}

/// The address error an instruction ends in. `inst` was run, with `before`
/// the registers it started from and `regs` those it left; `fault` is the
/// access it could not make, or its jump to an odd address, `next`. `word`
/// reads code. Returns the handler's address (as [`interrupt`] does) and
/// the cycles the instruction and exception took, in place of `inst`'s own.
pub fn address_error(
    regs: &mut [u32],
    mem: &mut impl Memory,
    word: &dyn Fn(u32) -> u16,
    inst: &Inst,
    before: &[u32],
    fault: Option<Fault>,
    next: u32,
) -> (Option<u32>, u32) {
    let (stopped, time, addr, write) = match fault {
        Some(f) => {
            let time = inst.cycles - crate::access_time(f.addr);
            let s = stopped_at_data(inst, word, before, regs, f, time);
            (
                s,
                time,
                (f.addr & ADDRESS) + lower_first(word(inst.addr), f.write),
                f.write,
            )
        }
        None => {
            let opcode = word(inst.addr);
            let (call, branch) = (opcode & 0xFFC0 == 0x4E80, opcode & 0xFF00 == 0x6100);
            let pc = if call {
                inst.next_addr()
            } else if branch {
                next
            } else if opcode & 0xF000 == 0x5000 {
                inst.addr + 4
            } else {
                inst.addr + 2
            };
            // A loop's count is not stepped down.
            let kept = if opcode & 0xF000 == 0x5000 {
                before
            } else {
                &*regs
            };
            let s = Stopped {
                regs: std::array::from_fn(|i| kept[i]),
                pc,
                opcode,
                program: true,
            };
            // It is the first of the two fetches at the instruction's end
            // (a call pushes its return address between them).
            let time = match opcode >> 12 {
                5 | 6 if !branch => 2,
                _ => inst.cycles - if call { 16 } else { 8 },
            };
            (s, time, next, false)
        }
    };
    regs[..COUNT].copy_from_slice(&stopped.regs);
    let supervisor = regs[at(SYS)] & sys::S != 0;
    let code = if stopped.program { 2 } else { 1 } | (supervisor as u16) << 2;
    let access = (stopped.opcode & 0xFFE0) | (!write as u16) << 4 | code;
    let level = mask(regs);
    let more = [stopped.opcode, addr as u16, (addr >> 16) as u16, access];
    let to = enter(regs, mem, stopped.pc, ADDRESS_ERROR, level, &more);
    (to, time + ADDRESS_ERROR_CYCLES)
}

/// The address error of a jump to the odd address `addr`, for a console that
/// only notices once the instruction is done, `opcode` being whatever it has
/// for that. Its frame has `addr` as the program counter too. Returns the
/// handler's address and the cycles it takes on top of the instruction's.
pub fn odd_jump(
    regs: &mut [u32],
    mem: &mut impl Memory,
    opcode: u16,
    addr: u32,
) -> (Option<u32>, u32) {
    let supervisor = regs[at(SYS)] & sys::S != 0;
    let access = (opcode & 0xFFE0) | 0x12 | (supervisor as u16) << 2;
    let level = mask(regs);
    let more = [opcode, addr as u16, (addr >> 16) as u16, access];
    let to = enter(regs, mem, addr, ADDRESS_ERROR, level, &more);
    // The instruction's two fetches from there never happened.
    (to, ADDRESS_ERROR_CYCLES - 8)
}
