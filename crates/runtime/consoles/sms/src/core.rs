//! [`GameCore`] for the Master System and Game Gear.

use crate::header::{Mapper, Model};
use crate::machine::{BUTTONS, Console};
use crate::psg::{SAMPLE_RATE, clock_rate};
use crate::rec::{Compiled, RunFn};
use hoist_core::files::CodePage;
use hoist_core::game::{AudioInfo, GameInfo, PortInfo, SaveInfo, VideoInfo};
use hoist_core::pages::PageLog;
use hoist_core::{CpuState, GameCore, Loc, Memory, Runtime};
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
        // The cartridge's RAM survives a reset, and the controllers stay as
        // they are; the rest starts over.
        let buttons = self.console.machine.buttons();
        let dirty = self.console.machine.cart.ram_dirty;
        let ram = std::mem::take(&mut self.console.machine.cart.ram);
        let misses = self.console.cpu.trace.take();
        let pages = self.console.cpu.pages.take();
        self.console = Console::new(self.rom).expect("ROM parsed before");
        self.console.machine.cart.ram = ram;
        self.console.machine.cart.ram_dirty = dirty;
        self.console.machine.hold(buttons);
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
                regs: CpuState::wide(&c.regs),
            },
            None => {
                let cpu = &self.console.cpu;
                CpuState {
                    pc: cpu.pc as u32,
                    halted: cpu.halted,
                    cycles: cpu.cycles,
                    regs: CpuState::wide(cpu.regs.values()),
                }
            }
        }
    }

    fn memories(&self) -> Vec<Memory<'_>> {
        let m = &self.console.machine;
        vec![
            ("RAM", m.ram().into()),
            ("VRAM", m.vdp.vram[..].into()),
            ("CRAM", m.vdp.cram().into()),
            ("VDP registers", m.vdp.regs[..].into()),
        ]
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::header::BANK;
    use crate::rec::{Ctx, REGS};
    use hoist_isa_z80 as z80;

    /// A game with cartridge RAM, that writes to it, then counts the frame
    /// interrupts there while it goes round two instructions at `LOOP`.
    fn game() -> &'static [u8] {
        let start = [
            0xF3, 0xED, 0x56, // di; im 1
            0x3E, 0x08, 0x32, 0xFC, 0xFF, // ld a,8; ld ($FFFC),a
            0x32, 0x00, 0x80, // ld ($8000),a
            0x3E, 0x60, 0xD3, 0xBF, // ld a,$60; out ($BF),a
            0x3E, 0x81, 0xD3, 0xBF, // ld a,$81; out ($BF),a
            0xFB, // ei
            0x00, 0x18, 0xFD, // nop; jr LOOP
        ];
        let interrupt = [
            0xDB, 0xBF, // in a,($BF)
            0x21, 0x01, 0x80, 0x34, // ld hl,$8001; inc (hl)
            0xFB, 0xC9, // ei; ret
        ];
        let mut rom = vec![0; 4 * BANK];
        rom[..start.len()].copy_from_slice(&start);
        rom[0x38..0x38 + interrupt.len()].copy_from_slice(&interrupt);
        rom[0x7FF0..0x7FF8].copy_from_slice(b"TMR SEGA");
        rom[0x7FFF] = 0x4F;
        rom.leak()
    }

    const LOOP: u32 = 20;

    /// The loop as compiled code, and nothing else.
    fn compiled(cx: &mut Ctx, r: &mut [u32; REGS], mut pc: u32) -> u32 {
        while pc == LOOP || pc == LOOP + 1 {
            let reg = |r: hoist_ir::Reg| r.0 as usize;
            r[reg(z80::R)] = (r[reg(z80::R)] + 1) & 0x7F;
            r[reg(z80::Q)] = 0;
            if pc == LOOP {
                pc += 1;
                cx.cyc += 4;
            } else {
                pc = LOOP;
                r[reg(z80::WZ)] = LOOP;
                cx.cyc += 12;
            }
            if cx.cyc >= cx.budget {
                break;
            }
        }
        pc
    }

    #[test]
    fn compiled_code_is_interrupted_where_the_interpreter_is() {
        let new = || SmsCore::new(game(), None).unwrap();
        let (mut one, mut other) = (new(), new().with_program(compiled));
        for frame in 0..200 {
            one.run_frame().unwrap();
            other.run_frame().unwrap();
            assert_eq!(one.cpu_state(), other.cpu_state(), "frame {frame}");
            assert_eq!(one.save_mut(0), other.save_mut(0), "frame {frame}");
        }
        // It counted, and only the loop was compiled.
        assert!(one.save_mut(0).unwrap()[1] > 190);
        let missed: Vec<u32> = other.misses().iter().map(|l| l.addr).collect();
        assert!(missed.contains(&0) && missed.contains(&0x38));
        assert!(!missed.contains(&LOOP));
    }

    #[test]
    fn a_reset_leaves_what_is_outside_the_console() {
        let mut core = SmsCore::new(game(), None).unwrap();
        assert!(!core.take_save_dirty(0));
        core.run_frame().unwrap();
        core.save_mut(0).unwrap()[0x7FFF] = 0x12;
        core.set_buttons(0, START | 1);
        core.reset();
        assert_eq!(core.console.machine.buttons(), [START as u8 | 1, 0]);
        assert!(!core.console.machine.nmi, "held, not pressed again");
        assert!(core.take_save_dirty(0), "the host hadn't kept it yet");
        assert!(!core.take_save_dirty(0));
        assert_eq!(core.save_mut(0).unwrap()[..1], [8]);
        assert_eq!(core.save_mut(0).unwrap()[0x7FFF], 0x12);
        assert_eq!(core.save_mut(1), None);
    }
}
