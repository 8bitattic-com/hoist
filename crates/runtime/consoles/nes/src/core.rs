//! [`GameCore`] for the NES.

use crate::machine::{BUTTONS, Nes};
use crate::ppu::{HEIGHT, WIDTH};
use crate::rec::{Compiled, RunFn};
use crate::region::Region;
use hoist_core::game::{
    AudioInfo, ControllerInfo, DeviceInfo, GameInfo, PortInfo, SaveInfo, VideoInfo,
};
use hoist_core::{CpuState, GameCore, Memory, Misses, Pages, Runtime, Tv};

pub use crate::apu::SAMPLE_RATE;

pub struct NesCore {
    rom: &'static [u8],
    title: String,
    nes: Nes,
    audio: Vec<f32>,
    /// Compiled code; without it the interpreter runs everything.
    compiled: Option<Compiled>,
}

impl NesCore {
    /// Without a `program` the interpreter runs. With one, code that was not
    /// compiled still runs, through the interpreter, which records where, and
    /// keeps the pages of RAM it ran from.
    pub fn new(
        rom: &'static [u8],
        title: Option<String>,
        program: Option<RunFn>,
    ) -> Result<Self, String> {
        let mut nes = Nes::new(rom).map_err(|e| e.to_string())?;
        let compiled = program.map(|run| Compiled::new(run, &nes));
        nes.misses = compiled.is_some().then(Misses::default);
        Ok(NesCore {
            rom,
            title: title.unwrap_or_default(),
            nes,
            audio: Vec::new(),
            compiled,
        })
    }
}

impl GameCore for NesCore {
    fn info(&self) -> GameInfo {
        let controllers = |numbers: &[u32]| {
            let pad = |&number| ControllerInfo {
                number,
                buttons: BUTTONS.to_vec(),
                axes: vec![],
                motors: vec![],
            };
            numbers.iter().map(pad).collect()
        };
        let port = |n: u32| PortInfo {
            devices: vec![
                DeviceInfo {
                    name: "pad",
                    controllers: controllers(&[n]),
                },
                DeviceInfo {
                    name: "four-score",
                    controllers: controllers(&[n, n + 2]),
                },
            ],
        };
        let cart = &self.nes.machine.cart;
        let save = |slot, kind, size: usize| SaveInfo {
            slot,
            kind,
            version: 1,
            size: size as u32,
            battery: true,
        };
        let mut saves = Vec::new();
        if cart.has_battery() {
            saves.push(save(0, "cart_ram", cart.prg_ram.len()));
            saves.extend(cart.sound_ram().map(|size| save(1, "sound_ram", size)));
        }
        GameInfo {
            console: "nes",
            model: match cart.header.region {
                Region::Ntsc => "ntsc",
                Region::Pal => "pal",
            },
            title: self.title.clone(),
            video: VideoInfo {
                width: WIDTH,
                height: HEIGHT,
                fps: cart.header.region.fps(),
            },
            audio: AudioInfo {
                sample_rate: SAMPLE_RATE,
                channels: 1,
            },
            ports: vec![port(0), port(1)],
            saves,
            media: None,
        }
    }

    fn reset(&mut self) {
        // RAM with a battery keeps what it holds, and the controllers stay as
        // they are; the rest starts over.
        let old = self.nes.machine.cart.has_battery().then(|| {
            let cart = &mut self.nes.machine.cart;
            (std::mem::take(&mut cart.prg_ram), cart.prg_ram_dirty)
        });
        let sound = self.nes.machine.battery_sound();
        let sound = sound.map(|(ram, dirty)| (ram.to_vec(), *dirty));
        let controllers = self.nes.machine.controllers();
        let misses = self.nes.misses.take();
        self.nes = Nes::new(self.rom).expect("ROM parsed before");
        if let Some(old) = old {
            let cart = &mut self.nes.machine.cart;
            (cart.prg_ram, cart.prg_ram_dirty) = old;
        }
        if let (Some(old), Some(new)) = (sound, self.nes.machine.battery_sound()) {
            new.0.copy_from_slice(&old.0);
            *new.1 = old.1;
        }
        self.nes.machine.set_controllers(controllers);
        self.nes.misses = misses;
        self.compiled = self.compiled.take().map(|c| c.restart(&self.nes));
    }

    fn run_frame(&mut self) -> Result<(), String> {
        match &mut self.compiled {
            Some(c) => c.run_frame(&mut self.nes).map_err(|e| e.to_string())?,
            None => self.nes.run_frame().map_err(|e| e.to_string())?,
        }
        self.audio = self.nes.machine.apu.take_samples();
        Ok(())
    }

    fn video(&self) -> (&[u8], u32, u32) {
        (self.nes.framebuffer(), WIDTH, HEIGHT)
    }

    fn video_aspect(&self) -> f32 {
        let region = self.nes.machine.cart.header.region;
        let tv = match region {
            Region::Ntsc => Tv::Ntsc,
            Region::Pal => Tv::Pal,
        };
        tv.aspect(WIDTH.into(), region.dot_hz(), HEIGHT.into())
    }

    fn audio(&self) -> &[f32] {
        &self.audio
    }

    fn set_buttons(&mut self, controller: u32, mask: u32) {
        self.nes
            .machine
            .set_buttons(controller as usize, mask as u8);
    }

    fn plug(&mut self, port: u32, device: Option<u32>) {
        self.nes.machine.plug(port as usize, device);
    }

    fn connect(&mut self, controller: u32, connected: bool) {
        self.nes.machine.connect(controller, connected);
    }

    fn save_mut(&mut self, slot: u32) -> Option<&mut [u8]> {
        let m = &mut self.nes.machine;
        match slot {
            0 => (m.cart.has_battery()).then_some(m.cart.prg_ram.as_mut_slice()),
            1 => Some(m.battery_sound()?.0),
            _ => None,
        }
    }

    fn take_save_dirty(&mut self, slot: u32) -> bool {
        let m = &mut self.nes.machine;
        match slot {
            0 => std::mem::take(&mut m.cart.prg_ram_dirty),
            1 => (m.battery_sound()).is_some_and(|(_, dirty)| std::mem::take(dirty)),
            _ => false,
        }
    }

    fn misses(&self) -> Option<&Misses<dyn Pages>> {
        self.nes.misses.as_ref().map(|m| m as _)
    }

    fn cpu_state(&self) -> CpuState {
        let n = self.nes.regs.values().len();
        let (pc, regs) = match &self.compiled {
            Some(c) => (c.pc, CpuState::wide(&c.regs[..n])),
            None => (self.nes.pc, CpuState::wide(self.nes.regs.values())),
        };
        CpuState {
            pc: pc as u32,
            halted: false,
            cycles: self.nes.machine.cycles,
            regs,
        }
    }

    fn memories(&self) -> Vec<Memory<'_>> {
        let m = &self.nes.machine;
        let (vram, palette) = m.ppu.memory();
        let mut all = vec![
            ("RAM", m.ram[..].into()),
            ("PRG RAM", m.cart.prg_ram[..].into()),
            ("CHR", m.cart.chr()[..].into()),
            ("VRAM", vram.into()),
            ("palette", palette.into()),
            ("OAM", m.ppu.oam[..].into()),
        ];
        if let Some(m) = m.cart.mmc5() {
            all.push(("expansion RAM", m.ram[..].into()));
        }
        all
    }
}

/// The NES runtime, as a game module starts it.
pub struct NesRuntime;

impl Runtime for NesRuntime {
    type Program = RunFn;

    fn create(
        rom: &'static [u8],
        title: Option<String>,
        program: Option<RunFn>,
    ) -> Result<Box<dyn GameCore>, String> {
        Ok(Box::new(NesCore::new(rom, title, program)?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hoist_core::check_save;
    use hoist_interp::Bus;

    /// Pixels are 8:7 on an NTSC television, and 1.386:1 on a PAL one.
    #[test]
    fn the_picture_has_a_televisions_shape() {
        for (pal, pixel) in [(0, 8.0 / 7.0_f64), (1, 2_950_000.0 / 2_128_137.0)] {
            let mut rom = b"NES\x1A\x01\x01".to_vec();
            rom.resize(16 + 0x4000 + 0x2000, 0);
            rom[9] = pal;
            let core = NesCore::new(rom.leak(), None, None).unwrap();
            assert_eq!(core.video_aspect(), (256.0 / 240.0 * pixel) as f32);
        }
    }

    #[test]
    fn a_reset_leaves_what_is_outside_the_console() {
        // A cartridge of one 16 KiB bank, and no code to speak of.
        let game = |battery| {
            let mut rom = b"NES\x1A\x01\x01".to_vec();
            rom.push(battery);
            rom.resize(16 + 0x4000 + 0x2000, 0);
            NesCore::new(rom.leak(), None, None).unwrap()
        };
        let mut core = game(2);
        core.set_buttons(0, 0x81);
        core.set_buttons(2, 5);
        core.connect(1, false);
        core.plug(0, Some(1));
        core.plug(1, None);
        let controllers = core.nes.machine.controllers();
        core.nes.machine.cart.prg_ram_dirty = true;
        core.nes.machine.cart.prg_ram[0] = 0x12;
        core.reset();
        assert_eq!(core.nes.machine.cart.prg_ram[0], 0x12);
        assert!(
            core.nes.machine.cart.prg_ram_dirty,
            "the host hadn't kept it yet"
        );
        assert_eq!(core.nes.machine.controllers(), controllers);
        assert_eq!(controllers.0, [0x81, 0, 5, 0]);
        // A Namco 163 has a second memory the battery keeps.
        let mut rom = b"NES\x1A\x01\x01\x32\x10".to_vec();
        rom.resize(16 + 0x4000 + 0x2000, 0);
        let mut core = NesCore::new(rom.leak(), None, None).unwrap();
        let sizes = core.info().saves.iter().map(|s| s.size).collect::<Vec<_>>();
        assert_eq!(sizes, [0x2000, 0x80]);
        assert!(!core.take_save_dirty(1));
        core.save_mut(1).unwrap()[5] = 0x34;
        for (at, v) in [(0xF800, 6), (0x4800, 0x56)] {
            core.nes.machine.write8(at, v);
        }
        core.reset();
        assert_eq!(core.save_mut(1).unwrap()[5..7], [0x34, 0x56]);
        assert!(core.take_save_dirty(1) && !core.take_save_dirty(1));
        // RAM without a battery loses what it held.
        let mut core = game(0);
        core.nes.machine.cart.prg_ram[0] = 0x12;
        core.reset();
        assert_eq!(core.nes.machine.cart.prg_ram[0], 0);
    }

    #[test]
    fn a_saves_layout() {
        // Bit after bit, bank 3 of an MMC1 with 32 KiB.
        let mmc1 = [0, 0, 1, 1, 0].map(|bit| (0xA000, bit));
        let mmc1 = [&mmc1[..], &[(0x6123, 7)]].concat();
        for (mapper, writes, at) in [
            (0, &[(0x6123, 7)][..], 0x123),
            (1, &mmc1, 0x6123),
            // An MMC5's bank 3.
            (
                5,
                &[(0x5102, 2), (0x5103, 1), (0x5113, 3), (0x6123, 7)],
                0x6123,
            ),
        ] {
            let mut rom = b"NES\x1A\x01\x01".to_vec();
            rom.extend([mapper << 4 | 2, 8, 0, 0, 0x90]);
            rom.resize(16 + 0x4000 + 0x2000, 0);
            let mut core = NesCore::new(rom.leak(), None, None).unwrap();
            let before = core.save_mut(0).unwrap().to_vec();
            for &(addr, v) in writes {
                core.nes.machine.cycles += 4;
                core.nes.machine.write8(addr, v);
            }
            check_save(&mut core, 0, ("cart_ram", 1), &before, &[(at, &[7])]);
        }
        // A Namco 163's sound RAM, written from an address in it on.
        let mut rom = b"NES\x1A\x01\x01\x32\x10".to_vec();
        rom.resize(16 + 0x4000 + 0x2000, 0);
        let mut core = NesCore::new(rom.leak(), None, None).unwrap();
        let before = core.save_mut(1).unwrap().to_vec();
        for (addr, v) in [(0xF800, 0x80 | 0x23), (0x4800, 7), (0x4800, 8)] {
            core.nes.machine.write8(addr, v);
        }
        check_save(&mut core, 1, ("sound_ram", 1), &before, &[(0x23, &[7, 8])]);
    }
}
