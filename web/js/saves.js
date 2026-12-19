// Save data, kept in this browser's local storage as base64.

const base64 = {
  encode(bytes) {
    let bin = "";
    for (let i = 0; i < bytes.length; i += 0x8000) bin += String.fromCharCode(...bytes.subarray(i, i + 0x8000));
    return btoa(bin);
  },
  decode(text) {
    return Uint8Array.from(atob(text), (c) => c.charCodeAt(0));
  },
};

class Saves {
  constructor(game) {
    this.game = game;
    this.slots = game.info.saves.map((s) => s.slot);
  }

  key(slot) {
    const { info } = this.game;
    return `hoist:${info.console}:${info.title}:save${slot}`;
  }

  // Loads stored saves into the module. Call before init.
  restore() {
    for (const slot of this.slots) {
      const stored = localStorage.getItem(this.key(slot));
      if (stored) this.game.loadSave(slot, base64.decode(stored));
    }
  }

  // Stores every slot the module reports as changed.
  persist() {
    for (const slot of this.slots) {
      if (!this.game.saveDirty(slot)) continue;
      const data = this.game.save(slot);
      if (data) localStorage.setItem(this.key(slot), base64.encode(data));
    }
  }
}
