//! [`GameCore`] for the Mega Drive.

use crate::cart::Region;
use crate::cpu::TAIL;
use crate::machine::Genesis;
use crate::pads::BUTTONS;
use crate::rec::{Compiled, RunFn};
use crate::vdp::WIDTH;
use crate::ym2612::SAMPLE;
use hoist_core::files::CodePage;
use hoist_core::game::{AudioInfo, GameInfo, PortInfo, SaveInfo, VideoInfo};
use hoist_core::loc::Trace;
use hoist_core::pages::PageLog;
use hoist_core::{CpuState, GameCore, Loc, Memory, Runtime, to_bytes};

pub struct GenesisCore {
    genesis: Genesis,
    rom: &'static [u8],
    title: String,
    pixels: Vec<u8>,
    size: (u32, u32),
    audio: Vec<f32>,
    /// Compiled code; without it the interpreter runs everything.
    compiled: Option<Compiled>,
}

impl GenesisCore {
    pub fn new(rom: &'static [u8], title: String) -> Result<Self, String> {
        let genesis = Genesis::new(rom).map_err(|e| e.to_string())?;
        let mut core = GenesisCore {
            genesis,
            rom,
            title,
            pixels: Vec::new(),
            size: (0, 0),
            audio: Vec::new(),
            compiled: None,
        };
        core.show();
        Ok(core)
    }

    /// Run compiled code instead of the interpreter. Code that was not
    /// compiled still runs, through the interpreter, which records where,
    /// and keeps the pages of RAM it ran from.
    pub fn with_program(mut self, run: RunFn) -> Self {
        self.compiled = Some(Compiled::new(run, &self.genesis));
        self.genesis.trace = Some(Trace::default());
        self.genesis.pages = Some(PageLog::new(TAIL));
        self
    }

    /// Take the VDP's finished picture.
    fn show(&mut self) {
        let vdp = &self.genesis.machine.vdp;
        self.size = (vdp.width as u32, vdp.height as u32);
        self.pixels.clear();
        for row in vdp.frame.chunks(WIDTH).take(vdp.height) {
            for p in &row[..vdp.width] {
                self.pixels.extend_from_slice(&p.to_le_bytes());
            }
        }
    }
}

impl GameCore for GenesisCore {
    fn info(&self) -> GameInfo {
        let m = &self.genesis.machine;
        let ports = if m.cart.j_cart { 4 } else { 2 };
        GameInfo {
            console: "genesis",
            model: if m.region == Region::Europe {
                "pal"
            } else {
                "ntsc"
            },
            title: self.title.clone(),
            video: VideoInfo {
                width: self.size.0,
                height: self.size.1,
                fps: m.fps(),
            },
            audio: AudioInfo {
                sample_rate: (m.hz() as f64 / SAMPLE as f64).round() as u32,
                channels: 2,
            },
            ports: (0..ports)
                .map(|_| PortInfo {
                    device: "genesis-pad",
                    buttons: BUTTONS.to_vec(),
                    axes: vec![],
                })
                .collect(),
            saves: m
                .cart
                .save()
                .map(|(kind, size)| SaveInfo {
                    slot: 0,
                    kind,
                    size: size as u32,
                    battery: true,
                })
                .into_iter()
                .collect(),
            media: None,
        }
    }

    fn reset(&mut self) {
        // The cartridge keeps its save, where the host knows it to be, and
        // the controllers stay plugged in. The rest starts over.
        let Ok(mut new) = Genesis::new(self.rom) else {
            return;
        };
        let old = &mut self.genesis;
        std::mem::swap(&mut new.machine.cart, &mut old.machine.cart);
        new.machine.cart.reset();
        for (new, old) in new.machine.pads.iter_mut().zip(&old.machine.pads) {
            new.connected = old.connected;
            new.buttons = old.buttons;
        }
        new.trace = old.trace.take();
        new.pages = old.pages.take();
        self.genesis = new;
        self.compiled = self.compiled.take().map(|c| c.restart(&self.genesis));
    }

    fn run_frame(&mut self) -> Result<(), String> {
        match &mut self.compiled {
            Some(c) => c.run_frame(&mut self.genesis),
            None => self.genesis.run_frame(),
        }
        .map_err(|e| e.to_string())?;
        self.show();
        self.audio = self.genesis.machine.sound.take_samples();
        Ok(())
    }

    fn video(&self) -> (&[u8], u32, u32) {
        (&self.pixels, self.size.0, self.size.1)
    }

    fn audio(&self) -> &[f32] {
        &self.audio
    }

    fn set_buttons(&mut self, port: u32, mask: u32) {
        if let Some(p) = self.genesis.machine.pads.get_mut(port as usize) {
            p.buttons = mask as u16;
        }
    }

    fn set_axis(&mut self, _port: u32, _axis: u32, _value: i32) {}

    fn connect(&mut self, port: u32, connected: bool) {
        if let Some(p) = self.genesis.machine.pads.get_mut(port as usize) {
            p.connected = connected;
        }
    }

    fn save_mut(&mut self, slot: u32) -> Option<&mut [u8]> {
        let cart = &mut self.genesis.machine.cart;
        (slot == 0 && cart.save().is_some()).then(|| cart.save_mut())
    }

    fn take_save_dirty(&mut self, slot: u32) -> bool {
        slot == 0 && self.genesis.machine.cart.take_dirty()
    }

    fn set_time(&mut self, _unix_seconds: f64) {}

    fn misses(&self) -> Vec<Loc> {
        hoist_core::loc::sorted(self.genesis.trace.as_ref())
    }

    fn miss_pages(&self) -> Option<&[CodePage]> {
        Some(self.genesis.pages.as_ref().map_or(&[], |l| l.pages()))
    }

    fn misses_version(&self) -> u64 {
        let misses = self.genesis.trace.as_ref().map_or(0, |t| t.len() as u64);
        misses + self.genesis.pages.as_ref().map_or(0, |l| l.changes)
    }

    fn cpu_state(&self) -> CpuState {
        let g = &self.genesis;
        let (pc, halted, mut regs) = match &self.compiled {
            Some(c) => (c.pc, c.stopped, CpuState::wide(&c.regs)),
            None => (g.pc, g.stopped, CpuState::wide(g.regs.values())),
        };
        // The Z80's too, whose code is the interpreter's in both.
        let (z80, z80_pc) = g.machine.z80.state();
        regs.extend(CpuState::wide(z80));
        regs.push(z80_pc.into());
        CpuState {
            pc,
            halted,
            cycles: g.machine.clock,
            regs,
        }
    }

    fn memories(&self) -> Vec<Memory<'_>> {
        let m = &self.genesis.machine;
        vec![
            ("RAM", m.ram[..].into()),
            ("sound RAM", m.z80.ram[..].into()),
            ("VRAM", m.vdp.vram[..].into()),
            ("CRAM", to_bytes(m.vdp.cram.iter().map(|v| v.to_le_bytes()))),
            (
                "VSRAM",
                to_bytes(m.vdp.vsram.iter().map(|v| v.to_le_bytes())),
            ),
            ("VDP registers", m.vdp.regs[..].into()),
        ]
    }
}

/// The Mega Drive / Genesis runtime, as a game module starts it.
pub struct GenesisRuntime;

impl Runtime for GenesisRuntime {
    type Program = RunFn;

    fn create(
        rom: &'static [u8],
        title: Option<String>,
        program: Option<RunFn>,
    ) -> Result<Box<dyn GameCore>, String> {
        let core = GenesisCore::new(rom, title.unwrap_or_default())?;
        Ok(Box::new(match program {
            Some(run) => core.with_program(run),
            None => core,
        }))
    }
}
