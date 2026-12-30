# 12. Keep games' libraries out of the repository

Status: Accepted, 2026-12-23. Where a library is changed with
[23](0023-one-command-one-folder.md)

## Context

The repository held a `library/` of labels for each game. Labels are only
addresses, but [code in RAM](0010-compile-ram-code-on-every-console.md) needs
pages too, and those hold the game's own bytes, which can't be published. Without
them, a PlayStation or Nintendo 64 game's labels do little.

## Decision

A library is the user's data, not source. Its files are beside the ROM, with the
ROM's name (`game.labels`, `game.pages`), and hoist finds them from the ROM's path.
There is no default folder.

## Alternatives

- **Commit labels, ignore pages:** a fresh clone would build slow versions of the
  very games that need a library most.
- **Commit where on the disc each page came from:** found nearly all the code of
  four PlayStation games we tried, but 6% of Porsche Challenge's, and Ocarina of
  Time's only after unpacking its files.
- **A library folder given by an option:** one more thing to pass, when the ROM's
  name says it.

## Consequences

- Nothing in the repository comes from a game, and `.gitignore` keeps it so.
- Nobody gets a head start from us: every game is learned from play, or from a
  labels file.
- Libraries need backing up, as they are the only record of what play found.

## Revisit if

Pages can be recreated from the ROM or disc for nearly every game.
