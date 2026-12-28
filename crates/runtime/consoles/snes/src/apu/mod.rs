//! The sound unit: an SPC700 CPU with 64 KiB of RAM, three timers and a
//! DSP, joined to the main CPU only by four ports (`$2140-$2143`).
//!
//! - [`spc700`]: the CPU, a plain interpreter. The sound program is uploaded
//!   at run time, so it is never recompiled.
//! - [`dsp`]: the sample player and mixer.
//! - [`Apu`], here: memory, timers, ports, and the boot loader.
//!
//! The unit runs on its own 1.024 MHz clock. The machine catches it up
//! lazily with [`Apu::run_to`], before every port access and at the end of
//! each frame.
//!
//! The boot ROM is not part of this crate. What it does runs here in Rust
//! instead (`Apu::boot`): the upload protocol every game uses to send its
//! sound program.

pub mod dsp;
pub mod spc700;

use dsp::Dsp;
use spc700::{Bus, Spc700};

/// Stereo samples per second.
pub const SAMPLE_RATE: u32 = 32_000;

/// SPC cycles per DSP sample.
const SAMPLE_CYCLES: u32 = 32;
/// Where the boot ROM sits while CONTROL bit 7 is set.
const BOOT_ROM: u16 = 0xFFC0;

/// Registers at `$F0-$FF`.
const CONTROL: u16 = 0xF1;
const DSP_ADDR: u16 = 0xF2;
const DSP_DATA: u16 = 0xF3;
const PORTS: u16 = 0xF4;
const TIMER_TARGETS: u16 = 0xFA;
const TIMER_OUTPUTS: u16 = 0xFD;

/// A timer: a divider of the SPC clock feeding an 8-bit counter, which
/// bumps a 4-bit output each time it reaches the target.
#[derive(Debug, Clone)]
struct Timer {
    /// SPC cycles per tick: 128 for timers 0 and 1, 16 for timer 2.
    period: u32,
    divider: u32,
    enabled: bool,
    /// Ticks per output step; 0 means 256.
    target: u8,
    stage: u8,
    out: u8,
}

impl Timer {
    fn new(period: u32) -> Self {
        Timer {
            period,
            divider: 0,
            enabled: false,
            target: 0,
            stage: 0,
            out: 0,
        }
    }

    fn advance(&mut self, cycles: u32) {
        self.divider += cycles;
        while self.divider >= self.period {
            self.divider -= self.period;
            if self.enabled {
                self.stage = self.stage.wrapping_add(1);
                if self.stage == self.target {
                    self.stage = 0;
                    self.out = (self.out + 1) & 0x0F;
                }
            }
        }
    }
}

/// Everything the SPC700 addresses.
struct Memory {
    ram: Box<[u8; 0x10000]>,
    dsp: Dsp,
    dsp_addr: u8,
    timers: [Timer; 3],
    /// What the main CPU wrote to the ports, as the SPC700 reads them.
    from_cpu: [u8; 4],
    /// What the SPC700 wrote, as the main CPU reads them.
    to_cpu: [u8; 4],
    /// CONTROL bit 7: the boot ROM covers `$FFC0-$FFFF`.
    boot_rom: bool,
    /// SPC cycles since the DSP's last sample.
    sample_clock: u32,
    samples: Vec<f32>,
}

impl Memory {
    /// Let `cycles` SPC cycles pass for the timers and the DSP.
    fn advance(&mut self, cycles: u32) {
        for t in &mut self.timers {
            t.advance(cycles);
        }
        self.sample_clock += cycles;
        while self.sample_clock >= SAMPLE_CYCLES {
            self.sample_clock -= SAMPLE_CYCLES;
            let (l, r) = self.dsp.sample(&mut self.ram);
            self.samples
                .extend([l as f32 / 32768.0, r as f32 / 32768.0]);
        }
    }

    fn write_control(&mut self, v: u8) {
        for (i, t) in self.timers.iter_mut().enumerate() {
            let on = v & (1 << i) != 0;
            if on && !t.enabled {
                t.stage = 0;
                t.out = 0;
            }
            t.enabled = on;
        }
        if v & 0x10 != 0 {
            self.from_cpu[0] = 0;
            self.from_cpu[1] = 0;
        }
        if v & 0x20 != 0 {
            self.from_cpu[2] = 0;
            self.from_cpu[3] = 0;
        }
        self.boot_rom = v & 0x80 != 0;
    }
}

impl Bus for Memory {
    fn read(&mut self, addr: u16) -> u8 {
        match addr {
            DSP_ADDR => self.dsp_addr,
            DSP_DATA => self.dsp.read(self.dsp_addr),
            0xF4..=0xF7 => self.from_cpu[(addr - PORTS) as usize],
            0xFD..=0xFF => std::mem::take(&mut self.timers[(addr - TIMER_OUTPUTS) as usize].out),
            // TEST, CONTROL and the timer targets are write-only.
            0xF0 | CONTROL | 0xFA..=0xFC => 0,
            // The boot ROM, which is not here: nothing reads it as data.
            BOOT_ROM.. if self.boot_rom => 0xFF,
            _ => self.ram[addr as usize],
        }
    }

    fn write(&mut self, addr: u16, v: u8) {
        // Writes always reach the RAM underneath as well.
        self.ram[addr as usize] = v;
        match addr {
            CONTROL => self.write_control(v),
            DSP_ADDR => self.dsp_addr = v,
            // The upper half of the DSP's address space is read-only.
            DSP_DATA if self.dsp_addr < 0x80 => self.dsp.write(self.dsp_addr, v),
            0xF4..=0xF7 => self.to_cpu[(addr - PORTS) as usize] = v,
            0xFA..=0xFC => self.timers[(addr - TIMER_TARGETS) as usize].target = v,
            _ => {}
        }
    }
}

/// The sound unit.
pub struct Apu {
    cpu: Spc700,
    mem: Memory,
    /// SPC cycles run since power-on (past the last [`Apu::run_to`] by at
    /// most the instruction that crossed it).
    cycle: u64,
}

impl Apu {
    pub fn ram(&self) -> &[u8] {
        &self.mem.ram[..]
    }

    /// The unit at power-on, about to run the boot loader.
    pub fn new() -> Self {
        let ram: Box<[u8]> = vec![0; 0x10000].into();
        Apu {
            cpu: Spc700::new(),
            mem: Memory {
                ram: ram.try_into().expect("64 KiB"),
                dsp: Dsp::new(),
                dsp_addr: 0,
                timers: [Timer::new(128), Timer::new(128), Timer::new(16)],
                from_cpu: [0; 4],
                to_cpu: [0; 4],
                boot_rom: true,
                sample_clock: 0,
                samples: Vec::new(),
            },
            cycle: 0,
        }
    }

    /// Run the SPC700, timers and DSP up to `cycle` SPC cycles (1.024 MHz)
    /// since power-on.
    pub fn run_to(&mut self, cycle: u64) {
        while self.cycle < cycle {
            let in_boot_rom = self.mem.boot_rom && self.cpu.pc >= BOOT_ROM && !self.cpu.halted;
            let n = if in_boot_rom {
                self.boot()
            } else {
                self.cpu.step(&mut self.mem)
            };
            self.cycle += n as u64;
            self.mem.advance(n);
        }
    }

    /// The main CPU reads `$2140-$2143` (port 0-3): what the SPC700 last
    /// wrote to `$F4-$F7`.
    pub fn read_port(&self, port: usize) -> u8 {
        self.mem.to_cpu[port & 3]
    }

    /// The main CPU writes `$2140-$2143`.
    pub fn write_port(&mut self, port: usize, v: u8) {
        self.mem.from_cpu[port & 3] = v;
    }

    /// Interleaved stereo samples ([`SAMPLE_RATE`] a second) produced since
    /// the last call.
    pub fn take_samples(&mut self) -> Vec<f32> {
        std::mem::take(&mut self.mem.samples)
    }

    /// One step of the boot loader, in place of the boot ROM's code: the PC
    /// says which part of it the SPC700 is in. Returns the cycles the real
    /// code takes for the step, so timers and sound keep time.
    ///
    /// The loader announces itself with `$AA`, `$BB` in ports 0 and 1 and
    /// waits for `$CC` in port 0. Each block then starts with its address
    /// in ports 2 and 3, and port 1 says what it is: nonzero for data, zero
    /// to jump there. Data bytes arrive in port 1, each with a count in
    /// port 0 that the loader echoes; a count that skips ahead starts the
    /// next block. Like the ROM, it keeps the address at `$00` and the
    /// count in Y.
    ///
    /// Games often write ports 0 and 1 with one 16-bit store, port 0 first.
    /// So, as in the ROM, port 1 is only read a step after port 0 showed
    /// that it is due.
    fn boot(&mut self) -> u32 {
        /// The entry points of the parts.
        const ANNOUNCE: u16 = 0xFFC9;
        const WAIT_START: u16 = 0xFFCF;
        const WAIT_FIRST: u16 = 0xFFD6;
        const TRANSFER: u16 = 0xFFDA;
        const STORE: u16 = 0xFFDE;
        const BLOCK: u16 = 0xFFEF;
        const JUMP: u16 = 0xFFFB;

        let (cpu, mem) = (&mut self.cpu, &mut self.mem);
        let [port0, port1, port2, port3] = mem.from_cpu;
        match cpu.pc {
            ..ANNOUNCE => {
                // Reset: set up the stack and clear the direct page.
                cpu.sp = 0xEF;
                cpu.a = 0;
                cpu.x = 0;
                mem.ram[0x01..=0xEF].fill(0);
                cpu.pc = ANNOUNCE;
                2400
            }
            ANNOUNCE..WAIT_START => {
                mem.to_cpu[0] = 0xAA;
                mem.to_cpu[1] = 0xBB;
                cpu.pc = WAIT_START;
                10
            }
            WAIT_START..WAIT_FIRST => {
                if port0 == 0xCC {
                    cpu.pc = BLOCK;
                    11
                } else {
                    9
                }
            }
            WAIT_FIRST..TRANSFER => {
                // A data block starts once the count is back to zero.
                cpu.y = port0;
                if port0 == 0 {
                    cpu.pc = TRANSFER;
                    5
                } else {
                    7
                }
            }
            TRANSFER..STORE => {
                if port0 == cpu.y {
                    // The next byte is on its way.
                    cpu.pc = STORE;
                    5
                } else if cpu.y.wrapping_sub(port0) & 0x80 != 0 {
                    // The count skipped ahead: this block is over.
                    cpu.pc = BLOCK;
                    14
                } else {
                    11
                }
            }
            STORE..BLOCK => {
                // Echo the byte's count and store it.
                cpu.a = port1;
                mem.to_cpu[0] = cpu.y;
                let base = u16::from_le_bytes([mem.ram[0], mem.ram[1]]);
                mem.write(base.wrapping_add(cpu.y as u16), port1);
                cpu.y = cpu.y.wrapping_add(1);
                cpu.pc = TRANSFER;
                if cpu.y == 0 {
                    mem.ram[1] = mem.ram[1].wrapping_add(1);
                    // The ROM branches on that addition's sign here, so a
                    // page at `$80xx` or above ends the block if the main
                    // CPU has moved the count on.
                    if mem.ram[1] & 0x80 != 0 && port0 != 0 && port0 <= 0x80 {
                        cpu.pc = BLOCK;
                    }
                }
                20
            }
            BLOCK..JUMP => {
                // A block's header: its address, and whether data follows.
                mem.ram[0] = port2;
                mem.ram[1] = port3;
                mem.to_cpu[0] = port0;
                cpu.a = port1;
                cpu.x = port1;
                cpu.y = port1;
                cpu.set_nz(port1);
                cpu.pc = if port1 != 0 { WAIT_FIRST } else { JUMP };
                25
            }
            _ => {
                // Start the program at the address the last header gave.
                let at = cpu.x as usize;
                cpu.pc = u16::from_le_bytes([mem.ram[at], mem.ram[(at + 1) & 0xFFFF]]);
                6
            }
        }
    }
}

impl Default for Apu {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Run until port 0 reads `want`, as the main CPU's upload loop does.
    fn wait_port0(apu: &mut Apu, now: &mut u64, want: u8) {
        for _ in 0..10_000 {
            *now += 20;
            apu.run_to(*now);
            if apu.read_port(0) == want {
                return;
            }
        }
        panic!("port 0 never read {want:02x}");
    }

    /// Write ports 0 and 1 as one 16-bit store does: port 0 first, port 1
    /// a moment later.
    fn write_ports01(apu: &mut Apu, now: &mut u64, port0: u8, port1: u8) {
        apu.run_to(*now);
        apu.write_port(0, port0);
        *now += 1;
        apu.run_to(*now);
        apu.write_port(1, port1);
    }

    /// Send one block's header: its address, and whether data follows.
    fn header(apu: &mut Apu, now: &mut u64, addr: u16, data: bool, kick: u8) {
        apu.write_port(2, addr as u8);
        apu.write_port(3, (addr >> 8) as u8);
        write_ports01(apu, now, kick, data as u8);
        wait_port0(apu, now, kick);
    }

    /// Upload `blocks` and start the program at `entry`, the way games do.
    fn upload(apu: &mut Apu, now: &mut u64, blocks: &[(u16, &[u8])], entry: u16) {
        wait_port0(apu, now, 0xAA);
        assert_eq!(apu.read_port(1), 0xBB);
        let mut kick = 0xCC;
        for &(addr, bytes) in blocks {
            header(apu, now, addr, true, kick);
            for (i, &b) in bytes.iter().enumerate() {
                write_ports01(apu, now, i as u8, b);
                wait_port0(apu, now, i as u8);
            }
            // The count skips one (and never lands on zero) to end the block.
            kick = (bytes.len() as u8).wrapping_add(1);
            if kick == 0 {
                kick = 1;
            }
        }
        header(apu, now, entry, false, kick);
    }

    /// A unit past the boot loader, running `code` at `$0200`.
    fn running(code: &[u8]) -> Apu {
        let mut apu = Apu::new();
        apu.mem.write_control(0);
        apu.mem.ram[0x200..0x200 + code.len()].copy_from_slice(code);
        apu.cpu.pc = 0x200;
        apu
    }

    #[test]
    fn boot_uploads_and_starts_a_program() {
        let mut apu = Apu::new();
        let mut now = 0;
        // Before the loader has announced itself the ports read zero.
        apu.run_to(100);
        assert_eq!(apu.read_port(0), 0);
        // mov $f5,#$5a ; mov a,$0300 ; mov $f6,a ; bra self
        let code = [0x8F, 0x5A, 0xF5, 0xE5, 0x00, 0x03, 0xC4, 0xF6, 0x2F, 0xFE];
        upload(
            &mut apu,
            &mut now,
            &[(0x0200, &code), (0x0300, &[0x77])],
            0x0200,
        );
        apu.run_to(now + 100);
        assert_eq!((apu.read_port(1), apu.read_port(2)), (0x5A, 0x77));
        assert_eq!(apu.mem.ram[0x200..0x20A], code);
        // The loader left the direct page clear and the stack where the ROM puts it.
        assert_eq!(apu.cpu.sp, 0xEF);
    }

    #[test]
    fn boot_upload_crosses_pages() {
        let mut apu = Apu::new();
        let mut now = 0;
        let data: Vec<u8> = (0..600u32).map(|i| (i * 7 + 1) as u8).collect();
        // The program: bra self.
        upload(
            &mut apu,
            &mut now,
            &[(0x1F80, &data), (0x0200, &[0x2F, 0xFE])],
            0x0200,
        );
        assert_eq!(apu.mem.ram[0x1F80..0x1F80 + 600], data[..]);
        apu.run_to(now + 100);
        assert_eq!(apu.cpu.pc & 0xFFF0, 0x0200);
    }

    #[test]
    fn program_can_return_to_the_loader() {
        let mut apu = Apu::new();
        let mut now = 0;
        // mov $f1,#$80 (boot ROM back on) ; jmp $ffc9
        let code = [0x8F, 0x80, 0xF1, 0x5F, 0xC9, 0xFF];
        upload(&mut apu, &mut now, &[(0x0200, &code)], 0x0200);
        // mov $f6,#$42 ; bra self
        upload(
            &mut apu,
            &mut now,
            &[(0x0400, &[0x8F, 0x42, 0xF6, 0x2F, 0xFE])],
            0x0400,
        );
        apu.run_to(now + 100);
        assert_eq!(apu.read_port(2), 0x42);
    }

    #[test]
    fn timers_count_and_clear_on_read() {
        // mov $fa,#$10 ; mov $fc,#$00 ; mov $f1,#$05 ; bra self
        let mut apu = running(&[
            0x8F, 0x10, 0xFA, 0x8F, 0x00, 0xFC, 0x8F, 0x05, 0xF1, 0x2F, 0xFE,
        ]);
        // Timer 0 steps every 16 * 128 cycles, timer 2 every 256 * 16.
        apu.run_to(3 * 16 * 128 + 400);
        assert_eq!(apu.mem.read(0xFD), 3);
        assert_eq!(apu.mem.read(0xFD), 0);
        assert_eq!(apu.mem.read(0xFE), 0);
        assert_eq!(apu.mem.read(0xFF), 1);
        // The output is four bits wide.
        apu.run_to(apu.cycle + 20 * 16 * 128);
        assert_eq!(apu.mem.read(0xFD), 20 & 0x0F);
    }

    #[test]
    fn ports_and_control() {
        // mov a,$f4 ; mov $f5,a ; mov $f1,#$10 ; mov a,$f4 ; mov $f6,a ; bra self
        let mut apu = running(&[
            0xE4, 0xF4, 0xC4, 0xF5, 0x8F, 0x10, 0xF1, 0xE4, 0xF4, 0xC4, 0xF6, 0x2F, 0xFE,
        ]);
        apu.write_port(0, 0x99);
        apu.write_port(2, 0x55);
        apu.run_to(100);
        // Port 1 echoes what was written; CONTROL bit 4 then cleared ports 0 and 1.
        assert_eq!((apu.read_port(1), apu.read_port(2)), (0x99, 0x00));
        assert_eq!(apu.mem.from_cpu, [0, 0, 0x55, 0]);
    }

    #[test]
    fn dsp_is_reached_through_its_registers() {
        // mov $f2,#$0c ; mov $f3,#$7f ; mov $f2,#$8c ; mov $f3,#$11 ; mov $f2,#$0c ; mov a,$f3 ; mov $f4,a ; bra self
        let mut apu = running(&[
            0x8F, 0x0C, 0xF2, 0x8F, 0x7F, 0xF3, 0x8F, 0x8C, 0xF2, 0x8F, 0x11, 0xF3, 0x8F, 0x0C,
            0xF2, 0xE4, 0xF3, 0xC4, 0xF4, 0x2F, 0xFE,
        ]);
        apu.run_to(100);
        // The write through the mirror at $8c did not land.
        assert_eq!(apu.read_port(0), 0x7F);
    }

    #[test]
    fn samples_keep_time_and_overshoot_carries() {
        let mut apu = running(&[0x2F, 0xFE]);
        // One cycle at a time: BRA's four cycles overshoot and carry.
        for c in 1..=3200u64 {
            apu.run_to(c);
            assert!(apu.cycle >= c && apu.cycle < c + 4);
        }
        assert_eq!(apu.take_samples().len(), 2 * 100);
        assert!(apu.take_samples().is_empty());
        // Identical calls give identical units.
        let run = |steps: &[u64]| {
            let mut apu = Apu::new();
            for &s in steps {
                apu.run_to(s);
                apu.write_port(0, s as u8);
            }
            (
                apu.cycle,
                apu.cpu.clone(),
                apu.mem.to_cpu,
                apu.take_samples(),
            )
        };
        assert_eq!(run(&[10, 5000, 5001, 9000]), run(&[10, 5000, 5001, 9000]));
    }
}
