//! Generates the test ROMs' code, as `hoist build` does a game's that was
//! played and learned from: runs each with nothing compiled, and takes its
//! misses, and the pages of RAM they ran from, as what play showed.
//!
//! Writes a file per console, which its test includes: `ROMS`, and a module of
//! compiled code for each. In place of one that is missing goes one that says
//! so when it is started: its test fails, but this crate still builds.

#[cfg(feature = "genesis")]
mod genesis;
#[cfg(feature = "n64")]
mod n64;
#[cfg(feature = "nes")]
mod nes;
#[cfg(feature = "ps1")]
mod ps1;
#[cfg(any(feature = "gb", feature = "nes", feature = "snes", feature = "sms"))]
mod ram;
#[cfg(any(
    feature = "genesis",
    feature = "n64",
    feature = "ps1",
    feature = "snes"
))]
mod random;
mod roms;
#[cfg(feature = "snes")]
mod snes;

use hoist_core::{GameCore, Runtime};
use hoist_toolchain::{Console, SavedPlay};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::{env, fs};

/// The consoles with a test here, by id.
const CONSOLES: [&str; 8] = ["gb", "nes", "snes", "sms", "genesis", "ps1", "n64", "gba"];

type Started = Result<Box<dyn GameCore>, String>;

/// How to build a console's ROMs.
struct Build {
    console: &'static dyn Console,
    /// Start one with a program that has no code.
    start: fn(&'static [u8]) -> Started,
}

#[allow(dead_code)]
fn empty<R: Runtime>(rom: &'static [u8], none: R::Program) -> Result<Box<dyn GameCore>, String> {
    R::create(rom, None, Some(none))
}

/// How to build the ROMs of the console `id`, if its feature is on. A
/// program returns the address it is called at when it has no code there.
fn build_of(id: &str) -> Option<Build> {
    match id {
        #[cfg(feature = "gb")]
        "gb" => Some(Build {
            console: &hoist_gb_build::GbConsole,
            start: |rom| empty::<hoist_gb::GbRuntime>(rom, |_, _, pc| pc),
        }),
        #[cfg(feature = "nes")]
        "nes" => Some(Build {
            console: &hoist_nes_build::NesConsole,
            start: |rom| empty::<hoist_nes::NesRuntime>(rom, |_, _, pc| pc),
        }),
        #[cfg(feature = "snes")]
        "snes" => Some(Build {
            console: &hoist_snes_build::SnesConsole,
            start: |rom| empty::<hoist_snes::SnesRuntime>(rom, |_, _, pc| pc),
        }),
        #[cfg(feature = "sms")]
        "sms" => Some(Build {
            console: &hoist_sms_build::SmsConsole,
            start: |rom| empty::<hoist_sms::SmsRuntime>(rom, |_, _, pc| pc),
        }),
        #[cfg(feature = "genesis")]
        "genesis" => Some(Build {
            console: &hoist_genesis_build::GenesisConsole,
            start: |rom| empty::<hoist_genesis::GenesisRuntime>(rom, |_, _, pc| pc),
        }),
        #[cfg(feature = "ps1")]
        "ps1" => Some(Build {
            console: &hoist_ps1_build::Ps1Console,
            start: |rom| {
                let none = hoist_ps1::rec::Program {
                    run: |_, _, pc| pc,
                    variants: &[],
                };
                empty::<hoist_ps1::Ps1Runtime>(rom, none)
            },
        }),
        #[cfg(feature = "n64")]
        "n64" => Some(Build {
            console: &hoist_n64_build::N64Console,
            start: |rom| {
                let none = hoist_n64::rec::Program {
                    run: |_, _, pc| pc,
                    variants: &[],
                    rsp: hoist_n64::rsp_rec::RspProgram {
                        run: |_, _, pc| pc,
                        variants: &[],
                    },
                    moved: hoist_n64::moved::MovedCode::NONE,
                };
                empty::<hoist_n64::N64Runtime>(rom, none)
            },
        }),
        #[cfg(feature = "gba")]
        "gba" => Some(Build {
            console: &hoist_gba_build::GbaConsole,
            start: |rom| {
                let none = hoist_gba::rec::Program {
                    run: |_, _, pc| pc,
                    known: &[],
                    variants: &[],
                };
                empty::<hoist_gba::GbaRuntime>(rom, none)
            },
        }),
        _ => None,
    }
}

/// A ROM to compile.
struct Rom {
    console: &'static str,
    path: PathBuf,
    /// What the test calls it.
    name: String,
    frames: u32,
}

/// The ROMs to compile at `path`, a file or a folder.
fn find(path: &Path, found: &mut Vec<PathBuf>) {
    if let Ok(items) = fs::read_dir(path) {
        for item in items.flatten() {
            find(&item.path(), found);
        }
        return;
    }
    let kind = path.extension().unwrap_or_default().to_ascii_lowercase();
    let kinds = ["gb", "gbc", "nes", "sfc", "sms", "n64", "gba"];
    let long = roms::TOO_LONG.iter().any(|name| path.ends_with(name));
    if path.is_file() && !long && kinds.iter().any(|r| kind == *r) {
        found.push(path.to_path_buf());
    }
}

/// Write `rom` and its program into `dir`. `root` is the test ROMs' folder.
fn generate(build: &Build, rom: &Rom, root: &Path, dir: &Path) -> Result<(), String> {
    let path = &rom.path;
    let bios = fs::read(root.join("gba/bios/cult-of-gba.bin")).ok();
    let image = match build
        .console
        .load(std::slice::from_ref(path), bios.as_deref())
    {
        Some(loaded) => loaded?.0,
        None => fs::read(path).map_err(|e| e.to_string())?,
    };
    let image: &'static [u8] = image.leak();
    let mut core = (build.start)(image)?;
    for _ in 0..rom.frames {
        // Some test what stops the console. The tests check that it does.
        if core.run_frame().is_err() {
            break;
        }
    }
    let misses = core.misses().ok_or("the interpreter kept no misses")?;
    let pages = misses.pages();
    let mut ran = misses.locations();
    ran.extend(pages.iter().flat_map(|p| p.places().skip(1)));
    let play = SavedPlay { ran: &ran, pages };
    let plan = hoist_toolchain::plan(build.console, image, vec![], vec![], &play)?;

    let io = |e: std::io::Error| e.to_string();
    if dir.exists() {
        fs::remove_dir_all(dir).map_err(io)?;
    }
    build.console.generate(image, &plan, dir)?;
    hoist_toolchain::write_runtime(build.console, dir)?;
    fs::write(dir.join("rom.bin"), image).map_err(io)?;
    // A module has one game, with its ROM at the crate's root. Here it's
    // beside the game.
    let root = dir.join("root.rs");
    let text = fs::read_to_string(&root).map_err(io)?;
    fs::write(root, text.replace("use crate::ROM;", "use super::ROM;")).map_err(io)
}

fn main() {
    println!("cargo:rerun-if-env-changed=HOIST_TEST_ROMS");
    println!("cargo:rerun-if-changed=build");
    let root = hoist_test_roms::dir();
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());

    let mut roms = Vec::new();
    let mut missing = Vec::new();
    for suite in roms::SUITES {
        let folder = root.join(suite.console);
        if build_of(suite.console).is_some() {
            println!("cargo:rerun-if-changed={}", folder.display());
            let mut found = Vec::new();
            find(&folder.join(suite.path), &mut found);
            found.sort();
            if found.is_empty() {
                missing.push((suite.console, format!("{}/{}", suite.console, suite.path)));
            }
            roms.extend(found.into_iter().map(|path| Rom {
                console: suite.console,
                name: path.strip_prefix(&root).unwrap().display().to_string(),
                path,
                frames: suite.frames,
            }));
        }
    }

    // These need none.
    type Make = fn() -> Vec<u8>;
    let made: &[(&str, &str, Make)] = &[
        #[cfg(feature = "gb")]
        ("gb", "changing code", ram::gb),
        #[cfg(feature = "gb")]
        ("gb", "changing code, small RAM", ram::gb_small),
        #[cfg(feature = "nes")]
        ("nes", "changing code", ram::nes),
        #[cfg(feature = "nes")]
        ("nes", "changing code, MMC5", ram::nes_mmc5),
        #[cfg(feature = "nes")]
        ("nes", "interrupts and sound", nes::ntsc),
        #[cfg(feature = "nes")]
        ("nes", "interrupts and sound, PAL", nes::pal),
        #[cfg(feature = "nes")]
        ("nes", "SXROM", nes::sxrom),
        #[cfg(feature = "nes")]
        ("nes", "UxROM", nes::uxrom),
        #[cfg(feature = "nes")]
        ("nes", "CNROM", nes::cnrom),
        #[cfg(feature = "nes")]
        ("nes", "AxROM", nes::axrom),
        #[cfg(feature = "nes")]
        ("nes", "Color Dreams", nes::color_dreams),
        #[cfg(feature = "nes")]
        ("nes", "GxROM", nes::gxrom),
        #[cfg(feature = "nes")]
        ("nes", "Camerica", nes::camerica),
        #[cfg(feature = "nes")]
        ("nes", "FME-7", nes::fme7),
        #[cfg(feature = "nes")]
        ("nes", "VRC4c", nes::vrc4c),
        #[cfg(feature = "nes")]
        ("nes", "VRC4d", nes::vrc4d),
        #[cfg(feature = "nes")]
        ("nes", "VRC4e", nes::vrc4e),
        #[cfg(feature = "nes")]
        ("nes", "VRC2a", nes::vrc2a),
        #[cfg(feature = "nes")]
        ("nes", "VRC6a", nes::vrc6a),
        #[cfg(feature = "nes")]
        ("nes", "VRC6b", nes::vrc6b),
        #[cfg(feature = "nes")]
        ("nes", "Namco 163", nes::namco163),
        #[cfg(feature = "nes")]
        ("nes", "unofficial instructions", nes::unofficial),
        #[cfg(feature = "nes")]
        ("nes", "controllers", nes::controllers),
        #[cfg(feature = "snes")]
        ("snes", "changing code", ram::snes),
        #[cfg(feature = "snes")]
        ("snes", "interrupts", snes::interrupts),
        #[cfg(feature = "snes")]
        ("snes", "controllers", snes::controllers),
        #[cfg(feature = "sms")]
        ("sms", "changing code", ram::sms),
        #[cfg(feature = "sms")]
        ("sms", "ports and Pause", ram::sms_ports),
        #[cfg(feature = "genesis")]
        ("genesis", "random instructions", genesis::rom),
        #[cfg(feature = "genesis")]
        ("genesis", "code the Z80 changes", genesis::z80),
        #[cfg(feature = "genesis")]
        ("genesis", "banks changed under the code", genesis::banks),
        #[cfg(feature = "genesis")]
        ("genesis", "interrupts", genesis::interrupts),
        #[cfg(feature = "genesis")]
        ("genesis", "colours", genesis::colours),
        #[cfg(feature = "genesis")]
        ("genesis", "controllers", genesis::controllers),
        #[cfg(feature = "ps1")]
        ("ps1", "random instructions", ps1::random),
        #[cfg(feature = "ps1")]
        ("ps1", "controllers", ps1::controllers),
        #[cfg(feature = "n64")]
        ("n64", "random instructions", n64::random),
        #[cfg(feature = "n64")]
        ("n64", "CPU and RSP side by side", n64::side_by_side),
        #[cfg(feature = "n64")]
        ("n64", "code the TLB maps", n64::mapped),
        #[cfg(feature = "n64")]
        ("n64", "code that moves", n64::moved),
        #[cfg(feature = "n64")]
        ("n64", "saves in SRAM", n64::sram),
        #[cfg(feature = "n64")]
        ("n64", "saves in flash", n64::flash),
        #[cfg(feature = "n64")]
        ("n64", "saves in EEPROM", n64::eeprom),
    ];
    for &(console, what, rom) in made {
        let path = out.join(format!("{console} {what}"));
        fs::write(&path, rom()).unwrap();
        roms.push(Rom {
            console,
            name: format!("{console}/{what}"),
            path,
            frames: match (console, what) {
                // Each has far more instructions.
                ("n64", _) => 30,
                // Time for everything that can be plugged in.
                (_, "controllers") => 240,
                _ => 60,
            },
        });
    }

    #[cfg(feature = "ps1")]
    println!("cargo:rerun-if-changed={}", root.join("ps1").display());
    #[cfg(feature = "ps1")]
    if let Ok(bios) = fs::read(root.join("ps1/bios/openbios.bin")) {
        let path = out.join("openbios.image");
        fs::write(&path, ps1::image(bios)).unwrap();
        roms.push(Rom {
            console: "ps1",
            name: "ps1/bios/openbios.bin".to_string(),
            path,
            frames: 600,
        });
    } else {
        missing.push(("ps1", "ps1/bios/openbios.bin".to_string()));
    }

    let numbered: Vec<(usize, &Rom)> = roms.iter().enumerate().collect();
    let failed: Vec<String> = hoist_test_roms::on_each_cpu(&numbered, |&(n, rom)| {
        let build = build_of(rom.console).unwrap();
        generate(&build, rom, &root, &out.join(format!("rom{n}")))
            .err()
            .map(|e| format!("{}: {e}", rom.name))
    })
    .into_iter()
    .flatten()
    .collect();
    assert!(
        failed.is_empty(),
        "{}\n(if one is missing something, run scripts/fetch-test-roms.sh again)",
        failed.join("\n")
    );

    for id in CONSOLES {
        let mut modules = String::new();
        let mut table = String::from("\nstatic ROMS: &[Rom] = &[\n");
        for (n, rom) in roms.iter().enumerate().filter(|(_, r)| r.console == id) {
            let dir = out.join(format!("rom{n}"));
            let _ = write!(
                modules,
                "mod rom{n} {{\n    pub static ROM: &[u8] = include_bytes!({:?});\n    \
                 #[allow(warnings, clippy::all)]\n    pub mod game {{\n        include!({:?});\n    }}\n}}\n",
                dir.join("rom.bin"),
                dir.join("root.rs"),
            );
            let _ = writeln!(
                table,
                "    Rom {{\n        name: {:?},\n        frames: {},\n        \
                 start: |compiled| common::start::<rom{n}::game::Runtime>(rom{n}::ROM, rom{n}::game::PROGRAM, compiled),\n    }},",
                rom.name, rom.frames,
            );
        }
        for (_, name) in missing.iter().filter(|(console, _)| *console == id) {
            let _ = writeln!(
                table,
                "    Rom {{ name: {name:?}, frames: 0, start: |_| Err({:?}.into()) }},",
                hoist_test_roms::missing(name),
            );
        }
        fs::write(
            out.join(format!("{id}.rs")),
            format!("{modules}{table}];\n"),
        )
        .unwrap();
    }
}
