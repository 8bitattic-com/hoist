//! Which code a PlayStation game runs: a test-host recording replayed
//! through the interpreter (a build tool), with RAM snapshotted as code
//! runs from it.

use hoist_core::files::Recording;
use hoist_discovery::play::{RamImage, Trace};
use hoist_ps1::cpu::{CodeLog, Progress, Ps1};
use std::collections::HashSet;

/// Most RAM snapshots kept from one recording.
const IMAGES: usize = 48;

/// Power on with disc `first` in.
fn start(rom: &[u8], first: usize) -> Result<Ps1, String> {
    let mut ps1 = hoist_ps1::core::boot_disc(rom, first)?;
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
    let mut ps1 = start(rom, 0)?;
    for (slot, card) in ps1.machine.sio.cards.iter_mut().enumerate() {
        if let Some(save) = recording.save(slot) {
            let n = card.data.len().min(save.len());
            card.data[..n].copy_from_slice(&save[..n]);
        }
    }
    let mut replay = recording.replay();
    let mut axes = recording.replay_axes();
    let mut plugs = recording.replay_plugs();
    let mut media = recording.replay_media();
    let mut stopped = None;
    for f in 0..recording.frames {
        for &(_, port, on) in plugs(f) {
            ps1.machine.sio.connect(port as usize, on);
        }
        for (pad, &mask) in ps1.machine.sio.pads.iter_mut().zip(&replay(f)) {
            pad.set_buttons(mask);
        }
        for &(_, axis, value, port) in axes(f) {
            if let Some(pad) = ps1.machine.sio.pads.get_mut(port as usize) {
                pad.set_axis(axis as usize, value);
            }
        }
        for &(_, disc) in media(f) {
            let n = disc.map(|n| n as usize);
            if n.is_none_or(|n| n < ps1.machine.discs.infos.len()) {
                ps1.machine.insert(n);
            }
        }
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

/// Power on with disc `disc` in and no buttons pressed, until the disc's
/// boot program (at `entry`) has run a while (or `limit` frames): what
/// every play from that disc starts with.
pub fn boot(
    rom: &[u8],
    disc: usize,
    entry: Option<u32>,
    limit: u32,
) -> Result<(Vec<RamImage>, HashSet<hoist_core::Loc>), String> {
    let mut ps1 = start(rom, disc)?;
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
