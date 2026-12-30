# 23. Build a game with one command, from one folder to another

Status: Accepted, 2026-12-30

## Context

A PlayStation game took four commands: `learn` for its misses, `pack` for its
discs, `map` for the recordings of what it read, and `build`. Each wrote its files
beside the ROM, so what players load was mixed with what builds need, and an index
or disc map could be out of step with the discs or module next to it.

## Decision

`hoist build <game folder>` does all of it, for one game.

- **Folders:** in the game's own, `bios`, `misses`, `library` and `publish`. An
  option puts any of them elsewhere. `publish` holds what players load and nothing
  else.
- **Misses:** every file from every player goes in one folder, in any order. The
  build tells what each is, and which game's, from what is in it.
- **In the module:** the packed discs' index and the disc map, as custom sections.
  They change when the module or discs do, and are small beside them.
- **The disc map** says what followed what, without counts, so that merging the
  same recording twice changes nothing and needs no list of recordings.
- **All or nothing:** what is published is replaced once the whole build has worked.

## Alternatives

- **A command for each step:** quicker to make a new disc map alone, but four things
  to run in the right order.
- **A folder for each console, with every game in it:** a build then has to say
  which game's files are which, by name.
- **Separate index and map files:** a map could then change without a build. But a
  player has to load both and check that they match, and a build takes a minute or
  two.
- **A map with counts, to load the likeliest first:** what one player often does
  isn't what the next one will, and each recording must then be counted only once.
- **Moving older libraries into place:** they are the only record of what play
  found, so hoist says where they go and the user moves them.

## Consequences

- A new disc map needs a build. Discs that haven't changed aren't packed again.
- There is no command to unpack a packed game: keep the dump.
- Everything a build reads can come from different places, as on a build server.

## Revisit if

Games are published so often that a build for a new disc map costs too much.
