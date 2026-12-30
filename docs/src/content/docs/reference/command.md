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
| `hoist build <game folder>` | [Build](../guides/building.md) a game: merge its misses into its library, compile its module and pack its discs |
| `hoist info <game folder>` | Identify a game: its console, SHA-1 and header, and anything wrong with it |
| `hoist serve <folder>` | Serve the [player](../guides/playing.md), which is the repository's `web/` |
| `hoist bundle <folder>` | Make a folder with hoist and all it needs to build games, which runs without Rust, on Linux on the same kind of processor. Only from the repository. The [Docker image](../guides/docker.md) holds one |
| `hoist --version` | The version, which each module carries too |

`build` and `info` take one game: its [folder](../guides/building.md#a-games-folder),
or its ROM, cue sheet or playlist when the folder has several games.

## Options

| Option | Commands | |
| --- | --- | --- |
| `--bios <file or folder>` | `build`, `info` | The console's [BIOS](../guides/building.md#the-bios), in place of the game's `bios` folder |
| `--misses <folder>` | `build` | What players' games found, in place of `misses` |
| `--library <folder>` | `build` | The [library](./labels.md), in place of `library` |
| `--out <folder>` | `build` | Where to write what players load, in place of `publish` |
| `--delete` | `build` | Delete the misses and recordings that were used, once the build has worked. Labels files, refused files and other games' are never deleted, nor are files with pages the library had no room for |
| `--optimise` | `build` | Make a [faster module](../guides/building.md#build-play-build-again), more slowly |
| `--work <folder>` | `build` | For the build's own files, such as the Rust it generates, made if need be and kept. Give each game its own: builds in one folder take turns. Without it they go in a temporary folder, deleted after the build |
| `--json` | `build` | Print the result [for another program](#output-for-programs) |
| `--port <n>` | `serve` | The port, in place of 8064 |
| `--games <folder>` | `serve` | List [a folder of games](../guides/playing.md#a-folder-of-games) in the player |
| `--delay <ms>`, `--speed <Mbit/s>` | `serve` | Load discs as a slower connection would. Only with `--games` |

## Exit codes

| Code | |
| --- | --- |
| 0 | It worked. A build does even if it refused some of the misses |
| 1 | `info` doesn't know the ROM, or found something wrong with it |
| 2 | An error: the command didn't do its work. What was published before is as it was |

## Output for programs

`info` prints on standard output. Everything else goes to standard error.

With `--json`, a build's standard output is one JSON object, here with line breaks
added:

```json
{
  "ok": true,
  "hoist": "0.1.0",
  "console": "gb",
  "title": "Tetris (World)",
  "sha1": "74591cc9501af93873f9a5d3eb12da12c0723bbc",
  "module": "Tetris (World)/publish/Tetris (World).wasm",
  "bytes": 957880,
  "instructions": 6693,
  "optimised": false,
  "files": [{ "file": "Tetris (World)/publish/Tetris (World).wasm", "bytes": 957880 }],
  "problems": [],
  "changed": true,
  "new_labels": 4,
  "new_pages": 0,
  "new_instructions": 0,
  "pages_left_out": 0,
  "new_disc_map": false,
  "used": ["Tetris (World)/misses/Tetris_World_-misses-20261230T120000.json"],
  "deleted": [],
  "refused": [],
  "others": 0
}
```

| Field | |
| --- | --- |
| `ok` | Whether the build worked. If not, `error` says why, and only `hoist` is there besides |
| `hoist` | The version of hoist. Modules give it too, in `hoist_info` |
| `console`, `sha1`, `title` | The game |
| `module`, `bytes` | The module's path and size |
| `instructions` | How many of the game's instructions are compiled: 0 for one that runs wholly on the interpreter |
| `optimised` | Whether it was built with `--optimise` |
| `files` | All that was published, the module first and then each disc |
| `problems` | What `info` would say is wrong with the ROM, such as a file shorter than its header says. The build goes on, and warns |
| `changed` | Whether the misses had anything the library hadn't |
| `new_labels`, `new_pages`, `new_instructions` | How much is new; the instructions are ones in RAM |
| `pages_left_out` | Pages of RAM code the library had no room for |
| `new_disc_map` | Whether the disc map has more |
| `used`, `deleted` | The files used, and which of them were deleted |
| `refused` | The files that were damaged or not possible for the game, each with its `file` and `error` |
| `others` | How many files were another game's or of another kind |

A command that is stopped, as for want of memory, prints no JSON.
