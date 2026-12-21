//! The Nintendo 64's part of the build: [`hoist_toolchain::Console`]. The
//! runtime modules embed is `hoist-n64`.
//!
//! Images come in three byte orders (`.z64`, `.v64`, `.n64`); the build
//! reads any of them and works on, and embeds, the console's own (`.z64`).
//! Nothing is compiled yet: a module runs its game on the interpreter.

use hoist_core::files::Recording;
use hoist_discovery::play::{Play, RamRoutine, Trace};
use hoist_discovery::{CodeMap, Loc};
use hoist_ir::{Inst, Isa};
use hoist_isa_vr4300::Vr4300;
use hoist_n64::cart::{Cic, Header, Order, Region, normalize};
use hoist_n64::core::N64Core;
use hoist_toolchain::{Console, Generated, HeaderField, Inspection, Loaded, Plan};
use std::path::Path;

/// Nintendo 64.
pub struct N64Console;

impl Console for N64Console {
    fn id(&self) -> &'static str {
        "n64"
    }

    fn name(&self) -> &'static str {
        "Nintendo 64"
    }

    fn detect(&self, rom: &[u8]) -> bool {
        Order::of(rom).is_some()
    }

    fn inspect(&self, rom: &[u8]) -> Inspection {
        let mut header = Vec::new();
        let mut problems = Vec::new();
        let Some(rom) = normalize(rom) else {
            problems.push("not a Nintendo 64 image".into());
            return Inspection { header, problems };
        };
        if let Some(h) = Header::parse(&rom) {
            header.push(HeaderField::new("Title", h.title.clone()));
            header.push(HeaderField::new("Game code", h.code.clone()));
            header.push(HeaderField::new("Version", h.version.to_string()));
            header.push(HeaderField::new(
                "Region",
                match h.region() {
                    Region::Ntsc => "NTSC",
                    Region::Pal => "PAL",
                },
            ));
            header.push(HeaderField::new("Entry", format!("{:#010x}", h.entry)));
        }
        match Cic::detect(&rom) {
            Some(c) => header.push(HeaderField::new("Boot chip", c.name())),
            None => {
                problems.push("the header's check matches no boot chip: booting as a 6102".into())
            }
        }
        header.push(HeaderField::new("Size", format!("{} MiB", rom.len() >> 20)));
        Inspection { header, problems }
    }

    fn runtime(&self) -> &'static str {
        "hoist_n64::N64Runtime"
    }

    /// Any of the three byte orders, as the console's own.
    fn load(&self, paths: &[&Path], _firmware: Option<&[u8]>) -> Option<Result<Loaded, String>> {
        let [path] = paths else { return None };
        let ext = path.extension()?.to_str()?.to_ascii_lowercase();
        if !matches!(ext.as_str(), "z64" | "v64" | "n64") {
            return None;
        }
        let bytes = match std::fs::read(path) {
            Ok(b) => b,
            Err(e) => return Some(Err(format!("{}: {e}", path.display()))),
        };
        let rom = normalize(&bytes)?;
        let n = rom.len();
        Some(Ok((rom, 0..n)))
    }

    /// The image in the console's byte order, which `load` made.
    fn embedded(&self, rom: &[u8]) -> Option<Vec<u8>> {
        Some(rom.to_vec())
    }

    fn record(&self, rom: &[u8], recording: &Recording) -> Result<Trace, String> {
        let rom: &'static [u8] = rom.to_vec().leak();
        let mut core = N64Core::new(rom, None)?;
        use hoist_core::GameCore;
        let mut buttons = recording.replay();
        let mut axes = recording.replay_axes();
        let mut plugs = recording.replay_plugs();
        let mut stopped = None;
        for f in 0..recording.frames {
            for &(_, port, connected) in plugs(f) {
                core.connect(port, connected);
            }
            for (port, mask) in buttons(f).iter().enumerate() {
                core.set_buttons(port as u32, *mask);
            }
            for &(_, axis, value, port) in axes(f) {
                core.set_axis(port, axis, value);
            }
            if let Err(e) = core.run_frame() {
                stopped = Some(format!("frame {f}: {e}"));
                break;
            }
        }
        Ok(Trace {
            executed: core.misses().into_iter().collect(),
            stopped,
            ram_code: Vec::new(),
            rom_words: Default::default(),
            images: Vec::new(),
        })
    }

    /// Nothing is compiled yet.
    fn discover(
        &self,
        _rom: &[u8],
        _symbols: &[Loc],
        _learned: &[Loc],
        _play: &Play,
    ) -> Result<CodeMap, String> {
        Ok(CodeMap::default())
    }

    /// Code in the cart (space 0), read at its address there.
    fn lifter<'a>(&self, rom: &'a [u8]) -> Result<Box<dyn Fn(Loc) -> Inst + 'a>, String> {
        Ok(Box::new(move |loc: Loc| {
            let base = (loc.addr & 0x1FFF_FFFF).wrapping_sub(0x1000_0000);
            Vr4300.lift(loc.addr, &mut |a| {
                let off = base.wrapping_add(a.wrapping_sub(loc.addr));
                rom.get(off as usize).copied().unwrap_or(0)
            })
        }))
    }

    fn lift_ram(&self, routine: &RamRoutine) -> Vec<Inst> {
        let base = routine.addr as u32;
        let fetch = |a: u32| {
            routine
                .bytes
                .get(a.wrapping_sub(base) as usize)
                .copied()
                .unwrap_or(0)
        };
        (0..routine.bytes.len() as u32)
            .step_by(4)
            .map(|o| Vr4300.lift(base + o, &mut |a| fetch(a)))
            .collect()
    }

    /// A program with nothing in it: `run` hands every address back to the interpreter.
    fn generate(&self, _rom: &[u8], _plan: &Plan, dir: &Path) -> Result<Generated, String> {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        let path = dir.join("root.rs");
        let text = "/// Compiled code: none yet, so every address goes to the interpreter.\n\
                    pub fn run(pc: u32) -> u32 {\n    pc\n}\n";
        std::fs::write(&path, text).map_err(|e| format!("{}: {e}", path.display()))?;
        Ok(Generated::default())
    }
}
