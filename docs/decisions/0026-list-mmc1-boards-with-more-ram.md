# 26. List the few MMC1 games with more than 8 KiB of RAM

Status: Accepted, 2026-12-31

## Context

Most NES boards with the MMC1 (mapper 1) have 8 KiB of save RAM. SOROM and SZROM
have 16 KiB and SXROM 32, in banks. An iNES header doesn't say which board it
is. With 8 KiB, those games write all their banks over each other.

## Decision

The size is a NES 2.0 header's. Without one, 13 dumps are listed with theirs, by
the CRC-32 of the ROM, and every other MMC1 game gets 8 KiB.

## Alternatives

- **The most for every game, as for the MMC5
  ([19](0019-64-kib-for-every-mmc5-game.md)):** the MMC5 has a register for the
  RAM's bank, but the MMC1 has none. These boards pick it with spare bits of the
  register that switches patterns, each board with different ones. On most other
  boards those bits switch patterns or ROM, so a game would lose its RAM whenever
  it changed them.
- **Telling by the banks a game picks:** the bits don't say which board it is,
  for the same reason, and a save's size has to be known before play.

## Consequences

- A dump that isn't listed, such as a translation or a hack of a listed game,
  gets 8 KiB unless it has a NES 2.0 header.
- The list is of what a dump doesn't say, which may be looked up by game.

## Revisit if

Another board needs a list too: a NES 2.0 header made from the ROM's hash would
then do for all of them.
