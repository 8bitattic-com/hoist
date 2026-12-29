# 7. Require shared memory

Status: Accepted, 2026-12-22

## Context

One thread couldn't always draw the Nintendo 64 at full speed, and the PlayStation
2, which we want to reach, needs far more. Threads in WASM need shared memory, and
a module built for it doesn't start without it.

## Decision

Modules are built for `wasm32-wasip1-threads` alone, and hosts must supply shared
memory. A console asks `hoist_core::jobs` to run jobs and never knows how many
threads there are. The host chooses the number.

## Alternatives

- **A second module without threads:** twice the builds, and a module can be 55 MB.
- **Nightly Rust with a rebuilt standard library:** not needed. Stable Rust has
  this target.

## Consequences

- Ocarina of Time's file select went from 54 to 123 frames a second on 4 threads.
- Browsers need to be Chrome or Edge 92, Firefox 79, Safari 15.2 or newer, and the
  page has to be cross-origin isolated by two headers. Opening the player from
  disk no longer works, hence `hoist serve`.
- A game must do the same on any number of threads, so jobs write only what is
  theirs.
- Memory's maximum is fixed when it is made: 512 MiB, as some devices refuse more.

## Revisit if

A host we need can't be cross-origin isolated.
