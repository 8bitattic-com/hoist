---
title: Nintendo 64
description: Nintendo 64 support, and its gaps.
sidebar:
  order: 5
---

NTSC and PAL, by the cart's region, with every game given the Expansion
Pak's 8 MiB. ROMs in any byte order (`.z64`, `.v64`, `.n64`) build into a
module holding the console's own order. Nothing is compiled yet: modules
run the game on the interpreter, which is too slow to play at full speed.
Super Mario 64 and Ocarina of Time reach their title screens.

Each section below lists what is implemented, then what isn't and why.

## Boot

Implemented: the state the PIF and the cart's boot code leave, without
running either: the game's first MiB at its entry point (lower for the
6103 and 6106), the variables libultra reads from low RDRAM, and
coprocessor 0 and the PI as a console has them after booting. The boot
chip is the one whose seed reproduces the header's check, and the PIF
answers the 6105's challenge.

Not implemented:

| Gap | Why not |
| --- | --- |
| Running the boot code (IPL3) itself | Not done yet. A game that checks what the boot code left beyond the above may behave differently; Banjo-Kazooie starts its RSP on an empty boot microcode |
| The 64DD | Not done yet |

## CPU

Implemented: every VR4300 instruction games use, with 64-bit registers and
32-bit instructions sign-extending their results, branch-likely, the
unaligned loads and stores, LL/SC, traps, SYSCALL, BREAK and ERET. The FPU
works in both register modes, with conversions in every rounding mode and
the compares. Coprocessor 0 has the timer and its interrupt, the TLB, and
exceptions. Every test in PeterLemon's CPU, FPU and COP0 suites shows what
a console does.

Not implemented:

| Gap | Why not |
| --- | --- |
| TLB miss, address error and overflow exceptions | Compiled code can't fault on a load or store yet. Games that page code through the TLB (GoldenEye) don't start |
| Exceptions in a delay slot | Not done yet. A SYSCALL, BREAK or trap there stops the game |
| The FPU's exceptions and rounding modes in arithmetic | Arithmetic rounds to nearest. Results that are NaN are the VR4300's quiet NaN |
| Caches and memory timing | Every instruction costs a cycle, plus multiply, divide and FPU latencies |

## RSP

Implemented: the scalar core and the whole vector unit, with the
accumulator, flags, the divide unit and its tables, and every load and
store. It runs beside the CPU at the RCP's clock, on the interpreter. 45
of PeterLemon's 56 RSP tests show what a console does.

Not implemented:

| Gap | Why not |
| --- | --- |
| The reserved vector opcodes, and LWV | Microcode doesn't use them |
| SP DMA rows with skips that aren't whole doublewords | Not done yet |

## RDP

Implemented: a software rasteriser. Fill and copy modes, one and two
cycles, rectangles and every triangle type, TMEM with its loads, every
texture format but YUV, palettes, the tiles' clamp, mirror, mask and
shift, the three-point filter, mipmap levels, the colour combiner, alpha
compare, the blender, and the compressed depth buffer. 52 of PeterLemon's
129 RDP tests match their screenshots; most of the rest differ by a few
per cent at edges.

Not implemented:

| Gap | Why not |
| --- | --- |
| A bit-exact rasteriser | Edges are sampled at pixel centres rather than with the RDP's coverage, so textures can sit a pixel apart at their edges |
| Anti-aliasing, coverage and dither | Not done yet |
| YUV textures | Not done yet |
| Drawing taking time | Commands are drawn as soon as they arrive |

## Video

Implemented: the VI's timing and interrupt, and its picture: the
framebuffer's pixels the video ranges cover, in 16 or 32 bits.

Not implemented:

| Gap | Why not |
| --- | --- |
| The VI's filters (anti-aliasing, divot, dither filter) | Not done yet |
| Interlaced fields offset by a line | Not done yet. Both fields show from the same origin |

## Sound

Implemented: the AI's two buffers, played at the rate the game sets and
resampled to 48 kHz.

## Controllers and saves

Implemented: a standard controller in each of the four ports, over the
joybus.

Not implemented:

| Gap | Why not |
| --- | --- |
| Saves (EEPROM, SRAM, FlashRAM) | Not done yet. The save type isn't in the header, so a game gets none |
| Controller Pak, Rumble Pak, Transfer Pak | Not done yet |

## Testing

`scripts/fetch-test-roms.sh` fetches PeterLemon's tests. Each draws its
results, and is compared with its screenshot: tests that print a pass or
fail per case by how much pass and fail they show, pictures by how many
pixels differ. The ones that differ are listed with the reason.
