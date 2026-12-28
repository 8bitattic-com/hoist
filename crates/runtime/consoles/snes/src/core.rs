//! [`GameCore`] for the Super NES.

use crate::apu::SAMPLE_RATE;
use crate::machine::{BUTTONS, Snes};
use crate::ppu::{HEIGHT, WIDTH};
use crate::rec::{Compiled, RunFn};
use hoist_core::files::CodePage;
use hoist_core::game::{AudioInfo, GameInfo, PortInfo, SaveInfo, VideoInfo};
use hoist_core::loc::Trace;
use hoist_core::pages::PageLog;
use hoist_core::{CpuState, GameCore, Loc, Memory, Runtime, to_bytes};

pub struct SnesCore {
    rom: &'static [u8],
    title: String,
    snes: Snes,
    audio: Vec<f32>,
    /// Compiled code; without it the interpreter runs everything.
    compiled: Option<Compiled>,
}

impl SnesCore {
    pub fn new(rom: &'static [u8], title: String) -> Result<Self, String> {
        let snes = Snes::new(rom).map_err(|e| e.to_string())?;
        Ok(SnesCore {
            rom,
            title,
            snes,
            audio: Vec::new(),
            compiled: None,
        })
    }

    /// Run compiled code instead of the interpreter. Code that was not
    /// compiled still runs, through the interpreter, which records where,
    /// and keeps the pages of RAM it ran from.
    pub fn with_program(mut self, run: RunFn) -> Self {
        self.compiled = Some(Compiled::new(run, &self.snes));
        self.snes.trace = Some(Trace::default());
        self.snes.pages = Some(PageLog::default());
        self
    }
}

impl GameCore for SnesCore {
    fn info(&self) -> GameInfo {
        let pad = || PortInfo {
            device: "snes-pad",
            buttons: BUTTONS.to_vec(),
            axes: vec![],
        };
        let cart = &self.snes.machine.cart;
        let saves = if cart.header.battery() {
            vec![SaveInfo {
                slot: 0,
                kind: "cart_ram",
                size: cart.sram.len() as u32,
                battery: true,
            }]
        } else {
            vec![]
        };
        GameInfo {
            console: "snes",
            model: match cart.header.region {
                crate::cart::Region::Ntsc => "ntsc",
                crate::cart::Region::Pal => "pal",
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
            ports: vec![pad(), pad()],
            saves,
            media: None,
        }
    }

    fn reset(&mut self) {
        // Battery RAM survives a reset, and the controllers stay as they are;
        // the rest of the console starts over.
        let ram = std::mem::take(&mut self.snes.machine.cart.sram);
        let dirty = self.snes.machine.cart.sram_dirty;
        let controllers = self.snes.machine.controllers();
        let misses = self.snes.trace.take();
        let pages = self.snes.pages.take();
        self.snes = Snes::new(self.rom).expect("ROM parsed before");
        self.snes.machine.cart.sram = ram;
        self.snes.machine.cart.sram_dirty = dirty;
        self.snes.machine.set_controllers(controllers);
        self.snes.trace = misses;
        self.snes.pages = pages;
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

    fn audio(&self) -> &[f32] {
        &self.audio
    }

    fn set_buttons(&mut self, port: u32, mask: u32) {
        self.snes.machine.set_buttons(port as usize, mask as u16);
    }

    fn set_axis(&mut self, _port: u32, _axis: u32, _value: i32) {}

    fn connect(&mut self, port: u32, connected: bool) {
        if let Some(c) = self.snes.machine.connected.get_mut(port as usize) {
            *c = connected;
        }
    }

    fn save_mut(&mut self, slot: u32) -> Option<&mut [u8]> {
        let cart = &mut self.snes.machine.cart;
        (slot == 0 && cart.header.battery()).then_some(cart.sram.as_mut_slice())
    }

    fn take_save_dirty(&mut self, slot: u32) -> bool {
        let cart = &mut self.snes.machine.cart;
        slot == 0 && cart.header.battery() && std::mem::take(&mut cart.sram_dirty)
    }

    fn set_time(&mut self, _unix_seconds: f64) {}

    fn misses(&self) -> Vec<Loc> {
        hoist_core::loc::sorted(self.snes.trace.as_ref())
    }

    fn miss_pages(&self) -> Option<&[CodePage]> {
        Some(self.snes.pages.as_ref().map_or(&[], |l| l.pages()))
    }

    fn misses_version(&self) -> u64 {
        let misses = self.snes.trace.as_ref().map_or(0, |t| t.len() as u64);
        misses + self.snes.pages.as_ref().map_or(0, |l| l.changes)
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
        let core = SnesCore::new(rom, title.unwrap_or_default())?;
        Ok(Box::new(match program {
            Some(run) => core.with_program(run),
            None => core,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reset_leaves_what_is_outside_the_console() {
        // The least a cartridge's header needs, and no code to speak of.
        let mut rom = vec![0; 0x8000];
        rom[0x7FC0..0x7FD5].fill(b' ');
        rom[0x7FD5..0x7FDA].copy_from_slice(&[0x20, 0, 0x08, 0, 0x01]);
        rom[0x7FDC..0x7FE0].copy_from_slice(&[0xFF, 0xFF, 0, 0]);
        rom[0x7FFC..0x7FFE].copy_from_slice(&[0x00, 0x80]);
        let mut core = SnesCore::new(rom.leak(), String::new()).unwrap();
        core.set_buttons(0, 0x801);
        core.connect(1, false);
        core.snes.machine.cart.sram_dirty = true;
        core.reset();
        assert!(
            core.snes.machine.cart.sram_dirty,
            "the host hadn't kept it yet"
        );
        assert_eq!(core.snes.machine.controllers(), ([0x801, 0], [true, false]));
    }
}
