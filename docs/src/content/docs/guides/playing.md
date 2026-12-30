---
title: Playing
description: Run a module in the test host and feed what it learns back into builds.
sidebar:
  order: 2
---

`web/` is a test host: a page that runs any module, for trying builds. Serve
it:

```sh
cargo run --release -p hoist-cli -- serve web
```

then open http://localhost:8064/ (`--port` picks another) and open a module.
For a PlayStation game, then open the disc's `.bin` files, all of them if it
has several, or all the files [`hoist pack`](./building.md#packing-discs) made of
the game. They are read as the game asks, never copied.

## A folder of games

```sh
cargo run --release -p hoist-cli -- serve --games ~/roms web
```

*Games* then lists every module in the folder and the folders in it. A
PlayStation game's disc is loaded in pieces as the game asks, if it is
[packed](./building.md#packing-discs), with its `.index` beside the module and
named like it. Otherwise open its files as above. The server gives out only
modules and packed discs, never ROMs or BIOSes, and only to this computer.
Without `--games`, *Games* isn't there.

To try a slower connection, `--delay 80 --speed 10` has each request for a disc
wait 80 ms, and everything it loads come at 10 Mbit/s. The status line counts the
waits long enough to hear. The game stands still in each, so a slow connection
can't make it go wrong. If the connection is lost it waits until it is back.

`?game=games/psx/game.wasm` after the page's address opens a module at once. It
can be on another server, if that lets other sites read its files (CORS), and
answers range requests for discs.

## Running a game

*Speed* runs the game up to 16 times faster, or as fast as the computer can;
sound is off above normal speed.

For a game on several discs, open the first disc's files, and the others'
at the same time or later. *Disc*, beside the speed, changes discs at any
time: the lid opens for a few seconds, then closes on the disc picked, as
a player would swap them. *Lid open* leaves it open.

The page has to be served, not opened from disk: modules run on several
threads, which share memory, and a browser only lets a page do that when it is
served with [the headers](../reference/module-interface.md) `hoist serve` sends.
Current Chrome, Edge, Firefox and Safari do, on desktop and mobile (Safari from
16.4, on iOS too, for drawing from a worker).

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

| Key | Game Boy Advance | Master System / Game Gear | Mega Drive |
| --- | --- | --- | --- |
| Arrows | D-pad | D-pad | D-pad |
| X | A | 2 | A |
| Z | B | 1 | B |
| C | | | C |
| S, A, D | | | X, Y, Z |
| Q, W | L, R | | |
| Enter | Start | Pause, or the Game Gear's Start | Start |
| Backspace, Right Shift | Select | | |
| N | | | Mode |

| Key | The player |
| --- | --- |
| P | Pause |
| F | Full screen |
| Tab, held | Run as fast as the computer can |

The game also pauses while its tab is out of sight.

A gamepad works too, beside the keyboard. On a console with several controller
ports the first plays player 1, and each one after it the next player.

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

On a Mega Drive, a gamepad's left, bottom and right face buttons are A, B and
C, and the left shoulder, the top button and the right shoulder are X, Y and Z.

Games on a cartridge with a tilt sensor (Kirby Tilt 'n' Tumble) are tilted
with I, J, K and L (halfway), a gamepad's right stick, or by tilting a
phone or tablet with a motion sensor.

## Misses

When code the build did not compile runs, on the module's interpreter, the page
lists these misses under *For the next build*. *Download* saves them as a
misses file, and *Clear* empties the list once you have it. The list is kept
until then, through reloads and new builds.

Keep these files in any folder, for any number of games, then add a game's to its
library and [build](./building.md) it again:

```sh
cargo run --release -p hoist-cli -- learn --delete game.gbc misses
cargo run --release -p hoist-cli -- build game.gbc
```

Both need the console's BIOS too for a PlayStation or Game Boy Advance game, the
one it was built with: add `--bios <file>`.

`learn` looks for the game's files in the last folder and every folder in it,
matching them by the ROM's SHA-1. It refuses those that are damaged or name
code the game can't run, and adds the rest to the game's
[library](../reference/labels.md), `game.labels` and `game.pages`.

The files it used are no longer needed, and `--delete` deletes them once the
library has what they held. Refused files and other games' are never deleted.

Until they are learned from, misses files hold the only copy of the RAM code
they found. After that the library does, so back it up.

## Disc reads

For a game on a disc, *Download disc reads* saves which sectors the game has
read since it started, in order and with the frame it asked in. It is kept only
while the game is open. Sectors a game reads again soon after aren't in it, as
the module still has them.

Keep these recordings in any folder, then add them to the
[packed](./building.md#packing-discs) game's
[disc map](../reference/disc-format.md#the-disc-map):

```sh
cargo run --release -p hoist-cli -- map --delete game.index reads
```

It writes `game.discmap` beside the index, and a player that loads the disc over
a network then loads ahead by it, from the next time the game is opened. Neither
the module nor the discs need making again. The more of a game its recordings
cover, the fewer waits. Each counts once, and other games' are left alone. As
with `learn`, `--delete` deletes those it used.

## Saves

A module keeps what the game's console would:

| Console | Saves |
| --- | --- |
| Game Boy, NES, Super NES, Master System, Game Gear, Mega Drive, Game Boy Advance | The cartridge's save memory, and its clock |
| Nintendo 64 | The cartridge's save memory, and a [Controller Pak](../compatibility/nintendo-64.md#controllers-and-saves) for each controller |
| PlayStation | Two memory cards |

The page stores them when they change, in the browser's local storage under the
ROM's SHA-1, so they outlast a new build. Each game has its own Controller Paks
and memory cards. The page can't export saves or import them.

Local storage holds about 5 MB for all games together, with the misses not yet
cleared. When a save doesn't fit, the page says so and keeps trying until
clearing misses makes room.

## How the player works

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
draws with WebGL2, which looks the same. `?screen=webgl2` (or `webgpu`, `2d`)
after the page's address tries that one first.

With WebGPU or WebGL2, a module can do some of its own drawing on the GPU
(level 1; the title line says so). The Nintendo 64's VI does. `?gpu=0`
keeps modules off the GPU, and `?check` compares each picture a module
draws on the GPU with the one it makes itself, warning in the console of
any that differ (`screen.checks` counts them).
