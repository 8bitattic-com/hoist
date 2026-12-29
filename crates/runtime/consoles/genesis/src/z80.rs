//! The Z80, which most games leave the sound to: its 8 KiB of RAM, its
//! window on the 68000's memory, and the lines the 68000 holds it by.
//!
//! It runs on the interpreter, up to the 68000's time whenever that touches
//! something of its, and at every line's start.

use crate::machine::Machine;
use hoist_interp::{Bus, Event, Registers, Scratch, execute};
use hoist_isa_z80::{self as isa, Timed};
use std::rc::Rc;

/// Master clocks in one of its cycles.
pub const CYCLE: u64 = 15;
/// How long the VDP holds its interrupt line: about 171.5 cycles, as measured
/// for BlastEm.
const INTERRUPT: u64 = 2573;
/// What an access to the 68000's bus costs it, on average, and the 68000,
/// which has to let go of it.
const WINDOW_WAIT: u64 = 3 * CYCLE;
const WINDOW_STOLEN: u64 = 11 * 7;

/// Its own state, which [`Machine`] takes out while it runs.
pub struct Cpu {
    pub regs: Registers,
    pub pc: u32,
    pub halted: bool,
    scratch: Scratch,
    /// The instructions its RAM's bytes last made, by address, with those
    /// bytes.
    decoded: Vec<Option<([u8; 4], Rc<Timed>)>>,
}

pub struct Z80 {
    pub ram: Box<[u8; 0x2000]>,
    cpu: Option<Box<Cpu>>,
    /// Up to when it has run, in master clocks.
    pub clock: u64,
    /// The 68000 asks for its bus.
    pub bus_request: bool,
    /// The 68000 holds it in reset.
    pub reset: bool,
    /// The upper 9 bits of the window's address.
    bank: u32,
    /// The interrupt line is down from the first to the second.
    interrupt: (u64, u64),
    /// Master clocks its window has taken from the 68000, not yet counted.
    pub stolen: u64,
}

impl Z80 {
    pub fn new() -> Z80 {
        let mut z = Z80 {
            ram: vec![0; 0x2000].try_into().expect("8 KiB"),
            cpu: Some(Box::new(Cpu {
                regs: Registers::new(isa::REGISTERS),
                pc: 0,
                halted: false,
                scratch: Scratch::default(),
                decoded: vec![None; 0x2000],
            })),
            clock: 0,
            bus_request: false,
            reset: true,
            bank: 0,
            interrupt: (0, 0),
            stolen: 0,
        };
        z.restart();
        z
    }

    /// What the reset line does. The window's address is not the Z80's, and
    /// stays.
    pub fn restart(&mut self) {
        let cpu = self.cpu.as_mut().expect("not running");
        cpu.pc = 0;
        cpu.halted = false;
        for r in [isa::I, isa::R, isa::R7, isa::IM, isa::IFF1, isa::IFF2] {
            cpu.regs.set(r, 0);
        }
        cpu.regs.set(isa::EI_PENDING, 0);
    }

    /// Its registers and where it is, for tools.
    pub fn state(&self) -> (&[u32], u32) {
        let cpu = self.cpu.as_ref().expect("not running");
        (cpu.regs.values(), cpu.pc)
    }

    /// Shift a bit into the window's address.
    pub fn set_bank(&mut self, v: u8) {
        self.bank = self.bank >> 1 | (v as u32 & 1) << 8;
    }

    /// The vertical interrupt comes at `t`.
    pub fn vint(&mut self, t: u64) {
        self.interrupt = (t, t + INTERRUPT);
    }

    /// Whether the 68000 has its bus at `t`.
    pub fn granted(&self, t: u64) -> bool {
        self.bus_request && !self.reset && t >= self.clock
    }
}

impl Machine {
    /// Run the Z80 up to time `t`.
    pub fn run_z80(&mut self, t: u64) {
        if self.z80.reset || self.z80.bus_request {
            self.z80.clock = self.z80.clock.max(t);
            return;
        }
        if self.z80.clock >= t {
            return;
        }
        let Some(mut cpu) = self.z80.cpu.take() else {
            // It is its own access that got here.
            return;
        };
        while self.z80.clock < t {
            self.step_z80(&mut cpu, t);
        }
        self.z80.cpu = Some(cpu);
    }

    fn step_z80(&mut self, cpu: &mut Cpu, until: u64) {
        let now = self.z80.clock;
        let (from, to) = self.z80.interrupt;
        let held = cpu.regs.get(isa::EI_PENDING) != 0;
        cpu.regs.set(isa::EI_PENDING, 0);
        let enabled = cpu.regs.get(isa::IFF1) != 0 && !held;
        if enabled && (from..to).contains(&now) {
            cpu.halted = false;
            let taken = isa::Z80.interrupt(cpu.pc, cpu.regs.get(isa::IM), 0xFF);
            self.run_timed(cpu, &taken);
            return;
        }
        if cpu.halted {
            // Nothing happens until the interrupt, or for now.
            let wake = if enabled && from > now { from } else { until };
            let each = isa::HALT_CYCLES as u64 * CYCLE;
            let n = (wake.min(until) - now).div_ceil(each);
            self.z80.clock += n * each;
            let r = cpu.regs.get(isa::R).wrapping_add(n as u32);
            cpu.regs.set(isa::R, r);
            return;
        }
        let pc = cpu.pc;
        if pc < 0x4000 {
            let at = |i: u32| self.z80.ram[(pc + i) as usize & 0x1FFF];
            let bytes = [at(0), at(1), at(2), at(3)];
            let slot = &mut cpu.decoded[pc as usize & 0x1FFF];
            let inst = match slot {
                Some((b, inst)) if *b == bytes && inst.inst.addr == pc => inst.clone(),
                _ => {
                    let inst = isa::Z80.lift_timed(pc, &mut |a| {
                        // Only RAM's: code running out of it is not real.
                        self.z80.ram[a as usize & 0x1FFF]
                    });
                    let inst = Rc::new(inst);
                    *slot = Some((bytes, inst.clone()));
                    inst
                }
            };
            self.run_timed(cpu, &inst);
        } else {
            // Code in the window is slow, and rare.
            let inst = isa::Z80.lift_timed(pc, &mut |a| self.z80_read(a, now));
            self.run_timed(cpu, &inst);
        }
    }

    fn run_timed(&mut self, cpu: &mut Cpu, timed: &Timed) {
        let mut bus = Z80Bus {
            m: self,
            times: &timed.accesses,
            at: 0,
        };
        let out = execute(&timed.inst, &mut cpu.regs, &mut bus, &mut cpu.scratch);
        cpu.pc = out.next_pc & 0xFFFF;
        cpu.halted = out.event == Event::Halt;
        self.z80.clock += out.cycles as u64 * CYCLE;
    }

    /// Wait for the 68000's bus at `t`, if a transfer to the VDP has it.
    /// Returns when the Z80 gets it.
    fn z80_window(&mut self, t: u64) -> u64 {
        let (from, to) = self.transfer_time;
        let wait = if (from..to).contains(&t) { to - t } else { 0 };
        let wait = (wait + WINDOW_WAIT).next_multiple_of(CYCLE);
        self.z80.clock += wait;
        self.z80.stolen += WINDOW_STOLEN;
        t + wait
    }

    fn z80_read(&mut self, addr: u32, t: u64) -> u8 {
        match addr & 0xFFFF {
            0x0000..0x4000 => self.z80.ram[addr as usize & 0x1FFF],
            0x4000..0x6000 => {
                self.sound.run(t);
                self.sound.ym.read(t)
            }
            0x7F00..0x8000 => {
                let t = self.z80_window(t);
                self.read_vdp(addr & 0x1E, t).0.to_be_bytes()[addr as usize & 1]
            }
            0x8000.. => {
                self.z80_window(t);
                let at = self.z80.bank << 15 | addr & 0x7FFF;
                match at >> 16 {
                    // It can't read the 68000's RAM, or its own again.
                    0xA0.. => 0xFF,
                    _ => self.read_plain(at & !1).to_be_bytes()[at as usize & 1],
                }
            }
            _ => 0xFF,
        }
    }

    fn z80_write(&mut self, addr: u32, v: u8, t: u64) {
        match addr & 0xFFFF {
            0x0000..0x4000 => self.z80.ram[addr as usize & 0x1FFF] = v,
            0x4000..0x6000 => {
                self.sound.run(t);
                self.sound.ym.write(t, addr & 3, v);
            }
            0x6000..0x6100 => self.z80.set_bank(v),
            0x7F00..0x8000 => {
                let t = self.z80_window(t);
                self.write_vdp(addr & 0x1F, v as u16 * 0x101, true, t);
            }
            0x8000.. => {
                self.z80_window(t);
                let at = self.z80.bank << 15 | addr & 0x7FFF;
                match at >> 16 {
                    0x00..0x40 => {
                        let v = v as u16 * 0x101;
                        self.cart.write(at, v, Some(at & 1));
                    }
                    0xE0.. => {
                        self.ram[at as usize & 0xFFFF] = v;
                        self.replan = true;
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
}

/// The Z80's memory while an instruction runs, which knows when each of its
/// accesses is.
struct Z80Bus<'a> {
    m: &'a mut Machine,
    times: &'a [u32],
    at: usize,
}

impl Z80Bus<'_> {
    fn time(&mut self) -> u64 {
        let t = self.times.get(self.at).copied().unwrap_or(0);
        self.at += 1;
        // Its clock is still the instruction's start, and any waits.
        self.m.z80.clock + t as u64 * CYCLE
    }
}

impl Bus for Z80Bus<'_> {
    fn read8(&mut self, addr: u32) -> u8 {
        let t = self.time();
        self.m.z80_read(addr, t)
    }

    fn write8(&mut self, addr: u32, v: u8) {
        let t = self.time();
        self.m.z80_write(addr, v, t);
    }

    /// Nothing is on its ports.
    fn call(&mut self, _func: u16, _args: &[u32]) -> u32 {
        self.time();
        0xFF
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cart::Cartridge;

    fn machine(program: &[(usize, &[u8])]) -> Machine {
        let mut rom = vec![0; 0x1000];
        rom[0x100..0x104].copy_from_slice(b"SEGA");
        let mut m = Machine::new(Cartridge::new(&rom).unwrap());
        for (at, code) in program {
            m.z80.ram[*at..at + code.len()].copy_from_slice(code);
        }
        m.z80.reset = false;
        m
    }

    #[test]
    fn a_handler_runs_once_for_each_interrupt() {
        // It turns interrupts back on as it returns, about 200 cycles after it came.
        let mut m = machine(&[
            (0, &[0xED, 0x56, 0xFB, 0x18, 0xFE]), // im 1; ei; jr $
            (
                0x38,
                &[
                    0x21, 0x00, 0x10, 0x34, // ld hl,$1000; inc (hl)
                    0x06, 0x0C, 0x10, 0xFE, // ld b,12; djnz $
                    0xFB, 0xC9, // ei; ret
                ],
            ),
        ]);
        for n in 1..=5 {
            let t = n * 262 * crate::vdp::LINE;
            m.run_z80(t);
            m.z80.vint(t);
            m.run_z80(t + 10 * crate::vdp::LINE);
            assert_eq!(m.z80.ram[0x1000] as u64, n);
        }
    }

    #[test]
    fn its_reset_leaves_the_window_where_it_was() {
        let mut m = machine(&[]);
        (0..9).for_each(|bit| m.z80.set_bank((0x155u32 >> bit) as u8 & 1));
        m.z80.restart();
        assert_eq!(m.z80.bank, 0x155);
    }
}
