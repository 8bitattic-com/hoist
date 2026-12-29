# 18. Compile a game as many small crates

Status: Accepted, 2026-12-27

## Context

A game's code was one crate. Rust does the first half of a crate's work on one CPU
and keeps all of it in memory, so Pokemon Emerald took 15.3 GiB. We wanted any game
to build within 10 minutes and 8 GB.

## Decision

A game's code is split into crates of about 1 MiB of Rust, compiled side by side,
one to a CPU, and linked at the end. Its ROM is a crate of its own.

## Alternatives

- **One crate, on a computer with more memory:** larger games would need more
  still.
- **Turn off one of the compiler's passes (`no-vectorize-slp`):** saved another 10 to
  50% of the time, but Metal Gear Solid on the PlayStation ran 6% slower.

## Consequences

- With this, and without the needless brackets that made rustc slow, on 5 CPUs:

| | Before | After |
| --- | --- | --- |
| Pokemon Emerald | 268 s, 15.3 GiB | 110 s, 1.3 GiB |
| Ocarina of Time | 174 s, 6.5 GiB | 59 s, 1.1 GiB |
| Crash Bandicoot | 64 s, 2.4 GiB | 25 s, 1.1 GiB |

- 14 games over eight consoles looked, sounded and ran as before.
- `--optimise` still brings the whole game together to link it. Emerald takes 326 s
  and 9.6 GiB that way, over the goal, to run 3% faster.

## Revisit if

Rust compiles one crate's first half on many CPUs, in much less memory.
