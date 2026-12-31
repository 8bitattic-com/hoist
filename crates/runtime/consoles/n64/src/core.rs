//! [`GameCore`] for the Nintendo 64.

use crate::ai::SAMPLE_RATE;
use crate::cart::{Header, Region};
use crate::cpu::N64;
use crate::machine::{CPU_HZ, Machine, RDRAM_SIZE};
use crate::pak;
use crate::rec::{Compiled, Program};
use crate::si::{AXES, BUTTONS, PORTS};
use crate::vi;
use hoist_core::game::{AudioInfo, ControllerInfo, GameInfo, PortInfo, SaveInfo, VideoInfo};
use hoist_core::ram_code::PageLog;
use hoist_core::{CpuState, GameCore, Memory, Misses, Pages, Runtime, gpu, to_bytes};
use hoist_ir::Reg;

/// The save slot of the first controller's pak: the cart's save is slot 0.
const PAKS: u32 = 1;

pub struct N64Core {
    rom: &'static [u8],
    title: String,
    n64: N64,
    audio: Vec<f32>,
    compiled: Option<Compiled>,
}

impl N64Core {
    /// Start `rom`, in the console's byte order.
    ///
    /// Without a `program` the interpreter runs. With one, code that was not
    /// compiled still runs, through the interpreter, which records where, and
    /// keeps the pages of RAM it ran from.
    pub fn new(
        rom: &'static [u8],
        title: Option<String>,
        program: Option<Program>,
    ) -> Result<Self, String> {
        let header = Header::parse(rom).ok_or("not an N64 ROM image")?;
        let mut n64 = N64::new(Machine::new(rom)?);
        n64.machine.misses = program
            .is_some()
            .then(|| Misses::new(PageLog::new(RDRAM_SIZE)));
        let compiled = program.map(|p| Compiled::new(p, &mut n64));
        Ok(N64Core {
            rom,
            title: title.unwrap_or(header.title),
            n64,
            audio: Vec::new(),
            compiled,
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
                fps: CPU_HZ as f64 / m.vi.field_cycles() as f64,
            },
            audio: AudioInfo {
                sample_rate: SAMPLE_RATE,
                channels: 2,
            },
            ports: (0..PORTS)
                .map(|port| {
                    PortInfo::pad(ControllerInfo {
                        number: port as u32,
                        buttons: BUTTONS.to_vec(),
                        axes: AXES.to_vec(),
                        motors: vec![],
                    })
                })
                .collect(),
            saves: m
                .save
                .iter()
                .map(|s| SaveInfo {
                    slot: 0,
                    kind: s.kind.name(),
                    version: 1,
                    size: s.data.len() as u32,
                    battery: true,
                })
                .chain((0..PORTS).map(|port| SaveInfo {
                    slot: PAKS + port as u32,
                    kind: "controller_pak",
                    version: 1,
                    size: pak::SIZE as u32,
                    battery: true,
                }))
                .collect(),
            media: None,
        }
    }

    fn reset(&mut self) {
        let misses = self.n64.machine.misses.take();
        // The host reads the GPU ring where it is: it outlives the console.
        let gpu = self.n64.machine.vi.gpu.take();
        if let Ok(mut m) = Machine::new(self.rom) {
            // The controllers stay as they are, and the save memory (the
            // cart's and the paks') where the host knows it to be.
            std::mem::swap(&mut m.si.pads, &mut self.n64.machine.si.pads);
            m.si.pads.iter_mut().for_each(|p| p.power_cycle());
            m.si.plugs = self.n64.machine.si.plugs;
            m.save = self.n64.machine.save.take();
            if let Some(s) = &mut m.save {
                s.power_cycle();
            }
            self.n64 = N64::new(m);
        }
        self.n64.machine.misses = misses;
        self.n64.machine.vi.gpu = gpu;
        self.compiled = self.compiled.take().map(|c| c.restart(&mut self.n64));
    }

    fn run_frame(&mut self) -> Result<(), String> {
        match &mut self.compiled {
            Some(c) => c.run_frame(&mut self.n64),
            None => self.n64.run_frame(),
        }
        .map_err(|e| e.to_string())?;
        self.audio = std::mem::take(&mut self.n64.machine.ai.out);
        Ok(())
    }

    fn video(&self) -> (&[u8], u32, u32) {
        self.n64.machine.vi.video()
    }

    fn video_aspect(&self) -> f32 {
        self.n64.machine.vi.aspect
    }

    fn audio(&self) -> &[f32] {
        &self.audio
    }

    fn set_buttons(&mut self, controller: u32, mask: u32) {
        if let Some(p) = self.n64.machine.si.pads.get_mut(controller as usize) {
            p.buttons = mask;
        }
    }

    fn set_axis(&mut self, controller: u32, axis: u32, value: i32) {
        if let Some(a) = self
            .n64
            .machine
            .si
            .pads
            .get_mut(controller as usize)
            .and_then(|p| p.axes.get_mut(axis as usize))
        {
            *a = value;
        }
    }

    fn plug(&mut self, port: u32, device: Option<u32>) {
        self.n64.machine.si.plug(port, device);
    }

    fn connect(&mut self, controller: u32, connected: bool) {
        self.n64.machine.si.connect(controller, connected);
    }

    fn save_mut(&mut self, slot: u32) -> Option<&mut [u8]> {
        let m = &mut self.n64.machine;
        match slot.checked_sub(PAKS) {
            Some(port) => Some(&mut m.si.pads.get_mut(port as usize)?.pak.data),
            None => Some(&mut m.save.as_mut()?.data),
        }
    }

    fn take_save_dirty(&mut self, slot: u32) -> bool {
        let m = &mut self.n64.machine;
        let dirty = match slot.checked_sub(PAKS) {
            Some(port) => m.si.pads.get_mut(port as usize).map(|p| &mut p.pak.dirty),
            None => m.save.as_mut().map(|s| &mut s.dirty),
        };
        dirty.is_some_and(std::mem::take)
    }

    fn misses(&self) -> Option<&Misses<dyn Pages>> {
        self.n64.machine.misses.as_ref().map(|m| m as _)
    }

    fn gpu(&mut self, offered: u32) -> u32 {
        // The VI, as a pass of `vi.wgsl`; it renders each picture itself
        // too only when asked to, for checking the GPU's against.
        let vi = &mut self.n64.machine.vi;
        if offered & !gpu::PIXELS_TOO >= gpu::DRAW {
            vi.gpu = Some(vi::Gpu::new(offered & gpu::PIXELS_TOO != 0));
            gpu::DRAW
        } else {
            vi.gpu = None;
            gpu::NONE
        }
    }

    fn gpu_ring(&self) -> Option<&gpu::Ring> {
        self.n64.machine.vi.gpu.as_ref().map(|g| &g.ring)
    }

    fn gpu_shaders(&self) -> &'static str {
        include_str!(concat!(env!("OUT_DIR"), "/shaders.json"))
    }

    fn cpu_state(&self) -> CpuState {
        let (pc, regs) = match &self.compiled {
            Some(c) => (c.pc, c.regs[..hoist_isa_vr4300::COUNT].to_vec()),
            None => {
                let regs = &self.n64.regs;
                let all = (0..hoist_isa_vr4300::COUNT).map(|i| regs.get64(Reg(i as u16)));
                (self.n64.pc, all.collect())
            }
        };
        CpuState {
            pc,
            halted: false,
            cycles: self.n64.machine.clock,
            regs,
        }
    }

    fn memories(&self) -> Vec<Memory<'_>> {
        let m = &self.n64.machine;
        let fpu = m.fpu.r.iter().copied().chain([m.fpu.fcr31.into()]);
        let rsp = m.rsp.regs.values().iter().copied().chain([m.sp.pc]);
        vec![
            ("RDRAM", m.rdram[..].into()),
            ("FPU registers", to_bytes(fpu.map(|v| v.to_le_bytes()))),
            ("COP0", to_bytes(m.cop0.state().map(|v| v.to_le_bytes()))),
            ("DMEM", m.sp.dmem[..].into()),
            ("IMEM", m.sp.imem[..].into()),
            ("RSP registers", to_bytes(rsp.map(|v| v.to_le_bytes()))),
            (
                "RSP vectors",
                to_bytes(m.rsp.vu.state().map(|v| v.to_le_bytes())),
            ),
        ]
    }
}

/// The Nintendo 64 runtime, as a game module starts it. Its "ROM" is the
/// image in the console's byte order.
pub struct N64Runtime;

impl Runtime for N64Runtime {
    type Program = Program;

    fn create(
        rom: &'static [u8],
        title: Option<String>,
        program: Option<Program>,
    ) -> Result<Box<dyn GameCore>, String> {
        Ok(Box::new(N64Core::new(rom, title, program)?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hoist_core::check_save;

    #[test]
    fn reset_leaves_the_controllers() {
        let mut rom = vec![0u8; 0x10_1000];
        rom[..4].copy_from_slice(&[0x80, 0x37, 0x12, 0x40]);
        rom[8..12].copy_from_slice(&0x8000_0400u32.to_be_bytes());
        rom[0x3B..0x3F].copy_from_slice(b"NHOE");
        let mut core = N64Core::new(rom.leak(), None, None).unwrap();
        assert!(core.misses().is_none(), "nothing is compiled to miss");
        core.set_buttons(0, 0x81);
        core.set_axis(0, 1, -5000);
        core.connect(3, false);
        core.plug(2, None);
        core.reset();
        let pads = &core.n64.machine.si.pads;
        assert_eq!((pads[0].buttons, pads[0].axes), (0x81, [0, -5000]));
        let connected: Vec<bool> = pads.iter().map(|p| p.connected).collect();
        assert_eq!(connected, [true, true, false, false]);
        core.connect(3, true);
        core.plug(2, Some(0));
        assert!(core.n64.machine.si.pads.iter().all(|p| p.connected));
    }

    #[test]
    fn a_save_outlives_a_reset_where_it_is() {
        let mut rom = vec![0u8; 0x1000];
        rom[0x3B..0x3F].copy_from_slice(b"NSME");
        let mut core = N64Core::new(rom.leak(), None, None).unwrap();
        let info = core.info();
        let saves: Vec<_> = info.saves.iter().map(|s| (s.slot, s.kind)).collect();
        let pak = "controller_pak";
        assert_eq!(
            saves,
            [(0, "eeprom"), (1, pak), (2, pak), (3, pak), (4, pak)]
        );
        core.n64.machine.save.as_mut().unwrap().dirty = true;
        core.n64.machine.si.pads[2].pak.dirty = true;
        for (slot, dirty) in [(0, true), (1, false), (3, true)] {
            let at = core.save_mut(slot).unwrap();
            assert_eq!(at.len(), info.saves[slot as usize].size as usize);
            at[3] = 7;
            let at = at.as_ptr();
            core.reset();
            let after = core.save_mut(slot).unwrap();
            assert_eq!((after[3], after.as_ptr()), (7, at));
            assert_eq!(core.take_save_dirty(slot), dirty);
            assert!(!core.take_save_dirty(slot));
        }
        assert!(core.save_mut(5).is_none());
    }

    #[test]
    fn a_saves_layout() {
        let game = |code: &[u8]| {
            let mut rom = vec![0u8; 0x1000];
            rom[0x3B..0x3F].copy_from_slice(code);
            let mut core = N64Core::new(rom.leak(), None, None).unwrap();
            let before = core.save_mut(0).unwrap().to_vec();
            (core, before)
        };
        // An EEPROM's block 2.
        let (mut core, before) = game(b"NSME");
        let save = core.n64.machine.save.as_mut().unwrap();
        save.joybus(&[0x05, 2, 1, 2, 3, 4, 5, 6, 7, 8], 0).unwrap();
        let written: [(usize, &[u8]); 1] = [(16, &[1, 2, 3, 4, 5, 6, 7, 8])];
        check_save(&mut core, 0, ("eeprom", 1), &before, &written);
        // SRAM, and Dezaemon 3D's third bank.
        for (code, from, at) in [(b"CZLE", 0x123, 0x123), (b"CDZJ", 0x8_0123, 0x1_0123)] {
            let (mut core, before) = game(code);
            let save = core.n64.machine.save.as_mut().unwrap();
            save.write(from, &[1, 2, 3, 4], 0);
            check_save(
                &mut core,
                0,
                ("cart_ram", 1),
                &before,
                &[(at, &[1, 2, 3, 4])],
            );
        }
        // Both flash chips' page 3.
        for code in [b"NZSE", b"NPOE"] {
            let (mut core, before) = game(code);
            let save = core.n64.machine.save.as_mut().unwrap();
            save.write(0x1_0000, &0xB400_0000u32.to_be_bytes(), 0);
            save.write(4, &[1, 2, 3, 4], 0);
            save.write(0x1_0000, &0xA500_0003u32.to_be_bytes(), 0);
            let written: [(usize, &[u8]); 1] = [(3 * 0x80 + 4, &[1, 2, 3, 4])];
            check_save(&mut core, 0, ("flash", 1), &before, &written);
        }
        // The second controller's pak.
        let slot = PAKS + 1;
        let before = core.save_mut(slot).unwrap().to_vec();
        let block = std::array::from_fn(|i| i as u8 + 1);
        core.n64.machine.si.pads[1].pak.write(0x520, &block);
        check_save(
            &mut core,
            slot,
            ("controller_pak", 1),
            &before,
            &[(0x520, &block)],
        );
    }
}
