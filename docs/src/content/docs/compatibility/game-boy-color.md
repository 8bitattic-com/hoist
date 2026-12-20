---
title: Game Boy Color
description: Game Boy Color support, which also runs Game Boy games, and its gaps.
sidebar:
  order: 1
---

Runs Game Boy Color games, and original Game Boy games too. Colour games
run as on a Game Boy Color, the rest as on a Game Boy; there is no choice
of model. There is no boot ROM: a game starts at its entry point with the
CPU and I/O registers the boot ROM would leave, including the joypad
selection and the boot chime's sound channel still on.

The library holds seven colour games: Link's Awakening DX, Metal Gear
Solid, Oracle of Ages, Pokémon Crystal, Pokémon Pinball, Pokémon Yellow and
Super Mario Bros. Deluxe. Its one Game Boy game is Tetris. Metal Gear Solid
and Tetris have no disassembly labels, so their compiled code comes from
discovery alone.

## Cartridges

| Mapper | State |
| --- | --- |
| ROM only | Supported, with RAM (types 0x08 and 0x09) always enabled |
| MBC1 | Supported, including multi-game carts (MBC1M) |
| MBC2 | Supported, with its built-in RAM |
| MBC3 | Supported, with the real-time clock |
| MBC30 | Supported: 8-bit ROM bank and eight RAM banks |
| MBC5 | Supported, with rumble |
| MBC7 | Supported: accelerometer and EEPROM |
| HuC1 | Supported, with infrared that never sees light |
| HuC3 | Supported: RAM and clock; infrared never sees light, no speaker |
| MMM01, MBC6, TAMA5, Pocket Camera | Run as MBC5, so their extra hardware is missing |

Battery-backed RAM, or MBC7's EEPROM, is save slot 0. The MBC3 and HuC3
clocks are save slot 1, count emulated time, and catch up from the host's
clock between sessions.

A ROM is detected as MBC30 when it has more than 32 KiB of RAM or more than
2 MiB of ROM (the Japanese Pokémon Crystal), and as MBC1M when it is 1 MiB
with a second Nintendo logo in bank 0x10. A ROM with an unknown cartridge
type runs as MBC5; one with an unknown size code uses the file's size.

MBC7's accelerometer is read from port 0's `tilt_x` and `tilt_y` axes. The
host decides where they come from: the web player uses a phone's motion
sensor, a gamepad's right stick, or I, J, K and L. Kirby Tilt 'n' Tumble's
jump is a flick of the console, which a motion sensor passes on (up to
4 g); a stick or keys only tilt, so it may not trigger. No MBC7 game has
been run yet: the mapper is tested against its documentation only.

Gaps, and which games they affect:

- **MMM01** multicarts map the wrong banks.
- **MBC6** (Net de Get), **TAMA5** (Tamagotchi 3) and the **Pocket Camera**
  sensor don't work.
- **HuC3**'s alarm doesn't fire and its tone generator is silent.
- MBC7's EEPROM is always the 256-byte 93LC56 of Kirby Tilt 'n' Tumble;
  Command Master's 512-byte 93LC66 only gets half.
- The clock's save is hoist's own 24-byte layout, not the footer other
  emulators use.

## CPU

Every documented SM83 instruction runs, with per-instruction cycle counts,
interrupt priority, the delay after `EI`, and Game Boy Color double speed.
`EI` then `HALT` with an interrupt already waiting takes the interrupt and
returns to the `HALT`, as hardware does. Undefined opcodes stop the game
with an error rather than locking up.

Each memory access happens at its own machine cycle: an I/O register read
or write inside an instruction sees the hardware as of that cycle, not the
instruction's start. Compiled code does the same, passing each access's
cycle as a constant.

Gaps:

- **The HALT bug** (HALT with interrupts disabled and one pending runs the
  next byte twice) is not modelled. Only test ROMs depend on it.
- **STOP doesn't stop.** It switches speed when a switch is prepared, and
  otherwise acts as a NOP: no low-power wait for a button press. The pause
  after a speed switch is also missing.
- Interrupt dispatch is atomic, writing the stack at its start, so the
  quirk where writing IE during the push cancels the interrupt is missing. Waking from HALT is 4 cycles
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

- **Mid-line changes can land a few pixels off.** Lines are drawn in runs,
  not pixel by pixel through the hardware's pixel queue, so where a change
  shows comes from two delays fitted to the Mealybug screenshots. Turning
  the window off and on again within a line, and WX quirks such as WX = 6,
  aren't modelled.
- **No VRAM, OAM or palette lockout** while the screen is drawing, so writes
  hardware would drop take effect.
- **DMA is instant.** OAM DMA has no transfer time or bus conflicts, and
  HDMA and general DMA don't stall the CPU.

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

- The sound hardware steps 4 cycles at a time, so effects that depend on
  the exact cycle differ. Most of SameSuite's sound tests check exactly
  this.
- The Game Boy's wave RAM quirks are missing: reads and writes while the
  channel plays always miss (hardware reaches the RAM in a 2-cycle
  window), and retriggering doesn't corrupt wave RAM.

## Input and accessories

One controller, with rumble and the joypad interrupt. The timer counts from
`DIV` as hardware does, including the extra ticks on writes.

Gaps:

- **No link cable or printer.** A transfer on the internal clock completes
  with no partner, its 8 bits timed from `DIV` as on hardware; one on an
  external clock waits forever, as on hardware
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
- **Code at `0x0000–0x3FFF` runs on the interpreter while MBC1's mode 1
  maps a bank other than 0 there**, as multi-game carts do for every game
  but the first.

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
| Blargg `mem_timing`, `mem_timing-2` | All |
| Blargg `halt_bug` | No |
| Blargg `oam_bug` | 2 of 8 |
| mooneye, Game Boy tests | 66 of 94: all mapper tests, the timer, interrupt and HALT tests, and the register state after boot; not the instruction timing tests, which time accesses with OAM DMA, nor OAM DMA itself or most picture timing |
| SameSuite | 15 of 71: all but most sound tests, which sample `PCM12` and `PCM34` at exact cycles |
| Mealybug Tearoom | 1 of 24: the rest differ by a few pixels where a mid-line change lands |

Unit tests cover header parsing, the mappers the suites don't (MBC30,
MBC7, HuC1, HuC3), the real-time clocks, every opcode, and code discovery. All of these run on the interpreter. Compiled code is
compared with the interpreter by hand, per game, with
`crates/runtime/module/examples/diff.rs`.
