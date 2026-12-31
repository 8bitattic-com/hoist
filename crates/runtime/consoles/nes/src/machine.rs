//! The NES around the CPU: memory map, controllers, OAM DMA, and the run loop
//! that drives the 6502 through the IR interpreter.
//!
//! Timing model: an instruction's base cycles are counted before its memory
//! accesses run, so a register access sees the PPU as of the end of the
//! instruction (where the 6502 does most of its reads and writes). Page
//! crossings and taken branches are added after. Compiled code uses the same
//! model, so the two agree cycle for cycle.

use crate::apu::Apu;
use crate::cart::{CartError, Cartridge};
use crate::ppu::Ppu;
use hoist_core::loc::LocHash;
use hoist_core::pages::PageLog;
use hoist_core::{Loc, Misses, Plugs, RAM_SPACE};
use hoist_interp::{Bus, Decoded, Event, RegFile, Registers, Scratch, execute};
use hoist_ir::{Inst, Isa};
use hoist_isa_6502::{self as cpu, Mos6502};
use std::collections::HashMap;

/// The controller's buttons in the bit order of [`Machine::set_buttons`]
/// masks, which is the order the pad shifts them out.
pub const BUTTONS: [&str; 8] = ["a", "b", "select", "start", "up", "down", "left", "right"];

/// Controllers there can be: the first two are in the ports themselves, or a
/// Four Score's with the others.
pub const PADS: usize = 4;
/// What goes into a port, by its number for the host. A Four Score has a plug
/// for each, which has two of its controllers: 0 and 2, and 1 and 3.
const PAD: u32 = 0;
const FOUR_SCORE: u32 = 1;
/// What each of the Four Score's plugs sends after them, the lowest bit first.
const SIGNATURES: [u32; 2] = [0x08, 0x04];

pub struct Machine {
    pub cart: Cartridge,
    pub ppu: Ppu,
    pub apu: Apu,
    pub ram: [u8; 0x800],
    pads: [u8; PADS],
    /// What is plugged in.
    plugs: Plugs<2, PADS>,
    /// What each port has left to send, the lowest bit first.
    shift: [u32; 2],
    strobe: bool,
    /// CPU cycles since power-on, including the instruction being run.
    pub cycles: u64,
}

impl Machine {
    pub fn new(cart: Cartridge) -> Self {
        let region = cart.header.region;
        let mut ppu = Ppu::of(region);
        ppu.clock_scanlines = cart.counts_scanlines();
        ppu.watched = cart.watches_fetches();
        ppu.tells_lines = cart.mmc5().is_some();
        let mut apu = Apu::of(region);
        apu.expansion = cart.sound();
        Machine {
            cart,
            ppu,
            apu,
            ram: [0; 0x800],
            pads: [0; PADS],
            plugs: Plugs::default(),
            shift: [0; 2],
            strobe: false,
            cycles: 0,
        }
    }

    /// Bring the PPU up to the current cycle.
    pub fn sync(&mut self) {
        let dots = self.cart.header.region.dots(self.cycles);
        self.ppu.run_to(dots, &mut self.cart);
    }

    /// Bring the sound chip up to the current cycle. DMC sample fetches it
    /// made on the way stall the CPU.
    pub fn sync_apu(&mut self) {
        self.apu.run_to(self.cycles, &self.cart);
        self.cycles += std::mem::take(&mut self.apu.stall);
    }

    /// Read RAM or cartridge memory without side effects (instruction fetch, tools).
    pub fn peek(&self, addr: u16) -> u8 {
        match addr {
            0..=0x1FFF => self.ram[addr as usize & 0x7FF],
            _ => self.cart.cpu_read(addr).unwrap_or(0),
        }
    }

    /// The `len` bytes of RAM from `addr`, if they are in one piece.
    pub(crate) fn ram_at(&self, addr: u16, len: usize) -> Option<&[u8]> {
        if addr < 0x2000 {
            self.ram.get(addr as usize & 0x7FF..)?.get(..len)
        } else {
            self.cart.ram_at(addr)?.get(..len)
        }
    }

    /// The buttons held on each controller, and what is plugged in:
    /// what outlives the console being switched off.
    pub fn controllers(&self) -> ([u8; PADS], Plugs<2, PADS>) {
        (self.pads, self.plugs)
    }

    pub fn set_controllers(&mut self, (pads, plugs): ([u8; PADS], Plugs<2, PADS>)) {
        self.pads = pads;
        self.plugs = plugs;
    }

    pub fn set_buttons(&mut self, controller: usize, mask: u8) {
        if let Some(pad) = self.pads.get_mut(controller) {
            *pad = mask;
            if self.strobe {
                self.load(controller % 2);
            }
        }
    }

    /// Put `device` into `port`, or leave it empty. It sends nothing until the
    /// game's next strobe.
    pub fn plug(&mut self, port: usize, device: Option<u32>) {
        if port < 2 && self.plugs.device(port) != device {
            self.plugs.plug(port as u32, device);
            self.shift[port] = 0;
            if self.strobe {
                self.load(port);
            }
        }
    }

    pub fn connect(&mut self, controller: u32, connected: bool) {
        self.plugs.connect(controller, connected);
    }

    /// The strobe has the devices in `port` take what is held.
    fn load(&mut self, port: usize) {
        let held = |n: usize| self.pads[n] as u32;
        // Ones follow what a device has to send.
        self.shift[port] = if self.plugs.device(port) == Some(FOUR_SCORE) {
            let two = [port, port + 2].map(|n| {
                let there = self.plugs.has(port, FOUR_SCORE, n);
                if there { held(n) } else { 0 }
            });
            two[0] | two[1] << 8 | SIGNATURES[port] << 16 | 0xFF << 24
        } else {
            held(port) | !0xFF
        };
    }

    fn read_pad(&mut self, port: usize) -> u8 {
        let four = self.plugs.device(port) == Some(FOUR_SCORE);
        if !four && !self.plugs.has(port, PAD, port) {
            // Nothing drives the data line.
            return 0x40;
        }
        if self.strobe {
            self.load(port);
        }
        let bit = self.shift[port] as u8 & 1;
        self.shift[port] = self.shift[port] >> 1 | 1 << 31;
        // The upper bits are open bus: on a console, the high byte of the address.
        bit | 0x40
    }

    /// The interrupt to take at this instruction boundary, if any: the NMI
    /// vector or the IRQ vector. The 6502 polls during an instruction's
    /// second-to-last cycle, so an edge in the last cycle waits for the next
    /// instruction. `irq_mask` is the I flag as the poll sees it (`CLI`,
    /// `SEI` and `PLP` change it only after the poll).
    pub fn poll(&mut self, irq_mask: bool) -> Option<u16> {
        self.sync();
        if self.apu.may_irq() || self.cycles >= self.apu.next_fetch() {
            self.sync_apu();
        }
        // Calibrated against blargg's ppu_vbl_nmi tests.
        let poll = self.cart.header.region.dots(self.cycles).saturating_sub(2);
        if let Some(t) = self.ppu.nmi_edge
            && t <= poll
        {
            self.ppu.nmi_edge = None;
            return Some(cpu::NMI_VECTOR);
        }
        if !irq_mask {
            let sound = self.apu.irq_at().is_some_and(|c| c < self.cycles);
            if self.cart.irq_at.is_some_and(|t| t <= poll) || sound {
                return Some(cpu::IRQ_VECTOR);
            }
        }
        None
    }

    /// The earliest CPU cycle at which [`Machine::poll`] or the end of the
    /// frame could find something new, so compiled code can run until then
    /// without looking. A lower bound: polling early only costs time.
    pub fn due(&self, irq_mask: bool) -> u64 {
        // The poll sees a PPU time `t` (dots) once two more have passed.
        let region = self.cart.header.region;
        let seen = |t: u64| region.cycles(t.saturating_add(2));
        let vblank = self.ppu.next_vblank_dot();
        let mut due = region.cycles(vblank).min(self.apu.next_fetch());
        if let Some(t) = self.ppu.nmi_edge {
            due = due.min(seen(t));
        }
        if !irq_mask {
            if let Some(t) = self.cart.irq_at {
                due = due.min(seen(t));
            } else if let Some(n) = self.cart.clocks_to_irq() {
                due = due.min(seen(self.ppu.scanline_clock_bound(n)));
            }
            let apu = self.apu.irq_at();
            due = due.min(apu.unwrap_or(self.apu.next_irq_bound()).saturating_add(1));
        }
        due
    }

    /// Push PC and P, set I and jump through `vector`: an interrupt's 7
    /// cycles. Returns the new PC.
    // Out of line, as it is rare and the poll before every instruction isn't.
    #[inline(never)]
    pub fn interrupt(&mut self, regs: &mut impl RegFile, pc: u16, vector: u16) -> u16 {
        self.cycles += cpu::INTERRUPT_CYCLES as u64;
        let mut s = regs.get(cpu::S);
        for v in [(pc >> 8) as u8, pc as u8, flags_p(regs)] {
            self.write8(0x100 | s, v);
            s = s.wrapping_sub(1) & 0xFF;
        }
        regs.set(cpu::S, s);
        regs.set(cpu::FI, 1);
        let lo = self.read8(vector as u32) as u16;
        let hi = self.read8(vector as u32 + 1) as u16;
        if vector == cpu::NMI_VECTOR {
            self.cart.restarts_lines();
        }
        lo | hi << 8
    }

    /// The sound chip's RAM, if the cartridge's battery keeps it, and whether
    /// the game has written it.
    pub fn battery_sound(&mut self) -> Option<(&mut [u8], &mut bool)> {
        let sound = self.apu.expansion.as_mut()?;
        sound.save().filter(|_| self.cart.has_battery())
    }

    /// Whether the cartridge's own sound chip has a register at `addr`.
    fn is_sound(&self, addr: u16) -> bool {
        (self.apu.expansion.as_ref()).is_some_and(|sound| sound.takes(addr))
    }

    /// Read a register of the cartridge's, or an MMC5's RAM.
    #[inline(never)]
    fn read_low(&mut self, addr: u16) -> u8 {
        let v = match addr {
            _ if self.is_sound(addr) => {
                self.sync_apu();
                self.apu.expansion.as_mut().and_then(|s| s.read(addr))
            }
            0x5204 if self.cart.mmc5().is_some() => {
                self.sync();
                Some(self.cart.mmc5_status())
            }
            _ => self.cart.low_read(addr, self.cycles),
        };
        v.unwrap_or((addr >> 8) as u8)
    }

    /// Write a register of the cartridge's, or an MMC5's RAM. Mapper
    /// registers can switch CHR banks or change the scanline IRQ: the picture
    /// chip must be up to date first.
    fn write_registers(&mut self, addr: u16, v: u8) {
        if self.apu.expansion.is_some() {
            self.write_sound(addr, v);
        }
        self.sync();
        self.cart.cpu_write(addr, v, self.cycles)
    }

    #[inline(never)]
    fn write_sound(&mut self, addr: u16, v: u8) {
        if self.is_sound(addr) {
            self.sync_apu();
            let cycles = self.apu.cycles;
            if let Some(sound) = &mut self.apu.expansion {
                sound.write(addr, v, cycles);
            }
        }
    }

    fn oam_dma(&mut self, page: u8) {
        // The CPU stalls for 513 cycles, or 514 when the DMA starts on an odd cycle.
        let stall = 513 + (self.cycles & 1);
        let base = (page as u16) << 8;
        for i in 0..256u16 {
            let v = self.read8((base + i) as u32);
            self.ppu.write_oam(v);
        }
        self.cart.restarts_lines();
        self.cycles += stall;
    }
}

impl Bus for Machine {
    fn read8(&mut self, addr: u32) -> u8 {
        let addr = addr as u16;
        match addr {
            0..=0x1FFF => self.ram[addr as usize & 0x7FF],
            0x2000..=0x3FFF => {
                self.sync();
                self.ppu.read_register(addr, &mut self.cart)
            }
            0x4016 => self.read_pad(0),
            0x4017 => self.read_pad(1),
            0x4015 => {
                self.sync_apu();
                // Bit 5 is not driven: it keeps the open-bus value.
                self.apu.read_status()
            }
            // Open bus: the high byte of the address is what the bus last held.
            0x4000..=0x401F => (addr >> 8) as u8,
            0x4020..=0x5FFF => self.read_low(addr),
            _ => self.cart.cpu_read(addr).unwrap_or((addr >> 8) as u8),
        }
    }

    fn write8(&mut self, addr: u32, v: u8) {
        let addr = addr as u16;
        match addr {
            0..=0x1FFF => self.ram[addr as usize & 0x7FF] = v,
            0x2000..=0x3FFF => {
                self.sync();
                self.ppu.write_register(addr, v, &mut self.cart);
            }
            0x4014 => self.oam_dma(v),
            0x4016 => {
                self.strobe = v & 1 != 0;
                if self.strobe {
                    self.load(0);
                    self.load(1);
                }
            }
            0x4000..=0x4013 | 0x4015 | 0x4017 => {
                self.sync_apu();
                self.apu.write(addr, v, &self.cart);
            }
            0x4018..=0x401F => {}
            0x6000..=0x7FFF => self.cart.cpu_write(addr, v, self.cycles),
            _ => self.write_registers(addr, v),
        }
    }
}

/// Why [`Nes::step`] could not continue.
#[derive(Debug, PartialEq, Eq)]
pub enum CpuError {
    Illegal { pc: u16, opcode: u8 },
}

impl std::fmt::Display for CpuError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CpuError::Illegal { pc, opcode } => {
                write!(f, "illegal opcode {opcode:02x} at {pc:04x}")
            }
        }
    }
}

pub struct Nes {
    pub machine: Machine,
    pub regs: Registers,
    pub pc: u16,
    /// The I flag as the next interrupt poll sees it.
    pub irq_mask: bool,
    scratch: Scratch,
    /// Lifted instructions, of ROM and of RAM.
    cache: HashMap<(u16, u16), Inst, LocHash>,
    ram_cache: Decoded<Inst>,
    /// What ran, with the pages of RAM it ran from, when compiled code runs
    /// the rest.
    pub misses: Option<Misses<PageLog>>,
}

impl Nes {
    /// Power on with `rom`: the reset sequence takes 7 cycles and reads the
    /// reset vector.
    pub fn new(rom: &[u8]) -> Result<Self, CartError> {
        let mut machine = Machine::new(Cartridge::new(rom)?);
        let lo = machine.read8(cpu::RESET_VECTOR as u32) as u16;
        let hi = machine.read8(cpu::RESET_VECTOR as u32 + 1) as u16;
        machine.cycles += 7;
        let mut regs = Registers::new(Mos6502.registers());
        regs.set(cpu::S, 0xFD);
        regs.set(cpu::FI, 1);
        Ok(Nes {
            machine,
            regs,
            pc: lo | hi << 8,
            irq_mask: true,
            scratch: Scratch::default(),
            cache: HashMap::default(),
            ram_cache: Decoded::default(),
            misses: None,
        })
    }

    /// Take an interrupt if one is due at this instruction boundary.
    pub fn poll(&mut self) -> bool {
        let Some(vector) = self.machine.poll(self.irq_mask) else {
            return false;
        };
        self.pc = self.machine.interrupt(&mut self.regs, self.pc, vector);
        self.irq_mask = true;
        true
    }

    /// Run one instruction (or take one interrupt).
    pub fn step(&mut self) -> Result<(), CpuError> {
        if self.poll() {
            return Ok(());
        }
        self.run_instruction()
    }

    /// Run the instruction at `pc`, without looking for an interrupt first.
    pub fn run_instruction(&mut self) -> Result<(), CpuError> {
        let i_before = self.regs.get(cpu::FI) != 0;
        let key = self.machine.cart.code_bank(self.pc).map(|b| (b, self.pc));
        if let Some(misses) = &mut self.misses {
            misses.ran.insert(Loc {
                space: key.map_or(RAM_SPACE, |k| k.0),
                addr: self.pc as u32,
            });
        }
        // The bytes of an instruction that may run past its bank can change
        // with the bank after it.
        let in_bank = (self.pc ^ self.pc.wrapping_add(2)) & 0xE000 == 0;
        let inst = match key {
            Some(key) if in_bank => {
                let lift = || lift_at(&self.machine, self.pc);
                self.cache.entry(key).or_insert_with(lift)
            }
            _ => {
                let pc = self.pc as u32;
                let inst = self.ram_cache.get(
                    pc,
                    pc,
                    |a| self.machine.peek(a as u16),
                    |fetch| Mos6502.lift(pc, fetch),
                );
                if key.is_none()
                    && let Some(misses) = &mut self.misses
                {
                    // A build reads RAM code's operands as it runs, so only
                    // the opcode (and a branch's offset) decide its code.
                    let fixed = cpu::fixed_len(self.machine.peek(self.pc));
                    misses
                        .log
                        .note(pc, pc, fixed, |a| self.machine.peek(a as u16));
                }
                inst
            }
        };
        let opcode = self.machine.peek(self.pc);
        self.machine.cycles += inst.cycles as u64;
        let out = execute(inst, &mut self.regs, &mut self.machine, &mut self.scratch);
        if out.event == Event::Illegal {
            return Err(CpuError::Illegal {
                pc: self.pc,
                opcode,
            });
        }
        let extra = out.cycles - inst.cycles + self.regs.get(cpu::EXTRA);
        self.regs.set(cpu::EXTRA, 0);
        self.machine.cycles += extra as u64;
        let i_after = self.regs.get(cpu::FI) != 0;
        self.irq_mask = if matches!(opcode, 0x58 | 0x78 | 0x28) {
            i_before
        } else {
            i_after
        };
        self.pc = out.next_pc as u16;
        Ok(())
    }

    /// Run until the PPU finishes a frame.
    pub fn run_frame(&mut self) -> Result<(), CpuError> {
        self.machine.ppu.frame_done = false;
        loop {
            // The frame ends at the first instruction boundary after vblank starts.
            self.machine.sync();
            if self.machine.ppu.frame_done {
                break;
            }
            self.step()?;
        }
        self.machine.sync_apu();
        Ok(())
    }

    pub fn framebuffer(&self) -> &[u8] {
        &self.machine.ppu.frame
    }
}

/// P as pushed by an interrupt (B clear), from the flag registers.
fn flags_p(regs: &impl RegFile) -> u8 {
    cpu::pack_p(
        regs.get(cpu::FC),
        regs.get(cpu::FZ),
        regs.get(cpu::FI),
        regs.get(cpu::FD),
        regs.get(cpu::FV),
        regs.get(cpu::FN),
    )
}

/// Lift the instruction at `pc` without side effects (instruction fetch only
/// reads RAM or cartridge memory).
fn lift_at(m: &Machine, pc: u16) -> Inst {
    Mos6502.lift(pc as u32, &mut |a| m.peek(a as u16))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_operand_in_the_next_bank_is_read_as_mapped() {
        #[rustfmt::skip]
        let start = [
            0xA2, 0x07, 0x8E, 0x00, 0x80, // $A000 holds...
            0xA0, 0x01, 0x8C, 0x01, 0x80, // ...bank 1
            0x20, 0xFF, 0x9F, 0x85, 0x10, // jsr $9FFF; sta $10
            0xC8, 0x8C, 0x01, 0x80, // bank 2
            0x20, 0xFF, 0x9F, 0x85, 0x11, // jsr $9FFF; sta $11
        ];
        let mut rom = b"NES\x1a\x04\x01\x40".to_vec(); // MMC3, 64 KiB
        rom.resize(16 + 0x10000 + 0x2000, 0);
        rom[16 + 0x1FFF] = 0xA9; // bank 0 ends in `lda #n`
        for bank in 1..3 {
            rom[16 + bank * 0x2000..][..2].copy_from_slice(&[bank as u8, 0x60]); // n; rts
        }
        rom[16 + 0xE000..][..start.len()].copy_from_slice(&start);
        rom[16 + 0xFFFC..][..2].copy_from_slice(&[0x00, 0xE0]);
        let mut nes = Nes::new(&rom).unwrap();
        for _ in 0..14 {
            nes.step().unwrap();
        }
        assert_eq!(nes.machine.ram[0x10..0x12], [1, 2]);
    }

    #[test]
    fn an_empty_port_reads_zeros() {
        let mut rom = b"NES\x1a\x01\x01".to_vec();
        rom.resize(16 + 0x4000 + 0x2000, 0);
        let mut m = Nes::new(&rom).unwrap().machine;
        m.set_buttons(0, 1); // A
        m.set_buttons(1, 1);
        let read = |m: &mut Machine| -> [u8; 10] {
            m.write8(0x4016, 1);
            m.write8(0x4016, 0);
            assert_eq!(m.read8(0x4016) & 1, 1);
            std::array::from_fn(|_| m.read8(0x4017) & 1)
        };
        // An official pad sends 1s after its eight buttons; an empty port
        // goes on sending 0s.
        let pad = [1, 0, 0, 0, 0, 0, 0, 0, 1, 1];
        assert_eq!(read(&mut m), pad);
        m.connect(1, false);
        assert_eq!(read(&mut m), [0; 10]);
        m.connect(1, true);
        m.plug(1, None);
        assert_eq!(read(&mut m), [0; 10]);
        m.plug(1, Some(0));
        assert_eq!(read(&mut m), pad);
    }

    /// A PAL console's frame is longer, and so is the time between its frame
    /// counter's IRQs.
    #[test]
    fn a_region_has_its_own_clocks() {
        let ntsc = (0, 59_561, 29_830, 1597);
        let pal = (1, 66_495, 33_254, 1920);
        for (region, frames, sequence, samples) in [ntsc, pal] {
            // NES 2.0, NROM; `jmp $C000`, with the frame counter's IRQ on.
            let mut rom = b"NES\x1a\x01\x01\x00\x08\0\0\0\0".to_vec();
            rom.push(region);
            rom.resize(16, 0);
            rom.extend([0x4C, 0x00, 0xC0]);
            rom.resize(16 + 0x4000 + 0x2000, 0);
            rom[16 + 0x3FFD] = 0xC0;
            let mut nes = Nes::new(&rom).unwrap();
            nes.run_frame().unwrap();
            nes.machine.apu.take_samples();
            let start = nes.machine.cycles;
            // Two, as each has half a cycle.
            nes.run_frame().unwrap();
            nes.run_frame().unwrap();
            let two = nes.machine.cycles - start;
            assert!(two.abs_diff(frames) <= 3, "{two}");
            // At 48 kHz, whatever the clock.
            let heard = nes.machine.apu.take_samples().len();
            assert!(heard.abs_diff(samples) <= 1, "{heard}");

            let irq = |nes: &mut Nes| {
                // Past the three cycles in a row that set it.
                for _ in 0..3 {
                    nes.step().unwrap();
                }
                nes.machine.read8(0x4015);
                while nes.machine.apu.irq_at().is_none() {
                    nes.step().unwrap();
                    nes.machine.sync_apu();
                }
                nes.machine.apu.irq_at().unwrap()
            };
            let first = irq(&mut nes);
            assert_eq!(irq(&mut nes) - first, sequence, "region {region}");
        }
    }

    #[test]
    fn a_four_score_sends_its_four_controllers_and_what_it_is() {
        let mut rom = b"NES\x1a\x01\x01".to_vec();
        rom.resize(16 + 0x4000 + 0x2000, 0);
        let mut m = Nes::new(&rom).unwrap().machine;
        for (n, held) in [0x81, 0x42, 0x24, 0x18].into_iter().enumerate() {
            m.set_buttons(n, held);
        }
        let read = |m: &mut Machine| -> [u32; 2] {
            m.write8(0x4016, 1);
            m.write8(0x4016, 0);
            [0x4016, 0x4017].map(|port| (0..32).fold(0, |v, n| v | (m.read8(port) as u32 & 1) << n))
        };
        assert_eq!(read(&mut m), [0xFFFF_FF81, 0xFFFF_FF42]);
        m.plug(0, Some(FOUR_SCORE));
        assert_eq!(read(&mut m), [0xFF08_2481, 0xFFFF_FF42], "one of its plugs");
        m.plug(1, Some(FOUR_SCORE));
        assert_eq!(read(&mut m), [0xFF08_2481, 0xFF04_1842]);
        m.connect(0, false);
        m.connect(3, false);
        assert_eq!(read(&mut m), [0xFF08_2400, 0xFF04_0042]);
        m.connect(0, true);
        // Changed part way, it sends nothing more until it is asked again.
        m.write8(0x4016, 1);
        m.write8(0x4016, 0);
        assert_eq!(m.read8(0x4016) & 1, 1);
        m.plug(0, Some(PAD));
        assert!((0..31).all(|_| m.read8(0x4016) & 1 == 0));
        assert_eq!(read(&mut m)[0], 0xFFFF_FF81);
        // But with the strobe up, it does at once.
        m.write8(0x4016, 1);
        m.plug(0, Some(FOUR_SCORE));
        m.set_buttons(2, 0xFF);
        m.write8(0x4016, 0);
        let sent = (0..16).fold(0, |v, n| v | (m.read8(0x4016) as u32 & 1) << n);
        assert_eq!(sent, 0xFF81);
    }

    #[test]
    fn nothing_is_due_while_nothing_can_interrupt() {
        let mut rom = b"NES\x1a\x01\x01".to_vec();
        rom.resize(16 + 0x4000 + 0x2000, 0);
        for mapper in [0, 4, 5] {
            rom[6] = mapper << 4;
            let mut m = Nes::new(&rom).unwrap().machine;
            m.write8(0x4017, 0x40); // no frame IRQ
            m.cycles += 100;
            assert_eq!(m.poll(false), None);
            // Not until vblank, about 27,000 cycles into the frame.
            let due = m.due(false);
            assert_eq!(due, m.due(true), "mapper {mapper}");
            assert!((20_000..30_000).contains(&due), "mapper {mapper}: {due}");
        }
    }
}
