# 3. Carry the interpreter in every module

Status: Accepted, 2026-12-19

## Context

A build can't always find all of a game's code. A compiled module that reached
code it didn't have stopped the game.

## Decision

Every module carries the console's interpreter. Code the build missed runs on it,
an instruction at a time, until compiled code can take over again. The module
reports what it interpreted, for the next build to compile.

## Alternatives

- **Compile the missing code in the browser:** needs the whole Rust toolchain
  there.
- **Leave the interpreter out to save space:** it was 4% of Super Mario Bros.'s
  module, 19 KB compressed, and is a smaller share of a larger game's.

## Consequences

- Missing code makes a game slower, never wrong.
- Compiled code must match the interpreter exactly, cycles included, as a game
  moves between them at any instruction. `hoist-compiled-tests` checks it.
- Each CPU is described once, in the IR, and both come from that.

## Revisit if

We can prove a build found all of a game's code.
