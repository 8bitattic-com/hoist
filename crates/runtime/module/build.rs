//! Embeds a game into the module when cargo builds it, as the `diff` example
//! needs. `hoist build` compiles modules without cargo, and writes these
//! files itself.
//!
//! `HOIST_ROM` is the path of the ROM; `HOIST_TITLE` and `HOIST_SHA1` (the
//! ROM's, as `hoist info` gives it) are optional. `HOIST_GEN` is the
//! directory `hoist build` generated: its `root.rs` names the console
//! runtime and holds the compiled program. Without `HOIST_GEN` the module
//! builds with no game and `hoist_init` reports an error, so
//! `cargo build --workspace` still works.

use std::{env, fs, path::PathBuf};

fn main() {
    for var in ["HOIST_ROM", "HOIST_TITLE", "HOIST_SHA1", "HOIST_GEN"] {
        println!("cargo:rerun-if-env-changed={var}");
    }
    let out = PathBuf::from(env::var("OUT_DIR").unwrap());
    let var = |name: &str| env::var(name).ok().filter(|v| !v.is_empty());
    let rom = match var("HOIST_ROM") {
        Some(path) => {
            println!("cargo:rerun-if-changed={path}");
            fs::read(&path).unwrap_or_else(|e| panic!("HOIST_ROM={path}: {e}"))
        }
        None => Vec::new(),
    };
    fs::write(out.join("rom.bin"), rom).unwrap();
    let include = format!("include_bytes!({:?})", out.join("rom.bin"));
    fs::write(out.join("rom.rs"), include).unwrap();
    for (file, name) in [("title.txt", "HOIST_TITLE"), ("sha1.txt", "HOIST_SHA1")] {
        fs::write(out.join(file), var(name).unwrap_or_default()).unwrap();
    }
    let game = match var("HOIST_GEN") {
        Some(dir) => {
            let dir = fs::canonicalize(&dir).unwrap_or_else(|e| panic!("HOIST_GEN={dir}: {e}"));
            for entry in fs::read_dir(&dir).unwrap().flatten() {
                println!("cargo:rerun-if-changed={}", entry.path().display());
            }
            format!(
                "include!({:?});\n",
                dir.join("root.rs").display().to_string()
            )
        }
        None => "pub type Runtime = crate::NoGame;\npub const PROGRAM: Option<()> = None;\n".into(),
    };
    fs::write(out.join("game.rs"), game).unwrap();
}
