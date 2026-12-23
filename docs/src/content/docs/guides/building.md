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
mkdir game
cargo run --release -p hoist-cli -- build --library game --work game-build -o game.wasm game.gbc
```

Every folder is yours to name; nothing has a default:

- `--library` is the game's own folder, which holds what is known of its
  code: `code.labels` and `code.pages` (see
  [labels](../reference/labels.md)). It is empty for a new game, and a build
  only reads it. Files of another ROM in it are an error.
- `--work` is for the build's own files, and is made if need be. Keep it to
  build the game faster next time, and give each game its own: builds in one
  folder take turns, and in different ones run at the same time.
- `-o` is the module to write.

The build compiles the code the library folder has, and what it finds from
there, into one `.wasm` in a minute or two. `hoist learn` adds what play
found (see [misses](./playing.md#misses)). Colour games run as on a Game Boy
Color, the rest as on a Game Boy.

`hoist add --library <dir> --labels <file> <rom>` merges a hoist-labels file
(such as a converted disassembly) into a library folder, and `hoist info`
identifies a ROM; `hoist` with no arguments lists the commands.

## PlayStation

A PlayStation game is built from its disc's cue sheet, with the console's
BIOS: one of the disc's region, such as SCPH-1001 (America) or SCPH-7502
(Europe):

```sh
cargo run --release -p hoist-cli -- build --library game --work game-build --bios SCPH1001.BIN -o game.wasm game.cue
```

The module embeds the BIOS but not the disc.

A game on several discs is built into one module from every disc's cue
sheet, in order, or from an `.m3u` playlist that lists them:

```sh
cargo run --release -p hoist-cli -- build --library game --work game-build --bios SCPH-7502.BIN -o game.wasm "game (Disc 1).cue" "game (Disc 2).cue"
```

The build boots each disc, and the game is named without the
`(Disc 1)` tag. In the test host, *Disc* changes discs while the game runs.

## Nintendo 64

A Nintendo 64 game is built from its ROM in any byte order (`.z64`,
`.v64` or `.n64`):

```sh
cargo run --release -p hoist-cli -- build --library game --work game-build -o game.wasm game.z64
```

The module holds the ROM in the console's own order. The build boots the
game for 600 frames on the interpreter to find the code it runs, which
takes most of a minute.
