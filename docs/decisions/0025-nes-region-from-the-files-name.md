# 25. Take a NES game's region from its file's name

Status: Accepted, 2026-12-31. Adds to [5](0005-one-model-of-each-console.md)

## Context

PAL or NTSC comes from the game's region ([5](0005-one-model-of-each-console.md)),
which other consoles' ROMs say. NES ROMs don't. A dump's NES 2.0 header can, but
most dumps have the older iNES header, whose field for it nobody fills in.
European games then ran a fifth fast, with high music.

## Decision

A NES 2.0 header says the region. Without one, the ROM file's name does, by the
places No-Intro puts in it: `(Europe)` is PAL, `(USA, Europe)` is NTSC. A name
that says nothing is NTSC. This is for the NES only.

`hoist build` writes the region into the header of the ROM the module embeds, so
that the build and the module agree, whatever the file or its library is called
later.

## Alternatives

- **An option of `hoist build`:** turned down in 5, and every build would have to
  be given it again.
- **A list of PAL games:** every one would have to be known.
- **The game's title, which the module has:** the library keeps the title a game
  was first built with, and it is there to be shown.

## Consequences

- A European game's file has to be named as such.
- Building the same ROM under another name can give another module. The header
  isn't part of the ROM's SHA-1, so its library, misses and saves stay the same.

## Revisit if

Dumps with NES 2.0 headers become the usual ones.
