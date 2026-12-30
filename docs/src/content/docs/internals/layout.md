---
title: Repository layout
description: How the crates are grouped, and what adding a console takes.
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
| `crates/common/isa/{sm83,6502,65816,mips,r3000,vr4300,rsp,z80,68000,arm7tdmi}` | CPUs described in IR; `mips` is what the three MIPS ones share |
| `crates/runtime/consoles/{gb,nes,snes,ps1,n64,sms,genesis,gba}` | Each console's hardware runtime |
| `crates/runtime/sound` | Sound parts several consoles' runtimes use: band-limited output, and Sega's PSG |
| `crates/runtime/module` | The game module: one game and its runtime behind the `hoist_*` exports. Its `diff` example [compares compiled code with the interpreter](../guides/tests.md#comparing-compiled-code-with-the-interpreter) |
| `crates/build/discovery` | Generic code discovery, and the RAM code play found |
| `crates/build/codegen` | Generic code generator: IR to Rust, laid out as region functions |
| `crates/build/toolchain` | The build pipeline: the `Console` trait each console implements, and build planning |
| `crates/build/shaders` | Shader translation for runtimes' build scripts: their WGSL, checked, and as GLSL ES 3.00 for WebGL2 |
| `crates/build/disc` | The [disc format](../reference/disc-format.md): packing discs, and reading them back |
| `crates/build/consoles/{gb,nes,snes,ps1,n64,sms,genesis,gba}` | Each console's part of the build: discovery, code generation and its `Console` |
| `crates/build/compiled-tests` | Tests that compiled code does what the interpreter does, on the free test ROMs |
| `crates/build/cli` | The `hoist` command: games' libraries and the labels format, compiling modules, and the list of supported consoles |
| `web/` | Test host page, served by `hoist serve` (development only) |
| `scripts/` | Test ROM download |
| `.cargo/config.toml` | How modules are compiled (SIMD, and a shared memory of up to 512 MiB), and a rule that new crate versions wait 7 days |
| `Dockerfile` | An image with `hoist` and all it needs [to build games](../guides/docker.md). `.github/workflows/release.yml` tests hoist and publishes it when a version is tagged |
| `docs/` | This documentation site (Astro and Starlight) |

## Adding a console

Add its CPU under `common/isa/` (unless one is already there), a runtime crate
and a build crate under `consoles/`, list it in
`crates/build/cli/src/consoles.rs`, and add its runtime as a
`crates/runtime/module` feature.
