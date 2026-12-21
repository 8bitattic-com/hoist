---
title: Playing and recording
description: Run a module in the test host and feed what it learns back into builds.
sidebar:
  order: 2
---

Open `web/index.html` straight from disk and open a module (for a
PlayStation game, then the disc's `.bin` files). Saves stay in the browser.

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

A PlayStation module also keeps the 4 KiB pages of RAM its missed code ran
from, in the misses file, so the build compiles that code from them
without a recording; a recording is only kept for an error. Each download
is its own misses file, named by when its first miss happened. Keep them
all, as you would recordings: a file's pages are the only copy of that
code.
