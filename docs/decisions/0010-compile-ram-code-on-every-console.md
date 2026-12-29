# 10. Compile code in RAM on every console

Status: Accepted, 2026-12-22. [20](0020-interpret-sound-processors.md) leaves
out the sound processors.

## Context

An address in RAM holds different code at different times, so a label can't stand
for it. The PlayStation and Nintendo 64 run nearly all their code from RAM, so
their modules kept the pages it ran from. On the Game Boy and NES it is a few
instructions a frame, and it stayed on the interpreter.

## Decision

Every console's module keeps the pages of RAM its interpreter ran code from, and
every console's build compiles them. A new console isn't done until it has been
checked for code in RAM, code that rewrites itself, and how the module picks
between versions of a page.

## Alternatives

- **Only where a profile shows it matters:** less work, but consoles would then
  differ in what learning can do, and whatever handles misses files would have to
  know which.

## Consequences

- Playing, learning and building again work alike on every console.
- Compiled code from RAM runs only while RAM holds the words it was compiled from,
  which has to be checked, and cheaply.
- Code that rewrites itself would fill a library, so copies and versions are
  capped.
- Pages hold the game's own bytes, which is one reason for
  [decision 12](0012-libraries-outside-the-repository.md).

[How it works](../src/content/docs/internals/how-it-works.md#code-in-ram) has the
details.

## Revisit if

A console turns up that can't run code from RAM.
