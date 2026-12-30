//! Builds a game with `hoist build`, plays the module in Node with the web
//! player's code, and compares each frame with the interpreter run here. Then
//! builds it again with the misses of that play, and plays it once more: what
//! play showed has to be compiled, and to change nothing.

use hoist_core::{GameCore, Runtime};
use hoist_util::{json, sha1};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

/// A game to build.
pub struct Game {
    /// Its ROM, or cue sheet.
    pub path: PathBuf,
    pub bios: Option<PathBuf>,
    /// How many frames to play.
    pub frames: u32,
    /// The most instructions the second build may leave to the interpreter:
    /// code that keeps rewriting itself.
    pub left: usize,
}

/// A test ROM by its path in the test ROMs' folder.
#[allow(dead_code)]
pub fn test_rom(path: &str) -> PathBuf {
    let file = hoist_test_roms::dir().join(path);
    assert!(file.is_file(), "{}", hoist_test_roms::missing(path));
    // `hoist build` runs in another folder.
    std::path::absolute(file).unwrap()
}

/// An empty folder for the tests of `console`.
pub fn folder(console: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("module-{console}"));
    if dir.exists() {
        fs::remove_dir_all(&dir).unwrap();
    }
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// Check `game`, whose console's runtime is `R`, in `dir`.
pub fn check<R: Runtime>(dir: &Path, game: &Game) {
    // What the module embeds; a disc's sectors are supplied, as to the module.
    build(dir, game);
    let rom = fs::read(dir.join("work/hoist-game/rom.bin")).unwrap();
    let mut core = R::create(rom.leak(), None, None).unwrap();
    let expected = interpret(core.as_mut(), game);
    // Or it would show nothing.
    let mut seen: Vec<&String> = expected.iter().collect();
    seen.sort();
    seen.dedup();
    assert!(seen.len() > 1, "every frame of the game is the same");

    let first = dir.join("misses/first.json");
    fs::create_dir_all(dir.join("misses")).unwrap();
    play(dir, game, &expected, &first);
    let missed = missed(&first);
    build(dir, game);
    let second = dir.join("second.json");
    play(dir, game, &expected, &second);
    let left = self::missed(&second);
    assert!(
        left <= game.left,
        "a build with the misses still leaves {left} instructions of {missed} to the interpreter"
    );
}

/// Run `hoist build` on the game, as a user would.
fn build(dir: &Path, game: &Game) {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let mut command = Command::new(cargo);
    command
        .current_dir(root)
        .args(["run", "--release", "--quiet", "-p", "hoist-cli", "--"])
        .arg("build");
    for name in ["misses", "library", "work"] {
        let folder = dir.join(name);
        if name != "misses" || folder.exists() {
            command.arg(format!("--{name}")).arg(folder);
        }
    }
    command.arg("--out").arg(dir.join("publish"));
    if let Some(bios) = &game.bios {
        command.arg("--bios").arg(bios);
    }
    let out = command.arg(&game.path).output().unwrap();
    let said = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "hoist build failed:\n{said}");
}

/// What port `port` of `n` buttons has pressed in frame `f`: each in turn, for
/// 10 frames of 20. `play.js` presses the same.
fn pressed(f: u32, buttons: usize) -> u32 {
    if f % 20 < 10 && buttons > 0 {
        1 << (f as usize / 20 % buttons)
    } else {
        0
    }
}

/// A line for each frame, as `play.js` prints them.
fn interpret(core: &mut dyn GameCore, game: &Game) -> Vec<String> {
    let info = core.info();
    let disc = info.media.map(|m| {
        let files = m.discs[0].iter();
        let read = |(name, _): &(String, u64)| fs::read(game.path.with_file_name(name)).unwrap();
        (
            m.sector_size as usize,
            files.flat_map(read).collect::<Vec<u8>>(),
        )
    });
    let frame = |f: u32| {
        for (n, port) in (0..).zip(&info.ports) {
            core.set_buttons(n, pressed(f, port.buttons.len()));
            for axis in 0..port.axes.len() as u32 {
                core.set_axis(n, axis, if f % 20 < 10 { 20000 } else { 0 });
            }
        }
        loop {
            if let Err(e) = core.run_frame() {
                panic!("frame {f}, on the interpreter: {e}");
            }
            let Some((first, _)) = core.media_wanted() else {
                break;
            };
            let (size, data) = disc.as_ref().unwrap();
            let at = first as usize * size;
            core.media_supply(first, &data[at..at + size]);
        }
        let sound: Vec<u8> = core.audio().iter().flat_map(|s| s.to_le_bytes()).collect();
        let (pixels, width, height) = core.video();
        format!(
            "{width}x{height} {} {}",
            sha1::hex_digest(pixels),
            sha1::hex_digest(&sound)
        )
    };
    (0..game.frames).map(frame).collect()
}

/// Play the published module in Node, on two threads, and compare its frames.
fn play(dir: &Path, game: &Game, expected: &[String], misses: &Path) {
    let here = Path::new(env!("CARGO_MANIFEST_DIR"));
    let name = game.path.file_stem().unwrap().to_str().unwrap();
    let out = Command::new("node")
        .arg(here.join("tests/common/play.js"))
        .arg(here.join("../../../web/js"))
        .arg(dir.join(format!("publish/{name}.wasm")))
        .args([&game.frames.to_string(), "2"])
        .arg(misses)
        .output()
        .unwrap_or_else(|e| panic!("running node, which this test needs: {e}"));
    let said = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "the module failed:\n{said}");
    let played = String::from_utf8(out.stdout).unwrap();
    let played: Vec<&str> = played.lines().collect();
    assert_eq!(played.len(), expected.len(), "frames played");
    for (f, (module, interpreter)) in played.iter().zip(expected).enumerate() {
        assert_eq!(
            module, interpreter,
            "frame {f}: its size, picture and sound, in the module and on the interpreter"
        );
    }
}

/// How many instructions a misses file has.
fn missed(path: &Path) -> usize {
    let doc = json::parse(&fs::read_to_string(path).unwrap()).unwrap();
    let locations = doc.get("locations").and_then(|l| l.as_array());
    locations.expect("the module's misses").len()
}
