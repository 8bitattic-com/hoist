# 9. Keep a game and its runtime in one module

Status: Accepted, 2026-12-22

## Context

A module holds the game's compiled code, its ROM and the console's runtime. So a
fix to a runtime reaches a game only when the game is built again.

## Decision

Keep them in one `.wasm`, and rebuild games when hoist changes.

## Alternatives

- **A runtime module for each console, and game modules that import from it:** a
  runtime fix would need no rebuild. But the speed comes from the compiled game,
  so games are rebuilt anyway for better code. It would add a second interface, between
  generated code and runtimes, to keep stable, and calls across modules can't be
  inlined.

## Consequences

- A module is one self-contained file (a disc's data aside), and generated code
  can use anything in the runtime.
- Changing the runtime means rebuilding every game that should have the change.
  `hoist_info` gives the version of hoist that built a module, to tell which.

## Revisit if

Rebuilding every game becomes too slow or costly, or people build modules
themselves and would have to redo them for each release.
