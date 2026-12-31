//! [`GameCore`] for the Super NES.

use crate::apu::SAMPLE_RATE;
use crate::cart::Region;
use crate::machine::{BUTTONS, Snes};
use crate::ppu::{HEIGHT, WIDTH};
use crate::rec::{Compiled, RunFn};
use hoist_core::game::{
    AudioInfo, ControllerInfo, DeviceInfo, GameInfo, PortInfo, SaveInfo, VideoInfo,
};
use hoist_core::{CpuState, GameCore, Memory, Misses, Pages, Runtime, Tv, to_bytes};

pub struct SnesCore {
    rom: &'static [u8],
    title: String,
    snes: Snes,
    audio: Vec<f32>,
    /// Compiled code; without it the interpreter runs everything.
    compiled: Option<Compiled>,
}

impl SnesCore {
    /// Without a `program` the interpreter runs. With one, code that was not
    /// compiled still runs, through the interpreter, which records where, and
    /// keeps the pages of RAM it ran from.
    pub fn new(
        rom: &'static [u8],
        title: Option<String>,
        program: Option<RunFn>,
    ) -> Result<Self, String> {
        let mut snes = Snes::new(rom).map_err(|e| e.to_string())?;
        let compiled = program.map(|run| Compiled::new(run, &snes));
        snes.misses = compiled.is_some().then(Misses::default);
        Ok(SnesCore {
            rom,
            title: title.unwrap_or_default(),
            snes,
            audio: Vec::new(),
            compiled,
        })
    }
}

impl GameCore for SnesCore {
    fn info(&self) -> GameInfo {
        let device = |name, numbers: std::ops::Range<u32>| DeviceInfo {
            name,
            controllers: numbers
                .map(|number| ControllerInfo {
                    number,
                    buttons: BUTTONS.to_vec(),
                    axes: vec![],
                    motors: vec![],
                })
                .collect(),
        };
        let ports = vec![
            PortInfo {
                devices: vec![device("pad", 0..1)],
            },
            PortInfo {
                devices: vec![device("pad", 1..2), device("multitap", 1..5)],
            },
        ];
        let cart = &self.snes.machine.cart;
        let saves = if cart.header.battery() {
            vec![SaveInfo {
                slot: 0,
                kind: "cart_ram",
                version: 1,
                size: cart.sram.len() as u32,
                battery: true,
            }]
        } else {
            vec![]
        };
        GameInfo {
            console: "snes",
            model: match cart.header.region {
                Region::Ntsc => "ntsc",
                Region::Pal => "pal",
            },
            title: self.title.clone(),
            video: VideoInfo {
                width: WIDTH,
                height: HEIGHT,
                fps: self.snes.machine.fps(),
            },
            audio: AudioInfo {
                sample_rate: SAMPLE_RATE,
                channels: 2,
            },
            ports,
            saves,
            media: None,
        }
    }

    fn reset(&mut self) {
        // RAM with a battery keeps what it holds, and the controllers stay as
        // they are; the rest starts over.
        let old = self.snes.machine.cart.header.battery().then(|| {
            let cart = &mut self.snes.machine.cart;
            (std::mem::take(&mut cart.sram), cart.sram_dirty)
        });
        let controllers = self.snes.machine.controllers();
        let misses = self.snes.misses.take();
        self.snes = Snes::new(self.rom).expect("ROM parsed before");
        if let Some(old) = old {
            let cart = &mut self.snes.machine.cart;
            (cart.sram, cart.sram_dirty) = old;
        }
        self.snes.machine.set_controllers(controllers);
        self.snes.misses = misses;
        self.compiled = self.compiled.take().map(|c| c.restart(&self.snes));
    }

    fn run_frame(&mut self) -> Result<(), String> {
        let ran = match &mut self.compiled {
            Some(c) => c.run_frame(&mut self.snes),
            None => self.snes.run_frame(),
        };
        // Also what a frame that stopped part way had drawn.
        self.snes.machine.ppu.flush();
        ran.map_err(|e| e.to_string())?;
        self.audio = self.snes.machine.apu.take_samples();
        Ok(())
    }

    fn video(&self) -> (&[u8], u32, u32) {
        (self.snes.framebuffer(), WIDTH, HEIGHT)
    }

    fn video_aspect(&self) -> f32 {
        let tv = match self.snes.machine.cart.header.region {
            Region::Ntsc => Tv::Ntsc,
            Region::Pal => Tv::Pal,
        };
        tv.aspect(WIDTH.into(), self.snes.machine.dot_hz(), HEIGHT.into())
    }

    fn audio(&self) -> &[f32] {
        &self.audio
    }

    fn set_buttons(&mut self, controller: u32, mask: u32) {
        self.snes
            .machine
            .set_buttons(controller as usize, mask as u16);
    }

    fn plug(&mut self, port: u32, device: Option<u32>) {
        self.snes.machine.plug(port as usize, device);
    }

    fn connect(&mut self, controller: u32, connected: bool) {
        self.snes.machine.connect(controller, connected);
    }

    fn save_mut(&mut self, slot: u32) -> Option<&mut [u8]> {
        let cart = &mut self.snes.machine.cart;
        (slot == 0 && cart.header.battery()).then_some(cart.sram.as_mut_slice())
    }

    fn take_save_dirty(&mut self, slot: u32) -> bool {
        let cart = &mut self.snes.machine.cart;
        slot == 0 && cart.header.battery() && std::mem::take(&mut cart.sram_dirty)
    }

    fn misses(&self) -> Option<&Misses<dyn Pages>> {
        self.snes.misses.as_ref().map(|m| m as _)
    }

    fn cpu_state(&self) -> CpuState {
        let (pc, waiting, regs) = match &self.compiled {
            Some(c) => (c.pc, c.waiting, CpuState::wide(&c.regs)),
            None => (
                self.snes.pc,
                self.snes.waiting,
                CpuState::wide(self.snes.regs.values()),
            ),
        };
        CpuState {
            pc,
            halted: waiting,
            cycles: self.snes.machine.clock,
            regs,
        }
    }

    fn memories(&self) -> Vec<Memory<'_>> {
        let m = &self.snes.machine;
        let (vram, cgram, oam) = m.ppu.memory();
        vec![
            ("WRAM", m.wram().into()),
            ("VRAM", to_bytes(vram.iter().map(|v| v.to_le_bytes()))),
            ("CGRAM", to_bytes(cgram.iter().map(|v| v.to_le_bytes()))),
            ("OAM", oam.into()),
            ("sound RAM", m.apu.ram().into()),
        ]
    }
}

/// The Super NES runtime, as a game module starts it.
pub struct SnesRuntime;

impl Runtime for SnesRuntime {
    type Program = RunFn;

    fn create(
        rom: &'static [u8],
        title: Option<String>,
        program: Option<RunFn>,
    ) -> Result<Box<dyn GameCore>, String> {
        Ok(Box::new(SnesCore::new(rom, title, program)?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hoist_core::check_save;
    use hoist_interp::Bus;

    /// A cartridge with the least its header needs, and no code to speak of.
    fn game(board: u8, country: u8) -> SnesCore {
        let mut rom = vec![0; 0x8000];
        rom[0x7FC0..0x7FD5].fill(b' ');
        rom[0x7FD5..0x7FDA].copy_from_slice(&[0x20, board, 0x08, 1, country]);
        rom[0x7FDC..0x7FE0].copy_from_slice(&[0xFF, 0xFF, 0, 0]);
        rom[0x7FFC..0x7FFE].copy_from_slice(&[0x00, 0x80]);
        SnesCore::new(rom.leak(), None, None).unwrap()
    }

    /// Pixels are 8:7 on an NTSC television, and 1.386 on a PAL one.
    #[test]
    fn the_picture_has_a_televisions_shape() {
        let pixels = |country| game(1, country).video_aspect() * 224.0 / 256.0;
        assert!((pixels(1) - 8.0 / 7.0).abs() < 1e-4);
        assert!((pixels(2) - 1.3862).abs() < 1e-4);
    }

    #[test]
    fn a_reset_leaves_what_is_outside_the_console() {
        let game = |board| game(board, 0x01);
        let mut core = game(2);
        core.set_buttons(0, 0x801);
        core.set_buttons(4, 5);
        core.connect(1, false);
        core.plug(0, None);
        core.plug(1, Some(1));
        let controllers = core.snes.machine.controllers();
        core.snes.machine.cart.sram_dirty = true;
        core.snes.machine.cart.sram[0] = 0x12;
        core.reset();
        assert_eq!(core.snes.machine.cart.sram[0], 0x12);
        assert!(
            core.snes.machine.cart.sram_dirty,
            "the host hadn't kept it yet"
        );
        assert_eq!(core.snes.machine.controllers(), controllers);
        assert_eq!(controllers.0, [0x801, 0, 0, 0, 5]);
        // RAM without a battery loses what it held.
        let mut core = game(1);
        let new = core.snes.machine.cart.sram.clone();
        core.snes.machine.cart.sram[0] = 0x12;
        core.reset();
        assert!(core.snes.machine.cart.sram == new);
    }

    #[test]
    fn a_saves_layout() {
        let mut core = game(2, 0x01);
        let before = core.save_mut(0).unwrap().to_vec();
        core.snes.machine.write8(0x70_0012, 7);
        check_save(&mut core, 0, ("cart_ram", 1), &before, &[(0x12, &[7])]);
    }
}
