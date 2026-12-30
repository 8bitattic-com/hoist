// A packed game's data files at their addresses, read as byte ranges.

// A failed request is tried again until it works or isn't wanted: after half
// a second, then twice as long each time, up to four seconds. One that nothing
// has come from for ten seconds has failed.
const REMOTE_RETRY_MS = 500;
const REMOTE_RETRY_MOST_MS = 4000;
const REMOTE_SILENCE_MS = 10000;

class RemoteFiles {
  // The files' addresses, by number.
  constructor(urls) {
    this.urls = urls;
    // Chunks asked for since the last requests went out, and the requests
    // still coming: { file, parts (those not here yet, in order), abort (of
    // the latest try) }.
    this.queue = [];
    this.requests = new Set();
    // Called when nothing is asked for or coming any more.
    this.onidle = null;
  }

  get idle() { return !this.queue.length && !this.requests.size; }

  // The bytes of `chunk`, as they are in its file.
  read(chunk) {
    return new Promise((resolve, reject) => {
      // Chunks asked for together go out together.
      if (!this.queue.length) queueMicrotask(() => this.send());
      this.queue.push({ chunk, resolve, reject });
    });
  }

  // Gives up requests that have none of these chunks, so that they don't
  // hold up one that does.
  only(chunks) {
    for (const request of this.requests) {
      if (request.parts.some(({ chunk }) => chunks.includes(chunk))) continue;
      this.fail(request, new Error("no longer wanted"));
      request.abort?.abort();
    }
  }

  // Requests the chunks in the queue, with one request for those that are
  // one after the other in a file.
  send() {
    let request = null, end = 0;
    for (const part of this.queue.splice(0)) {
      const { file, offset, length } = part.chunk;
      if (request?.file !== file || offset !== end) {
        request = { file, parts: [], abort: null };
        this.requests.add(request);
        // Once the whole queue is in requests.
        queueMicrotask(this.load.bind(this, request));
      }
      request.parts.push(part);
      end = offset + length;
    }
  }

  fail(request, err) {
    this.done(request);
    for (const { reject } of request.parts.splice(0)) reject(err);
  }

  async load(request) {
    for (let wait = REMOTE_RETRY_MS; request.parts.length; wait = Math.min(wait * 2, REMOTE_RETRY_MOST_MS)) {
      try {
        await this.receive(request);
      } catch (err) {
        if (err.final) return this.fail(request, err);
        if (request.parts.length) await new Promise((resolve) => setTimeout(resolve, wait));
      }
    }
    this.done(request);
  }

  done(request) {
    // After whoever waited for its chunks, who may ask for more.
    if (this.requests.delete(request)) setTimeout(() => this.idle && this.onidle?.());
  }

  // Gets what is left of a request, handing over each chunk once it is here.
  async receive(request) {
    const { file, parts } = request;
    const abort = request.abort = new AbortController();
    let silence;
    const heard = () => {
      clearTimeout(silence);
      silence = setTimeout(() => abort.abort(), REMOTE_SILENCE_MS);
    };
    heard();
    try {
      await this.receiveParts(file, parts, abort, heard);
    } finally {
      clearTimeout(silence);
    }
  }

  // `heard` is called whenever something comes.
  async receiveParts(file, parts, abort, heard) {
    const { offset } = parts[0].chunk;
    const last = parts.at(-1).chunk;
    const response = await fetch(this.urls[file], {
      headers: { Range: `bytes=${offset}-${last.offset + last.length - 1}` },
      signal: abort.signal,
      // Browsers have requests for one address wait for each other if they
      // may be cached.
      cache: "no-store",
    });
    if (response.status !== 206) {
      abort.abort();
      const { status } = response;
      const err = new Error(status === 200 ? "its server can't send part of a file" : `its server answered ${status}`);
      err.final = status < 500 && status !== 408 && status !== 429;
      throw err;
    }
    const reader = response.body.getReader();
    let bytes = null, have = 0;
    while (parts.length) {
      const { done, value } = await reader.read();
      if (done) throw new Error("the connection was cut");
      heard();
      // What came can end one chunk, and have others whole.
      for (let at = 0; at < value.length && parts.length;) {
        const { chunk, resolve } = parts[0];
        bytes ??= new Uint8Array(chunk.length);
        const piece = value.subarray(at, at + chunk.length - have);
        bytes.set(piece, have);
        at += piece.length;
        have += piece.length;
        if (have < chunk.length) break;
        parts.shift();
        resolve(bytes);
        bytes = null;
        have = 0;
      }
    }
  }
}
