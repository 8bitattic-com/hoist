---
title: Libraries and labels
description: What a game's library holds, and the hoist-labels format.
sidebar:
  order: 1
---

A game's library is two files beside its ROM, with the ROM's name. For
`game.gbc`, `game.labels` is in one format for every console: which ROM it is,
its title, notes from its header, and every location known to hold code.
`game.pages` has the pages of RAM code ran from, in the misses files' format.
It holds the game's own code, so don't share it.

The SHA-1 names the exact ROM; it leaves out a NES dump's 16-byte header and
a Super NES copier's 512-byte header, so a dump matches whichever header it
carries. Labels hold only where code is, never names.

```text
# hoist-labels 1
# platform gb
title Pokemon - Yellow Version - Special Pikachu Edition (USA, Europe) (CGB+SGB Enhanced)
game sha1=cc7d03262ebfaf2f06772c1a480c7d9d5f4a38e1 size=1048576
note Title: POKEMON YELLOW
code 01:4bbf
code 1f:44ce from=play
```

## Locations

A location is `<space>:<address>` in hex.

| Console | Space | Address |
| --- | --- | --- |
| Game Boy, NES | ROM bank | CPU address |
| Super NES | CPU mode the code runs in: bit 0 for an 8-bit accumulator, bit 1 for 8-bit index registers, bit 2 for emulation mode (the same bytes decode differently by mode) | Includes the bank: `03:808000` |
| PlayStation | `0` for the BIOS, `ffff` for RAM | The CPU's: `ffff:8003e018` |

`from=play` marks what `hoist learn` learned from play; the rest come from a
disassembly, converted into this format once.
