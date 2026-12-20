---
title: Overview
description: Which consoles hoist supports, and how far each has got.
sidebar:
  order: 0
---

<div class="names-table">

| Console | CPU | State |
| --- | --- | --- |
| [Game Boy Color](./game-boy-color.md) | SM83 | Also runs Game Boy games; all common cartridges, including the tilt sensor; compiled code matches the interpreter |
| [NES](./nes.md) | 6502 | NROM, UxROM, MMC1 and MMC3; compiled code matches the interpreter on most games tested |
| [Super NES](./super-nes.md) | 65816, SPC700 | LoROM and HiROM without coprocessors; code run from RAM is interpreted |
| [PlayStation](./playstation.md) | R3000 | Boots games to their title screens and intros; no full-motion video yet |

</div>

"Matches the interpreter" means the compiled module and the interpreter run
the same game frame for frame. The interpreter is built from the same CPU
description, and is what a module falls back to for code the build missed.

## Next

Optimising the compiled code, then playing games through to the end, so
that the interpreter is never needed.
