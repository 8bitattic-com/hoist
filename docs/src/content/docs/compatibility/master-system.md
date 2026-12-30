---
title: Master System and Game Gear
description: Master System and Game Gear support, and its gaps.
sidebar:
  order: 6
---

Runs Master System games on a Master System 2, NTSC or PAL, and Game Gear games
on a Game Gear. The two are one console with another screen, so they share a
runtime, and a module says which it is in its `model` (`sms` or `gg`).

Each section below lists what is implemented, then what isn't and why.

## Which console, and where from

A ROM's name says nothing for certain, so everything comes from the ROM:

| What | Told from |
| --- | --- |
| Master System or Game Gear, and Japan or elsewhere | The region in Sega's header (`TMR SEGA`), whatever the file's extension. A Game Gear cartridge whose header names the Master System runs as one, with the whole picture, as such cartridges put a real Game Gear in that mode |
| The same, without a header | Code that reads the Game Gear's Start button makes it a Game Gear game. Else it is a Japanese Master System game, as every game sold elsewhere had to have the header |
| NTSC or PAL | No header says. Codemasters' Master System games and a list of others run on a PAL console, everything else on an NTSC one |
| That it is a ROM for these consoles at all | Either header, or code that starts as their games do: interrupt mode 1, then the stack at the top of RAM |

Codemasters sold its Master System games only in Europe, and wrote them for
PAL's longer frame; its own header marks them. The others that need it are known
by the CRC-32 of their ROM, 19 in all, such as both versions of Sonic the
Hedgehog 2. A changed copy of one, such as a translation, isn't recognised, and
runs a fifth too fast. Other games sold only in Europe run at 60 Hz, faster than
players there knew them.

Two Codemasters Game Gear cartridges, The Excellent Dizzy Collection and
Fantastic Dizzy, put a Game Gear in the Master System's mode, and are listed too:
they run as Master System games at the Game Gear's 60 Hz.

A ROM with a copier's 512 extra bytes is refused.

## Cartridges

| Mapper | State |
| --- | --- |
| None, up to 48 KiB | Supported |
| Sega | Supported, with up to 32 KiB of RAM in the last slot |
| Codemasters | Supported, with 8 KiB of RAM, which isn't saved: the one game with any has no battery |

A larger ROM has Codemasters' mapper if it has Codemasters' header, and Sega's
otherwise. No header says whether a cartridge has RAM: a Sega one gets a save
slot when its ROM has the address of the register that switches RAM on. Some
games without any get one too, which stays empty.

Not implemented:

| Gap | Why not |
| --- | --- |
| Korean mappers, and the 4 PAK All Action one | Not done yet. Nothing marks their games, which start and then fail |
| RAM in place of the console's own, at `$C000` | Not done yet. No game sold is known to use it |
| The EEPROM of five Game Gear baseball games | Not done yet. They can't save |
| SG-1000, SC-3000 and Othello Multivision games | Another console: its colours and memory differ |

## CPU

Implemented: every Z80 instruction, the undocumented ones too, with their
flags, `R`, `Q` and `MEMPTR`, and each port access at its own T-state. The
interrupt, noticed three T-states before an instruction ends, the instruction
after `EI`, `HALT`, and the Pause button's NMI.

Not implemented:

| Gap | Why not |
| --- | --- |
| P/V read as 0 when an interrupt comes right after `LD A,I` or `LD A,R` | Not done yet. Games don't look at it with interrupts on |
| Writes to video memory that come too fast being lost | Not done yet. Games that worked on a console don't make any |
| The BIOS | Games start as it leaves them, without its logo or its check of the header |

## Video

Implemented: mode 4 with its tile flips, priorities and scroll locks, sprites
with their limit of 8 a line, double size and 8×16 ones, overflow and
collision, and 192, 224 and 240 line pictures. The TMS9918's modes, in the
Master System 2's fixed colours. Frame and line interrupts, both counters and
the status flags at the times within a line that were measured on consoles.
Registers and colours changed part way along a line take effect there. The Game
Gear's 160×144 window and 4096 colours.

Not implemented:

| Gap | Why not |
| --- | --- |
| Video memory written while a line is shown | A line's tiles and sprites are read when it starts |
| The first Master System's and the Mark III's differences: the table address bit that Japanese Ys needs, sprites that only half double | It is always a Master System 2. The Game Gear and later Master Systems are alike in these |
| The border | Only the picture is shown. Its left column, which most scrolling games blank, shows in the border's colour |
| The pictures of a television or the Game Gear's screen: blur, colour bleed, pixel shape | Pixels are shown square and clean, though a Master System's were wider |

## Audio

Implemented: the three tones and the noise, with Sega's shift register, at 48
kHz with the edges band-limited, and the Game Gear's stereo switches.

Not implemented:

| Gap | Why not |
| --- | --- |
| The FM sound chip (YM2413) of the Japanese Master System and Mark III | Not done yet. Games find none and use the usual sound |
| The console's output filter | Not done yet. The sound is a little brighter than hardware |

## Input and accessories

Implemented: two controllers on the Master System, either of which can be
unplugged through the module interface. `b` is button 1 and `a` is button 2.
`start` is Start on the Game Gear and Pause on the Master System, whose Pause is
on the console, so only the first port has it. The controller ports' output pins,
which games tell a Japanese console by.

Not implemented:

| Gap | Why not |
| --- | --- |
| Light Phaser, Paddle Control, Sports Pad, 3-D glasses | Not done yet |
| The Game Gear's link cable | Not done yet. Games find nobody at the other end |
| The Reset button | Reading it always finds it up |

## Compiled code

The build finds code from the start of the ROM, the interrupt and, on the Master
System, the Pause button's NMI, from the game's labels and from what
[play found](../guides/playing.md#misses). It keeps track of which bank is in
each slot, through the routines games switch banks with. It resolves indirect
jumps whose targets are constant and, in games without labels from a
disassembly, reads the jump tables near indirect jumps. Code in RAM is compiled
from the 256-byte pages of RAM modules keep of it, a routine at a time, and runs
only where RAM holds the routine's bytes. Anything the build missed runs on the
interpreter: slower, never wrong.

Not compiled until play finds it, so run on the interpreter at first:

- Code in RAM, and code in ROM that only code in RAM calls. Codemasters' games
  start from RAM, so most of their code is found this way.
- Code in a bank that depends on a value in RAM.
- Code behind jump tables that don't look like one, or in games with labels from
  a disassembly.

Never compiled:

- Code that rewrites itself: a module keeps at most 16 copies of a page,
  and where more than 8 versions of a routine were at one place, the build
  compiles only the instructions they agree on.
- An instruction that starts in one slot and ends in another, whose bytes can
  change, but for the one from bank 0 into bank 1 where those start.

## Testing

`scripts/fetch-test-roms.sh sms` fetches the tests, and `cargo test --release
-p hoist-sms -p hoist-sms-build -p hoist-isa-z80 -p hoist-sound` runs them and
the unit tests.

| Suite | Passing |
| --- | --- |
| SingleStepTests' Z80 suite | All 1604 opcodes: about 30 of the 1000 tests each has are fetched. Registers, flags, memory, ports and every access's T-state |
| FluBBa's VDP test 1.31 | Every test of its Master System part, on NTSC and PAL |
| sverx's SMS Test Suite 0.38 | It takes the console for a Master System 2. Its other parts are for a person to judge, so aren't run |

Unit tests cover the headers and the rules above, the mappers, the older video
modes, scrolling, sprites, the Game Gear's window, the sound chip, both
controllers, saves, a change of mode part way down a tall picture, discovery's
bank tracking, and interrupts in compiled code.

Not tested: the listed PAL games themselves, the older video modes and
Codemasters' RAM with a real game, and the 240 line picture beyond its size.
Compiled code is compared with the interpreter on the two test ROMs and on two
made up games, one whose code in RAM changes as it runs and one that shows when
it reads a port and is interrupted
([how](../guides/tests.md#comparing-compiled-code-with-the-interpreter)), and
per game with `crates/runtime/module/examples/diff.rs`.
