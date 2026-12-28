//! The Game Boy / Game Boy Color hardware around the CPU: memory map, timer,
//! joypad, serial port, DMA, and the PPU and APU.

use crate::apu::Apu;
use crate::cpu::{Cpu, CpuError, GbBus};
use crate::header::{CgbSupport, Header, HeaderError};
use crate::mbc::Cartridge;
use crate::ppu::{FRAME_CYCLES, Ppu};
use hoist_interp::Bus;
use hoist_isa_sm83 as sm83;

/// Which console the game runs on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Model {
    Dmg,
    Cgb,
}

impl Model {
    /// Game Boy Color for games that support it, original Game Boy otherwise.
    fn for_header(h: &Header) -> Model {
        if h.cgb == CgbSupport::None {
            Model::Dmg
        } else {
            Model::Cgb
        }
    }
}

/// The joypad's buttons in the bit order of [`GameBoy::set_buttons`] masks.
pub const BUTTONS: [&str; 8] = ["right", "left", "up", "down", "a", "b", "select", "start"];

/// DIV's internal counter when the boot ROM hands over.
const DIV_AT_BOOT: u16 = 0xABCC;

const INT_TIMER: u8 = 0x04;
const INT_SERIAL: u8 = 0x08;
const INT_JOYPAD: u8 = 0x10;

pub struct Machine {
    pub cart: Cartridge,
    pub ppu: Ppu,
    pub apu: Apu,
    cgb: bool,
    wram: Box<[u8; 0x8000]>,
    wram_bank: u8,
    hram: [u8; 0x7F],
    ie: u8,
    pub(crate) iflag: u8,
    // Timer
    div_counter: u16,
    tima: u8,
    tma: u8,
    tac: u8,
    // Joypad
    joyp_select: u8,
    buttons: u8,
    // Serial
    sb: u8,
    sc: u8,
    /// CPU cycles until a transfer on the internal clock completes.
    serial_cycles: u32,
    /// The page OAM DMA last copied from.
    oam_dma: u8,
    // CGB
    double_speed: bool,
    key1_prepare: bool,
    hdma_src: u16,
    hdma_dst: u16,
    hdma_remaining: u8,
    hdma_active: bool,
}

impl Machine {
    pub fn new(cart: Cartridge, model: Model) -> Self {
        let cgb = model == Model::Cgb;
        Machine {
            cart,
            ppu: Ppu::new(cgb),
            apu: Apu::new(cgb, DIV_AT_BOOT),
            cgb,
            wram: Box::new([0; 0x8000]),
            wram_bank: 1,
            hram: [0; 0x7F],
            ie: 0,
            iflag: 0xE1,
            div_counter: DIV_AT_BOOT,
            tima: 0,
            tma: 0,
            tac: 0xF8,
            // The boot ROM leaves both button groups selected.
            joyp_select: 0x00,
            buttons: 0,
            sb: 0,
            sc: 0x7E,
            serial_cycles: 0,
            oam_dma: if cgb { 0x00 } else { 0xFF },
            double_speed: false,
            key1_prepare: false,
            hdma_src: 0,
            hdma_dst: 0,
            hdma_remaining: 0,
            hdma_active: false,
        }
    }

    /// The buttons and tilt the host last gave.
    pub fn controls(&self) -> (u8, [i32; 2]) {
        (self.buttons, self.cart.tilt())
    }

    /// Hold the buttons and tilt of a console before this one: nothing is
    /// pressed anew.
    pub fn hold(&mut self, (buttons, tilt): (u8, [i32; 2])) {
        self.buttons = buttons;
        for (axis, value) in tilt.into_iter().enumerate() {
            self.cart.set_tilt(axis, value);
        }
    }

    pub fn set_buttons(&mut self, mask: u8) {
        if mask & !self.buttons != 0 {
            self.iflag |= INT_JOYPAD;
        }
        self.buttons = mask;
    }

    fn read_joyp(&self) -> u8 {
        let mut low = 0x0F;
        if self.joyp_select & 0x10 == 0 {
            low &= !(self.buttons & 0x0F);
        }
        if self.joyp_select & 0x20 == 0 {
            low &= !(self.buttons >> 4);
        }
        0xC0 | self.joyp_select | low
    }

    fn timer_bit(&self) -> u16 {
        match self.tac & 3 {
            0 => 9,
            1 => 3,
            2 => 5,
            _ => 7,
        }
    }

    fn timer_signal(&self) -> bool {
        self.tac & 4 != 0 && (self.div_counter >> self.timer_bit()) & 1 != 0
    }

    fn increment_tima(&mut self) {
        let (v, overflow) = self.tima.overflowing_add(1);
        if overflow {
            self.tima = self.tma;
            self.iflag |= INT_TIMER;
        } else {
            self.tima = v;
        }
    }

    /// Clear DIV's counter. The falls of its bits clock the timer and the
    /// sound's frame sequencer, so clearing a set bit clocks them.
    fn reset_div(&mut self) {
        let bit = if self.double_speed { 13 } else { 12 };
        self.apu.div_reset((self.div_counter >> bit) & 1 != 0);
        self.write_timer(|m| m.div_counter = 0);
    }

    /// Set a timer register, ticking TIMA if the change causes a falling edge.
    fn write_timer(&mut self, f: impl FnOnce(&mut Self)) {
        let before = self.timer_signal();
        f(self);
        if before && !self.timer_signal() {
            self.increment_tima();
        }
    }

    /// Before [`GbBus::peek`] looks at the memory around `addr`, which may be
    /// the sound chip's registers: catch it up.
    #[inline]
    pub(crate) fn settle(&mut self, addr: u16) {
        if addr >= 0xFE00 {
            self.apu.catch_up();
        }
    }

    /// Work RAM and high RAM, which reads and writes reach with no side
    /// effects: compiled code's fast path for its most common accesses.
    #[inline(always)]
    pub(crate) fn plain_ram(&mut self, addr: u16) -> Option<&mut u8> {
        match addr {
            0xC000..=0xDFFF => {
                let i = self.wram_index(addr);
                Some(&mut self.wram[i])
            }
            0xFF80..=0xFFFE => Some(&mut self.hram[(addr - 0xFF80) as usize]),
            _ => None,
        }
    }

    /// The `len` bytes of work RAM or high RAM from `addr`, if they are all
    /// in one or the other, in one piece.
    pub(crate) fn ram_at(&self, addr: u16, len: usize) -> Option<&[u8]> {
        let last = addr as usize + len.checked_sub(1)?;
        match (addr, last) {
            (0xC000.., ..=0xDFFF) => {
                let (start, end) = (self.wram_index(addr), self.wram_index(last as u16));
                (end == start + len - 1).then(|| &self.wram[start..=end])
            }
            (0xFF80.., ..=0xFFFE) => {
                let start = addr as usize - 0xFF80;
                Some(&self.hram[start..start + len])
            }
            _ => None,
        }
    }

    #[inline(always)]
    /// Its RAM, and high RAM.
    pub fn memory(&self) -> (&[u8], &[u8]) {
        (&self.wram[..], &self.hram)
    }

    fn wram_index(&self, addr: u16) -> usize {
        let a = addr as usize & 0x1FFF;
        if a < 0x1000 {
            a
        } else {
            self.wram_bank as usize * 0x1000 + (a - 0x1000)
        }
    }

    fn read_io(&self, addr: u16) -> u8 {
        match addr {
            0xFF00 => self.read_joyp(),
            0xFF01 => self.sb,
            0xFF02 => self.sc | 0x7E,
            0xFF04 => (self.div_counter >> 8) as u8,
            0xFF05 => self.tima,
            0xFF06 => self.tma,
            0xFF07 => self.tac | 0xF8,
            0xFF0F => self.iflag | 0xE0,
            0xFF10..=0xFF3F => self.apu.read(addr),
            0xFF46 => self.oam_dma,
            0xFF4D if self.cgb => 0x7E | ((self.double_speed as u8) << 7) | self.key1_prepare as u8,
            // Blocks left, less one; bit 7 set when no H-blank transfer runs.
            0xFF55 if self.cgb => {
                ((!self.hdma_active as u8) << 7) | (self.hdma_remaining.wrapping_sub(1) & 0x7F)
            }
            0xFF70 if self.cgb => 0xF8 | self.wram_bank,
            0xFF76 | 0xFF77 if self.cgb => self.apu.read_pcm(addr),
            0xFF40..=0xFF7F => self.ppu.read_reg(addr),
            _ => 0xFF,
        }
    }

    fn write_io(&mut self, addr: u16, v: u8) {
        match addr {
            0xFF00 => self.joyp_select = v & 0x30,
            0xFF01 => self.sb = v,
            0xFF02 => {
                self.sc = v;
                // Stops a transfer that was under way.
                self.serial_cycles = 0;
                if v & 0x81 == 0x81 {
                    // No link partner: the transfer shifts in 0xFF after 8
                    // bits. The clock is a DIV bit (8192 Hz, or 262144 Hz
                    // with the Game Boy Color's fast bit), so the first
                    // shift waits for its next fall.
                    let period = if self.cgb && v & 0x02 != 0 { 16 } else { 512 };
                    let first = period - self.div_counter as u32 % period;
                    self.serial_cycles = first + 7 * period;
                }
            }
            0xFF04 => self.reset_div(),
            0xFF05 => self.tima = v,
            0xFF06 => self.tma = v,
            0xFF07 => self.write_timer(|m| m.tac = v & 7),
            0xFF0F => self.iflag = v & 0x1F,
            0xFF10..=0xFF3F => self.apu.write(addr, v),
            0xFF46 => {
                self.oam_dma = v;
                // The top 8 KiB is work RAM's echo to the end.
                let src = (if v >= 0xE0 { v - 0x20 } else { v } as u16) << 8;
                for i in 0..0xA0u16 {
                    self.ppu.oam[i as usize] = self.peek(src + i);
                }
            }
            0xFF4D if self.cgb => self.key1_prepare = v & 1 != 0,
            0xFF51 if self.cgb => self.hdma_src = (self.hdma_src & 0x00FF) | ((v as u16) << 8),
            0xFF52 if self.cgb => self.hdma_src = (self.hdma_src & 0xFF00) | (v & 0xF0) as u16,
            0xFF53 if self.cgb => {
                self.hdma_dst = (self.hdma_dst & 0x00FF) | (((v & 0x1F) as u16) << 8)
            }
            0xFF54 if self.cgb => self.hdma_dst = (self.hdma_dst & 0xFF00) | (v & 0xF0) as u16,
            0xFF55 if self.cgb => {
                if self.hdma_active && v & 0x80 == 0 {
                    // Cancelled: the length written replaces what was left.
                    self.hdma_active = false;
                    self.hdma_remaining = (v & 0x7F) + 1;
                } else if v & 0x80 == 0 {
                    for _ in 0..=(v & 0x7F) {
                        self.hdma_block();
                    }
                    self.hdma_remaining = 0;
                } else {
                    self.hdma_remaining = (v & 0x7F) + 1;
                    self.hdma_active = true;
                    if self.ppu.mode() == 0 || !self.ppu.lcd_on() {
                        self.hdma_step();
                    }
                }
            }
            0xFF70 if self.cgb => self.wram_bank = (v & 7).max(1),
            0xFF40..=0xFF7F => {
                self.iflag |= self.ppu.write_reg(addr, v);
            }
            _ => {}
        }
    }

    fn hdma_block(&mut self) {
        self.settle(self.hdma_src);
        for _ in 0..16 {
            let b = self.peek(self.hdma_src);
            self.ppu.write_vram(0x8000 | (self.hdma_dst & 0x1FFF), b);
            self.hdma_src = self.hdma_src.wrapping_add(1);
            self.hdma_dst = (self.hdma_dst + 1) & 0x1FFF;
        }
    }

    fn hdma_step(&mut self) {
        if !self.hdma_active {
            return;
        }
        self.hdma_block();
        self.hdma_remaining -= 1;
        if self.hdma_remaining == 0 {
            self.hdma_active = false;
        }
    }

    /// Handle the CPU's STOP instruction: a CGB speed switch if one was requested.
    /// Start a frame: clear the last one's sound and the frame flag. Returns
    /// the most cycles it can take (one frame's worth, if the screen is off).
    pub fn start_frame(&mut self) -> u64 {
        self.apu.samples.clear();
        self.ppu.frame_done = false;
        let speed = if self.double_speed() { 2 } else { 1 };
        (FRAME_CYCLES * speed) as u64 + 1000
    }

    /// `STOP`: on the Game Boy Color, switch speed if a switch was prepared.
    pub fn stop(&mut self) {
        if self.cgb && self.key1_prepare {
            self.reset_div();
            self.double_speed = !self.double_speed;
            self.key1_prepare = false;
        }
    }

    pub fn double_speed(&self) -> bool {
        self.double_speed
    }

    /// A lower bound on the CPU cycles until the hardware next changes in a
    /// way the CPU could notice without touching an I/O register: an
    /// interrupt request, a PPU mode change (which also covers rendering,
    /// V-blank and H-blank DMA), the end of a serial transfer, or a timer
    /// overflow. Between such points compiled code runs without ticking the
    /// hardware and catches it up afterwards.
    pub fn next_event(&self) -> u32 {
        let speed = if self.double_speed { 2 } else { 1 };
        let mut n = self.ppu.dots_to_event().saturating_mul(speed);
        if self.serial_cycles > 0 {
            n = n.min(self.serial_cycles);
        }
        if self.tac & 4 != 0 {
            let period = 1u32 << (self.timer_bit() + 1);
            let first = period - (self.div_counter as u32 % period);
            n = n.min(first + (255 - self.tima as u32) * period);
        }
        n.max(4)
    }
}

impl Bus for Machine {
    fn read8(&mut self, addr: u32) -> u8 {
        let addr = addr as u16;
        if matches!(addr, 0xFF10..=0xFF3F | 0xFF76 | 0xFF77) {
            self.apu.catch_up();
        }
        self.peek(addr)
    }

    fn write8(&mut self, addr: u32, v: u8) {
        let addr = addr as u16;
        match addr {
            0x0000..=0x7FFF => self.cart.write_control(addr, v),
            0x8000..=0x9FFF => self.ppu.write_vram(addr, v),
            0xA000..=0xBFFF => self.cart.write_ram(addr, v),
            0xC000..=0xFDFF => {
                let i = self.wram_index(addr);
                self.wram[i] = v;
            }
            0xFE00..=0xFE9F => self.ppu.oam[(addr - 0xFE00) as usize] = v,
            0xFEA0..=0xFEFF => {}
            0xFF80..=0xFFFE => self.hram[(addr - 0xFF80) as usize] = v,
            0xFFFF => self.ie = v,
            _ => self.write_io(addr, v),
        }
    }
}

impl GbBus for Machine {
    fn peek(&self, addr: u16) -> u8 {
        match addr {
            0x0000..=0x7FFF => self.cart.read_rom(addr),
            0x8000..=0x9FFF => self.ppu.read_vram(addr),
            0xA000..=0xBFFF => self.cart.read_ram(addr),
            0xC000..=0xFDFF => self.wram[self.wram_index(addr)],
            0xFE00..=0xFE9F => self.ppu.oam[(addr - 0xFE00) as usize],
            0xFEA0..=0xFEFF => 0xFF,
            0xFF80..=0xFFFE => self.hram[(addr - 0xFF80) as usize],
            0xFFFF => self.ie,
            _ => self.read_io(addr),
        }
    }

    fn code_bank(&self, addr: u16) -> Option<u16> {
        match addr {
            0x0000..=0x3FFF => Some(self.cart.bank0() as u16),
            0x4000..=0x7FFF => Some(self.cart.high_bank()),
            _ => None,
        }
    }

    fn pending_interrupts(&self) -> u8 {
        self.ie & self.iflag & 0x1F
    }

    fn acknowledge_interrupt(&mut self, n: u8) {
        self.iflag &= !(1 << n);
    }

    fn stop(&mut self) {
        Machine::stop(self);
    }

    fn settle(&mut self, addr: u16) {
        Machine::settle(self, addr);
    }

    fn tick(&mut self, cycles: u32) {
        // Timer and DIV run at CPU speed.
        // TIMA counts falling edges of one DIV bit, i.e. crossings of multiples of
        // the period. The period divides 0x10000, so counting works across the wrap.
        let start = self.div_counter as u32;
        let end = start + cycles / 4 * 4;
        self.div_counter = end as u16;
        if self.tac & 4 != 0 {
            let period = 1u32 << (self.timer_bit() + 1);
            for _ in 0..end / period - start / period {
                self.increment_tima();
            }
        }
        // The PPU and APU run at a fixed rate; in double speed the CPU covers twice the cycles.
        let dots = if self.double_speed {
            cycles / 2
        } else {
            cycles
        };
        self.cart.tick(dots);
        if self.serial_cycles > 0 {
            // The serial clock comes from DIV, so it runs at CPU speed.
            if self.serial_cycles <= cycles {
                self.serial_cycles = 0;
                self.sb = 0xFF;
                self.sc &= 0x7F;
                self.iflag |= INT_SERIAL;
            } else {
                self.serial_cycles -= cycles;
            }
        }
        self.iflag |= self.ppu.step(dots);
        if self.ppu.hblank_entered {
            self.ppu.hblank_entered = false;
            self.hdma_step();
        }
        self.apu.tick(dots);
    }
}

/// A complete Game Boy: CPU (through the interpreter) plus hardware.
pub struct GameBoy {
    pub cpu: Cpu,
    pub machine: Machine,
    pub model: Model,
    pub header: Header,
}

impl GameBoy {
    /// Power on with `rom`, as a Game Boy Color for colour games and a Game
    /// Boy for the rest.
    pub fn new(rom: &[u8]) -> Result<Self, HeaderError> {
        let header = Header::parse(rom)?;
        let model = Model::for_header(&header);
        let cart = Cartridge::new(rom, &header);
        let machine = Machine::new(cart, model);
        let mut cpu = Cpu::post_boot_dmg();
        if model == Model::Cgb {
            for (r, v) in [
                (sm83::A, 0x11),
                (sm83::B, 0x00),
                (sm83::C, 0x00),
                (sm83::D, 0xFF),
                (sm83::E, 0x56),
                (sm83::H, 0x00),
                (sm83::L, 0x0D),
                (sm83::FZ, 1),
                (sm83::FN, 0),
                (sm83::FH, 0),
                (sm83::FC, 0),
            ] {
                cpu.regs.set(r, v);
            }
        }
        Ok(GameBoy {
            cpu,
            machine,
            model,
            header,
        })
    }

    /// Run until the next frame is complete (start of V-blank), or one frame's
    /// worth of cycles if the screen is off.
    pub fn run_frame(&mut self) -> Result<(), CpuError> {
        let budget = self.cpu.cycles + self.machine.start_frame();
        let mut r = Ok(());
        while r.is_ok() && !self.machine.ppu.frame_done && self.cpu.cycles < budget {
            r = self.cpu.step(&mut self.machine).map(|_| ());
        }
        self.machine.apu.catch_up();
        r
    }

    pub fn set_buttons(&mut self, mask: u8) {
        self.machine.set_buttons(mask);
    }

    pub fn framebuffer(&self) -> &[u8] {
        &self.machine.ppu.framebuffer
    }

    /// Interleaved stereo samples produced by the last frame.
    pub fn audio(&self) -> &[f32] {
        &self.machine.apu.samples
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::apu::tests::random;

    fn machine(model: Model) -> Machine {
        let rom = vec![0; 0x8000];
        let header = Header::parse(&rom).unwrap();
        Machine::new(Cartridge::new(&rom, &header), model)
    }

    #[test]
    fn a_serial_transfer_can_be_cancelled() {
        for cancel in [0x00, 0x01, 0x80] {
            let mut m = machine(Model::Dmg);
            m.write8(0xFF0F, 0);
            m.write8(0xFF01, 0x42);
            m.write8(0xFF02, 0x81);
            m.tick(1000);
            m.write8(0xFF02, cancel);
            m.tick(8192);
            assert_eq!(m.read8(0xFF01), 0x42);
            assert_eq!(m.read8(0xFF02), cancel | 0x7E);
            assert_eq!(m.iflag & INT_SERIAL, 0);
        }
    }

    #[test]
    fn sprite_dma_reads_the_echo_to_the_end() {
        let mut m = machine(Model::Dmg);
        for (page, ram) in [(0xC1, 0xC1), (0xE1, 0xC1), (0xFE, 0xDE), (0xFF, 0xDF)] {
            for i in 0..0xA0 {
                m.write8(ram << 8 | i, (page ^ i) as u8);
            }
            m.write8(0xFF46, page as u8);
            assert_eq!(m.read8(0xFF46), page as u8);
            for i in 0..0xA0 {
                assert_eq!(m.ppu.oam[i as usize], (page ^ i) as u8, "page {page:#x}");
            }
        }
    }
    /// Whatever looks at the sound chip finds it as if it had run all along:
    /// register accesses, DIV, speed switches, DMA and code.
    #[test]
    fn the_sound_chip_is_never_seen_late() {
        let mut both = [machine(Model::Cgb), machine(Model::Cgb)];
        let mut seed = 1;
        for turn in 0..40_000 {
            let r = random(&mut seed);
            let v = (r >> 16) as u8;
            let cycles = (r >> 8 & 0xFF) * 4;
            let mut seen = [(); 2].map(|_| Vec::new());
            for (i, (m, seen)) in both.iter_mut().zip(&mut seen).enumerate() {
                m.tick(cycles);
                if i == 1 {
                    m.apu.catch_up();
                }
                match r % 16 {
                    0 => m.write8(0xFF04, 0),
                    1 => {
                        // A transfer from the sound chip's registers.
                        m.write8(0xFF51, 0xFF);
                        m.write8(0xFF52, 0x10 + (v & 0x20));
                        m.write8(0xFF54, v);
                        m.write8(0xFF55, 0x80 * (v & 1));
                    }
                    2 if turn % 8 == 0 => {
                        m.write8(0xFF4D, 1);
                        m.stop();
                    }
                    3 => {
                        GbBus::settle(m, 0xFF80);
                        seen.extend((0xFF00..=0xFF7F).map(|a| m.peek(a)));
                    }
                    4..=8 => m.write8(0xFF10 + (r >> 8) % 0x16, v | 0x80),
                    9 => m.write8(0xFF30 + (v & 15) as u32, v),
                    10 => m.write8(0xFF26, 0x80),
                    _ => seen.push(m.read8(0xFF10 + v as u32 % 0x30)),
                }
                seen.push(m.read8(0xFF76 + (v & 1) as u32));
                if turn % 64 == 0 {
                    m.apu.catch_up();
                    seen.extend(m.apu.samples.iter().flat_map(|s| s.to_le_bytes()));
                    m.start_frame();
                }
            }
            assert!(seen[0] == seen[1], "turn {turn}, {}", r % 16);
            assert!(both[0].ppu.vram == both[1].ppu.vram, "turn {turn}");
        }
    }
}
