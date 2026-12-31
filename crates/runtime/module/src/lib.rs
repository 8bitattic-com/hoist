//! A game module: one game plus its console's runtime, behind fixed exports.
//!
//! Every module, for every console, exports the same plain functions. It
//! imports its memory, which is shared so helper threads can work in it,
//! and the few WASI calls Rust's standard library makes (time, output,
//! random numbers, and starting a thread). All data passes through the
//! module's memory, so any host works: a Web Worker, Node, or wasmtime.
//!
//! The exports are listed in the documentation (`docs/`, "Game module interface").
//!
//! The module is created on first use, so a host can call `hoist_info` and fill
//! save slots before `hoist_init`.

use hoist_core::{ABI_VERSION, GameCore, Runtime};
use std::cell::RefCell;

// Only the generated program names the console runtimes.
#[cfg(feature = "gb")]
use hoist_gb as _;
#[cfg(feature = "gba")]
use hoist_gba as _;
#[cfg(feature = "genesis")]
use hoist_genesis as _;
#[cfg(feature = "n64")]
use hoist_n64 as _;
#[cfg(feature = "nes")]
use hoist_nes as _;
#[cfg(feature = "ps1")]
use hoist_ps1 as _;
#[cfg(feature = "sms")]
use hoist_sms as _;
#[cfg(feature = "snes")]
use hoist_snes as _;

/// The game: its console's runtime and its code compiled ahead of time
/// (from `hoist build`).
#[allow(warnings, clippy::all)]
pub mod game {
    include!(concat!(env!("OUT_DIR"), "/game.rs"));
}

/// The game's ROM. Compiled code reads it directly, so reads at constant addresses fold.
pub static ROM: &[u8] = include!(concat!(env!("OUT_DIR"), "/rom.rs"));
static TITLE: &str = include_str!(concat!(env!("OUT_DIR"), "/title.txt"));
static SHA1: &str = include_str!(concat!(env!("OUT_DIR"), "/sha1.txt"));

/// The runtime of a module built without a game.
pub struct NoGame;

impl Runtime for NoGame {
    type Program = ();

    fn create(
        _rom: &'static [u8],
        _title: Option<String>,
        _program: Option<()>,
    ) -> Result<Box<dyn GameCore>, String> {
        Err("this module was built without a game".into())
    }
}

/// Start the game, running its compiled code (`compiled`) or the interpreter.
pub fn start(compiled: bool) -> Result<Box<dyn GameCore>, String> {
    let title = Some(TITLE.trim())
        .filter(|t| !t.is_empty())
        .map(str::to_string);
    let program = if compiled { game::PROGRAM } else { None };
    <game::Runtime as Runtime>::create(ROM, title, program)
}

/// The ROM's SHA-1, as `hoist info` gives it; empty if the build gave none.
pub fn sha1() -> &'static str {
    SHA1.trim()
}

/// Whether the module holds compiled code (not only the interpreter).
pub fn is_compiled() -> bool {
    game::PROGRAM.is_some()
}

struct State {
    core: Option<Box<dyn GameCore>>,
    info: Vec<u8>,
    error: Vec<u8>,
    /// The text of the last [`hoist_misses`] call.
    misses: Vec<u8>,
    /// Disc sectors the host is filling in.
    media: Vec<u8>,
    channels: u32,
    /// How many devices each port can have.
    devices: Vec<u32>,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State::create());
}

impl State {
    fn create() -> State {
        let mut s = State {
            core: None,
            info: Vec::new(),
            error: Vec::new(),
            misses: Vec::new(),
            media: Vec::new(),
            channels: 1,
            devices: Vec::new(),
        };
        match start(true) {
            Ok(core) => s.set_core(core),
            Err(e) => s.error = e.into_bytes(),
        }
        s
    }

    fn set_core(&mut self, core: Box<dyn GameCore>) {
        let info = core.info();
        self.channels = info.audio.channels.max(1);
        self.devices = info.ports.iter().map(|p| p.devices.len() as u32).collect();
        self.info = info.to_json(sha1()).to_string().into_bytes();
        self.core = Some(core);
    }
}

fn with<R>(f: impl FnOnce(&mut State) -> R) -> R {
    STATE.with(|s| f(&mut s.borrow_mut()))
}

/// As [`with`], but also after a crash, which leaves the state borrowed for good.
fn with_crashed<R>(f: impl FnOnce(&mut State) -> R) -> R {
    // SAFETY: only the host's thread has this state, and it never calls an
    // export from inside another. So a call that still borrows it is one
    // that ended in a trap, and is not coming back.
    STATE.with(|s| f(unsafe { &mut *s.as_ptr() }))
}

fn with_core<R>(default: R, f: impl FnOnce(&mut dyn GameCore) -> R) -> R {
    with(|s| match s.core.as_deref_mut() {
        Some(c) => f(c),
        None => default,
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn hoist_abi_version() -> u32 {
    ABI_VERSION
}

#[unsafe(no_mangle)]
pub extern "C" fn hoist_info() -> *const u8 {
    with(|s| s.info.as_ptr())
}

#[unsafe(no_mangle)]
pub extern "C" fn hoist_info_len() -> u32 {
    with(|s| s.info.len() as u32)
}

/// Run parallel work on up to `threads` threads, the caller's included:
/// starts helpers through the host's `thread-spawn`. Returns how many
/// there are. Call before `hoist_init`; what the game does doesn't change
/// with it, only how fast.
#[unsafe(no_mangle)]
pub extern "C" fn hoist_set_threads(threads: u32) -> u32 {
    hoist_core::jobs::set_threads(threads.max(1) as usize) as u32
}

#[unsafe(no_mangle)]
pub extern "C" fn hoist_init() -> i32 {
    with(|s| if s.core.is_some() { 0 } else { -1 })
}

#[unsafe(no_mangle)]
pub extern "C" fn hoist_reset() {
    with_core((), |c| c.reset())
}

/// 0 when the frame is done; 1 when the game waits for disc sectors
/// (`hoist_media_*`), after which another call carries on with the frame.
#[unsafe(no_mangle)]
pub extern "C" fn hoist_run_frame() -> i32 {
    with(|s| match s.core.as_deref_mut() {
        Some(c) => match c.run_frame() {
            Ok(()) if c.media_wanted().is_some() => 1,
            Ok(()) => 0,
            Err(e) => {
                s.error = e.into_bytes();
                -2
            }
        },
        None => -1,
    })
}

/// The first disc sector the game waits for.
#[unsafe(no_mangle)]
pub extern "C" fn hoist_media_first() -> u32 {
    with_core(0, |c| c.media_wanted().map_or(0, |w| w.0))
}

/// How many sectors from there the game would like.
#[unsafe(no_mangle)]
pub extern "C" fn hoist_media_count() -> u32 {
    with_core(0, |c| c.media_wanted().map_or(0, |w| w.1))
}

/// The sector the drive is on its way to, which the game will most likely
/// read next, or -1 when it isn't seeking.
#[unsafe(no_mangle)]
pub extern "C" fn hoist_media_next() -> i32 {
    with_core(-1, |c| c.media_next().map_or(-1, |s| s as i32))
}

/// A buffer of `bytes` for the host to put sectors in.
#[unsafe(no_mangle)]
pub extern "C" fn hoist_media_buffer(bytes: u32) -> *mut u8 {
    with(|s| {
        s.media.resize(bytes as usize, 0);
        s.media.as_mut_ptr()
    })
}

/// The buffer holds whole sectors from `first`.
#[unsafe(no_mangle)]
pub extern "C" fn hoist_media_supply(first: u32) {
    with(|s| {
        let data = std::mem::take(&mut s.media);
        if let Some(c) = s.core.as_deref_mut() {
            c.media_supply(first, &data);
        }
        s.media = data;
    })
}

/// The disc in the drive, or that it is closing on, from 0 as in
/// `hoist_info`'s `media.discs`; -1 with the lid open or no disc.
#[unsafe(no_mangle)]
pub extern "C" fn hoist_media_disc() -> i32 {
    with_core(-1, |c| c.media_disc().map_or(-1, |d| d as i32))
}

/// Change discs: put disc `disc` in, opening the lid first if it is
/// closed, or (-1) open the lid and leave it open.
#[unsafe(no_mangle)]
pub extern "C" fn hoist_media_insert(disc: i32) {
    with_core((), |c| c.media_insert(u32::try_from(disc).ok()))
}

#[unsafe(no_mangle)]
pub extern "C" fn hoist_video() -> *const u8 {
    with_core(std::ptr::null(), |c| c.video().0.as_ptr())
}

#[unsafe(no_mangle)]
pub extern "C" fn hoist_video_width() -> u32 {
    with_core(0, |c| c.video().1)
}

#[unsafe(no_mangle)]
pub extern "C" fn hoist_video_height() -> u32 {
    with_core(0, |c| c.video().2)
}

/// The width over the height at which to show the picture.
#[unsafe(no_mangle)]
pub extern "C" fn hoist_video_aspect() -> f32 {
    with_core(1.0, |c| c.video_aspect())
}

#[unsafe(no_mangle)]
pub extern "C" fn hoist_audio() -> *const f32 {
    with_core(std::ptr::null(), |c| c.audio().as_ptr())
}

#[unsafe(no_mangle)]
pub extern "C" fn hoist_audio_frames() -> u32 {
    with(|s| {
        let channels = s.channels;
        s.core
            .as_deref()
            .map_or(0, |c| c.audio().len() as u32 / channels)
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn hoist_input_buttons(controller: u32, mask: u32) {
    with_core((), |c| c.set_buttons(controller, mask))
}

#[unsafe(no_mangle)]
pub extern "C" fn hoist_input_axis(controller: u32, axis: u32, value: i32) {
    with_core((), |c| c.set_axis(controller, axis, value))
}

/// Plug a controller in (`connected` 1) or unplug it (0).
#[unsafe(no_mangle)]
pub extern "C" fn hoist_input_connect(controller: u32, connected: i32) {
    with_core((), |c| c.connect(controller, connected != 0))
}

/// Plug device `device` of the port's in `hoist_info` into `port`, or (-1)
/// leave it empty. One that isn't there changes nothing.
#[unsafe(no_mangle)]
pub extern "C" fn hoist_port_connect(port: u32, device: i32) {
    with(|s| {
        let device = u32::try_from(device).ok();
        let has = s.devices.get(port as usize).copied().unwrap_or(0);
        if let Some(c) = s.core.as_deref_mut()
            && device.is_none_or(|d| d < has)
        {
            c.plug(port, device);
        }
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn hoist_save(slot: u32) -> *mut u8 {
    with_core(std::ptr::null_mut(), |c| {
        c.save_mut(slot)
            .map_or(std::ptr::null_mut(), |s| s.as_mut_ptr())
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn hoist_save_size(slot: u32) -> u32 {
    with_core(0, |c| c.save_mut(slot).map_or(0, |s| s.len() as u32))
}

#[unsafe(no_mangle)]
pub extern "C" fn hoist_save_dirty(slot: u32) -> u32 {
    with_core(0, |c| c.take_save_dirty(slot) as u32)
}

#[unsafe(no_mangle)]
pub extern "C" fn hoist_set_time(unix_seconds: f64) {
    with_core((), |c| c.set_time(unix_seconds))
}

/// How hard a controller's motor shook over the last frame, from 0 to 1.
#[unsafe(no_mangle)]
pub extern "C" fn hoist_rumble(controller: u32, motor: u32) -> f32 {
    with_core(0.0, |c| c.rumble(controller, motor))
}

/// Draw through the host's GPU, at up to level `offered`: returns the level
/// the module uses. Call before `hoist_init`.
#[unsafe(no_mangle)]
pub extern "C" fn hoist_gpu(offered: u32) -> u32 {
    with_core(0, |c| c.gpu(offered))
}

#[unsafe(no_mangle)]
pub extern "C" fn hoist_gpu_ring() -> *const u8 {
    with_core(std::ptr::null(), |c| {
        c.gpu_ring().map_or(std::ptr::null(), |r| r.as_ptr())
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn hoist_gpu_ring_len() -> u32 {
    with_core(0, |c| c.gpu_ring().map_or(0, |r| r.bytes() as u32))
}

#[unsafe(no_mangle)]
pub extern "C" fn hoist_gpu_shaders() -> *const u8 {
    with_core(std::ptr::null(), |c| c.gpu_shaders().as_ptr())
}

#[unsafe(no_mangle)]
pub extern "C" fn hoist_gpu_shaders_len() -> u32 {
    with_core(0, |c| c.gpu_shaders().len() as u32)
}

#[unsafe(no_mangle)]
pub extern "C" fn hoist_misses() -> *const u8 {
    with_crashed(|s| {
        s.misses = match s.core.as_deref() {
            Some(c) => {
                let info = c.info();
                let game = hoist_core::files::Game {
                    console: info.console,
                    title: &info.title,
                    sha1: sha1(),
                };
                let (ran, pages) = c
                    .misses()
                    .map_or((Vec::new(), &[][..]), |m| (m.locations(), m.pages()));
                hoist_core::files::write_misses(game, &ran, pages).into_bytes()
            }
            None => Vec::new(),
        };
        s.misses.as_ptr()
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn hoist_misses_len() -> u32 {
    with_crashed(|s| s.misses.len() as u32)
}

/// Changes whenever the misses do, so a host need only fetch them then.
#[unsafe(no_mangle)]
pub extern "C" fn hoist_misses_version() -> u32 {
    with_crashed(|s| {
        let misses = s.core.as_deref().and_then(|c| c.misses());
        misses.map_or(0, |m| m.version()) as u32
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn hoist_error() -> *const u8 {
    with_crashed(|s| s.error.as_ptr())
}

#[unsafe(no_mangle)]
pub extern "C" fn hoist_error_len() -> u32 {
    with_crashed(|s| s.error.len() as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_a_crash_leaves_can_be_read() {
        // A trap ends a call without letting go of the state.
        STATE.with(|s| std::mem::forget(s.borrow_mut()));
        assert_eq!(hoist_misses_version(), 0);
        assert!(hoist_error_len() > 0, "there is no game here");
        assert!(!hoist_error().is_null());
        hoist_misses();
        assert_eq!(hoist_misses_len(), 0);
    }
}
