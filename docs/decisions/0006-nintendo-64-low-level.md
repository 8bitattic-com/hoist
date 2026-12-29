# 6. Run the Nintendo 64's real microcode

Status: Accepted, 2026-12-21

## Context

A Nintendo 64 game draws and makes sound by loading microcode into the RSP, which
sends commands to the RDP. An emulator can run that microcode, or recognise it
and do its job another way.

## Decision

Low level. The RSP's microcode is recompiled as game code is, and the RDP is
drawn as the hardware draws, checked against test ROMs.

## Alternatives

- **High level, reading games' display lists:** pictures come sooner and frames
  are cheaper. But each microcode is work of its own, custom ones (Rare's, Factor
  5's) don't run until someone does it, and it is less accurate.

## Consequences

- Any game's microcode can run, and nothing is specific to one game.
- The RSP is one more CPU in the IR, its instruction memory one more page of
  [code in RAM](0010-compile-ram-code-on-every-console.md).
- Drawing is expensive: the RDP is the largest part of a frame. It led to
  [threads](0007-require-shared-memory.md).

## Revisit if

Games stay too slow on the devices we care about once the RDP is as fast as we
can make it.
