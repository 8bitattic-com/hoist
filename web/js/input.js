// Player input: keyboard, gamepads and the motion sensor, as a button mask
// in the bit order of the module's port 0 buttons, and a value for each of
// its axes.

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

// Where each axis a module may declare comes from, by its name: a gamepad
// axis (the right stick), a key for each direction, and the device's
// motion sensor (acceleration in g, with x towards the screen's right and y
// towards its top).
const AXES = {
  tilt_x: { pad: 2, keys: ["KeyJ", "KeyL"], motion: (g) => -g.x },
  tilt_y: { pad: 3, keys: ["KeyI", "KeyK"], motion: (g) => g.y },
};
// An axis value of AXIS_FULL is full deflection (for a tilt, on its side).
const AXIS_FULL = 32767;
// Keys tilt halfway; a stick within DEAD_ZONE of centre counts as centred.
const KEY_DEFLECTION = 0.5;
const DEAD_ZONE = 0.15;

class Controls {
  constructor(port) {
    this.buttons = port?.buttons ?? [];
    this.axisNames = port?.axes ?? [];
    this.pad = this.buttons.includes("x") ? PAD_FOUR : PAD;
    this.keys = 0;
    this.axisKeys = new Set();
    // The latest motion sensor reading, once the device has sent one.
    this.motion = null;
    if (this.axisNames.some((n) => AXES[n]?.motion)) this.listenForMotion();
  }

  listenForMotion() {
    window.addEventListener("devicemotion", (e) => {
      const a = e.accelerationIncludingGravity;
      if (a?.x == null || a?.y == null) return;
      // Turned to the screen's orientation.
      const t = ((screen.orientation?.angle ?? 0) * Math.PI) / 180;
      const [c, s] = [Math.cos(t), Math.sin(t)];
      this.motion = { x: (a.x * c - a.y * s) / 9.81, y: (a.x * s + a.y * c) / 9.81 };
    });
    // iOS asks the player first, and only from a click or key press.
    const motion = window.DeviceMotionEvent;
    if (motion?.requestPermission) {
      const once = () => motion.requestPermission().catch(() => {});
      window.addEventListener("pointerdown", once, { once: true });
    }
  }

  bit(name) {
    const i = this.buttons.indexOf(name);
    return i < 0 ? 0 : 1 << i;
  }

  // Updates the held keys; returns false if the key is not a game input.
  key(code, down) {
    if (this.axisNames.some((n) => AXES[n]?.keys.includes(code))) {
      if (down) this.axisKeys.add(code);
      else this.axisKeys.delete(code);
      return true;
    }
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

  // Each axis's value: keys or a stick if either is pushed, otherwise the
  // motion sensor.
  axes() {
    return this.axisNames.map((name) => {
      const src = AXES[name];
      if (!src) return 0;
      const [neg, pos] = src.keys;
      let v = ((this.axisKeys.has(pos) ? 1 : 0) - (this.axisKeys.has(neg) ? 1 : 0)) * KEY_DEFLECTION;
      for (const pad of gamepads()) {
        const x = pad.axes[src.pad] ?? 0;
        if (Math.abs(x) > DEAD_ZONE && Math.abs(x) > Math.abs(v)) v = x;
      }
      if (v === 0 && this.motion && src.motion) v = src.motion(this.motion);
      return Math.round(Math.max(-4, Math.min(4, v)) * AXIS_FULL);
    });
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
