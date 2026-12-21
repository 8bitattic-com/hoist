//! Which code a PlayStation game runs: a test-host recording replayed
//! through the interpreter (a build tool), with RAM snapshotted as code
//! runs from it.

use hoist_core::files::Recording;
use hoist_discovery::play::{RamImage, Trace};
use hoist_ps1::cpu::{CodeLog, Progress, Ps1};
use std::collections::HashSet;

/// Most RAM snapshots kept from one recording.
const IMAGES: usize = 48;

fn start(rom: &[u8]) -> Result<Ps1, String> {
    let mut ps1 = hoist_ps1::core::boot(rom)?;
    ps1.trace = Some(HashSet::new());
    ps1.code_log = Some(CodeLog {
        limit: IMAGES,
        ..Default::default()
    });
    Ok(ps1)
}

fn images(ps1: &mut Ps1) -> Vec<RamImage> {
    let log = ps1.code_log.take().unwrap_or_default();
    log.images
        .into_iter()
        .zip(log.ran)
        .map(|(bytes, ran)| {
            let mut ran: Vec<u32> = ran.into_iter().collect();
            ran.sort_unstable();
            RamImage {
                base: 0,
                bytes,
                ran,
            }
        })
        .collect()
}

pub fn record(rom: &[u8], recording: &Recording) -> Result<Trace, String> {
    let mut ps1 = start(rom)?;
    if let Some(save) = &recording.save {
        let card = &mut ps1.machine.sio.card;
        let n = card.len().min(save.len());
        card[..n].copy_from_slice(&save[..n]);
    }
    let mut replay = recording.replay();
    let mut stopped = None;
    for f in 0..recording.frames {
        ps1.machine.sio.buttons = replay(f) as u16;
        match ps1.run_frame() {
            Ok(Progress::Frame) => {}
            Ok(Progress::Media) => unreachable!("a build reads the disc image itself"),
            Err(e) => {
                stopped = Some(format!("frame {f}: {e}"));
                break;
            }
        }
    }
    let images = images(&mut ps1);
    let ran = ps1.trace.take().unwrap_or_default();
    let mut trace = Trace::collect(ran, HashSet::new(), 4, |_| 0);
    trace.ram_code.clear();
    trace.images = images;
    trace.stopped = stopped;
    Ok(trace)
}

/// Frames booting runs on after the game's boot program starts: long
/// enough for the game to set itself up (its interrupt handlers and
/// callbacks, and its hooks in the kernel), which then run in every play.
const AFTER_ENTRY: u32 = 600;

/// Power on with no buttons pressed until the game's boot program has
/// run a while (or `limit` frames): what every play starts with.
pub fn boot(
    rom: &[u8],
    entry: Option<u32>,
    limit: u32,
) -> Result<(Vec<RamImage>, HashSet<hoist_core::Loc>), String> {
    let mut ps1 = start(rom)?;
    let mut after = None;
    for f in 0..limit {
        if let Err(e) = ps1.run_frame() {
            return Err(format!("booting, frame {f}: {e}"));
        }
        let started = entry.is_some_and(|e| {
            ps1.code_log
                .as_ref()
                .is_some_and(|l| l.ran.iter().any(|r| r.contains(&e)))
        });
        if started && after.is_none() {
            after = Some(f + AFTER_ENTRY);
        }
        if after.is_some_and(|a| f >= a) {
            break;
        }
    }
    let images = images(&mut ps1);
    Ok((images, ps1.trace.take().unwrap_or_default()))
}
