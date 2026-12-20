![hoist: a Rust ROM recompiler for the browser](docs/hoist-og.jpg)

hoist recompiles console ROMs ahead of time into self-contained WebAssembly
game modules. The game's own code is translated to WASM and runs directly,
not inside a CPU emulator. The module carries a runtime for the console's
hardware (screen, sound, cartridge, controllers), and every module, for
every console, exposes the same `hoist_*` interface.

**ROMs, built modules and recordings never go in this repository** (they
contain or derive from the game). `.gitignore` excludes them.

## Status

- **Game Boy / Game Boy Color**: plays in colour, with dmg-acid2 and
  cgb-acid2 pixel-exact. Passes Blargg `cpu_instrs` and `instr_timing`.
  Compiled code matches the interpreter frame for frame and runs several
  times faster.
- **NES**: NROM, UxROM, MMC1 and MMC3 boards. The 6502 passes nestest's
  official opcodes cycle for cycle. Compiled code matches the interpreter
  frame for frame on most games tested.
- **Super NES**: LoROM and HiROM cartridges without coprocessors, NTSC and
  PAL. The 65816 and the SPC700 pass gilyon's instruction tests in full.
  Compiled code matches the interpreter frame for frame on the games
  tested. Code a game runs from RAM is not compiled (the interpreter runs
  it), the sound chip's interpolation table is an approximation, and
  modes 5 and 6 are drawn at half their width.
- **PlayStation** (NTSC, discs as bin/cue): runs on the console's own BIOS,
  which the module embeds. The disc stays outside the module: the host
  supplies its sectors as the game reads them. Crash Bandicoot, Spyro the
  Dragon and Rayman boot to their title screens and intros, and on Crash
  compiled code matches the interpreter frame for frame. Full-motion video
  does not play yet (Tomb Raider and Crash Team Racing stop at theirs), the SPU interpolates linearly rather
  than with the hardware's Gaussian filter, and the CPU's load delay slots
  are not modelled.
- **Next**: optimising the compiled code, then playing games through to the
  end, so that the interpreter is never needed.

## How it works

1. **Discovery** finds the game's instructions from its entry points and the
   labels in the game library, following jumps and tracked ROM banks and
   reading jump tables. Builds also replay the test host's recordings, and
   add the code they ran and the misses they name to the library. Code
   copied to RAM is compiled only if a recording ran it.
2. **Code generation** turns each instruction into Rust through a shared IR,
   as region functions, one file per ROM bank. Each CPU is described once in
   that IR, and the interpreter is built from the same description.
3. **`hoist-module`** compiles the Rust with the console's runtime into one
   `.wasm`. A small dispatcher calls regions and takes interrupts. The
   hardware catches up only when code touches I/O or a hardware event is
   due, so timing matches the interpreter exactly.
4. **Fallback**: code the build missed runs through the interpreter the
   module carries, one instruction at a time, until compiled code can take
   over again. The game keeps playing with exact timing, and the module
   reports each such instruction for the next build.

A PlayStation game runs almost all of its code from RAM, where it loads it
from the disc. The build boots the console (and replays recordings),
snapshotting RAM whenever code runs whose bytes have changed, finds the code
in each snapshot, and compiles it a 4 KiB page at a time. A page that held
different code at different times (overlays) gets a version for each.
Before a page's compiled code runs, the module checks that RAM holds the
words it was compiled from, and trusts that until a store hits one of them.
Code play reached in RAM that booting already puts there (the game's boot
program) is saved to the library as labels, so later builds find it without
the recordings. Code loaded later (overlays) can only come from replays. A
build says of each recording whether it still adds anything; one that adds
nothing can be deleted.

Every optimisation is a generic pass; nothing is specific to one game.

## Use

Needs Rust 1.100 or newer with the WASM target
(`rustup target add wasm32-unknown-unknown`). `.cargo/config.toml` holds
crate versions back until they are 7 days old.

```sh
cargo run --release -p hoist-cli -- build -o out/game.wasm game.gbc
```

`build` finds the game in the library by hash, or adds it, named from the
file name. It compiles the game's code into one `.wasm` in a minute or two,
learning from every `.json` in `recordings/<library id>/`. Colour games run
as on a Game Boy Color, the rest as on a Game Boy. `hoist add --labels
<file>` merges a hoist-labels file (such as a converted disassembly) into the
library, and `hoist info` identifies a ROM; `hoist` with no arguments lists
the commands.

A PlayStation game is built from its disc's cue sheet, with the console's
BIOS (an NTSC one, such as SCPH-1001):

```sh
cargo run --release -p hoist-cli -- build --bios SCPH1001.BIN -o out/game.wasm game.cue
```

The module embeds the BIOS but not the disc.

To play, open `web/index.html` straight from disk and open a module (for a
PlayStation game, then the disc's `.bin` files). Arrows,
X, Z, Enter and Backspace are the D-pad, A, B, Start and Select, and S, A, Q
and W are X, Y, L and R on a Super NES (triangle, square, L1 and R1 on a
PlayStation, with 1 and 2 for L2 and R2); a gamepad works too. Saves stay in the browser. Play is recorded from power-on, and
when code that was not compiled runs, or the game stops with an error, the
page lists the misses and the recording. *Download* saves them: put them in
`recordings/<library id>/` and build again.

## The game library

Each game is one file, `library/<console>/<id>/code.labels`, in one format
for every console: which ROM it is, its title, notes from its header, and
every location known to hold code. The SHA-1 names the exact ROM; it leaves
out a NES dump's 16-byte header and a Super NES copier's 512-byte header, so
a dump matches whichever header it carries. Labels hold only where code is, never names.

```text
# hoist-labels 1
# platform gb
title Pokemon - Yellow Version - Special Pikachu Edition (USA, Europe) (CGB+SGB Enhanced)
game sha1=cc7d03262ebfaf2f06772c1a480c7d9d5f4a38e1 size=1048576
note Title: POKEMON YELLOW
code 01:4bbf
code 1f:44ce from=play
```

A location is `<space>:<address>` in hex. On Game Boy and NES the space is
the ROM bank. On Super NES it is the CPU mode the code runs in (bit 0 for an
8-bit accumulator, bit 1 for 8-bit index registers, bit 2 for emulation
mode), since the same bytes decode differently by mode, and the address
includes the bank: `03:808000`. On PlayStation the space is 0 for the BIOS and `ffff` for
RAM, and the address is the CPU's: `ffff:8003e018`. `from=play` marks what builds learned from play; the rest
come from a disassembly, converted into this format once.

## Layout

Crates are grouped by role. `runtime/` is what ships inside every module,
`build/` is the `hoist` tool, and `common/` is used by both. Build crates
may use runtime crates, never the other way round.

| Path | Role |
| --- | --- |
| `crates/common/util` | Small utilities in place of external crates: SHA-1, JSON and base64 |
| `crates/common/core` | What modules, runtimes and builds share: `GameCore` and `Runtime` (what every console's runtime implements), code locations, and the recording and misses files |
| `crates/common/ir` | The shared IR: ops, exits, register descriptions |
| `crates/common/interp` | Generic IR interpreter: the fallback in every module, and the reference compiled code is tested against |
| `crates/common/isa/{sm83,6502,65816,r3000}` | CPUs described in IR |
| `crates/runtime/consoles/{gb,nes,snes,ps1}` | Each console's hardware runtime |
| `crates/runtime/module` | The game module: one game and its runtime behind the `hoist_*` exports |
| `crates/build/discovery` | Generic code discovery and play traces |
| `crates/build/codegen` | Generic code generator: IR to Rust, laid out as region functions |
| `crates/build/toolchain` | The build pipeline: the `Console` trait each console implements, and build planning |
| `crates/build/consoles/{gb,nes,snes,ps1}` | Each console's part of the build: discovery, replaying recordings, code generation and its `Console` |
| `crates/build/cli` | The `hoist` command, the game library and its labels format, and the list of supported consoles |
| `library/` | The game library. No ROM data |
| `web/` | Test host page, opened from disk (development only) |
| `scripts/` | Test ROM download |
| `docs/` | Documentation assets |

Adding a console means adding its CPU under `common/isa/` (unless one is
already there), a runtime crate and a build crate under `consoles/`, listing
it in `crates/build/cli/src/consoles.rs`, and adding its runtime as a
`crates/runtime/module` feature.

## Game module interface

Every module imports nothing and exports the same functions. All data
passes through the module's memory, so a host can be a canvas page, a Web
Worker, Node or wasmtime. A game on a disc gets the disc's sectors from the
host: `hoist_run_frame` stops part way through a frame to ask for them, and
carries on when called again.

| Export | Meaning |
| --- | --- |
| `hoist_abi_version() -> u32` | Interface version (1) |
| `hoist_info() -> ptr`, `hoist_info_len()` | JSON: console and model, title, video size and fps, audio rate and channels, controller ports and buttons, save slots, and `media`: a disc's files (names and sizes, end to end) and sector size, or null |
| `hoist_init() -> i32` | Start; 0 on success. Fill save slots first |
| `hoist_reset()` | Power-cycle, keeping saves |
| `hoist_run_frame() -> i32` | Advance one video frame; 0 on success, 1 when the game waits for disc sectors (supply them, then call again to finish the frame) |
| `hoist_media_first() -> u32`, `hoist_media_count() -> u32` | The disc sectors the game waits for: the first, and how many from there it would like |
| `hoist_media_buffer(bytes) -> ptr`, `hoist_media_supply(first)` | Fill the buffer with whole sectors from `first`, then hand them over |
| `hoist_video() -> ptr`, `hoist_video_width()`, `hoist_video_height()` | RGBA8888 pixels |
| `hoist_audio() -> ptr`, `hoist_audio_frames()` | Interleaved `f32` samples from the last frame |
| `hoist_input_buttons(port, mask)`, `hoist_input_axis(port, axis, value)` | Controller input; bit order from `hoist_info` |
| `hoist_save(slot) -> ptr`, `hoist_save_size(slot)`, `hoist_save_dirty(slot)` | Save memory; `dirty` returns 1 once per change |
| `hoist_set_time(unix_seconds)` | Wall-clock time for real-time clocks: call after filling save slots, before `hoist_init` |
| `hoist_rumble(port) -> f32` | Controller vibration over the last frame, 0 to 1 |
| `hoist_misses() -> ptr`, `hoist_misses_len()` | JSON: every instruction that was not compiled and ran through the interpreter, which builds learn from. Call `hoist_misses` first |
| `hoist_error() -> ptr`, `hoist_error_len()` | Last error text |

A call can grow the module's memory, which detaches existing JavaScript
views of it. Hosts should call first, then create views.

## Tests

```sh
scripts/fetch-test-roms.sh      # downloads free test ROMs into test-roms/<console>/
cargo test --release
```

Tests that need the test ROMs are skipped when they are missing.

To check a game's compiled code against the interpreter frame by frame, and
time both, run the `diff` example natively on the Rust a build generated in
`target/hoist-gen/<library id>/`. `HOIST_RECORDING=<recording.json>` replays a
recording. Its checksum covers every frame's picture and sound, so a runtime
change can be compared bit for bit against an earlier build.

```sh
cargo run --release -p hoist-cli -- build -o out/game.wasm game.gbc
HOIST_ROM="$PWD/game.gbc" HOIST_GEN="$PWD/target/hoist-gen/<library id>" \
    cargo run --release -p hoist-module --features gb --example diff -- 20000
```

For a PlayStation game, `HOIST_ROM` is the `embedded.bin` the build wrote into
the generated directory, and `HOIST_MEDIA` is the folder with the disc's
files. The `boot` example of `hoist-ps1-build` runs a disc (or a `PS-X EXE`)
through the interpreter alone and saves pictures of it.
