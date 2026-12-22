//! Which code a Nintendo 64 game runs: booting it, or a test-host
//! recording replayed, through the interpreter (a build tool), keeping the
//! pages of RDRAM code ran from as they were then.

use hoist_core::Loc;
use hoist_core::files::{CodePage, Recording};
use hoist_discovery::play::{RamImage, Trace};
use hoist_n64::N64;
use hoist_n64::code::PageLog;
use hoist_n64::machine::Machine;
use std::collections::HashSet;

/// A kept page as a snapshot of RDRAM from the page's address.
pub fn page_image(page: &CodePage) -> RamImage {
    let mut ran = page.ran.clone();
    ran.sort_unstable();
    ran.dedup();
    RamImage {
        base: page.addr,
        bytes: page.bytes.clone(),
        ran,
    }
}

fn start(rom: &[u8]) -> Result<N64, String> {
    let rom: &'static [u8] = rom.to_vec().leak();
    let mut n64 = N64::new(Machine::new(rom)?);
    n64.trace = Some(HashSet::new());
    n64.machine.page_log = Some(PageLog::default());
    Ok(n64)
}

fn finish(n64: &mut N64) -> (Vec<RamImage>, HashSet<Loc>) {
    let log = n64.machine.page_log.take().unwrap_or_default();
    let images = log.pages.iter().map(page_image).collect();
    (images, n64.trace.take().unwrap_or_default())
}

/// Power on with no buttons pressed, for `frames` frames: what every play
/// starts with.
pub fn boot(rom: &[u8], frames: u32) -> Result<(Vec<RamImage>, HashSet<Loc>), String> {
    let mut n64 = start(rom)?;
    for f in 0..frames {
        n64.run_frame()
            .map_err(|e| format!("booting, frame {f}: {e}"))?;
    }
    Ok(finish(&mut n64))
}

/// Replay `recording`.
pub fn record(rom: &[u8], recording: &Recording) -> Result<Trace, String> {
    let mut n64 = start(rom)?;
    let mut buttons = recording.replay();
    let mut axes = recording.replay_axes();
    let mut plugs = recording.replay_plugs();
    let mut stopped = None;
    for f in 0..recording.frames {
        let pads = &mut n64.machine.si.pads;
        for &(_, port, connected) in plugs(f) {
            if let Some(p) = pads.get_mut(port as usize) {
                p.connected = connected;
            }
        }
        for (pad, mask) in pads.iter_mut().zip(buttons(f)) {
            pad.buttons = mask;
        }
        for &(_, axis, value, port) in axes(f) {
            if let Some(a) = pads
                .get_mut(port as usize)
                .and_then(|p| p.axes.get_mut(axis as usize))
            {
                *a = value;
            }
        }
        if let Err(e) = n64.run_frame() {
            stopped = Some(format!("frame {f}: {e}"));
            break;
        }
    }
    let (images, ran) = finish(&mut n64);
    let mut trace = Trace::collect(ran, HashSet::new(), 4, |_| 0);
    trace.ram_code.clear();
    trace.images = images;
    trace.stopped = stopped;
    Ok(trace)
}
