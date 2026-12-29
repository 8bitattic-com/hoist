# 19. Give every MMC5 game 64 KiB of RAM

Status: Accepted, 2026-12-29

## Context

NES boards with the MMC5 (mapper 5) came with different amounts of RAM on the
cartridge, some of it kept by a battery. The chip can bank up to 64 KiB. A ROM's
header often leaves the amount out, or has it wrong.

## Decision

Every MMC5 game gets 64 KiB, whatever its header says. If it has a battery, all
of it is the save.

## Alternatives

- **The header's size:** a game given too little RAM loses its saves, or breaks.
- **A list of games and their sizes:** nothing in hoist is specific to one game,
  and it would need every game to be known.

## Consequences

- A battery save is 64 KiB, more than any board kept. Another size later would
  mean converting the saves players have.
- A game that reads a bank its board lacks finds RAM there, not open bus.

## Revisit if

A game needs its board's real size to run.
