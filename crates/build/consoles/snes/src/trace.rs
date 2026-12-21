//! Which code a Super NES game runs: a test-host recording replayed through
//! the interpreter (a build tool).

use hoist_core::RAM_SPACE;
use hoist_core::files::Recording;
use hoist_discovery::play::Trace;
use hoist_snes::Snes;
use std::collections::HashSet;

pub fn record(rom: &[u8], recording: &Recording) -> Result<Trace, String> {
    let mut snes = Snes::new(rom).map_err(|e| e.to_string())?;
    if let Some(save) = recording.save(0) {
        let ram = &mut snes.machine.cart.sram;
        let n = ram.len().min(save.len());
        ram[..n].copy_from_slice(&save[..n]);
    }
    snes.trace = Some(HashSet::new());
    let frames = recording.frames;
    let mut replay = recording.replay();
    let mut plugs = recording.replay_plugs();
    // A game that stops (a recording of a crash) keeps what ran until then.
    let mut stopped = None;
    for f in 0..frames {
        for &(_, port, on) in plugs(f) {
            if let Some(c) = snes.machine.connected.get_mut(port as usize) {
                *c = on;
            }
        }
        let held = replay(f);
        snes.machine.set_buttons(0, held[0] as u16);
        snes.machine.set_buttons(1, held[1] as u16);
        if let Err(e) = snes.run_frame() {
            stopped = Some(format!("frame {f}: {e}"));
            break;
        }
    }
    // Code that ran from RAM is not compiled: only the ROM's is kept.
    let mut ran = snes.trace.take().unwrap_or_default();
    ran.retain(|l| l.space != RAM_SPACE);
    let mut trace = Trace::collect(ran, HashSet::new(), 4, |_| 0);
    trace.stopped = stopped;
    Ok(trace)
}
