---
title: Libraries and misses
description: What a game's library holds, and the formats of its files and of misses files.
sidebar:
  order: 2
---

A game's library is what hoist knows of it: up to three files in its `library`
[folder](../guides/building.md#a-games-folder), with the ROM's name. For
`game.gbc`:

| File | |
| --- | --- |
| `game.labels` | Which ROM it is, and where its code is |
| `game.pages` | The code it ran from RAM, which no address can stand for. It holds the game's own bytes, so don't share it |
| `game.discmap` | For a game on discs, what it read after what: its [disc map](./disc-format.md#the-disc-map) |

`hoist build` adds to them from what is in the game's `misses` folder, then
compiles from them. A new game has none. Back them up: they are the only record of
what play found once the misses are gone.

A game is known by the SHA-1 of its own bytes, which `hoist info` prints: a NES
dump's 16-byte header and a Super NES copier's 512-byte header are left out, a
Nintendo 64 ROM is put in the console's byte order first, and a PlayStation
game's is of all its discs' sectors. So a dump matches whichever header or byte
order it has.

## Labels

One text format, `hoist-labels`, serves every console. Labels hold only where
code is, never names.

```text
# hoist-labels 1
# platform gb
title Pokemon - Yellow Version - Special Pikachu Edition (USA, Europe) (CGB+SGB Enhanced)
game sha1=cc7d03262ebfaf2f06772c1a480c7d9d5f4a38e1 size=1048576
note Title: POKEMON YELLOW
code 01:4bbf
code 1f:44ce from=play
```

| Line | |
| --- | --- |
| `# hoist-labels 1` | The format, first in the file. Other lines that start with `#` are comments, except the next |
| `# platform <id>` | The console: `gb`, `nes`, `snes`, `ps1`, `n64`, `sms` (the Game Gear too), `genesis` or `gba` |
| `title <text>` | The game's name: its ROM's, when the library was made |
| `game sha1=<hex> size=<bytes>` | Which exact ROM |
| `bios sha1=<hex>` | The BIOS it was last learned with, on consoles that need one |
| `note <text>` | Something from the ROM's header, for people |
| `code <space>:<address>` | Where an instruction starts. `from=play` marks one learned from misses; the rest come from a disassembly, converted into this format |

A location's space and address are in hex:

| Console | Space | Address |
| --- | --- | --- |
| Game Boy, Master System, Game Gear | 16 KiB bank of the ROM | CPU address |
| NES | 8 KiB bank of the ROM, whatever the board switches | CPU address |
| Super NES | CPU mode the code runs in: bit 0 for an 8-bit accumulator, bit 1 for 8-bit index registers, bit 2 for emulation mode (the same bytes decode differently by mode) | Includes the bank: `03:808000` |
| PlayStation | `00` for the BIOS | CPU address |
| Mega Drive | 512 KiB bank of the ROM | CPU address |
| Game Boy Advance | `00` for the BIOS and the ROM | CPU address, plus 1 for Thumb code, in RAM too |
| Any | `ffff` for RAM | CPU address: `ffff:8003e018` |

To merge a labels file into a library, put it in the game's `misses` folder. It has
to end in `.labels`, and have a `game` line. It is never deleted.

Code in RAM is kept in `game.pages`, not in new labels. PlayStation and
Nintendo 64 labels from earlier versions have some, which are still used where
a page has the code. All of a Nintendo 64 game's code runs from RAM, so its
labels file says little more than which ROM it is.

## Misses files

A misses file is what one or more plays of a game ran that its module had not
compiled. A module gives one with [`hoist_misses`](./module-interface.md), and
the [player](../guides/playing.md#misses) downloads the same. `game.pages` is
in this format too, with no locations.

```json
{
  "format": "hoist-misses-1",
  "console": "gb",
  "title": "Tetris (World)",
  "sha1": "74591cc9501af93873f9a5d3eb12da12c0723bbc",
  "locations": ["00:02f8", "ffff:ffb6"],
  "pages": [{ "addr": "0000ff00", "bytes": "…", "ran": ["0000ffb6"] }]
}
```

| Field | |
| --- | --- |
| `console`, `sha1` | Which game. `title` is for people |
| `locations` | Every instruction that ran on the interpreter, as in labels |
| `pages` | The pages of RAM they ran from, as they were then. The same page can be there several times, with other bytes |
| `addr` | The page's first address: 4 KiB pages on the PlayStation and Nintendo 64, 256 bytes on the others |
| `bytes` | What it held, in base64, with a few bytes after for an instruction that runs past its end |
| `ran` | Where instructions started. On the Super NES, the CPU's mode is above the 24-bit address |

On the Nintendo 64, the page at `04001000` is the RSP's instruction memory.

`hoist build` takes files that end in `.json`, of up to 64 MiB, and refuses one
that is damaged, or names code the game can't run. A library holds up to 16,384
pages, and up to 256 with different bytes at one address, enough for a game that
loads many overlays there: a build says how many it left out. Of code that rewrites itself, a library keeps 16 versions.
