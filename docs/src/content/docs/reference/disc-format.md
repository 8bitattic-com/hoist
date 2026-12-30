---
title: Disc format
description: How hoist build stores a game's discs, for writing a player that loads them.
sidebar:
  order: 4
---

`hoist build` stores a game's discs so that a player loads only the pieces the
game reads. It is one format for every console with discs, though only the
PlayStation has any so far. Dumps, such as a cue sheet and its `.bin` files, are
what it is made from.

| Where | Holds |
| --- | --- |
| The module's `hoist-index` section | What the discs are, and where each chunk is |
| `game.disc1`, `game.disc2`... | A disc's chunks, one after the other |
| The module's `hoist-discmap` section | Optional. What the game may read next, [learned from play](#the-disc-map) |

The first and last are custom sections of the WebAssembly module, which a browser
gives with `WebAssembly.Module.customSections(module, "hoist-index")`, and which
can be read without running it.

A chunk is a run of the disc's sectors, compressed separately. A player reads
the index first, then only the byte ranges of the chunks it needs, from the data
files beside the module.
`web/js/packed.js` is a reader in JavaScript, and `web/js/remote.js` loads chunks
over HTTP.

Serve the data files as they are, with no `Content-Encoding`: the index has
positions in the files as they were written. The server must answer range
requests (`Range: bytes=...`). Chunks next to each other in a file can be asked for
in one, and used as each arrives.

## The index

Numbers are little-endian.

| Bytes | |
| --- | --- |
| 13 | `hoist-disc-1` and a line feed. Another version has another number |
| 4 | The length of the JSON |
| | JSON, described next |
| 16 for each chunk | Every chunk of the first disc in order, then the second's, and so on |

The JSON:

| Field | |
| --- | --- |
| `console` | As in `hoist_info`, such as `ps1` |
| `sha1` | The game's SHA-1, as in `hoist_info`: of every disc's image, end to end |
| `files` | The data files: `name`, and `size` in bytes |
| `discs` | The game's discs, in the module's order |

Each disc:

| Field | |
| --- | --- |
| `sector_size` | Bytes in a sector |
| `sectors` | How many it has, numbered as the module asks for them |
| `chunks` | How many chunks it has |
| `files` | The dump's files, `name` and `size`, which the disc's sectors are end to end |
| `about` | What else the console says of it: a PlayStation disc's `tracks`, `gaps` and `licence`. A player doesn't need it |

Each chunk:

| Bytes | |
| --- | --- |
| 8 | Where it starts in its data file |
| 4 | Its length there |
| 2 | How many sectors it has |
| 1 | Its data file, from 0 |
| 1 | How it is stored |

A chunk's first sector is the one after the last chunk's. Chunks can be any
length, in any order in the data files, and in another disc's file: sectors that
several chunks have in common are stored once. So don't work any of these out
from the chunk size `hoist build` uses, which is 64 sectors on the PlayStation.

## How a chunk is stored

| Number | |
| --- | --- |
| 0 | Its sectors, as they are |
| 1 | Its sectors, compressed with zlib, which browsers unpack with `DecompressionStream("deflate")` |
| 2 | Its sectors without what can be worked out again, below, compressed with zlib |

A player should refuse a number it doesn't know: there may be more.

## CD sectors

Of a CD's 2,352-byte sector, up to 304 bytes follow from the rest: the sync
pattern, the sector's position, and its error codes. A chunk stored by method 2
unpacks to a byte for each of its sectors, saying what is kept of it, then what
is kept of each in turn:

| Byte | Kept | The sector |
| --- | --- | --- |
| 0 | 2,352 bytes | As it is: CD audio, or a sector none of the others gives exactly |
| 1 | 2,048 | Mode 1: its data |
| 2 | 2,052 | Mode 2, form 1: the subheader's 4 bytes, and the data |
| 3 | 2,328 | Mode 2, form 2: the subheader's 4 bytes, and the data |
| 4 | 2,328 | As 3, with zeros for its error detection code |

To make a sector again:

| Mode 1 | Mode 2 form 1 | Mode 2 form 2 | |
| --- | --- | --- | --- |
| 0–11 | 0–11 | 0–11 | Sync: a zero, ten bytes of `FF`, a zero |
| 12–14 | 12–14 | 12–14 | Position: the sector's number plus 150 as minutes, seconds and 75ths, in BCD |
| 15 | 15 | 15 | The mode, 1 or 2 |
| | 16–23 | 16–23 | The subheader, twice |
| 16–2063 | 24–2071 | 24–2347 | The data |
| 2064–2067 | 2072–2075 | 2348–2351 | Error detection code (EDC): of bytes 0–2063 in mode 1, and from 16 up to the code in mode 2 |
| 2068–2075 | | | Zeros |
| 2076–2351 | 2076–2351 | | Error correction codes (ECC), P then Q, as ECMA-130 has them. In mode 2 they are made with bytes 12–15 as zeros |

`hoist build` makes every chunk's sectors again and compares them with the dump's.

## The disc map

`hoist build` makes it from [recordings of play](../guides/playing.md#disc-reads). It
has what games read after each block of 64 sectors, so a player can load that
ahead. It is only hints: without it, or with a wrong one, a game plays the same but
may wait more. The game's [library](./labels.md) keeps it, as `game.discmap`, and
each build puts it in the module.

It is JSON:

| Field | |
| --- | --- |
| `format` | `hoist-discmap-2` |
| `console`, `sha1` | As in the index |
| `block` | Sectors to a block, 64 |
| `first` | What games read first: `[disc, block]` for each |
| `next` | `[disc, block, after]` for each block read, with `after` as `first` is |

Discs and blocks count from 0. The block after another on the disc is there as any
other is, if a game read on to it. Nothing says how often, so a recording merged
twice changes nothing.

A recording, which the [player](../guides/playing.md#disc-reads) downloads, is
JSON too:

| Field | |
| --- | --- |
| `format` | `hoist-reads-1` |
| `console`, `sha1` | The game's, as in the index |
| `runs` | `[frame, disc, first, count]` for each run of sectors the game asked for, in order |

The player adds `title`, `fps`, `frames` (how many were run) and `sectors` (how
many each disc has), which `hoist build` doesn't read. It takes files that end in
`.json`, of up to 64 MiB, and refuses one that names sectors the discs don't have.

`web/js/discmap.js` loads by it. From where the game is, it follows the map to the
blocks the fewest steps away, taking the first four after each jump, and loads up to
24 of them whenever nothing the game asked for is loading. From power-on it takes
64, which is the intro, while the console starts.
