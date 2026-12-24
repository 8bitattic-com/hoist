//! Compiling a generated program into its module, with one call of rustc.
//!
//! The consoles' runtimes are compiled once, before any game: in the
//! repository by cargo, when they change, and in a bundle by whoever made
//! it. A bundle ([`bundle`]) is a folder with `hoist` and all it needs to
//! build games, for computers without Rust:
//!
//! ```text
//! bin/hoist
//! lib/rust/      the Rust toolchain
//! lib/runtimes/  the compiled runtimes
//! lib/module/    hoist-module's source, which each build compiles
//! ```

use crate::consoles;
use hoist_toolchain::Console;
use hoist_util::json;
use std::collections::BTreeSet;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};

const TARGET: &str = "wasm32-wasip1-threads";

/// How modules are compiled: as `Cargo.toml`'s release profile and
/// `.cargo/config.toml` have the runtimes compiled.
const FLAGS: [&str; 4] = [
    "opt-level=3",
    "strip=debuginfo",
    "target-feature=+simd128",
    "link-arg=--max-memory=536870912",
];

/// What a module embeds and is called.
pub struct Game<'a> {
    pub title: &'a str,
    pub sha1: &'a str,
    /// The ROM, or what the console embeds in its place.
    pub rom: &'a [u8],
}

/// Write `game` into `dir` as `hoist-module` includes it (its build script
/// does the same for cargo), with the program generated in `generated`.
pub fn write_game(dir: &Path, game: &Game, generated: &Path) -> Result<(), String> {
    let program = format!("include!({:?});\n", generated.join("root.rs"));
    let write = |name: &str, bytes: &[u8]| {
        let path = dir.join(name);
        std::fs::write(&path, bytes).map_err(|e| format!("{}: {e}", path.display()))
    };
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    write("rom.bin", game.rom)?;
    write("title.txt", game.title.as_bytes())?;
    write("sha1.txt", game.sha1.as_bytes())?;
    write("game.rs", program.as_bytes())
}

/// What compiles modules.
pub struct Compiler {
    rustc: PathBuf,
    /// The folder with hoist-module's `lib.rs`.
    module: PathBuf,
    /// The compiled runtimes and the crates they use.
    runtimes: Vec<PathBuf>,
}

impl Compiler {
    /// The bundle's, if this `hoist` is in one, or else the repository's,
    /// with the runtimes of `consoles` compiled if need be.
    pub fn new(consoles: &[&dyn Console]) -> Result<Compiler, String> {
        let exe = std::env::current_exe().map_err(|e| format!("finding hoist: {e}"))?;
        let lib = exe.parent().and_then(Path::parent).map(|d| d.join("lib"));
        match lib.filter(|lib| lib.join("runtimes").is_dir()) {
            Some(lib) => Compiler::bundled(&lib),
            None => Compiler::from_repository(consoles),
        }
    }

    fn bundled(lib: &Path) -> Result<Compiler, String> {
        Ok(Compiler {
            rustc: lib.join("rust/bin/rustc"),
            module: lib.join("module"),
            runtimes: files(&lib.join("runtimes"))?,
        })
    }

    fn from_repository(consoles: &[&dyn Console]) -> Result<Compiler, String> {
        let root = repository();
        let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
        let mut command = Command::new(cargo);
        command
            .current_dir(&root)
            .args(["build", "--release", "--target", TARGET])
            .args(["--message-format", "json-render-diagnostics"])
            .args(["-p", "hoist-core"]);
        for c in consoles {
            command.args(["-p", &format!("hoist-{}", c.id())]);
        }
        let out = command
            .stderr(Stdio::inherit())
            .output()
            .map_err(|e| format!("running cargo: {e}"))?;
        if !out.status.success() {
            return Err("compiling the runtimes failed".into());
        }
        let runtimes = libraries(&String::from_utf8_lossy(&out.stdout))?;
        // The rustc cargo uses: rustup picks it by folder.
        let rustc = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
        let sysroot = Command::new(rustc)
            .current_dir(&root)
            .args(["--print", "sysroot"])
            .output()
            .map_err(|e| format!("running rustc: {e}"))?;
        let sysroot = String::from_utf8_lossy(&sysroot.stdout).trim().to_string();
        Ok(Compiler {
            rustc: Path::new(&sysroot).join("bin/rustc"),
            module: root.join("crates/runtime/module/src"),
            runtimes,
        })
    }

    /// The compiled crate `name`.
    fn runtime(&self, name: &str) -> Result<&Path, String> {
        // Cargo leaves the hash (`libhoist_gb-0123.rlib`) off some.
        let is = |p: &Path| {
            let stem = p.file_stem().unwrap_or_default().to_string_lossy();
            stem.strip_prefix("lib").and_then(|s| s.split('-').next()) == Some(name)
        };
        self.runtimes
            .iter()
            .find(|p| is(p))
            .map(PathBuf::as_path)
            .ok_or_else(|| format!("the {name} runtime is missing"))
    }

    /// Compile the game in `game` ([`write_game`]) into the module `out`.
    /// The module doesn't depend on where any of the folders are. With
    /// `optimise`, its code, the runtime's and the standard library's are
    /// optimised together.
    pub fn compile(
        &self,
        console: &dyn Console,
        game: &Path,
        out: &Path,
        optimise: bool,
    ) -> Result<(), String> {
        let mut command = Command::new(&self.rustc);
        command
            .args(["--crate-name", "hoist_module", "--edition", "2024"])
            .args(["--crate-type", "cdylib", "--target", TARGET])
            .arg("--cfg")
            .arg(format!("feature={:?}", console.id()))
            .args(FLAGS.iter().flat_map(|f| ["-C", f]));
        if optimise {
            command.args(["-C", "lto=fat"]);
        }
        for name in ["hoist_core", &format!("hoist_{}", console.id())] {
            command
                .arg("--extern")
                .arg(joined(name, "=", self.runtime(name)?));
        }
        let folders: BTreeSet<&Path> = self.runtimes.iter().filter_map(|p| p.parent()).collect();
        for folder in folders {
            command.arg("-L").arg(joined("dependency", "=", folder));
        }
        // Panic messages name source files.
        for (folder, name) in [
            (game.parent().unwrap_or(game), "game"),
            (&self.module, "module"),
        ] {
            let mut map = folder.as_os_str().to_owned();
            map.push(format!("={name}"));
            command.arg("--remap-path-prefix").arg(map);
        }
        let status = command
            .arg("-o")
            .arg(out)
            .arg(self.module.join("lib.rs"))
            // Where it includes the game from.
            .env("OUT_DIR", game)
            .status()
            .map_err(|e| format!("running {}: {e}", self.rustc.display()))?;
        if !status.success() {
            return Err("compiling the module failed".into());
        }
        Ok(())
    }
}

/// The repository this `hoist` was built from.
fn repository() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..")
}

fn joined(a: &str, between: &str, b: &Path) -> OsString {
    let mut s = OsString::from(a);
    s.push(between);
    s.push(b);
    s
}

fn file_name(path: &Path) -> String {
    let name = path.file_name().unwrap_or_default();
    name.to_string_lossy().into_owned()
}

/// The libraries for [`TARGET`] that cargo's JSON messages say it made or
/// had already.
fn libraries(messages: &str) -> Result<Vec<PathBuf>, String> {
    let mut found = Vec::new();
    for line in messages.lines().filter(|l| l.starts_with('{')) {
        let message = json::parse(line).map_err(|e| format!("cargo's messages: {e}"))?;
        let files = message.get("filenames").and_then(|f| f.as_array());
        found.extend(
            files
                .unwrap_or_default()
                .iter()
                .filter_map(|f| f.as_str())
                .map(PathBuf::from)
                .filter(|p| p.extension().is_some_and(|e| e == "rlib"))
                // Not what build scripts use.
                .filter(|p| p.iter().any(|part| part == TARGET)),
        );
    }
    Ok(found)
}

/// The files in `dir`, not the folders, sorted.
fn files(dir: &Path) -> Result<Vec<PathBuf>, String> {
    let err = |e: std::io::Error| format!("{}: {e}", dir.display());
    let mut found = Vec::new();
    for item in std::fs::read_dir(dir).map_err(err)? {
        let path = item.map_err(err)?.path();
        if path.is_file() {
            found.push(path);
        }
    }
    found.sort();
    Ok(found)
}

/// Copy `from`, a file, or a folder's files and the folders in it, to `to`.
fn copy(from: &Path, to: &Path) -> Result<(), String> {
    let err = |e: std::io::Error| format!("copying {} to {}: {e}", from.display(), to.display());
    if from.is_dir() {
        std::fs::create_dir_all(to).map_err(err)?;
        for item in std::fs::read_dir(from).map_err(err)? {
            let item = item.map_err(err)?;
            copy(&item.path(), &to.join(item.file_name()))?;
        }
        return Ok(());
    }
    if let Some(dir) = to.parent() {
        std::fs::create_dir_all(dir).map_err(err)?;
    }
    std::fs::copy(from, to).map(drop).map_err(err)
}

/// `hoist bundle <dir>`.
pub fn bundle(args: &[String]) -> Result<ExitCode, String> {
    let [dir] = args else {
        return Err("give the folder to make".into());
    };
    let dir = Path::new(dir);
    if dir.exists() {
        return Err(format!("{}: exists already", dir.display()));
    }
    let compiler = Compiler::from_repository(&consoles::ALL)?;
    let exe = std::env::current_exe().map_err(|e| format!("finding hoist: {e}"))?;
    copy(&exe, &dir.join("bin/hoist"))?;
    for path in &compiler.runtimes {
        copy(path, &dir.join("lib/runtimes").join(file_name(path)))?;
    }
    copy(&compiler.module, &dir.join("lib/module"))?;

    let rust = compiler.rustc.ancestors().nth(2);
    copy(
        rust.ok_or("rustc is in no toolchain")?,
        &dir.join("lib/rust"),
    )?;
    eprintln!("wrote {}", dir.display());
    Ok(ExitCode::SUCCESS)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modules_are_compiled_as_the_runtimes() {
        let config = include_str!("../../../../.cargo/config.toml");
        let flags: Vec<&str> = config
            .lines()
            .filter_map(|l| l.trim().strip_prefix("\"-C\", \"")?.strip_suffix("\","))
            .collect();
        assert!(!flags.is_empty() && flags.iter().all(|f| FLAGS.contains(f)));
    }

    #[test]
    fn cargo_says_where_the_libraries_are() {
        let messages = r#"{"reason":"compiler-artifact","filenames":["/t/release/deps/libnaga-1.rlib"]}
{"reason":"compiler-artifact","filenames":["/t/wasm32-wasip1-threads/release/libhoist_gb-2.rlib","/t/wasm32-wasip1-threads/release/libhoist_gb-2.rmeta"]}
{"reason":"build-finished","success":true}
"#;
        assert_eq!(
            libraries(messages),
            Ok(vec![PathBuf::from(
                "/t/wasm32-wasip1-threads/release/libhoist_gb-2.rlib"
            )])
        );
    }
}
