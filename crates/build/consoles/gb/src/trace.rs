//! Which code a game runs: a test-host recording replayed through the
//! interpreter (a build tool). Traces show what static discovery must find.

use hoist_core::files::Recording;
use hoist_discovery::play::Trace;
use hoist_gb::GbBus;
use hoist_gb::machine::GameBoy;
use std::collections::HashSet;

pub fn record(rom: &[u8], recording: &Recording) -> Result<Trace, String> {
    let mut gb = GameBoy::new(rom).map_err(|e| e.to_string())?;
    if let Some(save) = recording.save(0) {
        let ram = &mut gb.machine.cart.ram;
        let n = ram.len().min(save.len());
        ram[..n].copy_from_slice(&save[..n]);
    }
    gb.cpu.trace = Some(HashSet::new());
    gb.machine.rom_reads = Some(Default::default());
    let frames = recording.frames;
    let mut replay = recording.replay();
    let mut axes = recording.replay_axes();
    // A game that stops (a recording of a crash) keeps what ran until then.
    let mut stopped = None;
    for f in 0..frames {
        gb.set_buttons(replay(f)[0] as u8);
        for &(_, axis, value, port) in axes(f) {
            if port == 0 {
                gb.machine.cart.set_tilt(axis as usize, value);
            }
        }
        if let Err(e) = gb.run_frame() {
            stopped = Some(format!("frame {f}: {e}"));
            break;
        }
    }
    let ran = gb.cpu.trace.take().unwrap_or_default();
    let reads = gb.machine.rom_reads.take().unwrap_or_default().pairs;
    let mut trace = Trace::collect(ran, reads, 4, |a| gb.machine.peek(a));
    trace.stopped = stopped;
    Ok(trace)
}
