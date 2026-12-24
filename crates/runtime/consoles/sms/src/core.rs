//! [`GameCore`] for the Master System and Game Gear.

use crate::header::{Mapper, Model};
use crate::machine::{BUTTONS, Console};
use crate::psg::{SAMPLE_RATE, clock_rate};
use crate::rec::{Compiled, RunFn};
use hoist_core::files::CodePage;
use hoist_core::game::{AudioInfo, GameInfo, PortInfo, SaveInfo, VideoInfo};
use hoist_core::pages::PageLog;
use hoist_core::{CpuState, GameCore, Loc, Runtime};
use std::collections::HashSet;

pub struct SmsCore {
    rom: &'static [u8],
    title: String,
    console: Console,
    /// Compiled code; without it the interpreter runs everything.
    compiled: Option<Compiled>,
    /// Buttons held on each port, and whether a controller is plugged in.
    held: [u32; 2],
    connected: [bool; 2],
}

/// The Pause button's bit: it is on the console, not on a controller.
const START: u32 = 0x40;

impl SmsCore {
    pub fn new(rom: &'static [u8], title: Option<String>) -> Result<Self, String> {
        let console = Console::new(rom).map_err(|e| e.to_string())?;
        let title = title
            .or_else(|| console.header.title.clone())
            .unwrap_or_default();
        Ok(SmsCore {
            rom,
            title,
            console,
            compiled: None,
            held: [0; 2],
            connected: [true; 2],
        })
    }

    /// Run compiled code instead of the interpreter. Code that was not
    /// compiled still runs, through the interpreter, which records where,
    /// and keeps the pages of RAM it ran from.
    pub fn with_program(mut self, run: RunFn) -> Self {
        self.compiled = Some(Compiled::new(run, &self.console.cpu));
        self.console.cpu.trace = Some(HashSet::new());
        self.console.cpu.pages = Some(PageLog::default());
        self
    }

    /// Whether the cartridge has RAM that keeps a game's progress. The one
    /// Codemasters game with RAM has no battery.
    fn saves(&self) -> bool {
        self.console.header.mapper == Mapper::Sega && !self.console.machine.cart.ram.is_empty()
    }

    fn is_game_gear(&self) -> bool {
        self.console.header.model == Model::GameGear
    }
}

impl GameCore for SmsCore {
    fn info(&self) -> GameInfo {
        let (_, width, height) = self.console.machine.vdp.picture();
        let frame = self.console.machine.vdp.frame_cycles();
        let port = |buttons: &[&'static str]| PortInfo {
            device: "gamepad",
            buttons: buttons.to_vec(),
            axes: vec![],
        };
        GameInfo {
            console: "sms",
            model: if self.is_game_gear() { "gg" } else { "sms" },
            title: self.title.clone(),
            video: VideoInfo {
                width: width as u32,
                height: height as u32,
                fps: clock_rate(self.console.header.standard) as f64 / frame as f64,
            },
            audio: AudioInfo {
                sample_rate: SAMPLE_RATE,
                channels: 2,
            },
            // The second controller has no Pause: the console has one.
            ports: if self.is_game_gear() {
                vec![port(&BUTTONS)]
            } else {
                vec![port(&BUTTONS), port(&BUTTONS[..6])]
            },
            saves: if self.saves() {
                vec![SaveInfo {
                    slot: 0,
                    kind: "cart_ram",
                    size: self.console.machine.cart.ram.len() as u32,
                    battery: true,
                }]
            } else {
                vec![]
            },
            media: None,
        }
    }

    fn reset(&mut self) {
        // The cartridge's RAM survives a reset; the rest starts over.
        let ram = std::mem::take(&mut self.console.machine.cart.ram);
        let misses = self.console.cpu.trace.take();
        let pages = self.console.cpu.pages.take();
        self.console = Console::new(self.rom).expect("ROM parsed before");
        self.console.machine.cart.ram = ram;
        self.console.cpu.trace = misses;
        self.console.cpu.pages = pages;
        self.compiled = self.compiled.take().map(|c| c.restart(&self.console.cpu));
    }

    fn run_frame(&mut self) -> Result<(), String> {
        match &mut self.compiled {
            Some(c) => c.run_frame(&mut self.console),
            None => self.console.run_frame(),
        }
        .map_err(|e| e.to_string())
    }

    fn video(&self) -> (&[u8], u32, u32) {
        let (pixels, width, height) = self.console.machine.vdp.picture();
        (pixels, width as u32, height as u32)
    }

    fn audio(&self) -> &[f32] {
        &self.console.machine.psg.samples
    }

    fn set_buttons(&mut self, port: u32, mask: u32) {
        let port = port as usize;
        if port < if self.is_game_gear() { 1 } else { 2 } {
            self.held[port] = mask;
            let seen = if self.connected[port] {
                mask
            } else {
                mask & START
            };
            self.console.set_buttons(port, seen as u8);
        }
    }

    fn set_axis(&mut self, _port: u32, _axis: u32, _value: i32) {}

    /// An empty port reads as a controller with nothing held.
    fn connect(&mut self, port: u32, connected: bool) {
        if !self.is_game_gear() && port < 2 {
            self.connected[port as usize] = connected;
            self.set_buttons(port, self.held[port as usize]);
        }
    }

    fn save_mut(&mut self, slot: u32) -> Option<&mut [u8]> {
        (slot == 0 && self.saves()).then_some(self.console.machine.cart.ram.as_mut_slice())
    }

    fn take_save_dirty(&mut self, slot: u32) -> bool {
        slot == 0 && self.saves() && std::mem::take(&mut self.console.machine.cart.ram_dirty)
    }

    fn set_time(&mut self, _unix_seconds: f64) {}

    fn misses(&self) -> Vec<Loc> {
        hoist_core::loc::sorted(self.console.cpu.trace.as_ref())
    }

    fn miss_pages(&self) -> Option<&[CodePage]> {
        Some(self.console.cpu.pages.as_ref().map_or(&[], |l| l.pages()))
    }

    fn misses_version(&self) -> u64 {
        let misses = self
            .console
            .cpu
            .trace
            .as_ref()
            .map_or(0, |t| t.len() as u64);
        misses + self.console.cpu.pages.as_ref().map_or(0, |l| l.changes)
    }

    fn cpu_state(&self) -> CpuState {
        match &self.compiled {
            Some(c) => CpuState {
                pc: c.pc as u32,
                halted: c.halted,
                cycles: c.cycles,
                regs: c.regs.to_vec(),
            },
            None => {
                let cpu = &self.console.cpu;
                CpuState {
                    pc: cpu.pc as u32,
                    halted: cpu.halted,
                    cycles: cpu.cycles,
                    regs: cpu.regs.values().to_vec(),
                }
            }
        }
    }
}

/// The Master System and Game Gear runtime, as a game module starts it.
pub struct SmsRuntime;

impl Runtime for SmsRuntime {
    type Program = RunFn;

    fn create(
        rom: &'static [u8],
        title: Option<String>,
        program: Option<RunFn>,
    ) -> Result<Box<dyn GameCore>, String> {
        let core = SmsCore::new(rom, title)?;
        Ok(Box::new(match program {
            Some(run) => core.with_program(run),
            None => core,
        }))
    }
}
