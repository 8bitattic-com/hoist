// What the page keeps between visits, by key, in this browser's IndexedDB:
// saves, and the files for the next build.

const Store = {
  // The database, once first asked for.
  db: null,

  open() {
    this.db ??= new Promise((resolve, reject) => {
      const opening = indexedDB.open("hoist", 1);
      opening.onupgradeneeded = () => opening.result.createObjectStore("kept");
      opening.onsuccess = () => resolve(opening.result);
      opening.onerror = () => {
        // To try again next time.
        this.db = null;
        reject(opening.error);
      };
    });
    return this.db;
  },

  // Does `ask` of the kept values. `answer` picks what to give, once it is done.
  async run(mode, ask, answer = () => {}) {
    const db = await this.open();
    return new Promise((resolve, reject) => {
      const transaction = db.transaction("kept", mode);
      const request = ask(transaction.objectStore("kept"));
      transaction.oncomplete = () => resolve(answer(request));
      transaction.onabort = () => reject(transaction.error);
      // Now, not once the page has heard of the request: it may be closing.
      if (mode === "readwrite") transaction.commit();
    });
  },

  // Undefined if there is none.
  get(key) { return this.run("readonly", (kept) => kept.get(key), (request) => request.result); },
  // Fails if there is no room.
  put(key, value) { return this.run("readwrite", (kept) => kept.put(value, key)); },
  remove(key) { return this.run("readwrite", (kept) => kept.delete(key)); },
};
