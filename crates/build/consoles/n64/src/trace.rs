//! Which code a Nintendo 64 game runs when it boots, through the
//! interpreter (a build tool), keeping the pages of RDRAM code ran from as
//! they were then.

use hoist_core::Loc;
use hoist_discovery::play::RamImage;
use hoist_n64::N64;
use hoist_n64::code::PageLog;
use hoist_n64::machine::Machine;
use std::collections::HashSet;

fn start(rom: &[u8]) -> Result<N64, String> {
    let rom: &'static [u8] = rom.to_vec().leak();
    let mut n64 = N64::new(Machine::new(rom)?);
    n64.trace = Some(HashSet::new());
    n64.machine.page_log = Some(PageLog::default());
    Ok(n64)
}

fn finish(n64: &mut N64) -> (Vec<RamImage>, HashSet<Loc>) {
    let log = n64.machine.page_log.take().unwrap_or_default();
    let images = log
        .pages()
        .iter()
        .map(hoist_toolchain::page_image)
        .collect();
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
