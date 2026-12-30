//! What the tests and example programs share.
//!
//! First, the free test ROMs, which `scripts/fetch-test-roms.sh` downloads
//! (they are not committed). A test whose ROMs are missing fails, saying what
//! to run: skipped, it would look as if it had passed.
//!
//! Paths are relative to the test ROMs' folder, so start with the console's
//! id: `gb/dmg-acid2/dmg-acid2.gb`.

mod media;

pub use media::{read_png, write_png, write_wav};

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

/// The test ROMs' folder: `HOIST_TEST_ROMS`, or `test-roms` in the repository.
pub fn dir() -> PathBuf {
    std::env::var_os("HOIST_TEST_ROMS").map_or_else(
        || Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../test-roms"),
        PathBuf::from,
    )
}

/// What to say when `path` isn't there.
pub fn missing(path: &str) -> String {
    let console = path.split('/').next().unwrap_or_default();
    format!(
        "no {path} in {}: run scripts/fetch-test-roms.sh {console}",
        dir().display()
    )
}

/// A test file's bytes.
#[track_caller]
pub fn read(path: &str) -> Vec<u8> {
    std::fs::read(dir().join(path)).unwrap_or_else(|_| panic!("{}", missing(path)))
}

/// A folder of tests, with something in it.
#[track_caller]
pub fn folder(path: &str) -> PathBuf {
    let folder = dir().join(path);
    let filled = std::fs::read_dir(&folder).is_ok_and(|mut files| files.next().is_some());
    assert!(filled, "{}", missing(path));
    folder
}

/// Run `run` on every one of `items`, which don't depend on each other: one
/// on each CPU, from the first on. Returns what it gave for each, in order.
pub fn on_each_cpu<T: Sync, R: Send>(items: &[T], run: impl Fn(&T) -> R + Sync) -> Vec<R> {
    let next = AtomicUsize::new(0);
    let done = Mutex::new(Vec::new());
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get());
    std::thread::scope(|s| {
        for _ in 0..threads.min(items.len()) {
            s.spawn(|| {
                loop {
                    let n = next.fetch_add(1, Ordering::Relaxed);
                    let Some(item) = items.get(n) else { break };
                    let result = run(item);
                    done.lock().unwrap().push((n, result));
                }
            });
        }
    });
    let mut done = done.into_inner().unwrap();
    done.sort_by_key(|(n, _)| *n);
    done.into_iter().map(|(_, result)| result).collect()
}

/// Controller 1's buttons for each frame, from
/// `HOIST_PRESS=frame:mask[:frames][,...]`: `mask` (as `hoist_input_buttons`
/// numbers them) is held from that frame, for 5 frames or as many as given.
pub fn presses() -> impl Fn(u32) -> u32 {
    let presses: Vec<(u32, u32, u32)> = std::env::var("HOIST_PRESS")
        .unwrap_or_default()
        .split(',')
        .filter_map(|p| {
            let mut p = p.split(':').map(|v| v.parse().ok());
            Some((p.next()??, p.next()??, p.next().flatten().unwrap_or(5)))
        })
        .collect();
    move |frame| {
        presses
            .iter()
            .filter(|&&(at, _, frames)| (at..at + frames).contains(&frame))
            .fold(0, |held, &(_, mask, _)| held | mask)
    }
}
