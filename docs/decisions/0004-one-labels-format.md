# 4. Read only hoist's own labels format

Status: Accepted, 2026-12-19. Merged by `hoist build` since [23](0023-one-command-one-folder.md)

## Context

Labels say where a game's code is. Some games have disassemblies whose symbols
give the same, and hoist read one such format, RGBDS's `.sym`, and kept the URL
it came from.

## Decision

hoist reads only `hoist-labels`. A disassembly is converted to it once, outside
the tool, and merged with `hoist add --labels`.

## Alternatives

- **Import each disassembler's format:** every console has its own, and each
  importer is code to keep for something done once per game.

## Consequences

- One parser and one format, for every console.
- A new disassembly needs a throwaway script.

The format is in [Libraries and misses](../src/content/docs/reference/labels.md).

## Revisit if

Converting disassemblies becomes routine.
