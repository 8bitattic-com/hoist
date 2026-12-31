//! [`GameCore`] for the PlayStation.

use crate::cpu::{Progress, Ps1};
use crate::disc::{BootPack, Discs, SECTOR};
use crate::gpu::video;
use crate::machine::{Machine, RAM_SIZE};
use crate::rec::{Compiled, Program};
use crate::sio::{AXES, BUTTONS, CARD_SIZE, MOTORS, PLACES, PORTS};
use crate::spu::SAMPLE_RATE;
use hoist_core::game::{
    AudioInfo, ControllerInfo, DeviceInfo, GameInfo, MediaInfo, PortInfo, SaveInfo, VideoInfo,
};
use hoist_core::ram_code::PageLog;
use hoist_core::{CpuState, GameCore, Memory, Misses, Pages, Runtime, to_bytes};

/// Start the console from a boot pack, with its first disc in: with the
/// discs' sectors after it (a build), discs are read from there; without,
/// the host supplies them.
pub fn boot(pack: &[u8]) -> Result<Ps1, String> {
    let (pack, data) = BootPack::read(pack)?;
    let discs = Discs::new(pack.discs, data);
    Ok(Ps1::new(Machine::new(pack.bios, discs, 0)))
}

pub struct Ps1Core {
    pack: &'static [u8],
    title: String,
    ps1: Ps1,
    audio: Vec<f32>,
    compiled: Option<Compiled>,
}

impl Ps1Core {
    /// Without a `program` the interpreter runs. With one, code that was not
    /// compiled still runs, through the interpreter, which records where, and
    /// keeps the pages of RAM it ran from.
    pub fn new(
        pack: &'static [u8],
        title: Option<String>,
        program: Option<Program>,
    ) -> Result<Self, String> {
        let mut ps1 = boot(pack)?;
        let compiled = program.map(|p| Compiled::new(p, &mut ps1));
        ps1.misses = compiled
            .is_some()
            .then(|| Misses::new(PageLog::new(RAM_SIZE)));
        Ok(Ps1Core {
            pack,
            title: title.unwrap_or_default(),
            ps1,
            audio: Vec::new(),
            compiled,
        })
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
                .map(|port| {
                    let device = |name, places| DeviceInfo {
                        name,
                        controllers: (port * PLACES..)
                            .take(places)
                            .map(|n| ControllerInfo {
                                number: n as u32,
                                buttons: BUTTONS.to_vec(),
                                axes: AXES.to_vec(),
                                motors: MOTORS.to_vec(),
                            })
                            .collect(),
                    };
                    PortInfo {
                        devices: vec![device("pad", 1), device("multitap", PLACES)],
                    }
                })
                .collect(),
            saves: (0..PORTS as u32)
                .map(|slot| SaveInfo {
                    slot,
                    kind: "memory_card",
                    version: 1,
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
        let misses = self.ps1.misses.take();
        let Ok(mut ps1) = boot(self.pack) else { return };
        ps1.machine.sio.keep_devices(&mut self.ps1.machine.sio);
        if disc.is_some() {
            ps1.machine.disc = disc;
        }
        ps1.misses = misses;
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

    fn video_aspect(&self) -> f32 {
        self.ps1.machine.gpu.aspect
    }

    fn audio(&self) -> &[f32] {
        &self.audio
    }

    fn set_buttons(&mut self, controller: u32, mask: u32) {
        if let Some(pad) = self.ps1.machine.sio.pads.get_mut(controller as usize) {
            pad.set_buttons(mask);
        }
    }

    fn set_axis(&mut self, controller: u32, axis: u32, value: i32) {
        if let Some(pad) = self.ps1.machine.sio.pads.get_mut(controller as usize) {
            pad.set_axis(axis as usize, value);
        }
    }

    fn plug(&mut self, port: u32, device: Option<u32>) {
        self.ps1.machine.sio.plug(port, device);
    }

    fn connect(&mut self, controller: u32, connected: bool) {
        self.ps1.machine.sio.connect(controller, connected);
    }

    fn rumble(&self, controller: u32, motor: u32) -> f32 {
        let pads = &self.ps1.machine.sio.pads;
        let motors = pads.get(controller as usize).map(|p| p.motors());
        motors
            .and_then(|m| m.get(motor as usize).copied())
            .unwrap_or(0.0)
    }

    fn save_mut(&mut self, slot: u32) -> Option<&mut [u8]> {
        let card = self.ps1.machine.sio.cards.get_mut(slot as usize)?;
        Some(card.data.as_mut_slice())
    }

    fn take_save_dirty(&mut self, slot: u32) -> bool {
        let card = self.ps1.machine.sio.cards.get_mut(slot as usize);
        card.is_some_and(|c| std::mem::take(&mut c.dirty))
    }

    fn misses(&self) -> Option<&Misses<dyn Pages>> {
        self.ps1.misses.as_ref().map(|m| m as _)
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
        Ok(Box::new(Ps1Core::new(rom, title, program)?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::disc::{DiscInfo, Track};
    use crate::sio::Sio;
    use hoist_core::check_save;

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

    fn core() -> Ps1Core {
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
        Ps1Core::new(pack.write(&[]).leak(), None, None).unwrap()
    }

    /// The second card's frame 105h, as the game writes it.
    #[test]
    fn a_saves_layout() {
        let mut core = core();
        let before = core.save_mut(1).unwrap().to_vec();
        let data: [u8; 128] = std::array::from_fn(|i| i as u8 + 1);
        let sum = data.iter().fold(0x01 ^ 0x05, |sum, b| sum ^ b);
        let command = [0x81, b'W', 0, 0, 0x01, 0x05];
        let sio = &mut core.ps1.machine.sio;
        sio.write(0, 0x1F80_104A, 3 | 1 << 13);
        let mut now = 0;
        for byte in command.into_iter().chain(data).chain([sum, 0, 0, 0]) {
            sio.write(now, 0x1F80_1040, byte.into());
            now += 100_000;
            sio.run(now);
            sio.read(0x1F80_1040);
        }
        assert!(core.take_save_dirty(1));
        let at = 0x105 * 128;
        check_save(&mut core, 1, ("memory_card", 1), &before, &[(at, &data)]);
    }

    #[test]
    fn reset_leaves_the_controllers() {
        let mut core = core();
        // Cross, and Analog: the pad goes to analog mode.
        core.set_buttons(0, 1 << 14 | 1 << 16);
        core.set_buttons(4, 1 << 3); // Start
        core.plug(1, None);
        let sio = &mut core.ps1.machine.sio;
        assert_eq!(read(sio, 0), Some([0x73, 0x5A, 0xFF, 0xBF]));
        assert_eq!(read(sio, 1), None);
        core.reset();
        // Still held, in digital mode again; Analog, still down, does nothing.
        core.set_buttons(0, 1 << 14 | 1 << 16);
        let sio = &mut core.ps1.machine.sio;
        assert_eq!(read(sio, 0), Some([0x41, 0x5A, 0xFF, 0xBF]));
        assert_eq!(read(sio, 1), None);
        // What was held in the empty port still is.
        core.plug(1, Some(0));
        let sio = &mut core.ps1.machine.sio;
        assert_eq!(read(sio, 1), Some([0x41, 0x5A, 0xF7, 0xFF]));
        core.connect(4, false);
        assert_eq!(read(&mut core.ps1.machine.sio, 1), None);
        // A Multitap stays too, and what is held in it.
        core.plug(0, Some(1));
        core.set_buttons(3, 1 << 3);
        core.reset();
        core.set_buttons(0, 0);
        let sio = &mut core.ps1.machine.sio;
        sio.write(0, 0x1F80_104A, 0);
        sio.write(0, 0x1F80_104A, 3);
        let got = [4, 0x42, 0, 0].map(|byte: u32| {
            sio.write(0, 0x1F80_1040, byte);
            sio.run(100_000);
            sio.read(0x1F80_1040)
        });
        assert_eq!(got, [0xFF, 0x41, 0x5A, 0xF7]);
    }
}
