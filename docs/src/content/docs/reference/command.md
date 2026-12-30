---
title: The hoist command
description: Every command and option, exit codes, and JSON output for other programs.
sidebar:
  order: 1
---

From the repository, `hoist` is `cargo run --release -p hoist-cli --`. With no
arguments it lists what is here.

| Command | |
| --- | --- |
| `hoist build <rom>` | [Build](../guides/building.md) a game's module from its ROM and [library](./labels.md) |
| `hoist learn <rom> <misses folder>` | Merge the game's [misses files](../guides/playing.md#misses) into its library |
| `hoist add --labels <file> <rom>` | Merge a [labels file](./labels.md#labels), such as a converted disassembly, into its library |
| `hoist info <rom>` | Identify a ROM: its console, SHA-1 and header, and anything wrong with it |
| `hoist pack <game.cue>` | [Pack a game's discs](../guides/building.md#packing-discs), from a cue sheet or an `.m3u` playlist |
| `hoist unpack <game.index>` | Write a packed game's `.bin` files back. It never writes over a file |
| `hoist map <game.index> <recordings folder>` | Merge [recordings of disc reads](../guides/playing.md#disc-reads) into a packed game's disc map |
| `hoist serve <folder>` | Serve the [player](../guides/playing.md), which is the repository's `web/` |
| `hoist bundle <folder>` | Make a folder with hoist and all it needs to build games, which runs without Rust, on Linux on the same kind of processor. Only from the repository. The [Docker image](../guides/docker.md) holds one |
| `hoist --version` | The version, which each module carries too |

## Options

| Option | Commands | |
| --- | --- | --- |
| `--bios <file>` | `build`, `learn`, `add`, `info` | The console's BIOS, which all four need for a PlayStation or Game Boy Advance game |
| `-o <file>` | `build` | The module's path, in place of `game.wasm` beside the ROM |
| `-o <folder>` | `pack`, `unpack` | Where to write, made if need be, in place of beside the game |
| `--optimise` | `build` | Make a [faster module](../guides/building.md#build-play-learn), more slowly |
| `--work <folder>` | `build` | For the build's own files, such as the Rust it generates, made if need be and kept. Give each game its own: builds in one folder take turns. Without it they go in a temporary folder, deleted after the build |
| `--delete` | `learn`, `map` | Delete the files that were used, once what they held is saved. Refused files and other games' are never deleted |
| `--json` | `build`, `learn`, `pack`, `map` | Print the result [for another program](#output-for-programs) |
| `--port <n>` | `serve` | The port, in place of 8064 |
| `--games <folder>` | `serve` | List [a folder of games](../guides/playing.md#a-folder-of-games) in the player |
| `--delay <ms>`, `--speed <Mbit/s>` | `serve` | Load discs as a slower connection would. Only with `--games` |

## Exit codes

| Code | |
| --- | --- |
| 0 | It worked |
| 1 | `learn` or `map` refused a file (the others are still used), or `info` doesn't know the ROM or found something wrong with it |
| 2 | An error: the command didn't do its work |

## Output for programs

`info` prints on standard output, and so do `learn` and `map` the files they used,
one to a line. Everything else goes to standard error.

With `--json`, standard output is one JSON object instead. A build's, here with
line breaks added:

```json
{
  "ok": true,
  "hoist": "0.1.0",
  "console": "gb",
  "title": "Tetris (World)",
  "sha1": "74591cc9501af93873f9a5d3eb12da12c0723bbc",
  "module": "Tetris (World).wasm",
  "bytes": 957880,
  "instructions": 6693,
  "optimised": false
}
```

| From | Field | |
| --- | --- | --- |
| All | `ok` | Whether the command did its work. If not, `error` says why, and only `hoist` is there besides |
| All | `hoist` | The version of hoist. Modules give it too, in `hoist_info` |
| All | `console`, `sha1` | The game |
| `build`, `learn` | `title` | The game's name |
| `build` | `module`, `bytes` | The module's path and size |
| `build` | `instructions` | How many of the game's instructions are compiled: 0 for one that runs wholly on the interpreter |
| `build` | `optimised` | Whether it was built with `--optimise` |
| `learn`, `map` | `changed` | Whether there was anything new. After `learn`, a build would then make another module |
| `learn`, `map` | `used`, `deleted` | The files used, and whether they were deleted |
| `learn`, `map` | `refused` | The files that were damaged or not possible for the game, each with its `file` and `error` |
| `learn`, `map` | `others` | How many files were another game's or of another kind |
| `learn` | `new_labels`, `new_pages`, `new_instructions` | How much is new; the instructions are ones in RAM |
| `learn` | `pages_left_out` | Pages of RAM code the library had no room for |
| `map` | `map`, `recordings` | The map's path, and how many recordings it has in all |
| `pack` | `files` | The files written, each with its path in `file` and its size in `bytes` |

A command that is stopped, as for want of memory, prints no JSON.
