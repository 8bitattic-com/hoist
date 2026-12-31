---
title: Game Boy Color
description: Game Boy Color support, which also runs Game Boy games, and its gaps.
sidebar:
  order: 1
---

Runs Game Boy Color games, and Game Boy games too. Colour games run as on a
Game Boy Color, the rest as on a Game Boy; there is no choice of model.
There is no boot ROM: a game starts at its entry point with the registers
the boot ROM leaves.

Each section below lists what is implemented, then what isn't and why.

## Cartridges

| Mapper | State |
| --- | --- |
| ROM only | Supported, with RAM (types 0x08 and 0x09) always enabled |
| MBC1 | Supported, including 1 MiB multi-game carts (MBC1M) |
| MBC2 | Supported, with its built-in RAM |
| MBC3, MBC30 | Supported, with the real-time clock |
| MBC5 | Supported, with rumble |
| MBC7 | Supported: tilt sensor and EEPROM |
| HuC1 | Supported; infrared never sees light |
| HuC3 | Supported, with its clock; infrared never sees light |
| MMM01, MBC6, TAMA5, Pocket Camera | Run as MBC5: their extra hardware is missing |

Save RAM (or MBC7's EEPROM) is save slot 0. The MBC3 and HuC3 clocks are
slot 1: they count emulated time and catch up from the host's clock between
sessions. A ROM with an unknown cartridge type runs as MBC5. A file without the
Nintendo logo in its header isn't taken for a Game Boy ROM: the build stops
with an error.

MBC7's tilt sensor reads controller 0's `tilt_x` and `tilt_y` axes; the host
decides what feeds them. The web player uses a phone's motion sensor, a
gamepad's right stick, or I, J, K and L.

Not implemented:

| Gap | Why not |
| --- | --- |
| MMM01 multicarts | A handful of compilations; a day of work |
| MBC6 (Net de Get), TAMA5 (Tamagotchi 3), Pocket Camera | One Japanese game each; the camera would also need image input from the host |
| HuC3's alarm and tone generator | Rarely used, and the protocol is poorly documented |
| MBC7's 512-byte EEPROM | Only Command Master (Japan) has it; it gets the 256 bytes Kirby Tilt 'n' Tumble uses |
| Clock saves in other emulators' format | The save is hoist's own 24-byte layout; nothing reads it but hoist |

MBC7 and HuC3 are tested against their documentation only: no MBC7 or HuC3
game has been run. Kirby Tilt 'n' Tumble's jump is a flick of the console,
which a motion sensor can deliver but a stick or keys may not.

## CPU

Implemented: every documented instruction with its cycle count, interrupt
priority, the delay after `EI` (and `EI` then `HALT` with an interrupt
waiting, which returns to the `HALT`), and double speed. Each access to an
I/O register happens at its own machine cycle, so it sees the hardware as of
that cycle; compiled code passes each access's cycle as a constant to the
same effect. Undefined opcodes stop the game with an error.

Not implemented:

| Gap | Why not |
| --- | --- |
| The HALT bug (the byte after `HALT` runs twice) | Only test ROMs depend on it |
| `STOP`'s low-power wait, and the pause after a speed switch | No known game depends on them |
| Interrupt dispatch timed per access (writing `IE` during the push cancels it) | Only a test ROM depends on it |

## Video

Implemented: background, window (with its line counter), 10 sprites per
line with each model's priority, 8×16 sprites, STAT interrupts and their
blocking, Game Boy Color attributes, VRAM banking and palettes, OAM DMA,
HDMA and general DMA.

Drawing takes as long as on hardware (172 dots plus fine scroll, window and
sprite stalls). A change to scroll, palettes, LCDC or the window during a
line takes effect part way along it. Also: LY reading 0 for most of line
153, the mode 2 interrupt as V-blank starts, the Game Boy's STAT write bug
(Road Rash, Zerd no Densetsu), and a blank first frame after the screen
turns on.

Colours are corrected as the screens showed them: Game Boy Color colours
with the correction Gambatte and higan use, Game Boy games in four shades of
green.

Not implemented:

| Gap | Why not |
| --- | --- |
| Mid-line changes exact to the pixel | Needs drawing pixel by pixel through the hardware's pixel queue, which would cost much of the speed of drawing in runs. Changes land within a few pixels, from two delays fitted to the Mealybug screenshots |
| The window switched off and on again within a line, past WX; the stray pixel when WX is moved to be reached again while it shows | Same: needs the pixel queue |
| VRAM, OAM and palette lockout during drawing | Games avoid writing then; a write hardware would drop takes effect |
| OAM DMA timing and bus conflicts | Games run OAM DMA from high RAM, where neither matters. Many of mooneye's timing tests use it to time other instructions |
| HDMA and general DMA stalling the CPU | No test or known game depends on it. A game copying every line gets about 7% more CPU time than on hardware. Stalling would make compiled code sync at every HBlank while a copy runs |
| The OAM corruption bug (Game Boy only) | Games avoid it, and it would cost time on every 16-bit increment |

## Audio

Implemented: all four channels with sweep, envelopes, length counters,
panning, master volume and power-off; the frame sequencer clocked by `DIV`;
envelope writes while playing ("zombie mode"); extra length clocks, the
sweep's negate quirk, the wave channel's sample buffer, noise shifts 14 and
15, length counters surviving power-off on the Game Boy, and `PCM12` and
`PCM34`. Output is 48 kHz stereo, band-limited so high tones don't alias.

Not implemented:

| Gap | Why not |
| --- | --- |
| Sound timed to the cycle (it steps 4 cycles at a time) | Can't be heard, and would mean stepping the sound chip every cycle. Most of SameSuite's sound tests check it |
| The Game Boy's wave RAM quirks (the access window while playing; retrigger corruption) | No known game depends on them |

## Input and accessories

Implemented: one controller with rumble and the joypad interrupt, the tilt
sensor, the timer (counting from `DIV`, with the extra ticks on writes),
and serial transfers on the internal clock, which complete with no partner,
timed from `DIV`.

Not implemented:

| Gap | Why not |
| --- | --- |
| Link cable and printer | Features needing a second player or device from the host, not compatibility fixes. Trading and link battles don't work |
| Infrared (Pokémon Crystal's Mystery Gift) | Same |
| Super Game Boy borders, palettes and multiplayer | Would mean a choice of model, which hoist doesn't offer |
| The timer's 4-cycle delay on overflow | Only test ROMs depend on it |
| Joypad interrupt limited to the selected button group | It fires on any new press; no known game minds |

## Compiled code

The build finds code from the entry point, the interrupt and `RST` vectors, the
game's labels, and what [play found](../guides/playing.md#misses). It follows
ROM bank switches (including short routines that set the bank) and reads jump
tables. Code in RAM, such as the routine games copy to high RAM for OAM DMA, is
compiled from the 256-byte pages of RAM modules keep of it, a routine at a
time, and runs only where RAM holds the routine's bytes. Anything the build
missed runs on the interpreter: slower, never wrong.

Not compiled until play finds it, so run on the interpreter at first:

- Code behind jump tables, in games with labels from a disassembly: tables
  aren't guessed there.
- Code called in a bank the build can't work out: one set from a computed value
  or an unrecognised routine, or above MBC1 bank 0x1F or MBC5 bank 0xFF.
- Code in RAM.

Never compiled:

- An instruction that starts in bank 0 and ends in the switchable bank,
  unless the cartridge has no mapper: its bytes change with the bank.
- Code that rewrites itself: a module keeps at most 16 copies of a page,
  and where more than 8 versions of a routine were at one place, the build
  compiles only the instructions they agree on.
- Code at `0x0000–0x3FFF` while MBC1's mode 1 maps another bank there, as
  multi-game carts do for every game but the first.

## Testing

`scripts/fetch-test-roms.sh` fetches the
[c-sp collection](https://github.com/c-sp/game-boy-test-roms) of test ROMs, and
`cargo test --release -p hoist-gb` runs them. Each suite lists the tests known
to fail, and fails if another one fails or a known failure passes. The mooneye
and Mealybug tests run are the Game Boy's; a Game Boy Color's picture is
checked by cgb-acid2 alone, and one SameSuite test.

| Suite | Passing |
| --- | --- |
| dmg-acid2, cgb-acid2 | Both, pixel for pixel |
| Blargg `cpu_instrs`, `instr_timing`, `interrupt_time`, `mem_timing`, `mem_timing-2`, `cgb_sound` | All |
| Blargg `dmg_sound` | 9 of 12: not the wave RAM quirks |
| Blargg `oam_bug` | 2 of 8: the OAM bug isn't modelled |
| Blargg `halt_bug` | No |
| mooneye | 68 of 94: not the OAM DMA timing tests, the 13 timed with it, half the picture timing tests, the timer's overflow delay (3) or `ie_push` |
| SameSuite | 15 of 71: not most sound tests |
| Mealybug Tearoom | 1 of 24: the rest differ where a change lands within a line, from 10 pixels to a third of the screen |

Unit tests cover header parsing, the mappers the suites don't (MBC30, MBC7,
HuC1, HuC3), the clocks, serial transfers, OAM DMA, sprite and window timing,
sound, that every opcode decodes, and code discovery. Compiled code is compared
with the interpreter on some of these test ROMs and on two made up games whose
code in RAM changes as it runs
([how](../guides/tests.md#comparing-compiled-code-with-the-interpreter)), and
per game with `crates/runtime/module/examples/diff.rs`.
