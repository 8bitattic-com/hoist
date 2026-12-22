---
title: Playing and recording
description: Run a module in the test host and feed what it learns back into builds.
sidebar:
  order: 2
---

Serve the player and open it:

```sh
cargo run --release -p hoist-cli -- serve
```

then open http://localhost:8064/ and open a module (for a PlayStation
game, then the disc's `.bin` files). Saves stay in the browser.

The page has to be served, not opened from disk: modules run on several
threads, which share memory, and a browser only lets a page share memory
when it is served with the headers `hoist serve` sends
(`Cross-Origin-Opener-Policy: same-origin` and
`Cross-Origin-Embedder-Policy: require-corp`). Current Chrome, Edge,
Firefox and Safari do, on desktop and mobile (Safari from 15.2, on iOS
too).

The game runs in a Web Worker, so the page's own work (drawing, storing
saves) doesn't hold it up. Work a console can split, such as the
Nintendo 64's drawing, runs on helper workers too: one per core, leaving
one for the page, up to eight threads.

Sound goes through a ring buffer in shared memory: the game's worker
writes each frame's samples into it, and an AudioWorklet plays them on
the browser's audio thread. At normal speed the worker runs frames on its
own, reading the controls from shared memory, to keep 40 ms of sound
queued, so the sound card's clock sets the pace. A frame that takes
longer than the queue lasts leaves a gap; the status line counts them,
and the worker then keeps more queued, up to 120 ms, coming back down
after a few seconds without one. Faster than normal, paused or
replaying, the page asks for frames itself, without sound.

For a game on several discs, open the first disc's files, and the others'
at the same time or later. *Disc*, beside the speed, changes discs at any
time: the lid opens for a few seconds, then closes on the disc picked, as
a player would swap them. Recordings keep the changes, so replays and
builds follow them.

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

## Recordings and misses

Play is recorded from power-on. When code that was not compiled runs, or
the game stops with an error, the page lists the misses and the recording.
*Download* saves them: put them in `recordings/<console>/<library id>/` and [build](./building.md)
again.

A PlayStation or Nintendo 64 module also keeps the 4 KiB pages of RAM its
missed code ran from, in the misses file, so the build compiles that code from them
without a recording; a recording is only kept for an error. Each download
is its own misses file, named by when its first miss happened. Keep them
all, as you would recordings: a file's pages are the only copy of that
code.
