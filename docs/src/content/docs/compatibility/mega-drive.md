---
title: Mega Drive / Genesis
description: Mega Drive / Genesis support, and its gaps.
sidebar:
  order: 7
---

Runs Mega Drive and Genesis cartridges, NTSC and PAL. A file without `SEGA`
where the header starts is refused.

The region comes from the header: 50 Hz for a game that lists Europe but neither
the Americas nor Japan, else 60 Hz. A product code that ends in `-50` is a
European release, which runs at 50 Hz whatever countries it lists.

Each section below lists what is implemented, then what isn't and why.

## Cartridges

Implemented: ROMs of up to 4 MiB, larger ones with the bank registers of
Super Street Fighter II, battery RAM where the header puts it, serial EEPROMs
(Sega's, Electronic Arts', Acclaim's and Codemasters' boards), and the J-Cart's
two controller ports.

The header doesn't say how an EEPROM is wired or that a cartridge is a
J-Cart, so both are looked up: by product code, or by the ROM's CRC-32 for the
three Codemasters games without one (Micro Machines Military, Micro Machines
Turbo Tournament 96 and Super Skidmarks). Seven games whose header leaves out
their battery RAM, or has it wrong, are listed too: PGA Tour Golf, Winter
Challenge, Buck Rogers, Psy-O-Blade, HardBall III, Might and Magic: Gates to
Another World and Madden NFL 98. So are Triple Play 96 and Triple Play: Gold
Edition, whose battery RAM is always over the ROM, with no switch. All of this
comes from public documentation and other emulators. Only Micro Machines 2 has
been tried. How much RAM Might and Magic and Madden NFL 98 have isn't sure: they
get 32 KiB, the most such a board has.

Battery RAM past the end of a ROM repeats up to the end of the cartridge's
space, as Barkley: Shut Up and Jam 2 needs. It hasn't been tried with the game.

Not implemented:

| Gap | Why not |
| --- | --- |
| Virtua Racing's SVP | Not done yet |
| Sonic & Knuckles' lock-on | Not done yet, nor tried with a file that holds both ROMs |
| Unlicensed cartridges' mappers and protection | Not done yet |
| The Mega-CD and 32X | They are other consoles |
| Interleaved dumps (`.smd` files) | Not done yet: they are refused |
| Overriding the region | The game decides, so that one ROM makes one kind of module |

## CPU

Implemented: every 68000 instruction with its cycles, both modes, tracing, and
every exception but bus errors. Each memory access is at its own time within the
instruction. `TAS` doesn't write to memory, as on the console.

Not implemented:

| Gap | Why not |
| --- | --- |
| The prefetch queue | Not done yet. An instruction is read whole when it starts, so code that rewrites the instruction after it runs the new one, where hardware may run the old |
| The upper byte of the program counter | It is always 0. A return address pushed by code in RAM starts with `00FF`, where a console's can start with `FFFF` |
| Memory refresh | Not done yet. The CPU gets 1 to 2% more time than on hardware |
| Interrupts at their exact cycle in an instruction | They are taken between instructions, and one more runs after a write that turns a waiting interrupt on |
| Bus errors and lock-ups | Unmapped addresses read as FFFF. On hardware some of them stop the console |
| The startup ROM and lock of later consoles (TMSS) | The console is the first model, which has neither |

## Video

Implemented: both planes, the window, all scroll modes, sprites with their
limits on a line and masking, shadow and highlight, 32 and 40 cells, 224 and
240 lines, and both interlace modes. A line's planes and sprites are put
together when its picture starts. Colours and the backdrop change where the
beam is.

Transfers from the 68000's memory, fills and copies take the time the VDP's
free slots allow, and the FIFO makes the CPU wait when it is full.

Not implemented:

| Gap | Why not |
| --- | --- |
| Scroll and sprites changed part way along a line | Not done yet. They count from the next line |
| Dots shown when colours are written during the picture | Not done yet |
| 240 lines at 60 Hz | Shown like a normal picture, where a console's rolls |
| The debug register, the Master System's video mode, and 128 KiB of video RAM | No released game is known to need them |
| The borders | A picture is 320 or 256 pixels wide, without them |

## Audio

Implemented: the YM2612 a sample at a time, with its envelopes (the SSG ones
too), vibrato and tremolo, timers, channel 3's separate frequencies and its
keying by timer A, the DAC and stereo, and the PSG.

The Z80 runs in step with the 68000: with its RAM, its window on the 68000's
memory and what that costs both, its interrupt, bus requests and reset.

Not implemented:

| Gap | Why not |
| --- | --- |
| The YM2612's distortion of quiet sounds | The converter is the later chips' |
| The YM2612's own order of work within a sample | Not done yet. Writes count from the next sample |
| The console's low-pass filter | Not done yet. The sound is brighter than on hardware |
| The YM2612's test register | Not done yet |
| The Z80 reading the 68000's RAM | It reads FF, as it does on most consoles |

## Input

Implemented: six-button controllers in both ports. The J-Cart's two ports read
theirs as three-button ones. Each can be unplugged through the module interface,
where the second port's is controller 4 and the J-Cart's are 8 and 9.

These can take a six-button controller's place through the module interface:

- A three-button controller, for the few early games that misread one with six.
- Sega's Team Player, with four controllers, in either port or both.
- Electronic Arts' 4-Way Play, with four controllers. It takes both ports, so it
  has to be plugged into both.

No local game reads either adapter, so only tests cover them.

Not implemented:

| Gap | Why not |
| --- | --- |
| Holding Mode at power-on, which makes a six-button controller a three-button one | Plug in a three-button one |
| The Team Player's switch for a single controller, and the time it takes to answer | Not done yet. It always has four, and answers at once |
| The mouse, Menacer and Justifier | Not done yet |
| The ports' serial mode and interrupt | Not done yet |

## Compiled code

The build finds code from the vectors, the game's labels, and what
[play found](../guides/playing.md#misses). It follows jumps through tables of
addresses, offsets and branches. Code in RAM is compiled from the 256-byte
pages of RAM modules keep of it, and runs only where RAM holds its bytes.
Anything the build missed runs on the interpreter: slower, never wrong.

Not compiled until play finds it, so run on the interpreter at first:

- Code in RAM.
- Code reached only through addresses the game keeps in RAM, as many
  games' objects are.
- In a game larger than 4 MiB, code called from another 512 KiB bank, unless
  it is in the first.

Never compiled:

- The Z80's program: the interpreter is fast enough for it.
- Code run while tracing, and instructions that raise an address error.
- In a game larger than 4 MiB, an instruction that goes on in the next 512 KiB
  bank, as the game can switch that one.
- Code in the same 8 KiB of the cartridge's space as battery RAM or an EEPROM,
  while that is switched on.
- Code that rewrites itself: a module keeps at most 16 copies of a page,
  and where more than 8 versions of a routine were at one place, the build
  compiles only the instructions they agree on.
- Code run from RAM's mirrors below `FF0000`.

A build fails if discovery finds more instructions than a quarter of the
ROM's size, rather than compiling less.

## Testing

`scripts/fetch-test-roms.sh genesis` fetches the tests, and
`cargo test --release -p hoist-isa-68000` runs them. The unit tests are run by
`cargo test --release -p 'hoist-genesis*' -p hoist-sound`.

| Suite | Passing |
| --- | --- |
| SingleStepTests `m68000` (every 68000 instruction) | All 39,949 of the part that is fetched: results, flags, cycles and memory accesses |

Unit tests cover the header, banks, battery RAM, EEPROMs, the J-Cart, the
cartridges looked up, code discovery, controllers, the PSG, the YM2612's notes,
timers and DAC, the Z80's interrupt and reset, and the VDP's transfers, FIFO,
counters, interrupts, sprite limits, shadow and highlight and colour changes.
Not tested against a suite: the VDP and the sound chips as a whole, as no
suitable test ROMs could be fetched. Compiled code is compared with the
interpreter in made up games, one of random instructions, one whose Z80 changes
the 68000's code in RAM, one that changes the bank it runs from, one that waits
for interrupts and one that reads the controllers, and per game with
`crates/runtime/module/examples/diff.rs`.
