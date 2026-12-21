//! [`GameCore`] for the Nintendo 64.

use crate::ai::SAMPLE_RATE;
use crate::cart::{Header, Region};
use crate::cpu::N64;
use crate::machine::Machine;
use crate::si::{AXES, BUTTONS, PORTS};
use hoist_core::game::{AudioInfo, GameInfo, PortInfo, VideoInfo};
use hoist_core::{CpuState, GameCore, Loc, Runtime};
use std::collections::HashSet;

pub struct N64Core {
    rom: &'static [u8],
    title: String,
    n64: N64,
    audio: Vec<f32>,
}

impl N64Core {
    /// Start `rom`, in the console's byte order.
    pub fn new(rom: &'static [u8], title: Option<String>) -> Result<Self, String> {
        let header = Header::parse(rom).ok_or("not an N64 ROM image")?;
        let mut n64 = N64::new(Machine::new(rom)?);
        n64.trace = Some(HashSet::new());
        Ok(N64Core {
            rom,
            title: title.unwrap_or(header.title),
            n64,
            audio: Vec::new(),
        })
    }
}

impl GameCore for N64Core {
    fn info(&self) -> GameInfo {
        let m = &self.n64.machine;
        GameInfo {
            console: "n64",
            model: match m.region {
                Region::Ntsc => "ntsc",
                Region::Pal => "pal",
            },
            title: self.title.clone(),
            video: VideoInfo {
                width: m.vi.width,
                height: m.vi.height,
                fps: crate::machine::CPU_HZ as f64
                    / m.vi.field_cycles(crate::machine::CPU_HZ) as f64,
            },
            audio: AudioInfo {
                sample_rate: SAMPLE_RATE,
                channels: 2,
            },
            ports: (0..PORTS)
                .map(|_| PortInfo {
                    device: "n64-controller",
                    buttons: BUTTONS.to_vec(),
                    axes: AXES.to_vec(),
                })
                .collect(),
            saves: Vec::new(),
            media: None,
        }
    }

    fn reset(&mut self) {
        let trace = self.n64.trace.take();
        if let Ok(m) = Machine::new(self.rom) {
            self.n64 = N64::new(m);
        }
        self.n64.trace = trace;
    }

    fn run_frame(&mut self) -> Result<(), String> {
        self.n64.run_frame().map_err(|e| e.to_string())?;
        self.audio = std::mem::take(&mut self.n64.machine.ai.out);
        Ok(())
    }

    fn video(&self) -> (&[u8], u32, u32) {
        let vi = &self.n64.machine.vi;
        (&vi.pixels, vi.width, vi.height)
    }

    fn audio(&self) -> &[f32] {
        &self.audio
    }

    fn set_buttons(&mut self, port: u32, mask: u32) {
        if let Some(p) = self.n64.machine.si.pads.get_mut(port as usize) {
            p.buttons = mask;
        }
    }

    fn set_axis(&mut self, port: u32, axis: u32, value: i32) {
        if let Some(a) = self
            .n64
            .machine
            .si
            .pads
            .get_mut(port as usize)
            .and_then(|p| p.axes.get_mut(axis as usize))
        {
            *a = value;
        }
    }

    fn connect(&mut self, port: u32, connected: bool) {
        if let Some(p) = self.n64.machine.si.pads.get_mut(port as usize) {
            p.connected = connected;
        }
    }

    fn save_mut(&mut self, _slot: u32) -> Option<&mut [u8]> {
        None
    }

    fn take_save_dirty(&mut self, _slot: u32) -> bool {
        false
    }

    fn set_time(&mut self, _unix_seconds: f64) {}

    fn misses(&self) -> Vec<Loc> {
        hoist_core::loc::sorted(self.n64.trace.as_ref())
    }

    fn cpu_state(&self) -> CpuState {
        CpuState {
            pc: self.n64.pc,
            halted: false,
            cycles: self.n64.machine.clock,
            regs: self.n64.regs.values().to_vec(),
        }
    }
}

/// A compiled program's entry point: run from `pc`, returning where it
/// stopped. A program that returns `pc` itself has no code there, and the
/// interpreter takes over.
pub type Program = fn(pc: u32) -> u32;

/// The Nintendo 64 runtime, as a game module starts it. Its "ROM" is the
/// image in the console's byte order. Nothing is compiled yet, so the
/// program goes unused and the interpreter runs the game.
pub struct N64Runtime;

impl Runtime for N64Runtime {
    type Program = Program;

    fn create(
        rom: &'static [u8],
        title: Option<String>,
        _program: Option<Program>,
    ) -> Result<Box<dyn GameCore>, String> {
        Ok(Box::new(N64Core::new(rom, title)?))
    }
}
