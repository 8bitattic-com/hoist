//! Compiling a generated program into its module.
//!
//! Rust compiles a crate's front half on one CPU and keeps all of it in
//! memory, so a large game as one crate is slow and takes many gigabytes.
//! Its code is compiled as many small crates instead ([`PART`]), one on each
//! CPU at a time, and the module links them.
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

use crate::{at, consoles};
use hoist_toolchain::{Console, Files, Generated};
use hoist_util::json;
use std::collections::BTreeSet;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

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
    pub rom: Vec<u8>,
}

/// Bytes of Rust in each crate a program's code is compiled as, or one
/// file, if larger. How long a program takes hardly depends on it; how much
/// memory does.
const PART: u64 = 1 << 20;

/// One of the crates a program's code is compiled as.
struct Part<'a> {
    name: String,
    /// The files it has ([`Files::modules`]) and what comes before them.
    prelude: &'a str,
    modules: &'a [(PathBuf, String)],
    bytes: u64,
}

/// `files` as crates of about `size` bytes: files next to each other, which
/// have the same prelude.
fn parts(files: &[Files], size: u64) -> Result<Vec<Part<'_>>, String> {
    let mut parts = Vec::new();
    for f in files {
        let mut left = f.modules.as_slice();
        while !left.is_empty() {
            let (mut n, mut bytes) = (0, 0);
            for (path, _) in left {
                let file = std::fs::metadata(path).map_err(at(path))?.len();
                if n > 0 && bytes + file > size {
                    break;
                }
                n += 1;
                bytes += file;
            }
            let (modules, rest) = left.split_at(n);
            parts.push(Part {
                name: format!("hoist_part_{}", parts.len()),
                prelude: &f.prelude,
                modules,
                bytes,
            });
            left = rest;
        }
    }
    Ok(parts)
}

impl Part<'_> {
    /// The crate's `lib.rs`.
    fn source(&self) -> String {
        let files = Files {
            prelude: String::new(),
            modules: self.modules.to_vec(),
        };
        format!(
            "#![allow(warnings)]\nuse hoist_rom::ROM;\npub mod code {{\n{}{}}}\n",
            self.prelude,
            files.declarations("pub ")
        )
    }
}

/// `root`, a program's `root.rs`, with `files` from the crates `parts`
/// instead of its own modules.
fn linked(root: &str, files: &[Files], parts: &[Part]) -> String {
    let mut root = root.to_string();
    let mut parts = parts.iter();
    for f in files.iter().filter(|f| !f.modules.is_empty()) {
        let mut uses = String::new();
        let mut n = 0;
        while n < f.modules.len() {
            let Some(p) = parts.next() else { break };
            for (_, module) in p.modules {
                uses += &format!("use {}::code::{module};\n", p.name);
            }
            n += p.modules.len();
        }
        root = root.replacen(&f.declarations(""), &uses, 1);
    }
    root
}

/// Run `f` on each of `0..n`, on as many threads as there are CPUs, until
/// one fails.
fn on_each_cpu(n: usize, f: impl Fn(usize) -> Result<(), String> + Sync) -> Result<(), String> {
    let cpus = std::thread::available_parallelism().map_or(1, |n| n.get());
    let next = AtomicUsize::new(0);
    let failed = Mutex::new(None);
    std::thread::scope(|s| {
        for _ in 0..cpus.min(n) {
            s.spawn(|| {
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    if i >= n {
                        break;
                    }
                    if let Err(e) = f(i) {
                        next.store(n, Ordering::Relaxed);
                        *failed.lock().unwrap() = Some(e);
                    }
                }
            });
        }
    });
    failed.into_inner().unwrap().map_or(Ok(()), Err)
}

fn write(path: &Path, bytes: &[u8]) -> Result<(), String> {
    std::fs::write(path, bytes).map_err(at(path))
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
            // Cargo takes these instead of `.cargo/config.toml`'s flags, not
            // as well, so the runtimes would lose their SIMD.
            .env_remove("RUSTFLAGS")
            .env_remove("CARGO_ENCODED_RUSTFLAGS")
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

    /// `rustc` for the crate `name`, in the Rust of a build in the folder
    /// `work`. The result doesn't depend on where any of the folders are.
    fn rustc(&self, name: &str, kind: &str, work: &Path) -> Command {
        let mut command = Command::new(&self.rustc);
        command
            .args(["--crate-name", name, "--edition", "2024"])
            .args(["--crate-type", kind, "--target", TARGET])
            .args(FLAGS.iter().flat_map(|f| ["-C", f]));
        // Panic messages name source files.
        for (folder, name) in [(work, "game"), (&self.module, "module")] {
            let mut map = folder.as_os_str().to_owned();
            map.push(format!("={name}"));
            command.arg("--remap-path-prefix").arg(map);
        }
        command
    }

    /// Compile `game`, with the program generated in `generated`, into the
    /// module `out`, in the build's own folder, `work`.
    /// With `optimise`, its code, the runtime's and the standard library's
    /// are optimised together.
    pub fn compile(
        &self,
        console: &dyn Console,
        game: Game,
        generated: (&Path, &Generated),
        work: &Path,
        out: &Path,
        optimise: bool,
    ) -> Result<(), String> {
        let dir = &work.join("hoist-game");
        if dir.exists() {
            std::fs::remove_dir_all(dir).map_err(at(dir))?;
        }
        std::fs::create_dir_all(dir).map_err(at(dir))?;
        let library = |name: &str| dir.join(format!("lib{name}.rlib"));

        // The ROM, once: its own crate, as the code reads it too.
        let rom = dir.join("rom.bin");
        write(&rom, &game.rom)?;
        let source = format!(
            "#![no_std]\npub static ROM: [u8; {}] = *include_bytes!({rom:?});\n",
            game.rom.len()
        );
        drop(game.rom);
        write(&dir.join("rom.rs"), source.as_bytes())?;
        let mut command = self.rustc("hoist_rom", "rlib", work);
        command.arg("-o").arg(library("hoist_rom"));
        run(command.arg(dir.join("rom.rs")))?;

        let mut externs: Vec<OsString> = Vec::new();
        for name in ["hoist_core", &format!("hoist_{}", console.id())] {
            externs.push("--extern".into());
            externs.push(joined(name, "=", self.runtime(name)?));
        }
        externs.push("--extern".into());
        externs.push(joined("hoist_rom", "=", &library("hoist_rom")));
        let folders: BTreeSet<&Path> = self.runtimes.iter().filter_map(|p| p.parent()).collect();
        for folder in folders {
            externs.push("-L".into());
            externs.push(joined("dependency", "=", folder));
        }

        let (generated, program) = generated;
        let parts = parts(&program.files, PART)?;
        // The largest first, so that none is left running alone at the end.
        let mut order: Vec<&Part> = parts.iter().collect();
        order.sort_by_key(|p| std::cmp::Reverse(p.bytes));
        on_each_cpu(order.len(), |i| {
            let p = order[i];
            let source = dir.join(format!("{}.rs", p.name));
            write(&source, p.source().as_bytes())?;
            let mut command = self.rustc(&p.name, "rlib", work);
            // Each is one CPU's work.
            command.args(["-C", "codegen-units=1"]);
            // Their LLVM bitcode is only of use to what optimises it all.
            let bitcode = if optimise {
                "linker-plugin-lto"
            } else {
                "embed-bitcode=no"
            };
            command.args(["-C", bitcode]);
            command.args(&externs).arg("-o").arg(library(&p.name));
            run(command.arg(source))
        })?;

        let root = generated.join("root.rs");
        let root = std::fs::read_to_string(&root).map_err(at(&root))?;
        write(
            &dir.join("game.rs"),
            linked(&root, &program.files, &parts).as_bytes(),
        )?;
        write(&dir.join("rom.rs"), b"&hoist_rom::ROM")?;
        write(&dir.join("title.txt"), game.title.as_bytes())?;
        write(&dir.join("sha1.txt"), game.sha1.as_bytes())?;
        let mut command = self.rustc("hoist_module", "cdylib", work);
        command
            .arg("--cfg")
            .arg(format!("feature={:?}", console.id()))
            .args(&externs)
            // Where the parts are.
            .arg("-L")
            .arg(joined("dependency", "=", dir));
        for p in &parts {
            command
                .arg("--extern")
                .arg(joined(&p.name, "=", &library(&p.name)));
        }
        if optimise {
            command.args(["-C", "lto=fat"]);
        }
        // Where it includes the game from.
        command.env("OUT_DIR", dir).arg("-o").arg(out);
        run(command.arg(self.module.join("lib.rs")))
    }
}

/// Run a `rustc` command.
fn run(command: &mut Command) -> Result<(), String> {
    let status = command
        .status()
        .map_err(|e| format!("running {}: {e}", command.get_program().display()))?;
    if !status.success() {
        return Err("compiling the module failed".into());
    }
    Ok(())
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
    let mut found = Vec::new();
    for item in std::fs::read_dir(dir).map_err(at(dir))? {
        let path = item.map_err(at(dir))?.path();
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
    use hoist_toolchain::Program;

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
    fn code_is_compiled_as_small_crates() {
        let dir = std::env::temp_dir().join(format!("hoist-parts-{}", std::process::id()));
        let mut program = Program::create(&dir).unwrap();
        let sizes = [("a", 40), ("b", 50), ("c", 30), ("big", 200), ("d", 10)];
        for (name, size) in sizes {
            std::fs::write(dir.join(format!("{name}.rs")), " ".repeat(size)).unwrap();
        }
        let names =
            |names: &[&str]| -> Vec<String> { names.iter().map(|n| n.to_string()).collect() };
        // As the Nintendo 64's: a second group in a module, and an empty one.
        let mut root = program.declare("use x::Ctx;\n", names(&["a", "b", "c", "big"]));
        root += "fn run() {}\nmod rsp {\n";
        root += &program.declare("use x::RspCtx as Ctx;\n", names(&["d"]));
        root += "}\nmod moved {\n";
        root += &program.declare("use x::Block;\n", names(&[]));
        root += "}\n";

        let files = &program.stats.files;
        let parts = parts(files, 100).unwrap();
        let split: Vec<(&str, Vec<&str>)> = parts
            .iter()
            .map(|p| {
                (
                    p.name.as_str(),
                    p.modules.iter().map(|m| m.1.as_str()).collect(),
                )
            })
            .collect();
        assert_eq!(
            split,
            [
                ("hoist_part_0", vec!["a", "b"]),
                ("hoist_part_1", vec!["c"]),
                ("hoist_part_2", vec!["big"]),
                ("hoist_part_3", vec!["d"]),
            ]
        );
        let source = parts[3].source();
        assert!(source.contains("use x::RspCtx as Ctx;\n"), "{source}");
        assert!(source.contains("pub mod d;\n"), "{source}");
        assert_eq!(
            linked(&root, files, &parts),
            "use x::Ctx;\nuse hoist_part_0::code::a;\nuse hoist_part_0::code::b;\n\
             use hoist_part_1::code::c;\nuse hoist_part_2::code::big;\n\n\
             fn run() {}\nmod rsp {\nuse x::RspCtx as Ctx;\nuse hoist_part_3::code::d;\n\n\
             }\nmod moved {\nuse x::Block;\n\n}\n"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_failure_stops_the_rest() {
        let ran = AtomicUsize::new(0);
        let run = |i| {
            ran.fetch_add(1, Ordering::Relaxed);
            if i == 0 {
                Err("no".to_string())
            } else {
                Ok(())
            }
        };
        assert_eq!(on_each_cpu(1, run), Err("no".into()));
        assert_eq!(on_each_cpu(0, run), Ok(()));
        assert_eq!(ran.load(Ordering::Relaxed), 1);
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
