# 13. Never run the game to build it

Status: Accepted, 2026-12-24. Learned from by `hoist build` since
[23](0023-one-command-one-folder.md)

## Context

Builds used to run the game on the interpreter to find code: first with random
buttons, then from recordings of play, and last just booting it. That was slow. Of
the 193 seconds Metal Gear Solid took to build, about 79 went on booting its discs and
finding code. By then modules reported what they missed, pages of RAM included.

## Decision

A build only reads: the ROM or disc, and the game's library. What it can't find
that way is learned from play, with `hoist learn`. Recordings and replays are
gone.

## Alternatives

- **Boot the game in the build:** a faster first play, for a slower build every
  time after.
- **Replay recorded buttons:** a recording holds none of the game's bytes, but the
  build must play all of it, and a change in timing can send it off course.

## Consequences

- A build depends only on its inputs, and about 600 lines went.
- A new game's first play is slow where code runs from RAM. One play and one
  `hoist learn` put it right:

| ms a frame | New | Learned once |
| --- | --- | --- |
| Crash Bandicoot | 11.6 | 2.7 |
| Super Mario 64 | 66.8 | 11.4 |
| Ocarina of Time | 41.8 | 9.0 |

- A PlayStation game's boot program is read from its disc, so it isn't slow from
  the very start.

## Revisit if

First plays matter more than they do now.
