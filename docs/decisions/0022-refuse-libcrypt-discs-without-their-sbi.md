# 22. Refuse to build a LibCrypt game without its .sbi

Status: Accepted, 2026-12-30

## Context

LibCrypt, on many European PlayStation games from late 1998 on, keeps a key in
the disc's subchannel, which a `.bin` file doesn't hold. A dump has it in a
separate `.sbi` file. Without it the game starts and plays, then crashes or
stops at a check that can be hours in, which looks like a bug of ours.

Nothing in the `.bin` file marks a protected disc.

## Decision

`hoist build` stops when a protected disc has no `.sbi` beside its cue sheet.
It knows them by serial number, from redump.org's list, kept in
`hoist-ps1-build`. The list only decides that error: the emulated drive follows
any disc's `.sbi`, listed or not.

## Alternatives

- **Only warn:** easy to miss, and the module it leaves is broken.
- **Patch the check out of games:** needs a patch for each game, and changes what
  it runs.
- **Refuse every European disc without an `.sbi`:** most have no protection, so
  have none to give.

## Consequences

- A list of games is in the source, though nothing else is specific to a game.
- Two serial numbers were sold both with the protection and without. They are
  left out of the list, so a protected copy of those without its `.sbi` still
  builds.

## Revisit if

Dumps come in a form that holds the subchannel.
