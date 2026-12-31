//! [`GameCore`] for the Master System and Game Gear.

use crate::header::{Mapper, Model, Standard};
use crate::machine::{BUTTONS, Console};
use crate::psg::{SAMPLE_RATE, clock_rate};
use crate::rec::{Compiled, RunFn};
use hoist_core::game::{AudioInfo, ControllerInfo, GameInfo, PortInfo, SaveInfo, VideoInfo};
use hoist_core::{CpuState, GameCore, Memory, Misses, Pages, Plugs, Runtime, Tv};

pub struct SmsCore {
    rom: &'static [u8],
    title: String,
    console: Console,
    /// Compiled code; without it the interpreter runs everything.
    compiled: Option<Compiled>,
    /// Buttons held on each controller, and what is plugged in.
    held: [u32; 2],
    plugs: Plugs<2, 2>,
}

/// The Pause button's bit: it is on the console, not on a controller.
const START: u32 = 0x40;

impl SmsCore {
    /// Without a `program` the interpreter runs. With one, code that was not
    /// compiled still runs, through the interpreter, which records where, and
    /// keeps the pages of RAM it ran from.
    pub fn new(
        rom: &'static [u8],
        title: Option<String>,
        program: Option<RunFn>,
    ) -> Result<Self, String> {
        let mut console = Console::new(rom).map_err(|e| e.to_string())?;
        let title = title
            .or_else(|| console.header.title.clone())
            .unwrap_or_default();
        let compiled = program.map(|run| Compiled::new(run, &console.cpu));
        console.cpu.misses = compiled.is_some().then(Misses::default);
        Ok(SmsCore {
            rom,
            title,
            console,
            compiled,
            held: [0; 2],
            plugs: Plugs::default(),
        })
    }

    /// Whether the cartridge has RAM that keeps a game's progress. The one
    /// Codemasters game with RAM has no battery.
    fn saves(&self) -> bool {
        self.console.header.mapper == Mapper::Sega && !self.console.machine.cart.ram.is_empty()
    }

    fn is_game_gear(&self) -> bool {
        self.console.header.model == Model::GameGear
    }

    /// Have the console see what is held on what is plugged in. An empty port
    /// reads as a controller with nothing held.
    fn hold(&mut self) {
        for (n, held) in self.held.into_iter().enumerate() {
            let there = self.is_game_gear() || self.plugs.has(n, 0, n);
            let seen = if there { held } else { held & START };
            self.console.set_buttons(n, seen as u8);
        }
    }
}

impl GameCore for SmsCore {
    fn info(&self) -> GameInfo {
        let (_, width, height) = self.console.machine.vdp.picture();
        let frame = self.console.machine.vdp.frame_cycles();
        let pad = |number, buttons: &[&'static str]| {
            PortInfo::pad(ControllerInfo {
                number,
                buttons: buttons.to_vec(),
                axes: vec![],
                motors: vec![],
            })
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
                vec![pad(0, &BUTTONS)]
            } else {
                vec![pad(0, &BUTTONS), pad(1, &BUTTONS[..6])]
            },
            saves: if self.saves() {
                vec![SaveInfo {
                    slot: 0,
                    kind: "cart_ram",
                    version: 1,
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
        // RAM with a battery keeps what it holds, and the controllers stay as
        // they are; the rest starts over.
        let buttons = self.console.machine.buttons();
        let old = self.saves().then(|| {
            let cart = &mut self.console.machine.cart;
            (std::mem::take(&mut cart.ram), cart.ram_dirty)
        });
        let misses = self.console.cpu.misses.take();
        self.console = Console::new(self.rom).expect("ROM parsed before");
        if let Some(old) = old {
            let cart = &mut self.console.machine.cart;
            (cart.ram, cart.ram_dirty) = old;
        }
        self.console.machine.hold(buttons);
        self.console.cpu.misses = misses;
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

    /// The Master System's as on a television, with three dots to every two of
    /// the CPU's clocks. The Game Gear's pixels are taken for square.
    fn video_aspect(&self) -> f32 {
        let (_, width, height) = self.video();
        let (width, height) = (f64::from(width), f64::from(height));
        if self.is_game_gear() {
            return (width / height) as f32;
        }
        let standard = self.console.header.standard;
        let tv = match standard {
            Standard::Ntsc => Tv::Ntsc,
            Standard::Pal => Tv::Pal,
        };
        tv.aspect(width, clock_rate(standard) as f64 * 1.5, height)
    }

    fn audio(&self) -> &[f32] {
        &self.console.machine.psg.samples
    }

    fn set_buttons(&mut self, controller: u32, mask: u32) {
        let controllers = if self.is_game_gear() { 1 } else { 2 };
        if controller < controllers {
            self.held[controller as usize] = mask;
            self.hold();
        }
    }

    fn plug(&mut self, port: u32, device: Option<u32>) {
        self.plugs.plug(port, device);
        self.hold();
    }

    fn connect(&mut self, controller: u32, connected: bool) {
        self.plugs.connect(controller, connected);
        self.hold();
    }

    fn save_mut(&mut self, slot: u32) -> Option<&mut [u8]> {
        (slot == 0 && self.saves()).then_some(self.console.machine.cart.ram.as_mut_slice())
    }

    fn take_save_dirty(&mut self, slot: u32) -> bool {
        slot == 0 && self.saves() && std::mem::take(&mut self.console.machine.cart.ram_dirty)
    }

    fn misses(&self) -> Option<&Misses<dyn Pages>> {
        self.console.cpu.misses.as_ref().map(|m| m as _)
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
        Ok(Box::new(SmsCore::new(rom, title, program)?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::header::BANK;
    use crate::rec::{Ctx, REGS};
    use hoist_core::check_save;
    use hoist_interp::Bus;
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
        let new = |program| SmsCore::new(game(), None, program).unwrap();
        let (mut one, mut other) = (new(None), new(Some(compiled)));
        for frame in 0..200 {
            one.run_frame().unwrap();
            other.run_frame().unwrap();
            assert_eq!(one.cpu_state(), other.cpu_state(), "frame {frame}");
            assert_eq!(one.save_mut(0), other.save_mut(0), "frame {frame}");
        }
        // It counted, and only the loop was compiled.
        assert!(one.save_mut(0).unwrap()[1] > 190);
        let missed = other.misses().unwrap().locations();
        let missed: Vec<u32> = missed.iter().map(|l| l.addr).collect();
        assert!(missed.contains(&0) && missed.contains(&0x38));
        assert!(!missed.contains(&LOOP));
    }

    #[test]
    fn an_empty_port_still_leaves_pause() {
        let mut core = SmsCore::new(game(), None, None).unwrap();
        let held = |core: &SmsCore| core.console.machine.buttons();
        core.set_buttons(0, START | 1);
        core.set_buttons(1, 2);
        core.plug(0, None);
        core.connect(1, false);
        assert_eq!(held(&core), [START as u8, 0]);
        core.reset();
        assert_eq!(held(&core), [START as u8, 0]);
        core.plug(0, Some(0));
        core.connect(1, true);
        assert_eq!(held(&core), [START as u8 | 1, 2]);
    }

    /// Pixels are 8:7 on an NTSC television, and 1.386 on a PAL one.
    #[test]
    fn the_picture_has_its_screens_shape() {
        let mut core = SmsCore::new(game(), None, None).unwrap();
        let mut aspect = |standard, model| {
            core.console.header.standard = standard;
            core.console.header.model = model;
            core.video_aspect() * 192.0 / 256.0
        };
        assert!((aspect(Standard::Ntsc, Model::MasterSystem) - 8.0 / 7.0).abs() < 1e-4);
        assert!((aspect(Standard::Pal, Model::MasterSystem) - 1.3862).abs() < 1e-4);
        assert_eq!(aspect(Standard::Ntsc, Model::GameGear), 1.0);
    }

    #[test]
    fn a_reset_leaves_what_is_outside_the_console() {
        let mut core = SmsCore::new(game(), None, None).unwrap();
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
        // Codemasters' RAM has no battery: it loses what it held.
        core.console.header.mapper = Mapper::Codemasters;
        core.reset();
        assert_eq!(core.console.machine.cart.ram[0x7FFF], 0);
    }

    #[test]
    fn a_saves_layout() {
        let mut core = SmsCore::new(game(), None, None).unwrap();
        let before = core.save_mut(0).unwrap().to_vec();
        for (addr, v) in [(0xFFFC, 8), (0x8001, 1), (0xFFFC, 0x0C), (0xBFFF, 2)] {
            core.console.machine.write8(addr, v);
        }
        let written: [(usize, &[u8]); 2] = [(1, &[1]), (0x7FFF, &[2])];
        check_save(&mut core, 0, ("cart_ram", 1), &before, &written);
    }
}
