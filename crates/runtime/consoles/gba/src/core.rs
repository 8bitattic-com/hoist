//! [`GameCore`] for the Game Boy Advance.

use crate::apu::SAMPLE_RATE;
use crate::cart::Cartridge;
use crate::cpu::Gba;
use crate::machine::{BUTTONS, CPU_HZ, Machine};
use crate::pack;
use crate::ppu::{HEIGHT, LINE_CYCLES, LINES, WIDTH};
use crate::rec::{Compiled, Program};
use crate::rtc::STATE_SIZE;
use hoist_core::files::CodePage;
use hoist_core::game::{AudioInfo, GameInfo, PortInfo, SaveInfo, VideoInfo};
use hoist_core::pages::PageLog;
use hoist_core::{CpuState, GameCore, Loc, Memory, Runtime};
use std::collections::HashSet;

/// Switch the console on with a pack's BIOS and ROM ([`pack`]).
pub fn boot(image: &'static [u8]) -> Result<Gba, String> {
    let (bios, rom) = pack::read(image).ok_or("not a Game Boy Advance boot pack")?;
    if !pack::has_bios(bios) {
        return Err("no Game Boy Advance BIOS".into());
    }
    Ok(Gba::new(Machine::new(bios, Cartridge::new(rom))))
}

/// Save slot holding the cartridge clock's state.
const RTC_SLOT: u32 = 1;

pub struct GbaCore {
    image: &'static [u8],
    title: String,
    gba: Gba,
    audio: Vec<f32>,
    /// Compiled code; without it the interpreter runs everything.
    compiled: Option<Compiled>,
    /// Save slot 1, the clock's state, which the host may write into to
    /// restore a saved clock, and what it held when last handed to the host.
    rtc_slot: [u8; STATE_SIZE],
    rtc_handed: [u8; STATE_SIZE],
}

impl GbaCore {
    pub fn new(image: &'static [u8], title: Option<String>) -> Result<Self, String> {
        let gba = boot(image)?;
        Ok(GbaCore {
            image,
            title: title.unwrap_or_else(|| pack::title(gba.machine.cart.rom)),
            gba,
            audio: Vec::new(),
            compiled: None,
            rtc_slot: [0; STATE_SIZE],
            rtc_handed: [0; STATE_SIZE],
        })
    }

    /// Run compiled code instead of the interpreter. Code that was not
    /// compiled still runs, through the interpreter, which records where,
    /// and keeps the pages of RAM it ran from.
    pub fn with_program(mut self, program: Program) -> Self {
        self.compiled = Some(Compiled::new(program, &mut self.gba));
        self.gba.trace = Some(HashSet::new());
        self.gba.page_log = Some(PageLog::default());
        self
    }

    /// Take in a clock state the host wrote into save slot 1.
    fn import_rtc(&mut self) {
        if self.rtc_slot != self.rtc_handed {
            if let Some(rtc) = &mut self.gba.machine.cart.rtc {
                rtc.load(&self.rtc_slot);
            }
            self.rtc_handed = self.rtc_slot;
        }
    }
}

impl GameCore for GbaCore {
    fn info(&self) -> GameInfo {
        let cart = &self.gba.machine.cart;
        let mut saves = Vec::new();
        if !cart.save.is_empty() {
            saves.push(SaveInfo {
                slot: 0,
                kind: cart.kind.name(),
                size: cart.save.len() as u32,
                battery: true,
            });
        }
        if cart.rtc.is_some() {
            saves.push(SaveInfo {
                slot: RTC_SLOT,
                kind: "rtc",
                size: STATE_SIZE as u32,
                battery: true,
            });
        }
        GameInfo {
            console: "gba",
            model: "agb",
            title: self.title.clone(),
            video: VideoInfo {
                width: WIDTH as u32,
                height: HEIGHT as u32,
                fps: CPU_HZ as f64 / (LINE_CYCLES * LINES as u64) as f64,
            },
            audio: AudioInfo {
                sample_rate: SAMPLE_RATE,
                channels: 2,
            },
            ports: vec![PortInfo {
                device: "gamepad",
                buttons: BUTTONS.to_vec(),
                axes: vec![],
            }],
            saves,
            media: None,
        }
    }

    fn reset(&mut self) {
        self.import_rtc();
        let Ok(mut gba) = boot(self.image) else {
            return;
        };
        // What saves is on the cartridge, and its clock keeps running.
        let (new, old) = (&mut gba.machine.cart, &mut self.gba.machine.cart);
        new.save = std::mem::take(&mut old.save);
        new.dirty = old.dirty;
        new.rtc = old.rtc.take();
        gba.machine.set_buttons(self.gba.machine.buttons());
        gba.trace = self.gba.trace.take();
        gba.page_log = self.gba.page_log.take();
        self.gba = gba;
        self.compiled = self.compiled.take().map(|c| c.restart(&mut self.gba));
    }

    fn run_frame(&mut self) -> Result<(), String> {
        self.import_rtc();
        let before = self.gba.machine.clock;
        match &mut self.compiled {
            Some(c) => c.run_frame(&mut self.gba),
            None => self.gba.run_frame(),
        }
        let m = &mut self.gba.machine;
        if let Some(rtc) = &mut m.cart.rtc {
            rtc.tick((m.clock - before) as u32);
        }
        self.audio.clear();
        std::mem::swap(&mut self.audio, &mut m.apu.samples);
        Ok(())
    }

    fn video(&self) -> (&[u8], u32, u32) {
        (&self.gba.machine.ppu.frame, WIDTH as u32, HEIGHT as u32)
    }

    fn audio(&self) -> &[f32] {
        &self.audio
    }

    fn set_buttons(&mut self, port: u32, mask: u32) {
        if port == 0 {
            self.gba.machine.set_buttons(mask);
        }
    }

    fn set_axis(&mut self, _port: u32, _axis: u32, _value: i32) {}

    fn save_mut(&mut self, slot: u32) -> Option<&mut [u8]> {
        if slot == RTC_SLOT {
            self.import_rtc();
            let rtc = self.gba.machine.cart.rtc.as_ref()?;
            self.rtc_slot = rtc.to_bytes();
            self.rtc_handed = self.rtc_slot;
            return Some(&mut self.rtc_slot);
        }
        let save = &mut self.gba.machine.cart.save;
        (slot == 0 && !save.is_empty()).then_some(save.as_mut_slice())
    }

    fn take_save_dirty(&mut self, slot: u32) -> bool {
        let cart = &mut self.gba.machine.cart;
        match slot {
            0 => {
                let dirty = std::mem::take(&mut cart.dirty);
                // The clock is saved along with the game.
                if dirty && let Some(rtc) = &mut cart.rtc {
                    rtc.dirty = true;
                }
                dirty
            }
            RTC_SLOT => cart
                .rtc
                .as_mut()
                .is_some_and(|c| std::mem::take(&mut c.dirty)),
            _ => false,
        }
    }

    fn set_time(&mut self, unix_seconds: f64) {
        self.import_rtc();
        if let Some(rtc) = &mut self.gba.machine.cart.rtc {
            rtc.catch_up(unix_seconds.max(0.0) as i64);
        }
    }

    fn misses(&self) -> Vec<Loc> {
        hoist_core::loc::sorted(self.gba.trace.as_ref())
    }

    fn miss_pages(&self) -> Option<&[CodePage]> {
        Some(self.gba.page_log.as_ref().map_or(&[], |l| l.pages()))
    }

    fn misses_version(&self) -> u64 {
        let misses = self.gba.trace.as_ref().map_or(0, |t| t.len() as u64);
        misses + self.gba.page_log.as_ref().map_or(0, |l| l.changes)
    }

    fn cpu_state(&self) -> CpuState {
        const COUNT: usize = hoist_isa_arm7tdmi::COUNT;
        let (pc, regs) = match &self.compiled {
            Some(c) => (c.pc, CpuState::wide(&c.regs[..COUNT])),
            None => (self.gba.pc, CpuState::wide(self.gba.regs.values())),
        };
        CpuState {
            pc,
            halted: self.gba.machine.halted,
            cycles: self.gba.machine.clock,
            regs,
        }
    }

    fn memories(&self) -> Vec<Memory<'_>> {
        let m = &self.gba.machine;
        vec![
            ("EWRAM", m.ewram[..].into()),
            ("IWRAM", m.iwram[..].into()),
            ("VRAM", m.ppu.vram[..].into()),
            ("palette", m.ppu.palette[..].into()),
            ("OAM", m.ppu.oam[..].into()),
        ]
    }
}

/// The Game Boy Advance runtime, as a game module starts it. Its "ROM" is a
/// boot pack ([`pack`]).
pub struct GbaRuntime;

impl Runtime for GbaRuntime {
    type Program = Program;

    fn create(
        rom: &'static [u8],
        title: Option<String>,
        program: Option<Program>,
    ) -> Result<Box<dyn GameCore>, String> {
        let core = GbaCore::new(rom, title)?;
        Ok(Box::new(match program {
            Some(p) => core.with_program(p),
            None => core,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reset_leaves_the_held_buttons() {
        let image = pack::write(&[1], &[0; 0x200]).leak();
        let mut core = GbaCore::new(image, None).unwrap();
        core.set_buttons(0, 0x81);
        core.reset();
        assert_eq!(core.gba.machine.buttons(), 0x81);
    }
}
