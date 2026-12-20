// Player input: keyboard and gamepads, as a button mask in the
// bit order of the module's port 0 buttons.

const KEYS = {
  ArrowRight: "right", ArrowLeft: "left", ArrowUp: "up", ArrowDown: "down",
  KeyX: "a", KeyZ: "b", KeyS: "x", KeyA: "y", KeyQ: "l", KeyW: "r", Digit1: "l2", Digit2: "r2",
  Enter: "start", Backspace: "select", ShiftRight: "select",
};
// Standard gamepad mapping (https://w3c.github.io/gamepad/#remapping).
const PAD = { 0: "a", 1: "b", 8: "select", 9: "start", 12: "up", 13: "down", 14: "left", 15: "right" };
// For a pad with four face buttons, by where each is: B at the bottom, A on
// the right, Y on the left and X at the top, with the shoulder buttons.
const PAD_FOUR = { ...PAD, 0: "b", 1: "a", 2: "y", 3: "x", 4: "l", 5: "r", 6: "l2", 7: "r2" };

class Controls {
  constructor(buttons) {
    this.buttons = buttons;
    this.pad = buttons.includes("x") ? PAD_FOUR : PAD;
    this.keys = 0;
  }

  bit(name) {
    const i = this.buttons.indexOf(name);
    return i < 0 ? 0 : 1 << i;
  }

  // Updates the held keys; returns false if the key is not a game button.
  key(code, down) {
    const name = KEYS[code];
    if (!name) return false;
    this.keys = down ? this.keys | this.bit(name) : this.keys & ~this.bit(name);
    return true;
  }

  mask() {
    let m = this.keys;
    for (const pad of gamepads()) {
      for (const [i, name] of Object.entries(this.pad)) if (pad.buttons[i]?.pressed) m |= this.bit(name);
      const [x = 0, y = 0] = pad.axes;
      if (x < -0.5) m |= this.bit("left");
      if (x > 0.5) m |= this.bit("right");
      if (y < -0.5) m |= this.bit("up");
      if (y > 0.5) m |= this.bit("down");
    }
    return m;
  }
}

function gamepads() {
  return (navigator.getGamepads?.() ?? []).filter(Boolean);
}

// Plays port 0's rumble strength on every gamepad that can vibrate.
function rumble(strength) {
  for (const pad of gamepads()) {
    pad.vibrationActuator?.playEffect?.("dual-rumble", {
      duration: 50, strongMagnitude: strength, weakMagnitude: strength,
    }).catch(() => {});
  }
}
