//! Which code a PlayStation game runs when it boots, through the
//! interpreter (a build tool), with RAM snapshotted as code runs from it.

use hoist_discovery::play::RamImage;
use hoist_ps1::cpu::{CodeLog, Ps1};
use std::collections::HashSet;

/// Most RAM snapshots kept from one boot.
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
