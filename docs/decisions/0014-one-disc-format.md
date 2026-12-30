# 14. One disc format of our own, loaded in pieces

Status: Accepted, 2026-12-27. Packing PlayStation discs, loading them in pieces
and loading paths are built. [23](0023-one-command-one-folder.md) put the index and
loading paths in the module

## Context

A PlayStation disc is up to about 700 MB, and a PlayStation 2's up to 8.5 GB.
Downloading or caching a whole one in a browser doesn't scale. Each disc console
also has its own dump formats, some with dozens of files to a disc.

## Decision

hoist will have one format for every console with a disc, and existing formats
will only be inputs to it.

- **Data:** chunks compressed separately, fetched as the game needs them. One file
  for each disc, under one index for the game.
- **Loading paths:** learned from play, in a file of their own. They are only hints,
  so a bad one can slow a game but not break it.
- **Copy protection:** in the module, as the emulated drive has to act on it.
- **Caching:** never whole discs. What to cache waits until we have recorded what
  games read.

## Alternatives

- **CHD:** the closest, and it took 12 discs from 7,546 to 3,992 MB. But its blocks
  are small for loading over a network, browsers would need a decoder for it, and
  we couldn't choose compression by chunk or put chunks in another order. Still a
  good input to accept.
- **ISO:** loses a PlayStation disc's CD audio and streamed sectors.
- **RVZ, CSO:** each serves one or two consoles.
- **One compressed file for the whole disc:** can't be read in pieces.

## Consequences

- Loading can improve without repacking discs or rebuilding modules.
- Players needn't see that a game has several discs. The emulated drive still has
  them, as games check for the lid and the right disc.
- Unpacked discs must match their dump byte for byte, so that SHA-1s and libraries
  still match.
- A jump to a part not yet loaded will pause the game.

## Revisit if

Recorded reads show that games jump about too much to load ahead.
