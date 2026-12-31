//! [`GameCore`] for the Game Boy.

use crate::machine::{BUTTONS, GameBoy, Model};
use crate::mbc::{CYCLES_PER_SECOND, RTC_STATE_SIZE, RTC_STATE_VERSION};
use crate::ppu::{FRAME_CYCLES, HEIGHT, WIDTH};
use crate::rec::{Compiled, RunFn};
use hoist_core::game::{AudioInfo, ControllerInfo, GameInfo, PortInfo, SaveInfo, VideoInfo};
use hoist_core::{CpuState, GameCore, Memory, Misses, Pages, Runtime};

pub struct GbCore {
    rom: &'static [u8],
    title: String,
    gb: GameBoy,
    /// Compiled code; without it the interpreter runs everything.
    compiled: Option<Compiled>,
    /// Save slot 1, the clock's state, which the host may write into to
    /// restore a saved clock, and what it held when last handed to the host.
    rtc_slot: [u8; RTC_STATE_SIZE],
    rtc_handed: [u8; RTC_STATE_SIZE],
    /// Vibration strength over the last frame.
    rumble: f32,
}

/// Save slot holding the cartridge clock's state.
const RTC_SLOT: u32 = 1;

/// The console's axes on a cartridge with an accelerometer (MBC7): how far the
/// console is tilted, ±32767 for on its side, positive with its right side
/// or its bottom lower.
const TILT_AXES: [&str; 2] = ["tilt_x", "tilt_y"];

impl GbCore {
    /// Start `rom` on the model its header asks for: a Game Boy Color for
    /// colour games, a Game Boy for the rest.
    ///
    /// Without a `program` the interpreter runs. With one, code that was not
    /// compiled still runs, through the interpreter, which records where, and
    /// keeps the pages of RAM it ran from.
    pub fn new(
        rom: &'static [u8],
        title: Option<String>,
        program: Option<RunFn>,
    ) -> Result<Self, String> {
        let mut gb = GameBoy::new(rom).map_err(|e| e.to_string())?;
        let title = title.unwrap_or_else(|| gb.header.title.clone());
        let compiled = program.map(|run| Compiled::new(run, &gb.cpu));
        gb.cpu.misses = compiled.is_some().then(Misses::default);
        Ok(GbCore {
            rom,
            title,
            gb,
            compiled,
            rtc_slot: [0; RTC_STATE_SIZE],
            rtc_handed: [0; RTC_STATE_SIZE],
            rumble: 0.0,
        })
    }

    /// Take in a clock state the host wrote into save slot 1.
    fn import_rtc(&mut self) {
        if self.rtc_slot != self.rtc_handed {
            if let Some(clock) = &mut self.gb.machine.cart.clock {
                clock.load(&self.rtc_slot);
            }
            self.rtc_handed = self.rtc_slot;
        }
    }
}

impl GameCore for GbCore {
    fn info(&self) -> GameInfo {
        let ram = &self.gb.machine.cart.ram;
        GameInfo {
            console: "gb",
            model: match self.gb.model {
                Model::Dmg => "dmg",
                Model::Cgb => "cgb",
            },
            title: self.title.clone(),
            video: VideoInfo {
                width: WIDTH as u32,
                height: HEIGHT as u32,
                fps: CYCLES_PER_SECOND as f64 / FRAME_CYCLES as f64,
            },
            audio: AudioInfo {
                sample_rate: crate::apu::SAMPLE_RATE,
                channels: 2,
            },
            ports: vec![PortInfo::pad(ControllerInfo {
                number: 0,
                buttons: BUTTONS.to_vec(),
                axes: if self.gb.machine.cart.has_tilt() {
                    TILT_AXES.to_vec()
                } else {
                    vec![]
                },
                motors: if self.gb.machine.cart.has_rumble() {
                    vec!["motor"]
                } else {
                    vec![]
                },
            })],
            saves: {
                let mut v = Vec::new();
                if !ram.is_empty() {
                    v.push(SaveInfo {
                        slot: 0,
                        kind: if self.gb.machine.cart.has_eeprom() {
                            "eeprom"
                        } else {
                            "cart_ram"
                        },
                        version: 1,
                        size: ram.len() as u32,
                        battery: self.gb.machine.cart.has_battery(),
                    });
                }
                if self.gb.machine.cart.clock.is_some() {
                    v.push(SaveInfo {
                        slot: RTC_SLOT,
                        kind: "rtc",
                        version: RTC_STATE_VERSION,
                        size: RTC_STATE_SIZE as u32,
                        battery: true,
                    });
                }
                v
            },
            media: None,
        }
    }

    fn reset(&mut self) {
        self.import_rtc();
        let controls = self.gb.machine.controls();
        let dirty = self.gb.machine.cart.ram_dirty;
        let ram = std::mem::take(&mut self.gb.machine.cart.ram);
        let clock = self.gb.machine.cart.clock.take();
        let misses = self.gb.cpu.misses.take();
        self.gb = GameBoy::new(self.rom).expect("ROM parsed before");
        self.gb.cpu.misses = misses;
        // Without a battery, it starts over too.
        let cart = &self.gb.machine.cart;
        if cart.has_battery() && cart.ram.len() == ram.len() {
            self.gb.machine.cart.ram = ram;
            self.gb.machine.cart.ram_dirty = dirty;
        }
        self.gb.machine.hold(controls);
        // The clock is on the cartridge: it keeps running through a reset.
        self.gb.machine.cart.clock = clock;
        self.compiled = self.compiled.take().map(|c| c.restart(&self.gb.cpu));
    }

    fn run_frame(&mut self) -> Result<(), String> {
        self.import_rtc();
        self.gb.machine.cart.rumble_cycles = 0;
        let r = match &mut self.compiled {
            Some(c) => c.run_frame(&mut self.gb).map_err(|e| e.to_string()),
            None => self.gb.run_frame().map_err(|e| e.to_string()),
        };
        // Counted at the base clock rate, whatever the CPU speed.
        self.rumble =
            (self.gb.machine.cart.rumble_cycles as f32 / crate::ppu::FRAME_CYCLES as f32).min(1.0);
        r
    }

    fn video(&self) -> (&[u8], u32, u32) {
        (self.gb.framebuffer(), WIDTH as u32, HEIGHT as u32)
    }

    fn audio(&self) -> &[f32] {
        self.gb.audio()
    }

    fn set_buttons(&mut self, controller: u32, mask: u32) {
        if controller == 0 {
            self.gb.set_buttons(mask as u8);
        }
    }

    fn set_axis(&mut self, controller: u32, axis: u32, value: i32) {
        if controller == 0 {
            self.gb.machine.cart.set_tilt(axis as usize, value);
        }
    }

    fn save_mut(&mut self, slot: u32) -> Option<&mut [u8]> {
        if slot == RTC_SLOT {
            self.import_rtc();
            let clock = self.gb.machine.cart.clock.as_ref()?;
            self.rtc_slot = clock.to_bytes();
            self.rtc_handed = self.rtc_slot;
            return Some(&mut self.rtc_slot);
        }
        let ram = &mut self.gb.machine.cart.ram;
        (slot == 0 && !ram.is_empty()).then_some(ram.as_mut_slice())
    }

    fn take_save_dirty(&mut self, slot: u32) -> bool {
        let cart = &mut self.gb.machine.cart;
        match slot {
            0 => {
                let dirty = std::mem::take(&mut cart.ram_dirty);
                // The clock is saved along with the game.
                if dirty && let Some(clock) = &mut cart.clock {
                    *clock.dirty() = true;
                }
                dirty
            }
            RTC_SLOT => cart
                .clock
                .as_mut()
                .is_some_and(|c| std::mem::take(c.dirty())),
            _ => false,
        }
    }

    fn set_time(&mut self, unix_seconds: f64) {
        self.import_rtc();
        if let Some(clock) = &mut self.gb.machine.cart.clock {
            clock.catch_up(unix_seconds.max(0.0) as u64);
        }
    }

    fn rumble(&self, controller: u32, motor: u32) -> f32 {
        if (controller, motor) == (0, 0) {
            self.rumble
        } else {
            0.0
        }
    }

    fn misses(&self) -> Option<&Misses<dyn Pages>> {
        self.gb.cpu.misses.as_ref().map(|m| m as _)
    }

    fn cpu_state(&self) -> CpuState {
        // The first 14 registers are the CPU's; the rest are the
        // interpreter's bookkeeping.
        match &self.compiled {
            Some(c) => CpuState {
                pc: c.pc as u32,
                halted: c.halted,
                cycles: c.cycles,
                regs: CpuState::wide(&c.regs[..14]),
            },
            None => {
                let cpu = &self.gb.cpu;
                CpuState {
                    pc: cpu.pc as u32,
                    halted: cpu.halted,
                    cycles: cpu.cycles,
                    regs: CpuState::wide(&cpu.regs.values()[..14]),
                }
            }
        }
    }

    fn memories(&self) -> Vec<Memory<'_>> {
        let m = &self.gb.machine;
        let (wram, hram) = m.memory();
        vec![
            ("WRAM", wram.into()),
            ("HRAM", hram.into()),
            ("VRAM", m.ppu.vram[..].into()),
            ("OAM", m.ppu.oam[..].into()),
        ]
    }
}

/// The Game Boy runtime, as a game module starts it.
pub struct GbRuntime;

impl Runtime for GbRuntime {
    type Program = RunFn;

    fn create(
        rom: &'static [u8],
        title: Option<String>,
        program: Option<RunFn>,
    ) -> Result<Box<dyn GameCore>, String> {
        Ok(Box::new(GbCore::new(rom, title, program)?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hoist_core::check_save;

    /// A game with an MBC3 clock that loops where it starts.
    fn core() -> GbCore {
        // MBC3 with a timer, RAM and a battery.
        game(0x10)
    }

    fn game(cartridge: u8) -> GbCore {
        let mut rom = vec![0; 0x8000];
        rom[0x100..0x102].copy_from_slice(&[0x18, 0xFE]);
        rom[0x147] = cartridge;
        rom[0x149] = 0x03; // 32 KiB of RAM
        rom[0x14D] = rom[0x134..0x14D]
            .iter()
            .fold(0u8, |c, b| c.wrapping_sub(*b).wrapping_sub(1));
        GbCore::new(rom.leak(), None, None).unwrap()
    }

    #[test]
    fn a_saves_layout() {
        // RAM of four banks.
        let mut core = game(0x10);
        let before = core.save_mut(0).unwrap().to_vec();
        let cart = &mut core.gb.machine.cart;
        cart.write_control(0x0000, 0x0A);
        for (bank, addr, v) in [(0, 0xA001, 1), (2, 0xBFFF, 2)] {
            cart.write_control(0x4000, bank);
            cart.write_ram(addr, v);
        }
        let written: [(usize, &[u8]); 2] = [(1, &[1]), (3 * 0x2000 - 1, &[2])];
        check_save(&mut core, 0, ("cart_ram", 1), &before, &written);
        // MBC2's 512 half-bytes, a byte each, which keeps all the game wrote.
        let mut core = game(0x06);
        let before = core.save_mut(0).unwrap().to_vec();
        let cart = &mut core.gb.machine.cart;
        cart.write_control(0x0000, 0x0A);
        cart.write_ram(0xA123, 0x5A);
        let written: [(usize, &[u8]); 1] = [(0x123, &[0x5A])];
        check_save(&mut core, 0, ("cart_ram", 1), &before, &written);
        // MBC7's EEPROM, of 16-bit words, by its serial lines.
        let mut core = game(0x22);
        let before = core.save_mut(0).unwrap().to_vec();
        let cart = &mut core.gb.machine.cart;
        cart.write_control(0x0000, 0x0A);
        cart.write_control(0x4000, 0x40);
        let mut send = |v: u32, bits: u32| {
            for i in (0..bits).rev() {
                let line = 0x80 | ((v >> i & 1) as u8 * 2);
                cart.write_ram(0xA080, line);
                cart.write_ram(0xA080, line | 0x40);
            }
            cart.write_ram(0xA080, 0);
        };
        send(0b100_1100_0000, 11); // writing allowed
        send(0b101_0000_0011 << 16 | 0x1234, 27); // word 3
        let written: [(usize, &[u8]); 1] = [(6, &[0x34, 0x12])];
        check_save(&mut core, 0, ("eeprom", 1), &before, &written);
    }

    #[test]
    fn a_saved_clock_loads() {
        let mut old = core();
        old.set_time(1_000.0);
        let saved = old.save_mut(RTC_SLOT).unwrap().to_vec();

        // As a host does it: a pointer from one call, the size from another.
        let mut new = core();
        let at = new.save_mut(RTC_SLOT).unwrap().as_mut_ptr();
        let slot = new.save_mut(RTC_SLOT).unwrap();
        assert_eq!(slot.as_mut_ptr(), at, "the slot moved");
        slot.copy_from_slice(&saved);
        // An hour, a minute and a second later.
        new.set_time(1_000.0 + 3_661.0);
        new.run_frame().unwrap();
        assert_eq!(new.save_mut(RTC_SLOT).unwrap()[..5], [1, 1, 1, 0, 0]);
    }

    #[test]
    fn a_rumble_cartridge_has_a_motor() {
        let motors = |core: &GbCore| core.info().ports[0].devices[0].controllers[0].motors.len();
        assert_eq!(motors(&core()), 0);
        // MBC5 with a motor, RAM and a battery.
        let mut core = game(0x1E);
        assert_eq!(motors(&core), 1);
        core.gb.machine.cart.write_control(0x4000, 0x08);
        core.run_frame().unwrap();
        assert!(core.rumble(0, 0) > 0.9);
        assert_eq!((core.rumble(0, 1), core.rumble(1, 0)), (0.0, 0.0));
    }

    #[test]
    fn a_reset_leaves_what_is_outside_the_console() {
        let mut core = core();
        core.gb.machine.cart.write_control(0x0000, 0x0A);
        core.gb.machine.cart.write_ram(0xA000, 0x12);
        core.set_buttons(0, 0x81);
        let fresh = GameBoy::new(core.rom).unwrap().machine.iflag;
        core.reset();
        assert_eq!(core.save_mut(0).unwrap()[0], 0x12);
        assert!(core.take_save_dirty(0), "the host hadn't kept it yet");
        assert!(!core.take_save_dirty(0));
        assert_eq!(core.gb.machine.controls().0, 0x81);
        // Held, not pressed again.
        assert_eq!(core.gb.machine.iflag, fresh);
        // MBC3 with RAM and no battery: it loses what it held.
        let mut core = game(0x12);
        let new = core.gb.machine.cart.ram.clone();
        core.gb.machine.cart.ram[0] = 0x12;
        core.reset();
        assert!(core.gb.machine.cart.ram == new);
    }
}
