---
title: Repository layout
description: How the crates are grouped, and what adding a console and making a release take.
sidebar:
  order: 2
---

Crates are grouped by role. `runtime/` is what ships inside every module,
`build/` is the `hoist` tool, and `common/` is used by both. Build crates
may use runtime crates, never the other way round.

| Path | Role |
| --- | --- |
| `crates/common/util` | Small utilities in place of external crates: SHA-1, CRC-32, JSON and base64 |
| `crates/common/core` | What modules, runtimes and builds share: `GameCore` and `Runtime` (what every console's runtime implements), code locations, and the misses files |
| `crates/common/ir` | The shared IR: ops, exits, register descriptions |
| `crates/common/interp` | Generic IR interpreter: the fallback in every module, and the reference compiled code is tested against |
| `crates/common/test-roms` | What tests and examples share: finding the test ROMs, a parallel runner, button presses, and writing pictures and sound |
| `crates/common/isa/{sm83,6502,65816,mips,r3000,vr4300,rsp,z80,68000,arm7tdmi}` | CPUs described in IR; `mips` is what the three MIPS ones share |
| `crates/runtime/consoles/{gb,nes,snes,ps1,n64,sms,genesis,gba}` | Each console's hardware runtime |
| `crates/runtime/sound` | Sound parts several consoles' runtimes use: band-limited output, and Sega's PSG |
| `crates/runtime/module` | The game module: one game and its runtime behind the `hoist_*` exports. Its `diff` example [compares compiled code with the interpreter](../guides/tests.md#comparing-compiled-code-with-the-interpreter) |
| `crates/build/discovery` | Generic code discovery, and the RAM code play found |
| `crates/build/codegen` | Generic code generator: IR to Rust, laid out as region functions |
| `crates/build/toolchain` | The build pipeline: the `Console` trait each console implements, and build planning |
| `crates/build/shaders` | Shader translation for runtimes' build scripts: their WGSL, checked, and as GLSL ES 3.00 for WebGL2 |
| `crates/build/disc` | The [disc format](../reference/disc-format.md): packing discs, reading them back, and disc maps |
| `crates/build/consoles/{gb,nes,snes,ps1,n64,sms,genesis,gba}` | Each console's part of the build: discovery, code generation and its `Console` |
| `crates/build/compiled-tests` | Tests that compiled code does what the interpreter does, on the free test ROMs and made up games, and that a module `hoist build` makes for each console plays the same in Node |
| `crates/build/cli` | The `hoist` command: games' libraries and the labels format, compiling modules, and the list of supported consoles |
| `web/` | [The player](../guides/playing.md), a test host served by `hoist serve` (development only) |
| `scripts/` | Fetching the [test ROMs](../guides/tests.md), and packing them |
| `.cargo/config.toml` | How modules are compiled (SIMD, and a shared memory of up to 512 MiB), and a rule that new crate versions wait 7 days |
| `Dockerfile` | An image with `hoist` and all it needs [to build games](../guides/docker.md) |
| `.github/workflows/` | The tests, [releases](#making-a-release), and publishing this site, on GitHub |
| `docs/` | This documentation site (Astro and Starlight), and in `docs/decisions/` the [decisions](https://github.com/8bitattic-com/hoist/tree/main/docs/decisions) behind hoist |

## Adding a console

A console has a short id, such as `gba`, which names its crates and features.

1. Describe its CPU in IR under `crates/common/isa/`, unless one there will do.
   The interpreter and the compiled code both come from that.
2. Write its runtime in `crates/runtime/consoles/<id>`: a `GameCore`, which is
   the console behind the [module interface](../reference/module-interface.md),
   and the `Runtime` that starts it.
3. Write its part of the build in `crates/build/consoles/<id>`: a `Console`,
   which recognises its ROMs, finds their code and generates the Rust.
4. Keep the pages of RAM its interpreter ran code from, and compile them. A
   console isn't done until [code in RAM](./how-it-works.md#code-in-ram) has been
   checked, code that rewrites itself included.
5. List it in `crates/build/cli/src/consoles.rs`, and add it as a feature of
   `crates/runtime/module` and `crates/build/compiled-tests`. New crates go in
   the workspace's `Cargo.toml`.
6. Add its test ROMs to `scripts/pack-test-roms.sh`, `scripts/fetch-test-roms.sh`
   and `crates/build/compiled-tests/build/roms.rs`, and a job to
   `.github/workflows/tests.yml`.
7. Add its buttons to `web/js/input.js`, if they have new names, its dumps'
   extensions to `.gitignore`, and its page under
   [Compatibility](../compatibility/index.md).

## Making a release

Set `version` in `Cargo.toml`, build once so that `Cargo.lock` has it, and commit
both. Then tag that commit with the version, such as `v0.2.0`, and push the tag.
`.github/workflows/release.yml` checks that the two agree, runs the tests, and
publishes the [Docker image](../guides/docker.md) for x86-64 and ARM64, as that
version, and as `latest` unless a later version is tagged.
