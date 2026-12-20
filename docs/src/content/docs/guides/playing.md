---
title: Playing and recording
description: Run a module in the test host and feed what it learns back into builds.
sidebar:
  order: 2
---

Open `web/index.html` straight from disk and open a module (for a
PlayStation game, then the disc's `.bin` files). Saves stay in the browser.

## Controls

| Key | Game Boy / NES | Super NES | PlayStation |
| --- | --- | --- | --- |
| Arrows | D-pad | D-pad | D-pad |
| X | A | A | circle |
| Z | B | B | cross |
| Enter | Start | Start | Start |
| Backspace, Right Shift | Select | Select | Select |
| S | | X | triangle |
| A | | Y | square |
| Q | | L | L1 |
| W | | R | R1 |
| 1, 2 | | | L2, R2 |

A gamepad works too.

Games on a cartridge with a tilt sensor (Kirby Tilt 'n' Tumble) are tilted
with I, J, K and L (halfway), a gamepad's right stick, or by tilting a
phone or tablet with a motion sensor.

## Recordings and misses

Play is recorded from power-on. When code that was not compiled runs, or
the game stops with an error, the page lists the misses and the recording.
*Download* saves them: put them in `recordings/<library id>/` and [build](./building.md)
again.
