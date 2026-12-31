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

// The page's copy of the game's saves: what the worker sends when a slot
// changes, stored now and then.
class Saves {
  constructor(info) {
    this.info = info;
    this.slots = info.saves.map((s) => s.slot);
    // Slots changed since they were last stored.
    this.changed = new Map();
  }

  key(slot, game = this.info.sha1) {
    // A save of another layout stays where it is, and isn't loaded.
    const { version } = this.info.saves.find((s) => s.slot === slot);
    return `hoist:${this.info.console}:${game}:save${slot}${version > 1 ? `:v${version}` : ""}`;
  }

  // The stored saves, as [slot, bytes] pairs, to load before init. One that
  // can't be read is left out, and stays stored until the game saves again.
  stored() {
    return this.slots.flatMap((slot) => {
      // Saves from before modules had their ROM's SHA-1 are under the title.
      const stored = localStorage.getItem(this.key(slot)) ?? localStorage.getItem(this.key(slot, this.info.title));
      try {
        return stored ? [[slot, base64.decode(stored)]] : [];
      } catch (err) {
        console.error(`save ${slot} in local storage is damaged: ${err.message}`);
        return [];
      }
    });
  }

  // A slot the game changed.
  note(slot, data) { this.changed.set(slot, data); }

  // Stores every slot changed since it was last stored. Local storage may
  // be full: a slot that doesn't fit is kept to try again. Returns whether
  // all are stored.
  persist() {
    for (const [slot, data] of this.changed) {
      try {
        localStorage.setItem(this.key(slot), base64.encode(data));
        this.changed.delete(slot);
      } catch { /* still in `changed` */ }
    }
    return this.changed.size === 0;
  }
}
