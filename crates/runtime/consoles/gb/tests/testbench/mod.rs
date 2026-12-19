//! A minimal Game Boy for running CPU test ROMs.
//!
//! It has flat memory, simple ROM banking (the low 7 bits of an MBC1/MBC5 bank write), the timer, interrupt flags, serial
//! output capture and a coarse LY counter with a V-blank interrupt. There is
//! no PPU or APU. Test ROMs such as Blargg's report results over serial.

use hoist_gb::{Cpu, CpuError, GbBus};
use hoist_interp::Bus;

pub struct TestBench {
    rom: Vec<u8>,
    mem: Box<[u8; 0x10000]>,
    rom_bank: u16,
    div_counter: u16,
    line_cycles: u32,
    pub serial: Vec<u8>,
}

impl TestBench {
    pub fn new(rom: Vec<u8>) -> Self {
        let mut mem = Box::new([0u8; 0x10000]);
        mem[0xFF00] = 0xCF;
        TestBench {
            rom,
            mem,
            rom_bank: 1,
            div_counter: 0,
            line_cycles: 0,
            serial: Vec::new(),
        }
    }

    pub fn serial_text(&self) -> String {
        String::from_utf8_lossy(&self.serial).into_owned()
    }

    fn rom_byte(&self, addr: u16) -> u8 {
        let a = if addr < 0x4000 {
            addr as usize
        } else {
            self.rom_bank as usize * 0x4000 + (addr as usize - 0x4000)
        };
        self.rom
            .get(a % self.rom.len().max(1))
            .copied()
            .unwrap_or(0xFF)
    }

    fn timer_bit(&self) -> Option<u16> {
        let tac = self.mem[0xFF07];
        if tac & 4 == 0 {
            return None;
        }
        Some(match tac & 3 {
            0 => 9,
            1 => 3,
            2 => 5,
            _ => 7,
        })
    }
}

impl Bus for TestBench {
    fn read8(&mut self, addr: u32) -> u8 {
        self.peek(addr as u16)
    }

    fn write8(&mut self, addr: u32, v: u8) {
        let addr = addr as u16;
        match addr {
            0x2000..=0x3FFF => {
                let bank = (v & 0x7F) as u16;
                self.rom_bank = if bank == 0 { 1 } else { bank };
            }
            0x0000..=0x7FFF => {}
            0xFF02 => {
                if v & 0x81 == 0x81 {
                    self.serial.push(self.mem[0xFF01]);
                    self.mem[0xFF0F] |= 0x08;
                }
                self.mem[0xFF02] = v & 0x7F;
            }
            0xFF04 => self.div_counter = 0,
            0xFF0F => self.mem[0xFF0F] = v | 0xE0,
            _ => self.mem[addr as usize] = v,
        }
    }
}

impl GbBus for TestBench {
    fn peek(&self, addr: u16) -> u8 {
        match addr {
            0x0000..=0x7FFF => self.rom_byte(addr),
            0xFF04 => (self.div_counter >> 8) as u8,
            0xFF44 => (self.line_cycles / 456) as u8,
            _ => self.mem[addr as usize],
        }
    }

    fn code_bank(&self, addr: u16) -> Option<u16> {
        match addr {
            0x0000..=0x3FFF => Some(0),
            0x4000..=0x7FFF => Some(self.rom_bank),
            _ => None,
        }
    }

    fn pending_interrupts(&self) -> u8 {
        self.mem[0xFFFF] & self.mem[0xFF0F] & 0x1F
    }

    fn acknowledge_interrupt(&mut self, n: u8) {
        self.mem[0xFF0F] &= !(1 << n);
    }

    fn tick(&mut self, cycles: u32) {
        for _ in 0..cycles / 4 {
            let before = self.div_counter;
            self.div_counter = self.div_counter.wrapping_add(4);
            if let Some(bit) = self.timer_bit() {
                let fell = (before >> bit) & 1 == 1 && (self.div_counter >> bit) & 1 == 0;
                if fell {
                    let (tima, overflow) = self.mem[0xFF05].overflowing_add(1);
                    if overflow {
                        self.mem[0xFF05] = self.mem[0xFF06];
                        self.mem[0xFF0F] |= 0x04;
                    } else {
                        self.mem[0xFF05] = tima;
                    }
                }
            }
        }
        let before_line = self.line_cycles / 456;
        self.line_cycles = (self.line_cycles + cycles) % (456 * 154);
        let line = self.line_cycles / 456;
        if before_line < 144 && line >= 144 {
            self.mem[0xFF0F] |= 0x01;
        }
    }
}

/// Result of running a test ROM.
#[derive(Debug)]
pub struct TestRun {
    pub serial: String,
    pub passed: Option<bool>,
    pub error: Option<CpuError>,
}

/// Run a test ROM until it reports "Passed" or "Failed" over serial, or the cycle budget runs out.
pub fn run_test_rom(rom: Vec<u8>, max_cycles: u64) -> TestRun {
    let mut bus = TestBench::new(rom);
    let mut cpu = Cpu::post_boot_dmg();
    let mut checked = 0;
    let mut error = None;
    while cpu.cycles < max_cycles {
        if let Err(e) = cpu.step(&mut bus) {
            error = Some(e);
            break;
        }
        if bus.serial.len() != checked {
            checked = bus.serial.len();
            let text = bus.serial_text();
            if text.contains("Passed") || text.contains("Failed") {
                break;
            }
        }
    }
    let serial = bus.serial_text();
    let passed = if serial.contains("Passed") {
        Some(true)
    } else if serial.contains("Failed") {
        Some(false)
    } else {
        None
    };
    TestRun {
        serial,
        passed,
        error,
    }
}
