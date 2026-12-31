---
title: Overview
description: Which consoles hoist supports, and how far each has got.
sidebar:
  order: 0
---

<div class="names-table">

| Console | CPU | State | Games complete |
| --- | --- | --- | --- |
| [Game Boy Color](./game-boy-color.md) | SM83 | Also runs Game Boy games; all common cartridges, including the tilt sensor | [0 of 8](./games/game-boy-color.md) |
| [NES](./nes.md) | 6502 | The common boards (NROM, UxROM, CNROM, AxROM, GxROM and MMC1 to MMC5), FME-7, VRC2, VRC4, VRC6, Namco 163 and a few more | [0 of 5](./games/nes.md) |
| [Super NES](./super-nes.md) | 65816, SPC700 | LoROM and HiROM cartridges without coprocessors | [0 of 2](./games/super-nes.md) |
| [PlayStation](./playstation.md) | R3000 | Full-motion video, CD and XA audio, games on several discs, LibCrypt; needs the console's BIOS | [0 of 8](./games/playstation.md) |
| [Nintendo 64](./nintendo-64.md) | VR4300, RSP | Runs games' own graphics and audio microcode, and draws in software; every kind of cartridge save, and Controller Paks | [0 of 4](./games/nintendo-64.md) |
| [Master System and Game Gear](./master-system.md) | Z80 | Sega and Codemasters cartridges; no FM sound | [0 of 4](./games/master-system.md) |
| [Mega Drive / Genesis](./mega-drive.md) | 68000, Z80 | Common cartridges, EEPROM saves and the J-Cart; the sound program is interpreted | [0 of 5](./games/mega-drive.md) |
| [Game Boy Advance](./game-boy-advance.md) | ARM7TDMI | Every kind of save memory and the clock; needs the console's BIOS | [0 of 3](./games/game-boy-advance.md) |

</div>

Compiled code is checked against the interpreter, which every module falls back
to for code the build missed: the two must run a game alike, frame for frame.
[How it works](../internals/how-it-works.md) explains both. The build compiles
code in RAM on every console, once
[play has found it](../guides/playing.md#misses).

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

Closing the gaps the consoles' pages list, and playing games through to the end.
