---
title: How it works
description: Discovery, code generation, the module build, code in RAM and the interpreter fallback.
sidebar:
  order: 1
---

1. **Discovery** finds the game's instructions from its entry points, the
   labels in its [library](../reference/labels.md) and the pages of RAM code
   there. It follows jumps and tracked ROM banks, and reads jump tables. (The
   NES build doesn't track banks: it follows code only into banks the board
   keeps fixed, and learns the rest from play.) The build never runs the game.
2. **Code generation** turns each instruction into Rust through a shared IR,
   as region functions. Each CPU is described once in that IR, and the
   interpreter is built from the same description.
3. **Compiling**: that Rust is compiled as many small crates, one on each CPU
   at a time, so that a large game is quick and takes little memory.
   `hoist-module` links them and the console's runtime, itself compiled
   beforehand, into one `.wasm`. A small dispatcher calls
   regions and takes interrupts. The hardware catches up only when code
   touches I/O or a hardware event is due, so timing matches the interpreter
   exactly.
4. **Fallback**: code the build missed runs through the interpreter the
   module carries, one instruction at a time, until compiled code can take
   over again. The game keeps playing with exact timing.
5. **Learning**: the module reports each instruction it interpreted, with the
   RAM it ran from. `hoist learn` adds these misses to the library, and the next
   build [compiles them](../guides/building.md#build-play-learn).

Every optimisation is a generic pass; no game's code is treated specially. Games
are only looked up for what a dump doesn't say, such as which save memory a
Nintendo 64 cartridge has.

The [decisions](https://github.com/8bitattic-com/hoist/tree/main/docs/decisions)
in the repository say why it is this way, and what was turned down.

## Code in RAM

An address in ROM always holds the same code. One in RAM doesn't: games copy
code there, load it from a disc, and replace it. So for code in RAM the library
keeps the bytes themselves. When a module interprets an instruction in RAM, it
keeps a copy of the page it is on, and another if other code turns up there
later.

The build compiles each copy as a version of its own. Before a version runs, the
module checks that RAM holds the words it was compiled from, and trusts that
until something writes to one of them. Code that has changed since runs on the
interpreter, and is reported like any other miss.

| Consoles | Pages | Compiled as |
| --- | --- | --- |
| Game Boy, NES, Super NES, Master System, Game Gear, Mega Drive | 256 bytes | Routines, as little of their code is in RAM: a routine copied to high RAM, say |
| Game Boy Advance | 256 bytes | Blocks of instructions, each entered only at its start |
| PlayStation, Nintendo 64 | 4 KiB | Whole pages, as nearly all their code is in RAM |

The first module of a PlayStation game also has its boot program, which the
build reads from the disc. A Nintendo 64 game's has nothing compiled. Both are
slow until the first round of learning.

The Super NES's and Mega Drive's sound processors run their programs from RAM too.
Those always run on the interpreter, which is fast enough for them.

Nintendo 64 games also move code about, relocating it as a linker would. The
build compiles that code to run at any address: see
[its page](../compatibility/nintendo-64.md#compiled-code).
