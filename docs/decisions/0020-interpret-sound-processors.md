# 20. Interpret the sound processors

Status: Accepted, 2026-12-29

## Context

The Super NES has a second CPU for its sound, the SPC700, and the Mega Drive a
Z80. Their programs are code in RAM, which the main CPU puts there.
[Decision 10](0010-compile-ram-code-on-every-console.md) has every console
compile its code in RAM, and doesn't say whether it means these too.

## Decision

It doesn't. The SPC700 and the Mega Drive's Z80 run on the interpreter, and
modules don't report what they ran. The Nintendo 64's RSP is compiled: its games
can't run at full speed otherwise.

## Alternatives

- **Compile them too:** interpreting the Z80 is 34 to 46% of a Mega Drive
  module's time in the two games measured. But a frame takes about 2 ms of the
  16.7 it has (under 0.8 on the Super NES), and it is a big job: each needs its
  own discovery, misses, checks of its RAM and compiled code that keeps in step
  with the main CPU.

## Consequences

- Learning from play doesn't speed up a game's sound program.
- A new console's second CPU is interpreted if it only plays sound and there is
  time to spare. Otherwise decision 10 holds for it.

## Revisit if

A module has to run on something much slower, or a game's sound program takes too
much of a frame.
