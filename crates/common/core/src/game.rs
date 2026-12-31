//! The interface every game module implements, whatever the console.
//!
//! A console's runtime implements [`GameCore`]; the module crate wraps it in the fixed
//! `hoist_*` WASM exports. Hosts only ever see those exports, so a host written
//! for one console works for all of them.

use crate::{Misses, Pages};
use hoist_util::json::Value;
use std::borrow::Cow;

/// Version of the `hoist_*` export interface. Bumped on incompatible changes.
pub const ABI_VERSION: u32 = 3;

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
    /// The console's ports, by number.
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

/// A socket on the console.
#[derive(Debug, Clone)]
pub struct PortInfo {
    /// What the host can plug into it. The first is there at the start.
    pub devices: Vec<DeviceInfo>,
}

/// What goes into a port: a controller, or an adapter with places for several.
#[derive(Debug, Clone)]
pub struct DeviceInfo {
    /// e.g. `pad`, `multitap`.
    pub name: &'static str,
    pub controllers: Vec<ControllerInfo>,
}

/// What one player holds.
#[derive(Debug, Clone)]
pub struct ControllerInfo {
    /// The number the host knows it by. It belongs to the place: no other
    /// port has it, and in whichever of its port's devices it is found, its
    /// buttons have the same bits and its axes the same numbers.
    pub number: u32,
    /// Button names in bit order: bit 0 is the first name.
    pub buttons: Vec<&'static str>,
    /// Axis names, numbered from 0. Values run from -32767 to 32767 at full
    /// deflection; the host picks a source for each by its name (`tilt_x`
    /// and `tilt_y` from a motion sensor or a stick, say).
    pub axes: Vec<&'static str>,
    /// The names of the motors that shake it, numbered from 0.
    pub motors: Vec<&'static str>,
}

impl PortInfo {
    /// A port that takes only a pad.
    pub fn pad(pad: ControllerInfo) -> PortInfo {
        PortInfo {
            devices: vec![DeviceInfo {
                name: "pad",
                controllers: vec![pad],
            }],
        }
    }

    /// Every controller it can have, whichever device is in it. One that
    /// several devices have comes more than once.
    pub fn controllers(&self) -> impl Iterator<Item = &ControllerInfo> {
        self.devices.iter().flat_map(|d| &d.controllers)
    }

    fn to_json(&self) -> Value {
        let controller = |c: &ControllerInfo| {
            Value::object([
                ("number", c.number.into()),
                ("buttons", c.buttons.clone().into()),
                ("axes", c.axes.clone().into()),
                ("motors", c.motors.clone().into()),
            ])
        };
        let device = |d: &DeviceInfo| {
            let controllers = d.controllers.iter().map(controller).collect();
            Value::object([
                ("device", d.name.into()),
                ("controllers", Value::Array(controllers)),
            ])
        };
        let devices = self.devices.iter().map(device).collect();
        Value::object([("devices", Value::Array(devices))])
    }
}

#[derive(Debug)]
pub struct SaveInfo {
    pub slot: u32,
    /// e.g. `cart_ram`, `memory_card`, `eeprom`.
    pub kind: &'static str,
    /// The version of its layout, from 1: what each byte means, for this
    /// console and kind. Raise it when a save from before would be read
    /// differently, and say in the documentation ("Save layouts") how to get
    /// from one to the next. [`check_save`] tests it.
    pub version: u32,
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
                Value::Array(self.ports.iter().map(PortInfo::to_json).collect()),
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
                                ("version", s.version.into()),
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
    /// whether the host has kept them yet, what is plugged into the ports,
    /// and what is held on the controllers.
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
    /// The sector the drive is on its way to, while it seeks: the game will
    /// most likely read from there, so a host can start loading it.
    fn media_next(&self) -> Option<u32> {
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
    /// The width over the height at which to show the last frame's whole
    /// picture, whoever draws it: as a television does ([`crate::Tv`]), or
    /// with square pixels on a console with its own screen.
    fn video_aspect(&self) -> f32 {
        let (_, width, height) = self.video();
        width as f32 / height.max(1) as f32
    }
    /// Interleaved samples produced by the last frame.
    fn audio(&self) -> &[f32];
    /// Hold the buttons in `mask` on `controller`. What is held on one is
    /// kept, by its number, also while it isn't there.
    fn set_buttons(&mut self, controller: u32, mask: u32);
    /// Move one of `controller`'s sticks, or tilt the console.
    fn set_axis(&mut self, _controller: u32, _axis: u32, _value: i32) {}
    /// Plug one of `port`'s devices in, by its number in
    /// [`PortInfo::devices`], or leave the port empty (`None`). Every port
    /// starts with its first. Consoles whose controls are built in ignore
    /// this, and `connect`. [`crate::Plugs`] keeps both.
    fn plug(&mut self, _port: u32, _device: Option<u32>) {}
    /// Plug `controller` in, or unplug it, as from an adapter that stays.
    /// All start plugged in.
    fn connect(&mut self, _controller: u32, _connected: bool) {}
    /// Save slot memory, readable and writable by the host. It must stay at
    /// one address: hosts write through a pointer from an earlier call.
    fn save_mut(&mut self, slot: u32) -> Option<&mut [u8]>;
    /// Whether the slot changed since the last call (the flag is cleared by reading it).
    fn take_save_dirty(&mut self, slot: u32) -> bool;
    /// Wall-clock time for real-time clocks, in seconds since the Unix epoch.
    fn set_time(&mut self, _unix_seconds: f64) {}
    /// How hard `motor` ([`ControllerInfo::motors`]) shook `controller` over
    /// the last frame, from 0 (off) to 1 (as hard as it can, all of it).
    fn rumble(&self, _controller: u32, _motor: u32) -> f32 {
        0.0
    }
    /// What ran through the interpreter because the compiled code did not
    /// have it. `None` without compiled code.
    fn misses(&self) -> Option<&Misses<dyn Pages>>;
    /// The CPU's state after the last frame, for development tools that
    /// compare compiled code with the interpreter.
    fn cpu_state(&self) -> CpuState;
    /// The console's memories, and its other processors' registers, for the
    /// same: what the CPU can change that [`GameCore::cpu_state`] doesn't
    /// have. Saves aren't among them.
    fn memories(&self) -> Vec<Memory<'_>>;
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
    pub regs: Vec<u64>,
}

impl CpuState {
    /// `regs` from registers of 32 bits.
    pub fn wide(regs: &[u32]) -> Vec<u64> {
        regs.iter().map(|&r| r.into()).collect()
    }
}

/// A named part of what a console holds, as bytes ([`GameCore::memories`]).
pub type Memory<'a> = (&'static str, Cow<'a, [u8]>);

/// The bytes of `values`, for a [`Memory`] that isn't kept as bytes:
/// `to_bytes(ram.iter().map(|v| v.to_le_bytes()))`.
pub fn to_bytes<const N: usize>(values: impl IntoIterator<Item = [u8; N]>) -> Cow<'static, [u8]> {
    values.into_iter().flatten().collect()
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
    if x.regs.len() != y.regs.len() {
        diffs.push(format!("{} vs {} registers", x.regs.len(), y.regs.len()));
    }
    for (i, (p, q)) in x.regs.iter().zip(&y.regs).enumerate() {
        if p != q {
            diffs.push(format!("register {i}: {p:x} vs {q:x}"));
        }
    }
    let (x, y) = (a.memories(), b.memories());
    let names = |memories: &[Memory<'_>]| memories.iter().map(|m| m.0).collect::<Vec<_>>();
    let (p, q) = (names(&x), names(&y));
    if p != q {
        diffs.push(format!("memories {} vs {}", p.join(", "), q.join(", ")));
    } else {
        for ((name, x), (_, y)) in x.iter().zip(&y) {
            if x != y {
                diffs.push(format!("{name} {}", bytes_differ(x, y)));
            }
        }
    }
    let ((x, width, height), (y, w, h)) = (a.video(), b.video());
    if (width, height) != (w, h) {
        diffs.push(format!("picture ({width}x{height} vs {w}x{h})"));
    } else if x != y {
        diffs.push("picture".into());
    }
    let (x, y) = (a.video_aspect(), b.video_aspect());
    if x != y {
        diffs.push(format!("the picture's shape ({x} vs {y})"));
    }
    if a.audio() != b.audio() {
        diffs.push(format!(
            "sound ({} vs {} samples)",
            a.audio().len(),
            b.audio().len()
        ));
    }
    let motors = |game: &dyn GameCore| -> Vec<(u32, u32, f32)> {
        let ports = game.info().ports;
        let controllers = ports.iter().flat_map(PortInfo::controllers);
        controllers
            .flat_map(|c| (0..c.motors.len() as u32).map(|m| (c.number, m)))
            .map(|(c, m)| (c, m, game.rumble(c, m)))
            .collect()
    };
    let (x, y) = (motors(a), motors(b));
    if x != y {
        diffs.push(format!("rumble {x:?} vs {y:?}"));
    }
    let slots = |game: &dyn GameCore| game.info().saves.iter().map(|s| s.slot).collect();
    let mut all: Vec<u32> = slots(a);
    for slot in slots(b) {
        if !all.contains(&slot) {
            all.push(slot);
        }
    }
    for slot in all {
        if a.save_mut(slot) != b.save_mut(slot) {
            diffs.push(format!("save memory {slot}"));
        }
    }
    diffs
}

/// For consoles' tests: check that slot `slot` is a `kind` of this `version`,
/// and that since it held `before`, only the bytes `written` changed, each run
/// of them at its place. A save the game wrote then has its bytes where every
/// module of that version has them.
pub fn check_save(
    game: &mut dyn GameCore,
    slot: u32,
    (kind, version): (&str, u32),
    before: &[u8],
    written: &[(usize, &[u8])],
) {
    let saves = game.info().saves;
    let info = saves.iter().find(|s| s.slot == slot);
    let info = info.expect("the save slot");
    assert_eq!(info.kind, kind);
    let mut expected = before.to_vec();
    for (at, bytes) in written {
        expected[*at..at + bytes.len()].copy_from_slice(bytes);
    }
    let now = game.save_mut(slot).expect("the save slot's memory");
    assert!(
        now == expected && info.version == version && info.size as usize == now.len(),
        "the layout of {kind} isn't version {version}'s {}. If that is meant, raise its version, \
         and say how to convert saves in \"Save layouts\" (module-interface.md)",
        bytes_differ(now, &expected)
    );
}

/// Where `x` and `y` first differ, and in how many bytes.
fn bytes_differ(x: &[u8], y: &[u8]) -> String {
    if x.len() != y.len() {
        return format!("({} vs {} bytes)", x.len(), y.len());
    }
    let mut at = (0..x.len()).filter(|&i| x[i] != y[i]);
    let Some(first) = at.next() else {
        return String::new();
    };
    let (p, q, more) = (x[first], y[first], at.count());
    let more = match more {
        0 => String::new(),
        n => format!(", and {n} more"),
    };
    format!("at {first:x}: {p:02x} vs {q:02x}{more}")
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

#[cfg(test)]
mod tests {
    use super::*;

    /// A console with one register, 4 bytes of RAM and two saves, and perhaps
    /// another register, memory and save.
    #[derive(Default)]
    struct Fake {
        reg: u64,
        ram: [u8; 4],
        saves: [[u8; 2]; 2],
        more: bool,
        width: u32,
        aspect: f32,
        rumble: f32,
    }

    impl GameCore for Fake {
        fn info(&self) -> GameInfo {
            GameInfo {
                console: "fake",
                model: "fake",
                title: String::new(),
                video: VideoInfo {
                    width: 0,
                    height: 0,
                    fps: 60.0,
                },
                audio: AudioInfo {
                    sample_rate: 48000,
                    channels: 2,
                },
                ports: vec![PortInfo::pad(ControllerInfo {
                    number: 4,
                    buttons: vec!["a", "b"],
                    axes: vec!["lx"],
                    motors: vec!["large"],
                })],
                saves: (0..2 + self.more as u32)
                    .map(|slot| SaveInfo {
                        slot,
                        kind: "memory_card",
                        version: 1,
                        size: 2,
                        battery: true,
                    })
                    .collect(),
                media: None,
            }
        }
        fn reset(&mut self) {}
        fn run_frame(&mut self) -> Result<(), String> {
            Ok(())
        }
        fn video(&self) -> (&[u8], u32, u32) {
            (&[], self.width, 0)
        }
        fn video_aspect(&self) -> f32 {
            self.aspect
        }
        fn audio(&self) -> &[f32] {
            &[]
        }
        fn set_buttons(&mut self, _controller: u32, _mask: u32) {}
        fn rumble(&self, _controller: u32, _motor: u32) -> f32 {
            self.rumble
        }
        fn save_mut(&mut self, slot: u32) -> Option<&mut [u8]> {
            if slot == 2 && self.more {
                return Some(&mut []);
            }
            self.saves.get_mut(slot as usize).map(|s| &mut s[..])
        }
        fn take_save_dirty(&mut self, _slot: u32) -> bool {
            false
        }
        fn misses(&self) -> Option<&Misses<dyn Pages>> {
            None
        }
        fn cpu_state(&self) -> CpuState {
            CpuState {
                pc: 0,
                halted: false,
                cycles: 0,
                regs: vec![self.reg; 1 + self.more as usize],
            }
        }
        fn memories(&self) -> Vec<Memory<'_>> {
            let mut all: Vec<Memory<'_>> = vec![("RAM", Cow::Borrowed(&self.ram))];
            if self.more {
                all.push(("more RAM", Cow::Borrowed(&[])));
            }
            all
        }
    }

    fn against_new(mut game: Fake) -> Vec<String> {
        differences(&mut game, &mut Fake::default())
    }

    #[test]
    fn ports_say_what_goes_into_them() {
        let info = Fake::default().info().to_json("");
        assert_eq!(
            info.get("ports").unwrap().to_string(),
            r#"[{"devices":[{"device":"pad","controllers":[{"number":4,"buttons":["a","b"],"axes":["lx"],"motors":["large"]}]}]}]"#
        );
    }

    #[test]
    fn two_runs_are_compared_in_full() {
        assert!(against_new(Fake::default()).is_empty());
        let reg = 0xFFFF_FFFF_0000_0000;
        let high = Fake {
            reg,
            ..Fake::default()
        };
        assert_eq!(against_new(high), ["register 0: ffffffff00000000 vs 0"]);
        let ram = |ram| Fake {
            ram,
            ..Fake::default()
        };
        assert_eq!(against_new(ram([0, 9, 0, 0])), ["RAM at 1: 09 vs 00"]);
        assert_eq!(
            against_new(ram([0, 0, 9, 9])),
            ["RAM at 2: 09 vs 00, and 1 more"]
        );
        let saves = [[0, 0], [0, 1]];
        let second = Fake {
            saves,
            ..Fake::default()
        };
        assert_eq!(against_new(second), ["save memory 1"]);
        let wide = Fake {
            width: 8,
            ..Fake::default()
        };
        assert_eq!(against_new(wide), ["picture (8x0 vs 0x0)"]);
        let shape = Fake {
            aspect: 1.5,
            ..Fake::default()
        };
        assert_eq!(against_new(shape), ["the picture's shape (1.5 vs 0)"]);
        let shaking = Fake {
            rumble: 0.5,
            ..Fake::default()
        };
        assert_eq!(
            against_new(shaking),
            ["rumble [(4, 0, 0.5)] vs [(4, 0, 0.0)]"]
        );
        // What only one of them has, whichever it is.
        let more = || Fake {
            more: true,
            ..Fake::default()
        };
        assert_eq!(
            against_new(more()),
            [
                "2 vs 1 registers",
                "memories RAM, more RAM vs RAM",
                "save memory 2"
            ]
        );
        assert_eq!(
            differences(&mut Fake::default(), &mut more()),
            [
                "1 vs 2 registers",
                "memories RAM vs RAM, more RAM",
                "save memory 2"
            ]
        );
    }
}
