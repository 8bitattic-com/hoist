// Plays a published game in Node, through the web player's own code for
// modules and discs, with no window, sound or clock:
//
//   node play.js <web/js> <game.wasm> <frames> <threads> <misses.json>
//
// Prints a line for each frame, with its picture's size and shape and the SHA-1s
// of the picture and the sound, and writes the misses. What is pressed is up to the
// frame's number: `pressed` in module.rs has to be the same.
"use strict";
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");
const { createHash } = require("node:crypto");
const { Worker } = require("node:worker_threads");

const [web, wasm, frames, threads, misses] = process.argv.slice(2);

// Scripts of a page, which see each other's names.
for (const name of ["module.js", "packed.js", "disc.js"]) {
  const file = path.join(web, name);
  vm.runInThisContext(fs.readFileSync(file, "utf8"), { filename: file });
}
const { GameModule, Disc, moduleImports, pluggedIn } = vm.runInThisContext("({ GameModule, Disc, moduleImports, pluggedIn })");

// A helper thread: hoistHelper, in Node's kind of worker.
const HELPER = `"use strict";
const { module, memory, tid, arg } = require("node:worker_threads").workerData;
${moduleImports}
new WebAssembly.Instance(module, moduleImports(memory, null)).exports.wasi_thread_start(tid, arg);`;
let helpers = 0;
const spawn = (module, memory, tid, arg) => {
  helpers++;
  new Worker(HELPER, { eval: true, workerData: { module, memory, tid, arg } });
};

const sha1 = (view) => createHash("sha1").update(view).digest("hex");

async function main() {
  const game = await GameModule.load(new Uint8Array(fs.readFileSync(wasm)), spawn);
  const has = game.setThreads(Number(threads));
  if (has !== Number(threads) || helpers !== has - 1) throw new Error(`${has} threads, ${helpers} of them started here`);
  let discs = [];
  if (game.info.media) {
    const folder = path.dirname(wasm);
    const files = fs.readdirSync(folder).map(async (name) => {
      const file = path.join(folder, name);
      return new File([await fs.openAsBlob(file)], name);
    });
    discs = Disc.open(game, await Promise.all(files));
  }
  game.init();
  const controllers = pluggedIn(game.info.ports);
  // Emptied and filled again, a port is as it was. A device it hasn't got
  // changes nothing.
  game.info.ports.forEach(({ devices }, port) => [-1, 0, devices.length].forEach((device) => game.plug(port, device)));
  const out = [];
  for (let f = 0; f < Number(frames); f++) {
    const input = controllers.map(({ number, buttons, axes }) => ({
      number,
      buttons: f % 20 < 10 && buttons.length ? 1 << Math.floor(f / 20) % buttons.length : 0,
      axes: axes.map(() => (f % 20 < 10 ? 20000 : 0)),
    }));
    let done = game.runFrame({ input });
    while (!done) {
      const { first, count } = game.mediaWanted();
      const disc = discs[game.mediaDisc()];
      if (!disc) throw new Error(`frame ${f}: the game reads disc ${game.mediaDisc()}, which isn't there`);
      await disc.ready(first);
      game.supplyMedia(first, disc.take(first, count));
      done = game.resume();
    }
    const { pixels, width, height } = game.videoView();
    const samples = game.audioView() ?? new Float32Array();
    out.push(`${width}x${height} ${game.aspect()} ${sha1(pixels)} ${sha1(samples)}\n`);
  }
  fs.writeFileSync(misses, JSON.stringify(game.misses()));
  await new Promise((done) => process.stdout.write(out.join(""), done));
}

main().then(() => process.exit(0), (err) => {
  console.error(err);
  process.exit(1);
});
