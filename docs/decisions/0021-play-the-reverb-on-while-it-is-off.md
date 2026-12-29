# 21. Play the PlayStation's reverb buffer on while the reverb is off

Status: Accepted, 2026-12-29

## Context

A game can switch the reverb off. The sound chip then stops writing the reverb's
buffer in sound RAM, but goes on playing what is there, over and over. Some games
switch it off while the end of the BIOS's startup sound is in the buffer, and
that repeats until they set the chip up. It sounds like a bug, and we had
silenced it as one.

nugget's `revread` test, recorded from a console, shows that a console plays the
buffer on, and DuckStation does too.

## Decision

Do as the console does: the buffer plays on. The drive takes the times measured on
consoles, because how loud the repeat is depends on how far the BIOS's sound has
faded when a game starts.

## Alternatives

- **Silence the reverb while it is off:** nicer at the start of those games, but
  not what a console does, and Giftscop needs the buffer to be heard.
- **Silence only the BIOS's sound:** nothing marks it as the BIOS's, so it would
  take a guess, or a rule for particular games, which we don't make.

## Consequences

- Five of the eleven games we tried repeat the end of the BIOS's sound quietly as
  they start. This is not a bug to fix.
- A drive that starts games sooner makes the repeat louder, so a change to its
  timing needs a listen.

## Revisit if

A recording of a console starting one of those games doesn't have the repeat.
