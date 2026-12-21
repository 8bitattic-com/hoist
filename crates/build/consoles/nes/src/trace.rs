//! Which code a NES game runs: a test-host recording replayed through the
//! interpreter (a build tool).

use hoist_core::files::Recording;
use hoist_discovery::play::Trace;
use hoist_nes::machine::Nes;
use std::collections::HashSet;

pub fn record(rom: &[u8], recording: &Recording) -> Result<Trace, String> {
    let mut nes = Nes::new(rom).map_err(|e| e.to_string())?;
    if let Some(save) = recording.save(0) {
        let ram = &mut nes.machine.cart.prg_ram;
        let n = ram.len().min(save.len());
        ram[..n].copy_from_slice(&save[..n]);
    }
    nes.trace = Some(HashSet::new());
    nes.machine.rom_reads = Some(Default::default());
    let frames = recording.frames;
    let mut replay = recording.replay();
    let mut plugs = recording.replay_plugs();
    // A game that stops (a recording of a crash) keeps what ran until then.
    let mut stopped = None;
    for f in 0..frames {
        for &(_, port, on) in plugs(f) {
            if let Some(c) = nes.machine.connected.get_mut(port as usize) {
                *c = on;
            }
        }
        let held = replay(f);
        nes.machine.set_buttons(0, held[0] as u8);
        nes.machine.set_buttons(1, held[1] as u8);
        if let Err(e) = nes.run_frame() {
            stopped = Some(format!("frame {f}: {e}"));
            break;
        }
    }
    let ran = nes.trace.take().unwrap_or_default();
    let reads = nes
        .machine
        .rom_reads
        .take()
        .map(|r| r.pairs)
        .unwrap_or_default();
    let mut trace = Trace::collect(ran, reads, 3, |a| nes.machine.peek(a));
    trace.stopped = stopped;
    Ok(trace)
}
