---
title: Playing
description: Run a module in the test host and feed what it learns back into builds.
sidebar:
  order: 2
---

Serve the player and open it:

```sh
cargo run --release -p hoist-cli -- serve
```

then open http://localhost:8064/ and open a module (for a PlayStation
game, then the disc's `.bin` files). Saves stay in the browser's local
storage, with the [misses](#misses) not yet downloaded. It holds about
5 MB for all games together. When a save doesn't fit, the page says so and
keeps trying until downloading misses makes room.

The page has to be served, not opened from disk: modules run on several
threads, which share memory, and a browser only lets a page share memory
when it is served with the headers `hoist serve` sends
(`Cross-Origin-Opener-Policy: same-origin` and
`Cross-Origin-Embedder-Policy: require-corp`). Current Chrome, Edge,
Firefox and Safari do, on desktop and mobile (Safari from 16.4, on iOS
too, for drawing from a worker).

The game runs in a Web Worker, so the page's own work (storing saves,
the browser's) doesn't hold it up. Work a console can split, such as the
Nintendo 64's drawing, runs on helper workers too: one per core, leaving
one for the page, up to eight threads.

Sound goes through a ring buffer in shared memory: the game's worker
writes each frame's samples into it, and an AudioWorklet plays them on
the browser's audio thread. At normal speed the worker runs frames on its
own, reading the controls from shared memory, to keep 40 ms of sound
queued, so the sound card's clock sets the pace. A frame that takes
longer than the queue lasts leaves a gap; the status line counts them,
and the worker then keeps more queued, up to 120 ms, coming back down
after a few seconds without one. Faster than normal, or paused, the page
asks for frames itself, without sound.

Pictures go the same way: the game's worker writes each frame into shared
memory, and a worker of the screen's own draws the newest on the canvas
at the display's rate, so the page never handles them. It draws with
WebGPU where the browser offers it, else WebGL2, else a plain 2D canvas,
and the title line says which. The GPU ones scale the frame to the
canvas's real pixels with sharp bilinear filtering: every pixel stays a
crisp block of the same size, blended only along its edges. Chrome on
Linux offers WebGPU only on some GPUs without flags, so there it usually
draws with WebGL2, which looks the same. `?screen=webgl2` (or `2d`)
after the page's address tries that one first.

With WebGPU or WebGL2, a module can do some of its own drawing on the GPU
(level 1; the title line says so). The Nintendo 64's VI does. `?gpu=0`
keeps modules off the GPU, and `?check` compares each picture a module
draws on the GPU with the one it makes itself, warning in the console of
any that differ (`screen.checks` counts them).

For a game on several discs, open the first disc's files, and the others'
at the same time or later. *Disc*, beside the speed, changes discs at any
time: the lid opens for a few seconds, then closes on the disc picked, as
a player would swap them.

## Controls

| Key | Game Boy / NES | Super NES | PlayStation | Nintendo 64 |
| --- | --- | --- | --- | --- |
| Arrows | D-pad | D-pad | D-pad | Stick and d-pad |
| X | A | A | circle | A |
| Z | B | B | cross | B |
| Enter | Start | Start | Start | Start |
| Backspace, Right Shift | Select | Select | Select | |
| S | | X | triangle | |
| A | | Y | square | |
| Q | | L | L1 | L |
| W | | R | R1 | R |
| D | | | | Z |
| I, J, K, L | | | right stick | C buttons |
| 1, 2 | | | L2, R2 | |
| 3, 4 | | | L3, R3 | |
| M | | | Analog | |

A gamepad works too. On consoles with two controller ports, a second
gamepad plays player 2.

A PlayStation has a DualShock in each port. It starts in digital mode, as
the hardware does; the Analog button (M, or a gamepad's centre button)
switches it to analog mode, unless the game has locked the mode. Many
games switch it themselves. In analog mode the gamepad's sticks are the
DualShock's, the arrows move the left stick as well as the d-pad, and I,
J, K and L move the right stick. Its motors shake the gamepad, if the
browser can.

On a Nintendo 64, a gamepad's A and B are the bottom and left face
buttons, the other two are C-down and C-left, the triggers are Z, and the
right stick is the four C buttons.

Games on a cartridge with a tilt sensor (Kirby Tilt 'n' Tumble) are tilted
with I, J, K and L (halfway), a gamepad's right stick, or by tilting a
phone or tablet with a motion sensor.

## Misses

When code the build did not compile runs, on the module's interpreter,
the page lists these misses. *Download* saves them as a misses file. Keep
these in any folder, for any number of games (`recordings/` is there for
it, and git ignores it), then add a game's to the library and
[build](./building.md) it again:

```sh
cargo run --release -p hoist-cli -- learn --delete game.gbc recordings
```

`learn` looks for the game's files in the folder and every folder in it,
matching them by the ROM's SHA-1. It checks each one, and refuses those that
are damaged or name code the game can't run. Code in ROM goes into the
library as labels, in `code.labels`. Code that ran from RAM needs its bytes,
so modules keep the pages of RAM it ran from in the misses file (4 KiB pages
on the PlayStation and Nintendo 64, 256 bytes on the Game Boy, NES and Super
NES), and `learn` merges those into `code.pages` beside the labels.

`code.pages` holds the game's own code, so git ignores it. Back it up: it is
the only copy of that code once the misses files are gone.

The files `learn` used are printed on standard output, one to a line, and
everything else on standard error. They are no longer needed, and
`--delete` deletes them once the library has what they held. Refused files
and other games' are never deleted. The exit code is 0, or 1 if any file was
refused.
