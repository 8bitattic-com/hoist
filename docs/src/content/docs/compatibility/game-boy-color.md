---
title: Game Boy Color
description: Game Boy Color support, which also runs Game Boy games, and its gaps.
sidebar:
  order: 1
---

Runs Game Boy Color games, and original Game Boy games too. Colour games
run as on a Game Boy Color, the rest as on a Game Boy; there is no choice
of model. There is no boot ROM: a game starts at its entry point with the
registers the boot ROM would leave.

The library holds seven colour games: Link's Awakening DX, Metal Gear
Solid, Oracle of Ages, Pokémon Crystal, Pokémon Pinball, Pokémon Yellow and
Super Mario Bros. Deluxe. Its one Game Boy game is Tetris. Metal Gear Solid
and Tetris have no disassembly labels, so their compiled code comes from
discovery alone.

## Cartridges

| Mapper | State |
| --- | --- |
| ROM only | Supported |
| MBC1 | Supported, except multicart wiring (MBC1M) |
| MBC2 | Supported, with its built-in RAM |
| MBC3 | Supported, with the real-time clock |
| MBC5 | Supported, with rumble |
| MBC30 | Not supported: ROM bank capped at 7 bits, RAM banks 4–7 ignored |
| MMM01, MBC6, MBC7, HuC1, HuC3, TAMA5, Pocket Camera | Run as MBC5, so their extra hardware is missing |

Battery-backed RAM is save slot 0. The MBC3 clock is save slot 1, counts
emulated time, and catches up from the host's clock between sessions.

Gaps, and which games they affect:

- **MBC7**: no accelerometer or EEPROM. Kirby Tilt 'n' Tumble and Command
  Master are unplayable.
- **HuC3**: no clock, infrared or speaker, and saves are not marked as
  battery-backed, so a host may not keep them (Robopon).
- **MMM01** multicarts and **MBC1M** collections (such as Mortal Kombat I &
  II) map the wrong banks.
- **MBC30**: the Japanese Pokémon Crystal can't use its 64 KiB of save RAM.
- **MBC6** (Net de Get), **TAMA5** (Tamagotchi 3) and the **Pocket Camera**
  sensor don't work.
- ROM+RAM cartridges (types 0x08 and 0x09) never enable their RAM. No
  licensed game is known to use them.
- ROMs with unknown cartridge types, or ROM size codes 0x52–0x54, are
  rejected.
- The clock's save is hoist's own 24-byte layout, not the footer other
  emulators use.

## CPU

Every documented SM83 instruction runs, with per-instruction cycle counts,
interrupt priority, the delay after `EI`, and Game Boy Color double speed.
Undefined opcodes stop the game with an error rather than locking up.

Gaps:

- **Timing is per instruction, not per memory access.** Hardware catches up
  after each instruction, so an I/O access inside a long instruction sees
  the hardware a few cycles early. Cycle-timed raster code can be slightly
  off.
- **The HALT bug** (HALT with interrupts disabled and one pending runs the
  next byte twice) is not modelled. Only test ROMs depend on it.
- **STOP doesn't stop.** It switches speed when a switch is prepared, and
  otherwise acts as a NOP: no low-power wait for a button press. The pause
  after a speed switch is also missing.
- Interrupt dispatch is atomic, so the quirk where writing IE during the
  push cancels the interrupt is missing. Waking from HALT is 4 cycles
  quicker than on hardware.

## Video

Supported: background, window (including its line counter), 10 sprites per
line with the right priority on each model, 8×16 sprites, STAT interrupts
with their blocking behaviour, Game Boy Color attributes, VRAM banking,
palettes, HDMA and general DMA, and OAM DMA.

Drawing takes as long as on hardware: 172 dots plus the fine scroll and
the stalls for the window and each sprite, so H-blank starts later on busy
lines. Lines are drawn in runs. When a game changes scroll, palettes, LCDC
or the window during a line, the line is first drawn up to the pixel the
hardware has reached, so the change takes effect part way along it. Scroll
and the tile map and tile data bits take effect from the next tile
fetched. The window starts when drawing reaches WX − 7, as on hardware.

Also modelled: LY reading 0 for most of line 153 (so an `LYC=0` interrupt
comes then), the mode 2 interrupt as V-blank starts, the Game Boy's STAT
write bug (Road Rash and Zerd no Densetsu rely on it), and a blank first
frame after the screen is switched on.

Colours are shown as the screens showed them. Game Boy Color colours are
corrected for its screen, which mixed and darkened them (the correction
Gambatte and higan use), and Game Boy games are in four shades of green.

Gaps:

- **Mid-line changes land a few pixels off.** The CPU's register writes are
  timed per instruction, not per access, so a change takes effect within a
  few pixels of where hardware shows it. Turning the window off and on
  again within a line, and WX quirks such as WX = 6, aren't modelled.
- **No VRAM, OAM or palette lockout** while the screen is drawing, so writes
  hardware would drop take effect.
- **DMA is instant.** OAM DMA has no transfer time or bus conflicts, and
  HDMA and general DMA don't stall the CPU. An HDMA started with the screen
  off copies only its first block until the screen is on. `HDMA5` reads
  `0xFF` after a cancelled transfer, not the remaining length.

## Audio

All four channels, with sweep, envelopes, length counters, panning, master
volume and power-off. The frame sequencer follows `DIV`, so resetting `DIV`
clocks it. Writing an envelope register while its channel plays changes
the volume as on hardware ("zombie mode"). Also modelled: extra length
clocks, the sweep's negate-mode quirk, the wave channel's sample buffer and
wave RAM access while it plays, noise shifts 14 and 15, the Game Boy's
length counters surviving power-off, and `PCM12` and `PCM34`. Output is
48 kHz stereo, band-limited so high tones don't alias.

Gaps:

- The sound hardware steps 4 cycles at a time, and the CPU's accesses land
  at instruction boundaries, so effects that depend on the exact cycle
  differ. Most of SameSuite's sound tests check exactly this.
- The Game Boy's wave RAM quirks are missing: reads and writes while the
  channel plays always miss (hardware reaches the RAM in a 2-cycle
  window), and retriggering doesn't corrupt wave RAM.

## Input and accessories

One controller, with rumble and the joypad interrupt. The timer counts from
`DIV` as hardware does, including the extra ticks on writes.

Gaps:

- **No link cable or printer.** A transfer on the internal clock completes
  with no partner; one on an external clock waits forever, as on hardware
  with no cable. Trading and link battles don't work.
- **No infrared**, so Pokémon Crystal's Mystery Gift and similar features
  find no partner.
- **No Super Game Boy**: no borders, palettes or multiplayer. Games see no
  Super Game Boy and run as on a Game Boy.
- The timer's 4-cycle delay on overflow is missing. The joypad interrupt
  fires on any new press, even for a button group that isn't selected.

## Compiled code

The build finds code from the entry point, the interrupt and `RST` vectors,
the library's labels and recordings. It follows ROM bank switches, including
short routines that set the bank, and reads jump tables. Code in RAM is
compiled only if a recording ran it. Anything the build missed runs on the
interpreter, which is slower but correct.

Gaps:

- **Jump tables aren't guessed for games that have labels**, so those games
  rely on the labels being complete.
- **Calls into a switchable bank the build can't work out are missed**: banks
  set from a computed value or by an unrecognised routine, and the high bank
  bits (MBC1 banks 0x20 and up, MBC5 banks 0x100 and up).
- **Code in RAM gets one version per address**: if a game puts different
  code at the same address over time, only the last version recorded is
  compiled.
- **Known bug**: on an MBC1 cartridge in mode 1, compiled code always runs
  bank 0 at `0x0000–0x3FFF`, where the interpreter runs the bank the mapper
  selects. This only affects MBC1 cartridges over 512 KiB that use mode 1,
  mostly multicarts.

## Testing

`scripts/fetch-test-roms.sh` fetches the
[c-sp collection](https://github.com/c-sp/game-boy-test-roms) of test ROMs,
and `cargo test --release -p hoist-gb` runs them on the real machine. Each
suite lists the tests known to fail, and fails if another test fails or a
known failure starts passing.

| Suite | Passing |
| --- | --- |
| dmg-acid2, cgb-acid2 | Both, pixel for pixel |
| Blargg `cpu_instrs`, `instr_timing`, `interrupt_time`, `cgb_sound` | All |
| Blargg `dmg_sound` | 9 of 12: not the wave RAM quirks |
| Blargg `mem_timing`, `mem_timing-2`, `halt_bug` | None |
| Blargg `oam_bug` | 2 of 8 |
| mooneye, Game Boy tests | 59 of 94: all mapper tests but the MBC1 multicart, and the timer, interrupt and HALT tests; not instruction memory timing, OAM DMA timing or most picture timing |
| SameSuite | 8 of 71: the sound tests sample `PCM12` and `PCM34` at exact cycles |
| Mealybug Tearoom | 1 of 24: the rest differ by a few pixels where a mid-line change lands |

Unit tests cover header parsing, the real-time clock, every opcode, and
code discovery. All of these run on the interpreter. Compiled code is
compared with the interpreter by hand, per game, with
`crates/runtime/module/examples/diff.rs`.
