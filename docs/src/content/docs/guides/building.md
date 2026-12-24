---
title: Building a game
description: Compile a ROM or disc into a WebAssembly game module.
sidebar:
  order: 1
---

Needs Rust 1.100 or newer with the threaded WASM target
(`rustup target add wasm32-wasip1-threads`), which stable Rust ships with
a standard library built for threads. `.cargo/config.toml` holds crate
versions back until they are 7 days old, and builds modules with WASM's
SIMD instructions and a shared memory of up to 512 MiB.

```sh
cargo run --release -p hoist-cli -- build game.gbc
```

A game's files are beside its ROM, with the ROM's name:

| File | |
| --- | --- |
| `game.gbc` | The ROM |
| `game.labels`, `game.pages` | The game's library: what is known of its code (see [labels](../reference/labels.md)). A new game has none |
| `game.wasm` | The module the build writes |

The build compiles the code the library has, and what it finds from there,
into the module in a minute or two. `hoist learn` adds what play found to the
library (see [misses](./playing.md#misses)); a build only reads it. A library
goes with one exact ROM, and with another's it is an error. Rename the files
together: a ROM without its library builds as a new game. Colour games run as
on a Game Boy Color, the rest as on a Game Boy.

`--optimise` makes a faster module (Crash Bandicoot by 11%, Super Mario 64 by
5%) and takes over twice as long to compile: for a finished library. Two
options change where a build writes:

- `-o` is the module's own path.
- `--work` is a folder for the build's own files, such as the Rust it
  generates, made if need be and kept. Give each game its own: builds in one
  folder take turns. Without it they go in a temporary folder, deleted after
  the build. Builds without it, or in different folders, run at the same time.

`hoist add --labels <file> <rom>` merges a hoist-labels file (such as a
converted disassembly) into the game's library, and `hoist info` identifies a
ROM; `hoist` with no arguments lists the commands.

## From another program

With `--json`, `build` and `learn` print one JSON object on standard output,
and everything else on standard error:

```json
{"ok":true,"hoist":"0.1.0","console":"gb","title":"Tetris (World)","sha1":"74591c…","module":"Tetris (World).wasm","bytes":956229,"instructions":6693,"optimised":false}
```

| From | Field | |
| --- | --- | --- |
| Both | `ok` | Whether the command did its work. If not, `error` says why, and only `hoist` is there besides |
| Both | `hoist` | The version of hoist. Modules give it too, in `hoist_info` |
| Both | `console`, `title`, `sha1` | The game |
| `build` | `module`, `bytes` | The module's path and size |
| `build` | `instructions` | How many of the game's instructions are compiled: 0 for one that runs wholly on the interpreter |
| `build` | `optimised` | Whether it was built with `--optimise` |
| `learn` | `changed` | Whether the library has anything new, so that a build would make another module |
| `learn` | `new_labels`, `new_pages`, `new_instructions` | How much is new; the instructions are ones in RAM |
| `learn` | `pages_left_out` | Pages of RAM code the library had no room for |
| `learn` | `used`, `deleted` | The misses files now in the library, and whether they were deleted |
| `learn` | `refused` | The files that were damaged or not possible for the game, each with its `file` and `error` |
| `learn` | `others` | How many files were another game's or no misses file |

The exit code is 0, 1 when `learn` refused a file (the others are still
learned from), or 2 when `ok` is false. A command that is stopped, as for want
of memory, prints no JSON.

## Without Rust

`hoist bundle <dir>` makes a folder with `bin/hoist` and all it needs to build
games: the consoles' runtimes, compiled, and the Rust toolchain. It runs on
Linux on the same kind of processor, from any path, and needs no network.

The repository's `Dockerfile` makes an image with one, for x86-64 or ARM64:

```sh
docker build -t hoist .
docker run --rm --user "$(id -u):$(id -g)" -v "$PWD:/roms" hoist build game.gbc
```

Another image can take the bundle and run it itself, such as a function on AWS
Lambda:

```dockerfile
FROM public.ecr.aws/lambda/nodejs:24
COPY --from=hoist /opt/hoist /opt/hoist
```

It needs glibc 2.34 or newer, libgcc and zlib, and writes only beside the ROM
and in the temporary folder (`TMPDIR`, or `/tmp`). A large PlayStation game
(Metal Gear Solid) takes three minutes on 6 processors and 7 GB of memory;
most games need far less.

## PlayStation

A PlayStation game is built from its disc's cue sheet, with the console's
BIOS: one of the disc's region, such as SCPH-1001 (America) or SCPH-7502
(Europe):

```sh
cargo run --release -p hoist-cli -- build --bios SCPH1001.BIN game.cue
```

The module embeds the BIOS but not the disc.

A game on several discs is built into one module from an `.m3u` playlist, a
text file you make that names each disc's cue sheet, in order:

```text
game (Disc 1).cue
game (Disc 2).cue
```

```sh
cargo run --release -p hoist-cli -- build --bios SCPH-7502.BIN game.m3u
```

The game's files have the playlist's name, so this one's module is
`game.wasm`. In the test host, *Disc* changes discs while the
game runs.

## Nintendo 64

A Nintendo 64 game is built from its ROM in any byte order (`.z64`,
`.v64` or `.n64`):

```sh
cargo run --release -p hoist-cli -- build game.z64
```

The module holds the ROM in the console's own order. A new game's first module
runs wholly on the interpreter, several times slower than the console, as a
game's code can only be found once it is in memory. Play it a while, then
[learn from the misses](./playing.md#misses) and build again.
