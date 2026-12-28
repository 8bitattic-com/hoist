//! The interface every game module implements, whatever the console.
//!
//! A console's runtime implements [`GameCore`]; the module crate wraps it in the fixed
//! `hoist_*` WASM exports. Hosts only ever see those exports, so a host written
//! for one console works for all of them.

use crate::Loc;
use hoist_util::json::Value;

/// Version of the `hoist_*` export interface. Bumped on incompatible changes.
pub const ABI_VERSION: u32 = 2;

/// hoist's version: what built a module, and what its runtime is from.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Debug)]
pub struct GameInfo {
    pub console: &'static str,
    /// The hardware the game runs as, such as `cgb` for a Game Boy Color.
    pub model: &'static str,
    pub title: String,
    pub video: VideoInfo,
    pub audio: AudioInfo,
    pub ports: Vec<PortInfo>,
    pub saves: Vec<SaveInfo>,
    /// The discs the host supplies, for consoles whose games are on them.
    pub media: Option<MediaInfo>,
}

/// The discs the host supplies sector by sector: for each, the files that
/// make up its image, in order. A disc's sector `n` is at byte
/// `n * sector_size` of its files, end to end.
#[derive(Debug)]
pub struct MediaInfo {
    pub sector_size: u32,
    pub discs: Vec<Vec<(String, u64)>>,
}

#[derive(Debug)]
pub struct VideoInfo {
    pub width: u32,
    pub height: u32,
    pub fps: f64,
}

#[derive(Debug)]
pub struct AudioInfo {
    pub sample_rate: u32,
    pub channels: u32,
}

#[derive(Debug)]
pub struct PortInfo {
    pub device: &'static str,
    /// Button names in bit order: bit 0 is the first name.
    pub buttons: Vec<&'static str>,
    /// Axis names, numbered from 0. Values run from -32767 to 32767 at full
    /// deflection; the host picks a source for each by its name (`tilt_x`
    /// and `tilt_y` from a motion sensor or a stick, say).
    pub axes: Vec<&'static str>,
}

#[derive(Debug)]
pub struct SaveInfo {
    pub slot: u32,
    /// e.g. `cart_ram`, `memory_card`, `eeprom`.
    pub kind: &'static str,
    pub size: u32,
    pub battery: bool,
}

impl GameInfo {
    /// The `hoist_info` document, of the ROM with this SHA-1.
    pub fn to_json(&self, sha1: &str) -> Value {
        let v = &self.video;
        let a = &self.audio;
        Value::object([
            ("abi", ABI_VERSION.into()),
            ("hoist", VERSION.into()),
            ("console", self.console.into()),
            ("model", self.model.into()),
            ("title", (&self.title).into()),
            ("sha1", sha1.into()),
            (
                "video",
                Value::object([
                    ("width", v.width.into()),
                    ("height", v.height.into()),
                    // 4 bytes per pixel, rows top to bottom, no padding.
                    ("format", "rgba8888".into()),
                    ("fps", v.fps.into()),
                ]),
            ),
            (
                "audio",
                Value::object([
                    ("sample_rate", a.sample_rate.into()),
                    ("channels", a.channels.into()),
                    // Interleaved samples in -1.0..=1.0.
                    ("format", "f32".into()),
                ]),
            ),
            (
                "ports",
                Value::Array(
                    self.ports
                        .iter()
                        .map(|p| {
                            Value::object([
                                ("device", p.device.into()),
                                ("buttons", p.buttons.clone().into()),
                                ("axes", p.axes.clone().into()),
                            ])
                        })
                        .collect(),
                ),
            ),
            (
                "saves",
                Value::Array(
                    self.saves
                        .iter()
                        .map(|s| {
                            Value::object([
                                ("slot", s.slot.into()),
                                ("kind", s.kind.into()),
                                ("size", s.size.into()),
                                ("battery", s.battery.into()),
                            ])
                        })
                        .collect(),
                ),
            ),
            (
                "media",
                match &self.media {
                    None => Value::Null,
                    Some(m) => {
                        let files = |files: &[(String, u64)]| {
                            Value::Array(
                                files
                                    .iter()
                                    .map(|(name, size)| {
                                        Value::object([
                                            ("name", name.as_str().into()),
                                            ("size", Value::Number(*size as f64)),
                                        ])
                                    })
                                    .collect(),
                            )
                        };
                        Value::object([
                            ("sector_size", m.sector_size.into()),
                            // The first disc's, for hosts from before `discs`.
                            ("files", files(m.discs.first().map_or(&[], |d| d))),
                            (
                                "discs",
                                Value::Array(
                                    m.discs
                                        .iter()
                                        .map(|d| Value::object([("files", files(d))]))
                                        .collect(),
                                ),
                            ),
                        ])
                    }
                },
            ),
        ])
    }
}

/// One running game. Implemented once per platform.
pub trait GameCore {
    fn info(&self) -> GameInfo;
    /// Switch the console off and on. What is outside it stays: saves,
    /// whether the host has kept them yet, which controllers are plugged in,
    /// and what is held on them.
    fn reset(&mut self);
    /// Advance exactly one video frame. With a disc, it can stop before
    /// the frame is done, to wait for sectors ([`GameCore::media_wanted`]);
    /// calling it again carries on with the same frame.
    fn run_frame(&mut self) -> Result<(), String>;
    /// The disc sectors the game waits for, `(first, count)`, when
    /// `run_frame` stopped early for them.
    fn media_wanted(&self) -> Option<(u32, u32)> {
        None
    }
    /// The host supplies whole sectors from `first`, of the disc in the
    /// drive ([`GameCore::media_disc`]).
    fn media_supply(&mut self, _first: u32, _data: &[u8]) {}
    /// The disc in the drive, or that the drive is closing on, numbered
    /// from 0 as in [`MediaInfo::discs`]; `None` with the lid left open.
    fn media_disc(&self) -> Option<u32> {
        None
    }
    /// Change discs: put disc `disc` in, opening the lid first if it is
    /// closed, or open the lid and leave it open (`None`).
    fn media_insert(&mut self, _disc: Option<u32>) {}
    /// RGBA8888 pixels of the last frame, with its width and height: as many
    /// pixels as those say, so 0 by 0 when only the GPU draws the picture.
    fn video(&self) -> (&[u8], u32, u32);
    /// Interleaved samples produced by the last frame.
    fn audio(&self) -> &[f32];
    fn set_buttons(&mut self, port: u32, mask: u32);
    fn set_axis(&mut self, port: u32, axis: u32, value: i32);
    /// Plug a controller into `port`, or unplug it, leaving the port empty
    /// as the console sees it. Every port starts with one plugged in.
    /// Consoles whose controls are built in ignore it.
    fn connect(&mut self, _port: u32, _connected: bool) {}
    /// Save slot memory, readable and writable by the host. It must stay at
    /// one address: hosts write through a pointer from an earlier call.
    fn save_mut(&mut self, slot: u32) -> Option<&mut [u8]>;
    /// Whether the slot changed since the last call (the flag is cleared by reading it).
    fn take_save_dirty(&mut self, slot: u32) -> bool;
    /// Wall-clock time for real-time clocks, in seconds since the Unix epoch.
    fn set_time(&mut self, unix_seconds: f64);
    /// How hard the controller on `port` should vibrate over the last frame,
    /// from 0 (off) to 1 (on the whole frame).
    fn rumble(&self, _port: u32) -> f32 {
        0.0
    }
    /// Every instruction that ran through the interpreter because the
    /// compiled code did not have it, since the module started, as
    /// sorted ([`crate::loc::sorted`]); empty if all of it ran compiled.
    fn misses(&self) -> Vec<Loc>;
    /// The pages of RAM the misses there ran from, as they were then, so a
    /// build can compile them; `None` for consoles that do not keep them.
    fn miss_pages(&self) -> Option<&[crate::files::CodePage]> {
        None
    }
    /// A number that changes whenever the misses or their pages do, so a
    /// host can skip fetching them when it has not.
    fn misses_version(&self) -> u64 {
        self.misses().len() as u64
    }
    /// The CPU's state after the last frame, for development tools that
    /// compare compiled code with the interpreter.
    fn cpu_state(&self) -> CpuState;
    /// Draw through the host's GPU, at up to the level `offered`
    /// ([`crate::gpu`], with [`crate::gpu::PIXELS_TOO`] to keep handing
    /// over pixels): returns the level used from then on. Called before the
    /// first frame. By default, none.
    fn gpu(&mut self, _offered: u32) -> u32 {
        crate::gpu::NONE
    }
    /// Where the module writes its GPU work, at a level above none.
    fn gpu_ring(&self) -> Option<&crate::gpu::Ring> {
        None
    }
    /// The module's shaders, as `hoist_shaders` writes them (JSON), or
    /// empty without any.
    fn gpu_shaders(&self) -> &'static str {
        ""
    }
}

/// A CPU's architectural state, as compared between compiled code and the interpreter.
#[derive(Debug, PartialEq, Eq)]
pub struct CpuState {
    pub pc: u32,
    pub halted: bool,
    /// Cycles run since power-on.
    pub cycles: u64,
    pub regs: Vec<u32>,
}

/// How two runs of a game differ after a frame, compiled and interpreted.
pub fn differences(a: &mut dyn GameCore, b: &mut dyn GameCore) -> Vec<String> {
    let mut diffs = Vec::new();
    let (x, y) = (a.cpu_state(), b.cpu_state());
    if x.cycles != y.cycles {
        diffs.push(format!("cycles {} vs {}", x.cycles, y.cycles));
    }
    if x.pc != y.pc || x.halted != y.halted {
        let halted = |h| if h { " (halted)" } else { "" };
        diffs.push(format!(
            "pc {:04x}{} vs {:04x}{}",
            x.pc,
            halted(x.halted),
            y.pc,
            halted(y.halted)
        ));
    }
    if x.regs != y.regs {
        diffs.push(format!("registers {:?} vs {:?}", x.regs, y.regs));
    }
    if a.video().0 != b.video().0 {
        diffs.push("picture".into());
    }
    if a.audio() != b.audio() {
        diffs.push(format!(
            "sound ({} vs {} samples)",
            a.audio().len(),
            b.audio().len()
        ));
    }
    if a.save_mut(0).map(|s| s.to_vec()) != b.save_mut(0).map(|s| s.to_vec()) {
        diffs.push("save memory".into());
    }
    diffs
}

/// A console's runtime, as a game module starts it. The generated program
/// names its console's runtime; the module calls it to make the game.
pub trait Runtime {
    /// The compiled program's entry point.
    type Program: Copy + 'static;

    /// Start `rom`. `title` overrides the header's. Without a `program` the
    /// interpreter runs.
    fn create(
        rom: &'static [u8],
        title: Option<String>,
        program: Option<Self::Program>,
    ) -> Result<Box<dyn GameCore>, String>;
}
