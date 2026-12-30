//! [`GameCore`] for the PlayStation.

use crate::cpu::{Progress, Ps1};
use crate::disc::{BootPack, Discs, SECTOR};
use crate::gpu::video;
use crate::machine::{Machine, RAM_SIZE};
use crate::rec::{Compiled, Program};
use crate::sio::{AXES, BUTTONS, CARD_SIZE, PORTS};
use crate::spu::SAMPLE_RATE;
use hoist_core::files::CodePage;
use hoist_core::game::{AudioInfo, GameInfo, MediaInfo, PortInfo, SaveInfo, VideoInfo};
use hoist_core::loc::Trace;
use hoist_core::ram_code::PageLog;
use hoist_core::{CpuState, GameCore, Loc, Memory, Runtime, to_bytes};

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
        self.ps1.trace = Some(Trace::default());
        self.ps1.page_log = Some(PageLog::new(RAM_SIZE));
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
        // The memory cards and controllers stay; the rest of the console
        // starts over, with the first disc in. The host's sectors are kept if
        // it was in.
        let disc = self.ps1.machine.disc.take().filter(|d| d.number == 0);
        let misses = self.ps1.trace.take();
        let pages = self.ps1.page_log.take();
        let Ok(mut ps1) = boot(self.pack) else { return };
        ps1.machine.sio.keep_devices(&mut self.ps1.machine.sio);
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

    fn media_next(&self) -> Option<u32> {
        let m = &self.ps1.machine;
        let info = &m.disc.as_ref()?.info;
        let sector = m.cdrom.seeking_to().filter(|&s| s < info.sectors)?;
        info.image_sector(sector)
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
            Some(c) => (c.pc, CpuState::wide(&c.regs[..hoist_isa_r3000::COUNT])),
            None => (self.ps1.pc, CpuState::wide(self.ps1.regs.values())),
        };
        CpuState {
            pc,
            halted: false,
            cycles: self.ps1.machine.clock,
            regs,
        }
    }

    fn memories(&self) -> Vec<Memory<'_>> {
        let m = &self.ps1.machine;
        let gte = (0..32).map(|n| m.gte.read(n));
        let gte = gte.chain((0..32).map(|n| m.gte.read_control(n)));
        vec![
            ("RAM", m.ram[..].into()),
            ("scratchpad", m.scratchpad().into()),
            ("GTE registers", to_bytes(gte.map(|v| v.to_le_bytes()))),
            ("VRAM", to_bytes(m.gpu.vram.iter().map(|v| v.to_le_bytes()))),
            ("sound RAM", m.spu.ram[..].into()),
        ]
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::disc::{DiscInfo, Track};
    use crate::sio::Sio;

    /// What the device at `port` answers a read of its buttons with, or
    /// `None` for an empty port.
    fn read(sio: &mut Sio, port: u32) -> Option<[u8; 4]> {
        sio.write(0, 0x1F80_104A, 0);
        sio.write(0, 0x1F80_104A, 3 | port << 13);
        let mut now = 0;
        let mut send = |byte: u32| {
            sio.write(now, 0x1F80_1040, byte);
            now += 100_000;
            sio.run(now);
            sio.read(0x1F80_1040) as u8
        };
        send(0x01);
        let got = [0x42, 0, 0, 0].map(&mut send);
        (got[0] != 0xFF).then_some(got)
    }

    #[test]
    fn reset_leaves_the_controllers() {
        let info = DiscInfo {
            tracks: vec![Track {
                number: 1,
                audio: false,
                pregap: 0,
                start: 0,
            }],
            sectors: 100,
            gaps: vec![],
            bad_q: vec![],
            files: vec![],
            licence: String::new(),
        };
        let pack = BootPack {
            bios: vec![],
            discs: vec![info],
        };
        let mut core = Ps1Core::new(pack.write(&[]).leak(), String::new()).unwrap();
        // Cross, and Analog: the pad goes to analog mode.
        core.set_buttons(0, 1 << 14 | 1 << 16);
        core.connect(1, false);
        let sio = &mut core.ps1.machine.sio;
        assert_eq!(read(sio, 0), Some([0x73, 0x5A, 0xFF, 0xBF]));
        assert_eq!(read(sio, 1), None);
        core.reset();
        // Still held, in digital mode again; Analog, still down, does nothing.
        core.set_buttons(0, 1 << 14 | 1 << 16);
        let sio = &mut core.ps1.machine.sio;
        assert_eq!(read(sio, 0), Some([0x41, 0x5A, 0xFF, 0xBF]));
        assert_eq!(read(sio, 1), None);
    }
}
