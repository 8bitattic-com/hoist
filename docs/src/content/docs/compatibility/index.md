---
title: Overview
description: Which consoles hoist supports, and how far each has got.
sidebar:
  order: 0
---

<div class="names-table">

| Console | CPU | State | Games complete |
| --- | --- | --- | --- |
| [Game Boy Color](./game-boy-color.md) | SM83 | Also runs Game Boy games; all common cartridges, including the tilt sensor; compiled code matches the interpreter | [0 of 8](./games/game-boy-color.md) |
| [NES](./nes.md) | 6502 | NROM, UxROM, MMC1 and MMC3; compiled code matches the interpreter on most games tested | [0 of 5](./games/nes.md) |
| [Super NES](./super-nes.md) | 65816, SPC700 | LoROM and HiROM without coprocessors; code run from RAM is interpreted | [0 of 2](./games/super-nes.md) |
| [PlayStation](./playstation.md) | R3000 | Plays games with full-motion video and CD and XA audio; compiled code matches the interpreter | [0 of 7](./games/playstation.md) |
| [Nintendo 64](./nintendo-64.md) | VR4300, RSP | Runs games' graphics and audio microcode, compiled, and draws in software; compiled code matches the interpreter | [0 of 1](./games/nintendo-64.md) |

</div>

"Matches the interpreter" means the compiled module and the interpreter run
the same game frame for frame. The interpreter is built from the same CPU
description, and is what a module falls back to for code the build missed.

## Games

"Games complete" counts the games tried that were played to the end. Each
console's page under Games lists them, with the date each was last
checked:

| | State | Meaning |
| --- | --- | --- |
| ✅ | Complete | Played to the end, or through every mode for a game without one, with nothing wrong |
| ▶️ | Playable | Nothing wrong so far, but not played to the end |
| ⚠️ | Issues | Plays, but with problems |
| ⛔ | Not playable | Doesn't get as far as play |
| ❓ | Not judged | Not played enough to say |

## Next

Optimising the compiled code, then playing games through to the end, so
that the interpreter is never needed.
