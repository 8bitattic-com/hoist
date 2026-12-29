//! [`GameCore`] for the NES.

use crate::machine::{BUTTONS, Nes};
use crate::ppu::{HEIGHT, WIDTH};
use crate::rec::{Compiled, RunFn};
use hoist_core::files::CodePage;
use hoist_core::game::{AudioInfo, GameInfo, PortInfo, SaveInfo, VideoInfo};
use hoist_core::loc::Trace;
use hoist_core::pages::PageLog;
use hoist_core::{CpuState, GameCore, Loc, Memory, Runtime};

/// NTSC frame rate: 1.789773 MHz / 29780.5 cycles.
pub const FPS: f64 = 60.0988;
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
    pub fn new(rom: &'static [u8], title: String) -> Result<Self, String> {
        let nes = Nes::new(rom).map_err(|e| e.to_string())?;
        Ok(NesCore {
            rom,
            title,
            nes,
            audio: Vec::new(),
            compiled: None,
        })
    }

    /// Run compiled code instead of the interpreter. Code that was not
    /// compiled still runs, through the interpreter, which records where,
    /// and keeps the pages of RAM it ran from.
    pub fn with_program(mut self, run: RunFn) -> Self {
        self.compiled = Some(Compiled::new(run, &self.nes));
        self.nes.trace = Some(Trace::default());
        self.nes.pages = Some(PageLog::default());
        self
    }
}

impl GameCore for NesCore {
    fn info(&self) -> GameInfo {
        let pad = || PortInfo {
            device: "nes-pad",
            buttons: BUTTONS.to_vec(),
            axes: vec![],
        };
        let cart = &self.nes.machine.cart;
        let saves = if cart.has_battery() {
            vec![SaveInfo {
                slot: 0,
                kind: "cart_ram",
                size: cart.prg_ram.len() as u32,
                battery: true,
            }]
        } else {
            vec![]
        };
        GameInfo {
            console: "nes",
            model: "ntsc",
            title: self.title.clone(),
            video: VideoInfo {
                width: WIDTH,
                height: HEIGHT,
                fps: FPS,
            },
            audio: AudioInfo {
                sample_rate: SAMPLE_RATE,
                channels: 1,
            },
            ports: vec![pad(), pad()],
            saves,
            media: None,
        }
    }

    fn reset(&mut self) {
        // Battery RAM survives a reset, and the controllers stay as they are;
        // the rest of the console starts over.
        let ram = std::mem::take(&mut self.nes.machine.cart.prg_ram);
        let dirty = self.nes.machine.cart.prg_ram_dirty;
        let controllers = self.nes.machine.controllers();
        let misses = self.nes.trace.take();
        let pages = self.nes.pages.take();
        self.nes = Nes::new(self.rom).expect("ROM parsed before");
        self.nes.machine.cart.prg_ram = ram;
        self.nes.machine.cart.prg_ram_dirty = dirty;
        self.nes.machine.set_controllers(controllers);
        self.nes.trace = misses;
        self.nes.pages = pages;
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

    fn audio(&self) -> &[f32] {
        &self.audio
    }

    fn set_buttons(&mut self, port: u32, mask: u32) {
        self.nes.machine.set_buttons(port as usize, mask as u8);
    }

    fn set_axis(&mut self, _port: u32, _axis: u32, _value: i32) {}

    fn connect(&mut self, port: u32, connected: bool) {
        if let Some(c) = self.nes.machine.connected.get_mut(port as usize) {
            *c = connected;
        }
    }

    fn save_mut(&mut self, slot: u32) -> Option<&mut [u8]> {
        let cart = &mut self.nes.machine.cart;
        (slot == 0 && cart.has_battery()).then_some(cart.prg_ram.as_mut_slice())
    }

    fn take_save_dirty(&mut self, slot: u32) -> bool {
        let cart = &mut self.nes.machine.cart;
        slot == 0 && std::mem::take(&mut cart.prg_ram_dirty)
    }

    fn set_time(&mut self, _unix_seconds: f64) {}

    fn misses(&self) -> Vec<Loc> {
        hoist_core::loc::sorted(self.nes.trace.as_ref())
    }

    fn miss_pages(&self) -> Option<&[CodePage]> {
        Some(self.nes.pages.as_ref().map_or(&[], |l| l.pages()))
    }

    fn misses_version(&self) -> u64 {
        let misses = self.nes.trace.as_ref().map_or(0, |t| t.len() as u64);
        misses + self.nes.pages.as_ref().map_or(0, |l| l.changes)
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
        let core = NesCore::new(rom, title.unwrap_or_default())?;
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
        // A cartridge of one 16 KiB bank, and no code to speak of.
        let mut rom = b"NES\x1A\x01\x01".to_vec();
        rom.resize(16 + 0x4000 + 0x2000, 0);
        let mut core = NesCore::new(rom.leak(), String::new()).unwrap();
        core.set_buttons(0, 0x81);
        core.connect(1, false);
        core.nes.machine.cart.prg_ram_dirty = true;
        core.reset();
        assert!(
            core.nes.machine.cart.prg_ram_dirty,
            "the host hadn't kept it yet"
        );
        assert_eq!(core.nes.machine.controllers(), ([0x81, 0], [true, false]));
    }
}
