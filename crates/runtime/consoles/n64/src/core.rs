//! [`GameCore`] for the Nintendo 64.

use crate::ai::SAMPLE_RATE;
use crate::cart::{Header, Region};
use crate::cpu::N64;
use crate::machine::{Machine, RDRAM_SIZE};
use crate::pak;
use crate::rec::{Compiled, Program};
use crate::si::{AXES, BUTTONS, PORTS};
use crate::vi;
use hoist_core::files::CodePage;
use hoist_core::game::{AudioInfo, GameInfo, PortInfo, SaveInfo, VideoInfo};
use hoist_core::loc::Trace;
use hoist_core::ram_code::PageLog;
use hoist_core::{CpuState, GameCore, Loc, Memory, Runtime, gpu, to_bytes};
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
    pub fn new(rom: &'static [u8], title: Option<String>) -> Result<Self, String> {
        let header = Header::parse(rom).ok_or("not an N64 ROM image")?;
        let mut n64 = N64::new(Machine::new(rom)?);
        n64.trace = Some(Trace::default());
        n64.machine.page_log = Some(PageLog::new(RDRAM_SIZE));
        Ok(N64Core {
            rom,
            title: title.unwrap_or(header.title),
            n64,
            audio: Vec::new(),
            compiled: None,
        })
    }

    /// Run compiled code instead of the interpreter. Code that was not
    /// compiled still runs, through the interpreter, which records where.
    pub fn with_program(mut self, program: Program) -> Self {
        self.compiled = Some(Compiled::new(program, &mut self.n64));
        self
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
            saves: m
                .save
                .iter()
                .map(|s| SaveInfo {
                    slot: 0,
                    kind: s.kind.name(),
                    size: s.data.len() as u32,
                    battery: true,
                })
                .chain((0..PORTS).map(|port| SaveInfo {
                    slot: PAKS + port as u32,
                    kind: "controller_pak",
                    size: pak::SIZE as u32,
                    battery: true,
                }))
                .collect(),
            media: None,
        }
    }

    fn reset(&mut self) {
        let trace = self.n64.trace.take();
        let pages = self.n64.machine.page_log.take();
        // The host reads the GPU ring where it is: it outlives the console.
        let gpu = self.n64.machine.vi.gpu.take();
        if let Ok(mut m) = Machine::new(self.rom) {
            // The controllers stay as they are, and the save memory (the
            // cart's and the paks') where the host knows it to be.
            std::mem::swap(&mut m.si.pads, &mut self.n64.machine.si.pads);
            m.si.pads.iter_mut().for_each(|p| p.power_cycle());
            m.save = self.n64.machine.save.take();
            if let Some(s) = &mut m.save {
                s.power_cycle();
            }
            self.n64 = N64::new(m);
        }
        self.n64.trace = trace;
        self.n64.machine.page_log = pages;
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
            p.connect(connected);
        }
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

    fn set_time(&mut self, _unix_seconds: f64) {}

    fn misses(&self) -> Vec<Loc> {
        hoist_core::loc::sorted(self.n64.trace.as_ref())
    }

    fn miss_pages(&self) -> Option<&[CodePage]> {
        Some(
            self.n64
                .machine
                .page_log
                .as_ref()
                .map_or(&[], |l| l.pages()),
        )
    }

    fn misses_version(&self) -> u64 {
        let misses = self.n64.trace.as_ref().map_or(0, |t| t.len() as u64);
        misses + self.n64.machine.page_log.as_ref().map_or(0, |l| l.changes)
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
        let core = N64Core::new(rom, title)?;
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
    fn reset_leaves_the_controllers() {
        let mut rom = vec![0u8; 0x10_1000];
        rom[..4].copy_from_slice(&[0x80, 0x37, 0x12, 0x40]);
        rom[8..12].copy_from_slice(&0x8000_0400u32.to_be_bytes());
        rom[0x3B..0x3F].copy_from_slice(b"NHOE");
        let mut core = N64Core::new(rom.leak(), None).unwrap();
        core.set_buttons(0, 0x81);
        core.set_axis(0, 1, -5000);
        core.connect(3, false);
        core.reset();
        let pads = &core.n64.machine.si.pads;
        assert_eq!((pads[0].buttons, pads[0].axes), (0x81, [0, -5000]));
        let connected: Vec<bool> = pads.iter().map(|p| p.connected).collect();
        assert_eq!(connected, [true, true, true, false]);
    }

    #[test]
    fn a_save_outlives_a_reset_where_it_is() {
        let mut rom = vec![0u8; 0x1000];
        rom[0x3B..0x3F].copy_from_slice(b"NSME");
        let mut core = N64Core::new(rom.leak(), None).unwrap();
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
}
