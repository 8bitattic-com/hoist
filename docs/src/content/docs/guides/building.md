---
title: Building a game
description: Compile a ROM or disc into a WebAssembly game module.
sidebar:
  order: 1
---

Needs Rust 1.100 or newer with the WASM target
(`rustup target add wasm32-unknown-unknown`). `.cargo/config.toml` holds
crate versions back until they are 7 days old.

```sh
cargo run --release -p hoist-cli -- build -o out/game.wasm game.gbc
```

`build` finds the game in the library by hash, or adds it, named from the
file name. It compiles the game's code into one `.wasm` in a minute or two,
learning from every `.json` in `recordings/<console>/<library id>/` (see
[recordings](./playing.md#recordings-and-misses)). Colour games run
as on a Game Boy Color, the rest as on a Game Boy.

Replaying recordings is most of a build's time, about as long as the play
took. A build keeps what each replay found in `target/hoist-replays/`, and
replays only recordings that are new or changed, or every one when `hoist`
itself has changed (its interpreter is what replays them).

`hoist add --labels <file>` merges a hoist-labels file (such as a converted
disassembly) into the library, and `hoist info` identifies a ROM; `hoist`
with no arguments lists the commands.

## PlayStation

A PlayStation game is built from its disc's cue sheet, with the console's
BIOS: one of the disc's region, such as SCPH-1001 (America) or SCPH-7502
(Europe):

```sh
cargo run --release -p hoist-cli -- build --bios SCPH1001.BIN -o out/game.wasm game.cue
```

The module embeds the BIOS but not the disc.

A game on several discs is built into one module from every disc's cue
sheet, in order, or from an `.m3u` playlist that lists them:

```sh
cargo run --release -p hoist-cli -- build --bios SCPH-7502.BIN -o out/game.wasm "game (Disc 1).cue" "game (Disc 2).cue"
```

The build boots each disc, and its library entry is named without the
`(Disc 1)` tag. In the test host, *Disc* changes discs while the game runs.
