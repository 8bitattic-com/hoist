# 24. Give controllers fixed numbers, apart from ports

Status: Accepted, 2026-12-31

## Context

Input went to ports, one controller to each. A multitap puts four or five in one
port, a host has to be able to plug one in while the game runs, and players have to
be numbered across the ports.

## Decision

A port is a socket, and has a list of devices the host can plug into it. A device has
controllers, and input, rumble and unplugging go to a controller by number.

A controller's number belongs to its place: the port it is reached through, and
where in that port's adapter. It is the same whatever else is plugged in. So numbers
have gaps: a PlayStation's second pad is controller 4, whether the first port has a
multitap or a pad. Players are the controllers there are, in order of number.

What is held and what is unplugged is kept by number, also while that place isn't
there, and through a reset.

## Alternatives

- **Number the controllers that are there, from 0:** no gaps, but plugging a multitap
  into port 1 would make player 2 player 5. Input on its way to the module would
  reach another player, and every host would have to renumber at the same moment as
  the module.
- **Address them by port and place in it:** says the same with two numbers in every
  call. A host would still need an order for its players.
- **Always have a multitap in, with a port for each of its places:** no devices to
  choose, but it says a console has eight ports, and games that find a multitap can
  behave differently for a single player.

## Consequences

- A host shouldn't take a controller's number for the player's.
- A console's numbers can't change once hosts rely on them, so leave room for the
  largest adapter each port takes.
- A mouse or light gun is another device of its port, in the place of the pad.

The interface is in [Game module interface](../src/content/docs/reference/module-interface.md).

## Revisit if

An adapter takes more controllers than its port has numbers.
