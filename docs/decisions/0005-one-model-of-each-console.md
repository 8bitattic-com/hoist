# 5. No choice of console model

Status: Accepted, 2026-12-19. Extended to the Nintendo 64, 2026-12-21. How a NES
game's region is known is in [25](0025-nes-region-from-the-files-name.md)

## Context

Some consoles came in versions that run the same game differently. `hoist build`
had a `--model` option, which could run a colour Game Boy game in grey.

## Decision

The game decides, and there is no option. Colour games run on a Game Boy Color
and the rest on a Game Boy. Every Nintendo 64 game gets the Expansion Pak's
8 MiB. PAL or NTSC comes from the game's region.

## Alternatives

- **`--model`:** the automatic choice was right for almost every game, and each
  option is another combination to test.
- **4 MiB for Nintendo 64 games that don't ask for more:** no game has needed it.

## Consequences

- One ROM makes one kind of module.
- The Game Boy's runtime still has both models inside, as its games and test
  suites need both.

## Revisit if

A Nintendo 64 game goes wrong with 8 MiB. Give that game 4 MiB from what
identifies it, still with no option.
