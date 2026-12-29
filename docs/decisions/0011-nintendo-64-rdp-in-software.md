# 11. Keep the Nintendo 64's RDP in software

Status: Accepted, 2026-12-22

## Context

The module interface has three GPU levels: 0, the module makes the picture; 1,
vertex and fragment shaders; 2, compute shaders too, which need WebGPU. The
Nintendo 64's video output (the VI) runs at level 1. The next step was its RDP at
level 2.

The RDP draws into the memory the CPU reads, so each full sync, of which there are
one or two a frame, would wait for the GPU. We measured that round trip (upload,
compute, read back) in Chrome on Windows: about 3 ms, median.

## Decision

The RDP stays in software, on threads. Level 2 is meant for the PlayStation 2's
GS, should hoist get there.

## Alternatives

- **The RDP at level 2:** break-even at best. Ocarina of Time took about 7.5 ms a
  frame in all, and the RDP was only part of it.
- **Wait only when the game reads what the RDP drew:** could pay off, but depends
  on how often games do, which we haven't measured. Ocarina of Time reads its depth
  buffer and copies its picture.

## Consequences

- The picture is the same on every machine, whatever its GPU.
- Games ran at 180 to 400 frames a second on the desktop PC we measured, so there
  was room to spare.
- The GS suits level 2 better: it has memory of its own that games seldom read
  back, and draws too much for software in WASM. A browser without WebGPU would
  need a fallback.

## Revisit if

Slower devices need the speed. First count how often games read pages the RDP
drew.
