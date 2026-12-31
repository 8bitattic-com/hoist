// Player input: keyboard, gamepads and the motion sensor, as a button mask
// in the bit order of a module's controller's buttons, and a value for each
// of its axes. The keyboard and the first gamepad play the first controller,
// the second gamepad the second, and so on (with one controller, every gamepad
// plays it). A gamepad keeps its player when another is unplugged.

const KEYS = {
  ArrowRight: "right", ArrowLeft: "left", ArrowUp: "up", ArrowDown: "down",
  KeyX: "a", KeyZ: "b", KeyS: "x", KeyA: "y", KeyQ: "l", KeyW: "r", Digit1: "l2", Digit2: "r2",
  Digit3: "l3", Digit4: "r3", KeyM: "analog",
  Enter: "start", Backspace: "select", ShiftRight: "select",
  // A Nintendo 64's Z and C buttons.
  KeyD: "z", KeyI: "c_up", KeyK: "c_down", KeyJ: "c_left", KeyL: "c_right",
  // A Mega Drive's C and Mode buttons; its Z is D.
  KeyC: "c", KeyN: "mode",
};
// Standard gamepad mapping (https://w3c.github.io/gamepad/#remapping).
const PAD = {
  0: "a", 1: "b", 4: "l", 5: "r", 8: "select", 9: "start", 12: "up", 13: "down", 14: "left", 15: "right",
};
// For a pad with four face buttons, by where each is: B at the bottom, A on
// the right, Y on the left and X at the top, with the shoulder buttons, the
// sticks' buttons and the centre button (a DualShock's Analog button).
const PAD_FOUR = {
  ...PAD, 0: "b", 1: "a", 2: "y", 3: "x", 6: "l2", 7: "r2", 10: "l3", 11: "r3", 16: "analog",
};
// For a Nintendo 64 controller: A at the bottom and B on the left, the
// other two face buttons C-down and C-left, the triggers Z. The right
// stick is the four C buttons (in `mask`).
const PAD_N64 = { ...PAD, 0: "a", 2: "b", 1: "c_down", 3: "c_left", 6: "z", 7: "z" };
// For a Mega Drive controller: A, B and C along the left, bottom and right,
// with X, Y and Z on the left shoulder, the top and the right shoulder.
const PAD_GENESIS = { ...PAD, 2: "a", 0: "b", 1: "c", 4: "x", 3: "y", 5: "z", 8: "mode" };

// Where each axis a module may declare comes from, by its name: a gamepad
// axis, a key for each direction (moving the axis `keyed` of the way), and
// the device's motion sensor (acceleration in g, with x towards the
// screen's right and y towards its top). Sticks' y is down.
const AXES = {
  tilt_x: { pad: 2, keys: ["KeyJ", "KeyL"], keyed: 0.5, motion: (g) => -g.x },
  tilt_y: { pad: 3, keys: ["KeyI", "KeyK"], keyed: 0.5, motion: (g) => g.y },
  lx: { pad: 0, keys: ["ArrowLeft", "ArrowRight"], keyed: 1 },
  ly: { pad: 1, keys: ["ArrowUp", "ArrowDown"], keyed: 1 },
  rx: { pad: 2, keys: ["KeyJ", "KeyL"], keyed: 1 },
  ry: { pad: 3, keys: ["KeyI", "KeyK"], keyed: 1 },
};
// An axis value of AXIS_FULL is full deflection (for a tilt, on its side).
const AXIS_FULL = 32767;
// A stick within DEAD_ZONE of centre counts as centred.
const DEAD_ZONE = 0.15;

class Controls {
  // The controller as hoist_info describes it, which player's it is, from
  // 0, and how many there are.
  constructor({ number, buttons, axes, motors }, player, players) {
    this.controller = number;
    this.buttons = buttons;
    this.axisNames = axes;
    this.motors = motors;
    const has = (name) => this.buttons.includes(name);
    this.pad = has("c") ? PAD_GENESIS : has("x") ? PAD_FOUR : has("c_up") ? PAD_N64 : PAD;
    this.player = player;
    this.players = players;
    this.keys = 0;
    this.held = new Set();
    // The left stick moves the d-pad, unless the controller has a stick of its own.
    this.stickPad = !this.axisNames.includes("lx");
    // The latest motion sensor reading, once the device has sent one.
    this.motion = null;
    // Ends the listening for it.
    this.closed = new AbortController();
    if (this.axisNames.some((n) => AXES[n]?.motion)) this.listenForMotion();
  }

  close() {
    this.closed.abort();
  }

  listenForMotion() {
    const { signal } = this.closed;
    window.addEventListener("devicemotion", (e) => {
      const a = e.accelerationIncludingGravity;
      if (a?.x == null || a?.y == null) return;
      // Turned to the screen's orientation (`screen` alone is host.js's).
      const t = ((window.screen.orientation?.angle ?? 0) * Math.PI) / 180;
      const [c, s] = [Math.cos(t), Math.sin(t)];
      this.motion = { x: (a.x * c - a.y * s) / 9.81, y: (a.x * s + a.y * c) / 9.81 };
    }, { signal });
    // iOS asks the player first, and only from a click or key press.
    const motion = window.DeviceMotionEvent;
    if (motion?.requestPermission) {
      const once = () => motion.requestPermission().catch(() => {});
      window.addEventListener("pointerdown", once, { once: true, signal });
    }
  }

  bit(name) {
    const i = this.buttons.indexOf(name);
    return i < 0 ? 0 : 1 << i;
  }

  // Updates the held keys; returns false if the key is not a game input.
  // Only the first player has the keyboard.
  key(code, down) {
    if (this.player !== 0) return false;
    const axis = this.axisNames.some((n) => AXES[n]?.keys.includes(code));
    if (axis) {
      if (down) this.held.add(code);
      else this.held.delete(code);
    }
    const name = KEYS[code];
    const bit = name ? this.bit(name) : 0;
    if (bit) this.keys = down ? this.keys | bit : this.keys & ~bit;
    return axis || bit !== 0;
  }

  // Lets go of every key.
  release() {
    this.keys = 0;
    this.held.clear();
  }

  // The gamepads playing this controller.
  gamepads() {
    const pads = gamepads();
    return this.players > 1 ? pads.filter((p) => p.index === seats[this.player]) : pads;
  }

  // What is held on it, as GameModule.runFrame takes it.
  input() {
    return { number: this.controller, buttons: this.mask(), axes: this.axes() };
  }

  mask() {
    let m = this.keys;
    for (const pad of this.gamepads()) {
      for (const [i, name] of Object.entries(this.pad)) if (pad.buttons[i]?.pressed) m |= this.bit(name);
      if (this.pad === PAD_N64) {
        const [, , cx = 0, cy = 0] = pad.axes;
        if (cx < -0.5) m |= this.bit("c_left");
        if (cx > 0.5) m |= this.bit("c_right");
        if (cy < -0.5) m |= this.bit("c_up");
        if (cy > 0.5) m |= this.bit("c_down");
      }
      if (!this.stickPad) continue;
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
      let v = ((this.held.has(pos) ? 1 : 0) - (this.held.has(neg) ? 1 : 0)) * src.keyed;
      for (const pad of this.gamepads()) {
        const x = pad.axes[src.pad] ?? 0;
        if (Math.abs(x) > DEAD_ZONE && Math.abs(x) > Math.abs(v)) v = x;
      }
      if (v === 0 && this.motion && src.motion) v = src.motion(this.motion);
      return Math.round(Math.max(-4, Math.min(4, v)) * AXIS_FULL);
    });
  }
}

// The gamepad of each player (its `index`, or null), when there are several:
// a new one takes the first player without.
const seats = [];

function gamepads() {
  const pads = (navigator.getGamepads?.() ?? []).filter(Boolean);
  for (const [player, index] of seats.entries()) if (!pads.some((p) => p.index === index)) seats[player] = null;
  for (const { index } of pads) {
    if (seats.includes(index)) continue;
    const free = seats.indexOf(null);
    seats[free < 0 ? seats.length : free] = index;
  }
  return pads;
}

// Shakes the players' gamepads as their controllers do (GameModule.rumble's
// `shaking`), if they can. A controller with one motor shakes both of a
// gamepad's.
function rumble(players, shaking) {
  for (const controls of players) {
    const strengths = shaking.find((s) => s.number === controls.controller)?.strengths;
    if (!strengths) continue;
    const of = (name) => strengths[Math.max(0, controls.motors.indexOf(name))];
    for (const pad of controls.gamepads()) {
      pad.vibrationActuator?.playEffect?.("dual-rumble", {
        duration: 50, strongMagnitude: of("large"), weakMagnitude: of("small"),
      }).catch(() => {});
    }
  }
}
