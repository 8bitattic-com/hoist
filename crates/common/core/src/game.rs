//! The interface every game module implements, whatever the console.
//!
//! A console's runtime implements [`GameCore`]; the module crate wraps it in the fixed
//! `hoist_*` WASM exports. Hosts only ever see those exports, so a host written
//! for one console works for all of them.

use crate::Loc;
use hoist_util::json::Value;

/// Version of the `hoist_*` export interface. Bumped on incompatible changes.
pub const ABI_VERSION: u32 = 1;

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
    /// The `hoist_info` document.
    pub fn to_json(&self) -> Value {
        let v = &self.video;
        let a = &self.audio;
        Value::object([
            ("abi", ABI_VERSION.into()),
            ("console", self.console.into()),
            ("model", self.model.into()),
            ("title", (&self.title).into()),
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
        ])
    }
}

/// One running game. Implemented once per platform.
pub trait GameCore {
    fn info(&self) -> GameInfo;
    fn reset(&mut self);
    /// Advance exactly one video frame.
    fn run_frame(&mut self) -> Result<(), String>;
    /// RGBA8888 pixels of the last frame, with its width and height.
    fn video(&self) -> (&[u8], u32, u32);
    /// Interleaved samples produced by the last frame.
    fn audio(&self) -> &[f32];
    fn set_buttons(&mut self, port: u32, mask: u32);
    fn set_axis(&mut self, port: u32, axis: u32, value: i32);
    /// Save slot memory, readable and writable by the host.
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
    /// The CPU's state after the last frame, for development tools that
    /// compare compiled code with the interpreter.
    fn cpu_state(&self) -> CpuState;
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
