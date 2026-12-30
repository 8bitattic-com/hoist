---
title: Game Boy Advance
description: Game Boy Advance support, and its gaps.
sidebar:
  order: 8
---

Cartridges up to 32 MiB, with every kind of save memory and the real-time clock.
The module runs on the console's own BIOS, which it embeds: give it to the build
with `--bios`, as for a [PlayStation](../guides/building.md) game. It starts
each game as the console does, logo first, and games' calls to it run its own
code. There are no regions: every console runs at 59.73 frames a second.

Each section below lists what is implemented, then what isn't and why.

## Cartridges

Implemented: battery-backed RAM (32 KiB), flash (64 and 128 KiB) and EEPROM
(512 bytes and 8 KiB), found by the name of Nintendo's library for it, which
games contain; the EEPROM's size is learnt from the first command. The clock
(S-3511) of cartridges with its library keeps the host's time, and is saved
along with the game.

Not implemented:

| Gap | Why not |
| --- | --- |
| Save memory of games without the library's name | They get none. There is no list of games to look them up in |
| The clock's alarm | No known game uses it |
| Rumble, and the tilt, gyro and light sensors | Not done yet |
| Repeating a small ROM past its end (the Classic NES Series) | Not done yet. Reads there give the address, as from a ROM that is unplugged |

## CPU

Implemented: every ARM and Thumb instruction, with the modes and their
registers, exceptions, reads through the program counter, unaligned loads, and
the results of the odd cases that can be told: empty register lists, a base
that is in its own list, shifts by 32 and more. Each instruction uses the bus
as the CPU does, access by access, so its time is exact, multiplies by their
operand included.

Not implemented:

| Gap | Why not |
| --- | --- |
| Instructions already fetched when they are written over | They run as they are after the write; the CPU would still run the old ones. Only games that check for an emulator do it, such as the Classic NES Series |
| The carry after a multiply | It is kept. The CPU leaves a value nobody uses |

## Memory and timing

Implemented: the cost of each access by its region and width, following on or
not; the wait states games set, for the cartridge and the larger RAM, and the
cartridge's prefetch buffer; DMA taking the bus from the CPU between two
accesses; what reads of nothing give (open bus), and the BIOS's own protection
from being read; when an interrupt reaches the CPU, and how long it takes to halt
and go on.

Not implemented:

| Gap | Why not |
| --- | --- |
| The CPU waiting while the picture is read from video memory | Not done yet. A game that copies while the screen is drawn gets a little more time than on hardware |
| The prefetch buffer starting again at each 128 KiB | Not done yet. It costs two cycles where code runs over one |
| Cycles without the bus passing during a DMA | Not done yet. The CPU waits for the whole of it |

## Video

Implemented: modes 0 to 5, with scrolling, affine and bitmap backgrounds;
sprites, affine and double size too, with the limit on how many a line has time
for; both windows and the sprite window; blending and fading; mosaic; the
"green swap" register. What games write between lines shows on the next, and
layers that are switched on take as many lines to appear as they do on the
console.

Not implemented:

| Gap | Why not |
| --- | --- |
| Changes in the middle of a line | They count for the whole line. Games change registers in the horizontal blank |
| The colours of the first model's dark screen | Colours are as the palette has them. Games were often made brighter to make up for that screen, and look more vivid here |

## Sound

Implemented: the four older channels, with the wave channel's two banks, and
the two sample channels, fed by DMA as their timers run; volumes, panning and
the bias. Output is 48 kHz stereo, band-limited so high tones don't alias.

Not implemented:

| Gap | Why not |
| --- | --- |
| The output's own rate and depth (`SOUNDBIAS`) | The mix is exact instead, up to full scale: the console's 6 to 9 bits add a little noise |

## Input and other devices

Implemented: the buttons with their interrupt, the four timers, chained too, and
the four DMA channels with every start, video capture included.

Not implemented:

| Gap | Why not |
| --- | --- |
| Link cable, wireless adapter, e-Reader and GameCube | Features needing a second player or device from the host. Transfers the console clocks finish with nobody there |

## Compiled code

The build finds code from the cartridge's entry point, the BIOS's, the game's
labels, and what [play found](../guides/playing.md#misses). It follows
function pointers in constants and in tables, the jump tables compilers write,
and what comes after each function it knows. An address's lowest bit says
whether it is Thumb code, in labels too, as in the CPU's own jumps.

Instructions are compiled in blocks that are only entered at their start. After
an interrupt the interpreter runs the few instructions up to the next.

Games copy code to RAM to run it faster. It is compiled from the 256-byte pages
modules keep of it, a version for each thing a page held, and runs only where
RAM holds that version. A write over compiled code is noticed at once. Anything
the build missed runs on the interpreter: slower, never wrong.

Not compiled until play finds it, so run on the interpreter at first:

- Code in RAM.
- Code reached only through jumps the build couldn't work out.

A game that runs mostly from RAM, as some 3D games do, is slow until it has been
played and [learnt](../guides/playing.md#misses) once: Need for Speed: Most Wanted
takes several times longer per frame before that.

Never compiled:

- Code that rewrites itself: a module keeps at most 16 copies of a page, and
  where more than 8 versions of a routine were at one place, the rest run on the
  interpreter.
- Code in RAM run at one of the addresses where the RAM repeats.
- Code in video memory, save memory, or past the cartridge's end.

A large role-playing game has some 800,000 instructions, and its build takes
about two minutes.

## Testing

`scripts/fetch-test-roms.sh gba` fetches the tests, and
`cargo test --release -p hoist-isa-arm7tdmi -p hoist-gba -p hoist-gba-build`
runs them, on [Cult of GBA's BIOS](https://github.com/Cult-of-GBA/BIOS), a free
one. A test that is known to fail is listed, and the run fails if it passes.

| Suite | Passing |
| --- | --- |
| [SingleStepTests](https://github.com/SingleStepTests/ARM7TDMI), a sample of each kind of instruction | All 55,854, with every access to the bus and its cycle |
| [jsmolka's gba-tests](https://github.com/jsmolka/gba-tests) | `arm`, `thumb`, `memory`, `unsafe`, the four save tests and the three pictures; not `nes`, which writes over instructions already fetched, nor `bios`, which passes on Nintendo's BIOS |
| [FuzzARM](https://github.com/DenSinH/FuzzARM) | `ARM_Any` and `THUMB_Any` |
| [NanoBoyAdvance's hardware tests](https://github.com/nba-emu/hw-test), timing: timers, DMA, interrupts, halting, the picture's events | 11 of 14: not one of the cases in `cancel-irq-ie`, nor two in `128kb-boundary`, nor five in `haltcnt`, which times the BIOS and passes on Nintendo's |
| The same, pictures: affine reference points, mosaic, layers switched on, green swap | 4 of 5: not `greenswap`, which changes the register in the middle of lines |

Not run: the hardware tests that time the CPU's access to video memory, which
isn't modelled.

Unit tests cover the save memories, the clock, the timers, the sound channels,
code discovery, the check of compiled code against RAM, and a DMA over code that
is running. Random instructions are run one at a time and merged into blocks,
which must agree.

Compiled code is compared with the interpreter on FuzzARM, jsmolka's tests and
`irq-delay`: see
[Testing](../guides/tests.md#comparing-compiled-code-with-the-interpreter).
`crates/runtime/module/examples/diff.rs` does the same with one game.
