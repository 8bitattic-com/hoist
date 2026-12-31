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
cargo run --release -p hoist-cli -- build "roms/Game (USA)"
```

These pages write the command in full; where hoist is installed, as in the
image, it is just `hoist build "roms/Game (USA)"`.
[The hoist command](../reference/command.md) lists every command and option.

## A game's folder

A build takes one game, by the folder it is in:

```text
Game (USA)/
  Game (USA).gbc    its ROM
  bios/             the console's BIOS, if it needs one
  misses/           what players' games found
  library/          what is known of the game
  publish/          what the build makes
```

Only the ROM and BIOS need be there: the build makes `library` and `publish`. Each
of the four can be elsewhere, with [an option](../reference/command.md#options).

| Folder | |
| --- | --- |
| `misses` | [Misses](./playing.md#misses), [recordings of disc reads](./playing.md#disc-reads) and [labels files](../reference/labels.md#labels), from any number of players, in any folders. The build tells what each file is, and which game's, from what is in it |
| `library` | The game's [library](../reference/labels.md), which every build adds the misses to. Back it up |
| `publish` | All that a player needs, and nothing else: `Game (USA).wasm`, and `Game (USA).disc1` and so on for a game on discs |

What is in `publish` is replaced only once the whole build has worked.

Builds on one computer take turns with a library. On a network drive, build a
game from one computer at a time: of two builds at once, one can lose what the
other learned.

A library goes with one exact ROM, and with another's it is an error. Its files
have the ROM's name, so rename them together. Earlier versions of hoist kept a
library beside its ROM: a build that finds one there stops, and says which files
to move.

If a folder has several ROMs, give one's path in place of the folder's.

## Build, play, build again

The build compiles the code the library has, and what it finds from there.
What it missed runs on the module's interpreter: slower, never wrong. So a game
gets faster in rounds:

1. Build it.
2. [Play it](./playing.md), and download the [misses](./playing.md#misses), the
   code that ran on the interpreter, into the `misses` folder.
3. Build it again.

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

## The BIOS

PlayStation and Game Boy Advance games need their console's BIOS, which the module
embeds. Put it in the game's `bios` folder, or keep those of every game together
and give the folder:

```sh
cargo run --release -p hoist-cli -- build --bios roms/psx/bios "roms/psx/Game (Europe)"
```

From a folder, the build takes the newest BIOS of the game's region, such as
SCPH-5501 for America or SCPH-7502 for Europe, and says which. The library notes
it, and later builds take the same one while it is there, as some of what is
learned is of the BIOS's own code. To pick another, give its file: a library from an
earlier version of hoist doesn't say which it was learned with, so do that for its
first build.

## PlayStation

A PlayStation game is built from its disc's cue sheet and the files that names.

A new game's first module has its boot program compiled, read from the disc.
Most of the console's kernel, and code the game loads later, are compiled once
[learned from play](./playing.md#misses).

A game on several discs is built into one module. Cue sheets in one folder named
`Game (Disc 1).cue`, `Game (Disc 2).cue` and so on are the discs of `Game`. With
any other names, add an `.m3u` playlist, a text file that names each disc's cue
sheet, in order:

```text
first.cue
second.cue
```

The game's files then have the playlist's name.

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

### Packed discs

The build also stores a game's discs in hoist's own
[format](../reference/disc-format.md), which a player loads a piece at a time:
`publish` has `Game.disc1`, `Game.disc2` and so on beside the module. It takes
about 6 seconds a disc on eight CPUs, and makes discs about half their size:
between a quarter and four fifths, as CD audio compresses least. Discs that haven't
changed since they were published aren't packed again.

Every chunk is unpacked and compared with the disc as it is made. Builds need the
dump, though, and hoist doesn't make it again from a packed disc: keep it.

## Nintendo 64

A Nintendo 64 game is built from its ROM in any byte order (`.z64`,
`.v64` or `.n64`). A new game's first module runs wholly on the interpreter, several times slower
than the console, as a game's code can only be found once it is in memory. Play
it a while, then build it again with the [misses](./playing.md#misses).
