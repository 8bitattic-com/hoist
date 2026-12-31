// The page's copy of the game's saves: what the worker sends when a slot
// changes, stored now and then.
class Saves {
  constructor(info) {
    this.info = info;
    // Slots changed since they were last stored, and what is being stored.
    this.changed = new Map();
    this.storing = new Map();
  }

  key(slot) {
    // A save of another layout stays where it is, and isn't loaded.
    const { console, sha1, saves } = this.info;
    const { version } = saves.find((s) => s.slot === slot);
    return `${console}:${sha1}:save${slot}${version > 1 ? `:v${version}` : ""}`;
  }

  // The stored saves, as [slot, bytes] pairs, to load before init.
  async stored() {
    const slots = this.info.saves.map((s) => s.slot);
    const saves = await Promise.all(slots.map(async (slot) => [slot, await Store.get(this.key(slot))]));
    return saves.filter(([, data]) => data);
  }

  // A slot the game changed.
  note(slot, data) { this.changed.set(slot, data); }

  // Stores every slot changed since it was last stored. One that can't be
  // is kept to try again. Returns whether all of them were stored.
  async persist() {
    const stored = [...this.changed].map(async ([slot, data]) => {
      // It is on its way already.
      if (this.storing.get(slot)?.data !== data) this.storing.set(slot, { data, done: Store.put(this.key(slot), data) });
      const { done } = this.storing.get(slot);
      try {
        await done;
        if (this.changed.get(slot) === data) this.changed.delete(slot);
        return true;
      } catch (err) {
        console.error(`save ${slot} wasn't stored: ${err?.message}`);
        return false;
      } finally {
        if (this.storing.get(slot)?.done === done) this.storing.delete(slot);
      }
    });
    return (await Promise.all(stored)).every(Boolean);
  }
}
