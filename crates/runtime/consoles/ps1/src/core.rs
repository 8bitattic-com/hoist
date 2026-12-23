//! [`GameCore`] for the PlayStation.

use crate::cpu::{PageLog, Progress, Ps1};
use crate::disc::{BootPack, Discs, SECTOR};
use crate::gpu::video;
use crate::machine::Machine;
use crate::rec::{Compiled, Program};
use crate::sio::{AXES, BUTTONS, CARD_SIZE, PORTS};
use crate::spu::SAMPLE_RATE;
use hoist_core::files::CodePage;
use hoist_core::game::{AudioInfo, GameInfo, MediaInfo, PortInfo, SaveInfo, VideoInfo};
use hoist_core::{CpuState, GameCore, Loc, Runtime};
use std::collections::HashSet;

/// Start the console from a boot pack, with its first disc in: with the
/// discs' sectors after it (a build), discs are read from there; without,
/// the host supplies them.
pub fn boot(pack: &[u8]) -> Result<Ps1, String> {
    boot_disc(pack, 0)
}

/// Start the console with disc `first` in.
pub fn boot_disc(pack: &[u8], first: usize) -> Result<Ps1, String> {
    let (pack, data) = BootPack::read(pack)?;
    let discs = Discs::new(pack.discs, data);
    Ok(Ps1::new(Machine::new(pack.bios, discs, first)))
}

pub struct Ps1Core {
    pack: &'static [u8],
    title: String,
    ps1: Ps1,
    audio: Vec<f32>,
    compiled: Option<Compiled>,
}

impl Ps1Core {
    pub fn new(pack: &'static [u8], title: String) -> Result<Self, String> {
        Ok(Ps1Core {
            pack,
            title,
            ps1: boot(pack)?,
            audio: Vec::new(),
            compiled: None,
        })
    }

    /// Run compiled code instead of the interpreter. Code that was not
    /// compiled still runs, through the interpreter, which records where.
    pub fn with_program(mut self, program: Program) -> Self {
        self.compiled = Some(Compiled::new(program, &mut self.ps1));
        self.ps1.trace = Some(HashSet::new());
        self.ps1.page_log = Some(PageLog::default());
        self
    }
}

impl GameCore for Ps1Core {
    fn info(&self) -> GameInfo {
        let (_, w, h) = self.ps1.machine.gpu.frame();
        let discs = &self.ps1.machine.discs.infos;
        GameInfo {
            console: "ps1",
            model: if self.ps1.machine.gpu.timing == video::PAL {
                "pal"
            } else {
                "ntsc"
            },
            title: self.title.clone(),
            video: VideoInfo {
                width: w,
                height: h,
                fps: self.ps1.machine.gpu.timing.fps(),
            },
            audio: AudioInfo {
                sample_rate: SAMPLE_RATE,
                channels: 2,
            },
            ports: (0..PORTS)
                .map(|_| PortInfo {
                    device: "ps1-dualshock",
                    buttons: BUTTONS.to_vec(),
                    axes: AXES.to_vec(),
                })
                .collect(),
            saves: (0..PORTS as u32)
                .map(|slot| SaveInfo {
                    slot,
                    kind: "memory_card",
                    size: CARD_SIZE as u32,
                    battery: true,
                })
                .collect(),
            media: (!discs.is_empty()).then(|| MediaInfo {
                sector_size: SECTOR as u32,
                discs: discs
                    .iter()
                    .map(|d| d.files.iter().map(|f| (f.name.clone(), f.size)).collect())
                    .collect(),
            }),
        }
    }

    fn reset(&mut self) {
        // The memory cards stay; the rest of the console starts over, with
        // the first disc in. The host's sectors are kept if it was in.
        let cards = std::mem::take(&mut self.ps1.machine.sio.cards);
        let disc = self.ps1.machine.disc.take().filter(|d| d.number == 0);
        let misses = self.ps1.trace.take();
        let pages = self.ps1.page_log.take();
        let Ok(mut ps1) = boot(self.pack) else { return };
        ps1.machine.sio.cards = cards;
        if disc.is_some() {
            ps1.machine.disc = disc;
        }
        ps1.trace = misses;
        ps1.page_log = pages;
        self.ps1 = ps1;
        self.compiled = self.compiled.take().map(|c| c.restart(&mut self.ps1));
    }

    fn run_frame(&mut self) -> Result<(), String> {
        let r = match &mut self.compiled {
            Some(c) => c.run_frame(&mut self.ps1),
            None => self.ps1.run_frame(),
        };
        if r.map_err(|e| e.to_string())? == Progress::Frame {
            self.audio = self.ps1.machine.spu.take_samples();
        }
        Ok(())
    }

    fn media_wanted(&self) -> Option<(u32, u32)> {
        let m = &self.ps1.machine;
        if !m.media_wait() {
            return None;
        }
        m.disc.as_ref().and_then(|d| d.wanted())
    }

    fn media_supply(&mut self, first: u32, data: &[u8]) {
        if let Some(d) = &mut self.ps1.machine.disc {
            d.supply(first, data);
        }
    }

    fn media_disc(&self) -> Option<u32> {
        self.ps1.machine.inserted().map(|n| n as u32)
    }

    fn media_insert(&mut self, disc: Option<u32>) {
        let n = disc.map(|n| n as usize);
        if n.is_none_or(|n| n < self.ps1.machine.discs.infos.len()) {
            self.ps1.machine.insert(n);
        }
    }

    fn video(&self) -> (&[u8], u32, u32) {
        self.ps1.machine.gpu.frame()
    }

    fn audio(&self) -> &[f32] {
        &self.audio
    }

    fn set_buttons(&mut self, port: u32, mask: u32) {
        if let Some(pad) = self.ps1.machine.sio.pads.get_mut(port as usize) {
            pad.set_buttons(mask);
        }
    }

    fn set_axis(&mut self, port: u32, axis: u32, value: i32) {
        if let Some(pad) = self.ps1.machine.sio.pads.get_mut(port as usize) {
            pad.set_axis(axis as usize, value);
        }
    }

    fn connect(&mut self, port: u32, connected: bool) {
        self.ps1.machine.sio.connect(port as usize, connected);
    }

    fn rumble(&self, port: u32) -> f32 {
        self.ps1
            .machine
            .sio
            .pads
            .get(port as usize)
            .map_or(0.0, |p| p.rumble())
    }

    fn save_mut(&mut self, slot: u32) -> Option<&mut [u8]> {
        let card = self.ps1.machine.sio.cards.get_mut(slot as usize)?;
        Some(card.data.as_mut_slice())
    }

    fn take_save_dirty(&mut self, slot: u32) -> bool {
        let card = self.ps1.machine.sio.cards.get_mut(slot as usize);
        card.is_some_and(|c| std::mem::take(&mut c.dirty))
    }

    fn set_time(&mut self, _unix_seconds: f64) {}

    fn misses(&self) -> Vec<Loc> {
        hoist_core::loc::sorted(self.ps1.trace.as_ref())
    }

    fn miss_pages(&self) -> Option<&[CodePage]> {
        Some(self.ps1.page_log.as_ref().map_or(&[], |l| l.pages()))
    }

    fn misses_version(&self) -> u64 {
        let misses = self.ps1.trace.as_ref().map_or(0, |t| t.len() as u64);
        misses + self.ps1.page_log.as_ref().map_or(0, |l| l.changes)
    }

    fn cpu_state(&self) -> CpuState {
        let (pc, regs) = match &self.compiled {
            Some(c) => (c.pc, c.regs[..hoist_isa_r3000::COUNT].to_vec()),
            None => (self.ps1.pc, self.ps1.regs.values().to_vec()),
        };
        CpuState {
            pc,
            halted: false,
            cycles: self.ps1.machine.clock,
            regs,
        }
    }
}

/// The PlayStation runtime, as a game module starts it. Its "ROM" is a
/// [`BootPack`].
pub struct Ps1Runtime;

impl Runtime for Ps1Runtime {
    type Program = Program;

    fn create(
        rom: &'static [u8],
        title: Option<String>,
        program: Option<Program>,
    ) -> Result<Box<dyn GameCore>, String> {
        let core = Ps1Core::new(rom, title.unwrap_or_default())?;
        Ok(Box::new(match program {
            Some(p) => core.with_program(p),
            None => core,
        }))
    }
}
