---
title: How it works
description: Discovery, code generation, the module build and interpreter fallback.
sidebar:
  order: 1
---

1. **Discovery** finds the game's instructions from its entry points and the
   labels in the game library, following jumps and tracked ROM banks and
   reading jump tables. (The NES build doesn't track banks: it follows code
   only into banks the board keeps fixed, and learns the rest from play.)
   Builds also add the misses modules report (code they ran on their
   interpreter) to the library. Code in RAM is compiled only on the
   PlayStation and the Nintendo 64, whose modules keep the pages of RAM it
   ran from; on the other consoles it runs on the interpreter.
2. **Code generation** turns each instruction into Rust through a shared IR,
   as region functions, one file per ROM bank. Each CPU is described once in
   that IR, and the interpreter is built from the same description.
3. **`hoist-module`** compiles the Rust with the console's runtime into one
   `.wasm`. A small dispatcher calls regions and takes interrupts. The
   hardware catches up only when code touches I/O or a hardware event is
   due, so timing matches the interpreter exactly.
4. **Fallback**: code the build missed runs through the interpreter the
   module carries, one instruction at a time, until compiled code can take
   over again. The game keeps playing with exact timing, and the module
   reports each such instruction for the next build.

Every optimisation is a generic pass; nothing is specific to one game.

## Code in RAM (PlayStation)

A PlayStation game runs almost all of its code from RAM, where it loads it
from the disc. The build boots the console, snapshotting RAM whenever code runs whose bytes have changed, finds the code
in each snapshot, and compiles it a 4 KiB page at a time. A page that held
different code at different times (overlays) gets a version for each. A
branch in a page's last word takes the next page's first word, its delay
slot, into the page's version.

Before a page's compiled code runs, the module checks that RAM holds the
words it was compiled from, and trusts that until a store hits one of them.

Code play reached in RAM that booting already puts there (the game's boot
program) is saved to the library as labels, so later builds find it without
the misses. Code loaded later (overlays) needs its bytes, from the pages a
module keeps of the RAM its missed code ran from. The build puts those
pages into as few snapshots as hold them, and finds the code there like
any other.
