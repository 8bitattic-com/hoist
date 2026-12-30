---
title: Building a game
description: Compile a ROM or disc into a WebAssembly game module.
sidebar:
  order: 1
---

hoist runs on Linux. From its repository it needs Rust 1.100 or newer with the
threaded WASM target:

```sh
rustup target add wasm32-wasip1-threads
```

To build without Rust, use the [Docker image](./docker.md). Then, from the
repository's folder:

```sh
cargo run --release -p hoist-cli -- build game.gbc
```

These pages write the command in full; where hoist is installed, as in the
image, it is just `hoist build game.gbc`. [The hoist command](../reference/command.md)
lists every command and option.

A game's files are beside its ROM, with the ROM's name:

| File | |
| --- | --- |
| `game.gbc` | The ROM |
| `game.labels`, `game.pages` | The game's [library](../reference/labels.md): what is known of its code. A new game has none |
| `game.wasm` | The module the build writes |

A library goes with one exact ROM, and with another's it is an error. Rename
the files together: a ROM without its library builds as a new game.

## Build, play, learn

The build compiles the code the library has, and what it finds from there.
What it missed runs on the module's interpreter: slower, never wrong. So a game
gets faster in rounds:

1. Build it.
2. [Play it](./playing.md), and download the [misses](./playing.md#misses): the
   code that ran on the interpreter.
3. `hoist learn` adds them to the library.
4. Build it again.

Most cartridge games are fast from the first build. A
[PlayStation](#playstation) or [Nintendo 64](#nintendo-64) game is slow until
it has been round once, as nearly all its code runs from RAM.

On five CPUs, a build takes from a few seconds for a small game to two minutes
for the largest, Pokemon Emerald. It uses every CPU it may, and 1 to 3 GB of
memory.

`--optimise` makes a faster module, and takes about three times as long and up
to 10 GB of memory: for a finished library. How much it gains depends on the
game: Crash Bandicoot runs 11% faster, Super Mario 64 5%, Metal Gear Solid 2%,
and Super Mario Bros. 3 no faster.

## PlayStation

A PlayStation game is built from its disc's cue sheet, with the console's
BIOS: one of the disc's region, such as SCPH-1001 (America) or SCPH-7502
(Europe):

```sh
cargo run --release -p hoist-cli -- build --bios SCPH1001.BIN game.cue
```

The module embeds the BIOS but not the disc, which the player opens
separately.

A new game's first module has its boot program compiled, read from the disc.
Most of the console's kernel, and code the game loads later, are compiled once
[learned from play](./playing.md#misses).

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
`game.wasm`.

### Copy-protected games

Many European games from late 1998 on have a copy protection, LibCrypt, which
a `.bin` file doesn't hold. The game checks it as it runs, and crashes or stops
without it. Such a disc needs its `.sbi` file too, beside its cue sheet with
the same name, and `hoist build` stops with an error when it isn't there:

```text
game (Disc 1).cue
game (Disc 1).bin
game (Disc 1).sbi
```

Each disc has its own, which the module embeds.
[redump.org](http://redump.org/) has one on the page of each protected disc.
`hoist info` says whether a game needs one.

SLES-02402 (Mánager de Liga) and SLES-03189 (102 Dalmatians) were sold both
with the protection and without, so for these two a missing `.sbi` isn't an
error.

### Packing discs

`hoist pack` stores a game's discs in hoist's own [format](../reference/disc-format.md),
which a player can load a piece at a time:

```sh
cargo run --release -p hoist-cli -- pack game.m3u
```

It writes `game.index`, and `game.disc1`, `game.disc2` and so on, beside the cue
sheet or playlist, or in a folder given with `-o`. It needs no BIOS, takes about
6 seconds a disc on eight CPUs, and makes discs about half their size: between
a quarter and four fifths, as CD audio compresses least. The module doesn't
change: open it in the [player](./playing.md) with these files in place of the
`.bin` files.

Every chunk is unpacked and compared with the disc as it is made. `hoist unpack
game.index` writes the `.bin` files back exactly, but not the cue sheets or
`.sbi` files, which builds need: keep those.

## Nintendo 64

A Nintendo 64 game is built from its ROM in any byte order (`.z64`,
`.v64` or `.n64`):

```sh
cargo run --release -p hoist-cli -- build game.z64
```

A new game's first module runs wholly on the interpreter, several times slower
than the console, as a game's code can only be found once it is in memory. Play
it a while, then [learn from the misses](./playing.md#misses) and build again.

## Game Boy Advance

A Game Boy Advance game is built from its ROM with the console's BIOS, which
the module embeds:

```sh
cargo run --release -p hoist-cli -- build --bios gba_bios.bin game.gba
```
