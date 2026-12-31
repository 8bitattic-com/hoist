// The screen: a worker of its own draws the game's frames on the page's
// canvas (handed over as an OffscreenCanvas), with WebGPU where the browser
// has it, else WebGL2, else a 2D canvas. The game's worker writes each frame
// into shared memory (FrameShare) and the screen's worker draws the newest
// at the display's rate, so the page is not in the way of either, and
// frames are scaled on the GPU to the canvas's real pixels.

// Frames in shared memory, from the game's worker (writing) to the
// screen's (reading): three slots, so the writer always has one that is
// neither the newest nor being read. Self-contained: both workers run it
// from its source text.
class FrameShare {
  // Header (Int32): the newest slot (-1: none yet), the slot being read
  // (-1: none), then each slot's width, height and frame number.
  static HEADER = 64;

  // `frames` is the number of the last frame written, to one this replaces.
  static create(bytes, frames = 0) {
    const share = new FrameShare(new SharedArrayBuffer(FrameShare.HEADER + 3 * bytes));
    share.frames = frames;
    Atomics.store(share.head, 0, -1);
    Atomics.store(share.head, 1, -1);
    return share;
  }

  constructor(buffer) {
    this.buffer = buffer;
    this.head = new Int32Array(buffer, 0, FrameShare.HEADER / 4);
    this.capacity = (buffer.byteLength - FrameShare.HEADER) / 3;
    this.frames = 0;
  }

  fits(bytes) { return bytes <= this.capacity; }

  slot(n, bytes) { return new Uint8Array(this.buffer, FrameShare.HEADER + n * this.capacity, bytes); }

  // Writes a frame of RGBA `pixels`.
  write(pixels, width, height) {
    const newest = Atomics.load(this.head, 0), reading = Atomics.load(this.head, 1);
    let n = 0;
    while (n === newest || n === reading) n++;
    this.slot(n, pixels.length).set(pixels);
    this.head[2 + 3 * n] = width;
    this.head[3 + 3 * n] = height;
    this.head[4 + 3 * n] = ++this.frames;
    Atomics.store(this.head, 0, n);
  }

  // The newest frame, { pixels, width, height, number }, held for reading
  // until `done`; or null if there is none yet.
  read() {
    for (;;) {
      const n = Atomics.load(this.head, 0);
      if (n < 0) return null;
      Atomics.store(this.head, 1, n);
      // The writer may have started on this slot before it was marked: it
      // only does once a newer frame is out, so take that one instead.
      if (Atomics.load(this.head, 0) !== n) continue;
      const width = this.head[2 + 3 * n], height = this.head[3 + 3 * n];
      return { pixels: this.slot(n, width * height * 4), width, height, number: this.head[4 + 3 * n] };
    }
  }

  done() { Atomics.store(this.head, 1, -1); }
}

// The screen's worker. Self-contained: it runs from its own source text.
function hoistScreen() {
  // Sharp bilinear scaling: each texel a solid block, blended only across
  // the boundary between two, so pixels stay crisp at any size. `src` is
  // the picture's size, `dst` the canvas's.
  const WGSL = `
    struct Sizes { src: vec2f, dst: vec2f };
    @group(0) @binding(0) var frame: texture_2d<f32>;
    @group(0) @binding(1) var linear: sampler;
    @group(0) @binding(2) var<uniform> sizes: Sizes;
    struct Out { @builtin(position) pos: vec4f, @location(0) uv: vec2f };
    @vertex fn vs(@builtin(vertex_index) i: u32) -> Out {
      let p = vec2f(f32((i << 1u) & 2u), f32(i & 2u));
      var o: Out;
      o.pos = vec4f(p * 2.0 - 1.0, 0.0, 1.0);
      o.uv = vec2f(p.x, 1.0 - p.y);
      return o;
    }
    @fragment fn fs(v: Out) -> @location(0) vec4f {
      let texel = v.uv * sizes.src;
      let scale = max(floor(sizes.dst / sizes.src), vec2f(1.0));
      let region = 0.5 - 0.5 / scale;
      let d = fract(texel) - 0.5;
      let f = (d - clamp(d, -region, region)) * scale + 0.5;
      return textureSample(frame, linear, (floor(texel) + f) / sizes.src);
    }`;
  const GLSL_VERTEX = `#version 300 es
    out vec2 uv;
    void main() {
      vec2 p = vec2(float((gl_VertexID << 1) & 2), float(gl_VertexID & 2));
      uv = vec2(p.x, 1.0 - p.y);
      gl_Position = vec4(p * 2.0 - 1.0, 0.0, 1.0);
    }`;
  const GLSL_FRAGMENT = `#version 300 es
    precision highp float;
    uniform sampler2D frame;
    uniform vec2 src;
    uniform vec2 dst;
    in vec2 uv;
    out vec4 color;
    void main() {
      vec2 texel = uv * src;
      vec2 scale = max(floor(dst / src), vec2(1.0));
      vec2 region = 0.5 - 0.5 / scale;
      vec2 d = fract(texel) - 0.5;
      vec2 f = (d - clamp(d, -region, region)) * scale + 0.5;
      color = texture(frame, (floor(texel) + f) / src);
    }`;

  // The GPU ring's commands and texture formats (hoist_core::gpu).
  const GPU = {
    HEADER: 4, WRAP: 0, TEXTURE: 1, WRITE_TEXTURE: 2, UNIFORMS: 3, DRAW: 4, PRESENT: 5, FRAME: 6,
    RGBA8: 1, R16UI: 2, R32UI: 3,
  };
  const texelBytes = (format) => (format === GPU.R16UI ? 2 : 4);
  // The texture a level-0 frame is uploaded to: no module uses this id.
  const FRAME_TEXTURE = -1;

  // Each backend draws on the canvas, and runs a module's GPU work up to
  // its `level`, through the same few operations: textures and uniform
  // buffers by id, the module's `shaders`, `draw` (a pass of one over a
  // texture), `present` (the texture to show), `submit` (the frame's
  // work is all there), `redraw` (show the presented texture at the
  // canvas's size) and `readback` (a texture's RGBA, for checking). One
  // that loses its graphics device calls `lost(message, ready)`, with a
  // promise of when it can be made again.
  async function webgpu(canvas, lost) {
    const adapter = await navigator.gpu?.requestAdapter();
    const device = await adapter?.requestDevice();
    if (!device) return null;
    device.addEventListener("uncapturederror", (e) => postMessage({ type: "error", message: `WebGPU: ${e.error.message}` }));
    const context = canvas.getContext("webgpu");
    const format = navigator.gpu.getPreferredCanvasFormat();
    context.configure({ device, format, alphaMode: "opaque" });
    const module = device.createShaderModule({ code: WGSL });
    const presenter = device.createRenderPipeline({
      layout: "auto",
      vertex: { module, entryPoint: "vs" },
      fragment: { module, entryPoint: "fs", targets: [{ format }] },
    });
    const sampler = device.createSampler({ magFilter: "linear", minFilter: "linear" });
    const sizes = device.createBuffer({ size: 16, usage: GPUBufferUsage.UNIFORM | GPUBufferUsage.COPY_DST });
    const FORMATS = { [GPU.RGBA8]: "rgba8unorm", [GPU.R16UI]: "r16uint", [GPU.R32UI]: "r32uint" };
    let resources = new Map(), pipelines = [], shown = null, encoder = null;
    // Queue writes run before commands submitted after them, so the
    // commands recorded so far go first.
    const submit = () => {
      if (encoder) device.queue.submit([encoder.finish()]);
      encoder = null;
    };
    const presentGroups = new WeakMap();
    device.lost.then((info) => lost(info.message, Promise.resolve()));
    return {
      name: "WebGPU",
      level: 1,
      reset() {
        for (const r of resources.values()) (r.texture ?? r.buffer).destroy();
        resources = new Map();
        pipelines = [];
        shown = null;
      },
      shaders(list) {
        pipelines = list.map((s) => {
          const m = device.createShaderModule({ code: s.wgsl });
          return device.createRenderPipeline({
            layout: "auto",
            vertex: { module: m, entryPoint: s.vertex },
            fragment: { module: m, entryPoint: s.fragment, targets: [{ format: "rgba8unorm" }] },
          });
        });
      },
      texture(id, width, height, f) {
        const r = resources.get(id);
        if (r?.width === width && r.height === height && r.format === f) return;
        r?.texture.destroy();
        const usage = GPUTextureUsage.TEXTURE_BINDING | GPUTextureUsage.COPY_DST | GPUTextureUsage.COPY_SRC
          | (f === GPU.RGBA8 ? GPUTextureUsage.RENDER_ATTACHMENT : 0);
        resources.set(id, { texture: device.createTexture({ size: [width, height], format: FORMATS[f], usage }), width, height, format: f });
      },
      writeTexture(id, x, y, width, height, bytes) {
        const r = resources.get(id);
        if (!r) return;
        submit();
        device.queue.writeTexture({ texture: r.texture, origin: [x, y] }, bytes,
          { bytesPerRow: width * texelBytes(r.format) }, [width, height]);
      },
      uniforms(id, bytes) {
        let r = resources.get(id);
        const size = Math.ceil(bytes.length / 16) * 16;
        if (r?.size !== size) {
          r?.buffer.destroy();
          r = { buffer: device.createBuffer({ size, usage: GPUBufferUsage.UNIFORM | GPUBufferUsage.COPY_DST }), size };
          resources.set(id, r);
        }
        submit();
        device.queue.writeBuffer(r.buffer, 0, bytes);
      },
      draw(shader, target, ids) {
        const pipeline = pipelines[shader], t = resources.get(target);
        if (!pipeline || !t) return;
        const entries = ids.map((id, binding) => {
          const r = resources.get(id);
          return { binding, resource: r.texture ? r.texture.createView() : { buffer: r.buffer } };
        });
        encoder ??= device.createCommandEncoder();
        const pass = encoder.beginRenderPass({
          colorAttachments: [{ view: t.texture.createView(), loadOp: "clear", storeOp: "store" }],
        });
        pass.setPipeline(pipeline);
        pass.setBindGroup(0, device.createBindGroup({ layout: pipeline.getBindGroupLayout(0), entries }));
        pass.draw(3);
        pass.end();
      },
      present(id) { shown = resources.get(id) ?? null; },
      submit,
      redraw() {
        if (!shown) return;
        device.queue.writeBuffer(sizes, 0, new Float32Array([shown.width, shown.height, canvas.width, canvas.height]));
        let group = presentGroups.get(shown.texture);
        if (!group) {
          group = device.createBindGroup({
            layout: presenter.getBindGroupLayout(0),
            entries: [
              { binding: 0, resource: shown.texture.createView() },
              { binding: 1, resource: sampler },
              { binding: 2, resource: { buffer: sizes } },
            ],
          });
          presentGroups.set(shown.texture, group);
        }
        const e = device.createCommandEncoder();
        const pass = e.beginRenderPass({
          colorAttachments: [{ view: context.getCurrentTexture().createView(), loadOp: "clear", storeOp: "store" }],
        });
        pass.setPipeline(presenter);
        pass.setBindGroup(0, group);
        pass.draw(3);
        pass.end();
        device.queue.submit([e.finish()]);
      },
      async readback(id) {
        const r = resources.get(id);
        if (!r) return null;
        const row = Math.ceil((r.width * 4) / 256) * 256;
        const buffer = device.createBuffer({ size: row * r.height, usage: GPUBufferUsage.COPY_DST | GPUBufferUsage.MAP_READ });
        encoder ??= device.createCommandEncoder();
        encoder.copyTextureToBuffer({ texture: r.texture }, { buffer, bytesPerRow: row }, [r.width, r.height]);
        submit();
        await buffer.mapAsync(GPUMapMode.READ);
        const mapped = new Uint8Array(buffer.getMappedRange());
        const out = new Uint8Array(r.width * r.height * 4);
        for (let y = 0; y < r.height; y++) out.set(mapped.subarray(y * row, y * row + r.width * 4), y * r.width * 4);
        buffer.destroy();
        return out;
      },
    };
  }

  function webgl2(canvas, lost) {
    const gl = canvas.getContext("webgl2", { alpha: false, antialias: false, depth: false });
    if (!gl) return null;
    const compile = (vertex, fragment) => {
      const program = gl.createProgram();
      for (const [type, source] of [[gl.VERTEX_SHADER, vertex], [gl.FRAGMENT_SHADER, fragment]]) {
        const s = gl.createShader(type);
        gl.shaderSource(s, source);
        gl.compileShader(s);
        if (!gl.getShaderParameter(s, gl.COMPILE_STATUS)) throw new Error(gl.getShaderInfoLog(s));
        gl.attachShader(program, s);
      }
      gl.linkProgram(program);
      if (!gl.getProgramParameter(program, gl.LINK_STATUS)) throw new Error(gl.getProgramInfoLog(program));
      return program;
    };
    const presenter = compile(GLSL_VERTEX, GLSL_FRAGMENT);
    const src = gl.getUniformLocation(presenter, "src"), dst = gl.getUniformLocation(presenter, "dst");
    gl.bindVertexArray(gl.createVertexArray());
    gl.pixelStorei(gl.UNPACK_ALIGNMENT, 1);
    gl.pixelStorei(gl.PACK_ALIGNMENT, 1);
    const fbo = gl.createFramebuffer();
    // Internal format, format, type and array for each texture format.
    const FORMATS = {
      [GPU.RGBA8]: [gl.RGBA8, gl.RGBA, gl.UNSIGNED_BYTE, Uint8Array],
      [GPU.R16UI]: [gl.R16UI, gl.RED_INTEGER, gl.UNSIGNED_SHORT, Uint16Array],
      [GPU.R32UI]: [gl.R32UI, gl.RED_INTEGER, gl.UNSIGNED_INT, Uint32Array],
    };
    let resources = new Map(), programs = [], shown = null;
    canvas.addEventListener("webglcontextlost", (e) => {
      e.preventDefault(); // Or it is never restored.
      lost(e.statusMessage, new Promise((resolve) => canvas.addEventListener("webglcontextrestored", resolve, { once: true })));
    }, { once: true });
    return {
      name: "WebGL2",
      level: 1,
      reset() {
        for (const r of resources.values()) r.texture ? gl.deleteTexture(r.texture) : gl.deleteBuffer(r.buffer);
        for (const p of programs) gl.deleteProgram(p.program);
        resources = new Map();
        programs = [];
        shown = null;
      },
      // GLSL ES 3.00 has no binding numbers: each binding's names are
      // pointed at its number, as a texture unit or uniform block binding.
      shaders(list) {
        programs = list.map((s) => {
          const program = compile(s.glsl.vertex, s.glsl.fragment);
          gl.useProgram(program);
          for (const b of s.glsl.bindings) {
            for (const name of b.names) {
              if (b.kind === "uniform") {
                const block = gl.getUniformBlockIndex(program, name);
                if (block !== gl.INVALID_INDEX) gl.uniformBlockBinding(program, block, b.binding);
              } else {
                const at = gl.getUniformLocation(program, name);
                if (at) gl.uniform1i(at, b.binding);
              }
            }
          }
          return { program, kinds: new Map(s.glsl.bindings.map((b) => [b.binding, b.kind])) };
        });
      },
      texture(id, width, height, f) {
        const r = resources.get(id);
        if (r?.width === width && r.height === height && r.format === f) return;
        if (r) gl.deleteTexture(r.texture);
        const texture = gl.createTexture();
        gl.bindTexture(gl.TEXTURE_2D, texture);
        gl.texStorage2D(gl.TEXTURE_2D, 1, FORMATS[f][0], width, height);
        // Integer textures can't be filtered.
        const filter = f === GPU.RGBA8 ? gl.LINEAR : gl.NEAREST;
        for (const [k, v] of [
          [gl.TEXTURE_MIN_FILTER, filter], [gl.TEXTURE_MAG_FILTER, filter],
          [gl.TEXTURE_WRAP_S, gl.CLAMP_TO_EDGE], [gl.TEXTURE_WRAP_T, gl.CLAMP_TO_EDGE],
        ]) gl.texParameteri(gl.TEXTURE_2D, k, v);
        resources.set(id, { texture, width, height, format: f });
      },
      writeTexture(id, x, y, width, height, bytes) {
        const r = resources.get(id);
        if (!r) return;
        const [, format, type, Array] = FORMATS[r.format];
        gl.bindTexture(gl.TEXTURE_2D, r.texture);
        gl.texSubImage2D(gl.TEXTURE_2D, 0, x, y, width, height, format, type,
          new Array(bytes.buffer, bytes.byteOffset, bytes.length / Array.BYTES_PER_ELEMENT));
      },
      uniforms(id, bytes) {
        let r = resources.get(id);
        if (!r) resources.set(id, (r = { buffer: gl.createBuffer() }));
        gl.bindBuffer(gl.UNIFORM_BUFFER, r.buffer);
        gl.bufferData(gl.UNIFORM_BUFFER, bytes, gl.DYNAMIC_DRAW);
      },
      draw(shader, target, ids) {
        const p = programs[shader], t = resources.get(target);
        if (!p || !t) return;
        gl.bindFramebuffer(gl.FRAMEBUFFER, fbo);
        gl.framebufferTexture2D(gl.FRAMEBUFFER, gl.COLOR_ATTACHMENT0, gl.TEXTURE_2D, t.texture, 0);
        gl.viewport(0, 0, t.width, t.height);
        gl.useProgram(p.program);
        ids.forEach((id, binding) => {
          const r = resources.get(id);
          if (p.kinds.get(binding) === "uniform") {
            gl.bindBufferBase(gl.UNIFORM_BUFFER, binding, r.buffer);
          } else {
            gl.activeTexture(gl.TEXTURE0 + binding);
            gl.bindTexture(gl.TEXTURE_2D, r.texture);
          }
        });
        gl.drawArrays(gl.TRIANGLES, 0, 3);
        gl.activeTexture(gl.TEXTURE0);
        gl.bindFramebuffer(gl.FRAMEBUFFER, null);
      },
      present(id) { shown = resources.get(id) ?? null; },
      submit() {},
      redraw() {
        if (!shown) return;
        gl.viewport(0, 0, canvas.width, canvas.height);
        gl.useProgram(presenter);
        gl.activeTexture(gl.TEXTURE0);
        gl.bindTexture(gl.TEXTURE_2D, shown.texture);
        gl.uniform2f(src, shown.width, shown.height);
        gl.uniform2f(dst, canvas.width, canvas.height);
        gl.drawArrays(gl.TRIANGLES, 0, 3);
      },
      async readback(id) {
        const r = resources.get(id);
        if (!r) return null;
        const out = new Uint8Array(r.width * r.height * 4);
        gl.bindFramebuffer(gl.FRAMEBUFFER, fbo);
        gl.framebufferTexture2D(gl.FRAMEBUFFER, gl.COLOR_ATTACHMENT0, gl.TEXTURE_2D, r.texture, 0);
        gl.readPixels(0, 0, r.width, r.height, gl.RGBA, gl.UNSIGNED_BYTE, out);
        gl.bindFramebuffer(gl.FRAMEBUFFER, null);
        return out;
      },
    };
  }

  // Shows RGBA textures at their own size; the page's CSS scales them.
  // Runs no module work.
  function canvas2d(canvas) {
    const ctx = canvas.getContext("2d");
    if (!ctx) return null;
    const textures = new Map();
    let shown = null;
    return {
      name: "2D",
      level: 0,
      fixedSize: true,
      reset() { textures.clear(); shown = null; },
      texture(id, width, height) {
        const t = textures.get(id);
        if (t?.image.width !== width || t.image.height !== height) textures.set(id, { image: new ImageData(width, height) });
      },
      writeTexture(id, x, y, width, height, bytes) {
        const t = textures.get(id);
        if (t && x === 0 && y === 0 && width === t.image.width) t.image.data.set(bytes.subarray(0, width * height * 4));
      },
      present(id) { shown = textures.get(id) ?? null; },
      submit() {},
      redraw() {
        if (!shown) return;
        if (canvas.width !== shown.image.width || canvas.height !== shown.image.height) {
          canvas.width = shown.image.width;
          canvas.height = shown.image.height;
        }
        ctx.putImageData(shown.image, 0, 0);
      },
    };
  }

  // Tries each backend in turn, from `first` (a name, to test one).
  async function pick(canvas, first) {
    const all = [["webgpu", webgpu], ["webgl2", webgl2], ["2d", canvas2d]];
    const from = Math.max(0, all.findIndex(([name]) => name === first));
    for (const [name, make] of all.slice(from)) {
      try {
        const again = async () => make(canvas, (message, ready) => remake(again, message, ready));
        const backend = await again();
        if (backend) return backend;
        postMessage({ type: "skipped", message: `${name}: not available` });
      } catch (err) {
        postMessage({ type: "skipped", message: `${name}: ${err.message}` });
      }
    }
    throw new Error("the canvas has no context to draw with");
  }

  let canvas = null, backend = null, share = null, port = null;
  // The frame last drawn, the canvas size the page last asked for, and
  // whether the canvas needs drawing again.
  let shown = 0, size = null, dirty = false;
  // A module drawing on the GPU: its memory, the ring there, and whether
  // to check its pictures against the ones it shares (`check`).
  let gpu = null;

  // Compiles the module's shaders, once there is a backend to.
  const prepare = () => {
    if (!gpu || !backend) return;
    try {
      backend.shaders(gpu.shaders);
    } catch (err) {
      gpu = null;
      postMessage({ type: "error", message: `the module's shaders: ${err.message}` });
    }
  };

  // The backend lost its graphics device: makes it `again` once it is
  // `ready`, trying until it works. Every frame stands alone, so the next
  // one puts the picture back.
  const remake = async (again, message, ready) => {
    backend = null;
    postMessage({ type: "lost", message });
    await ready;
    while (!backend) {
      // A pause first: a device in trouble may be lost again at once.
      await new Promise((resolve) => setTimeout(resolve, 1000));
      backend = await again().catch(() => null);
    }
    shown = 0;
    prepare();
    postMessage({ type: "backend", name: backend.name, level: backend.level });
  };

  // Copies out of shared memory, which GPU uploads may not read.
  let staging = new Uint8Array(0);
  const copyOut = (source) => {
    if (staging.length < source.length) staging = new Uint8Array(Math.max(source.length, staging.length * 2));
    const out = staging.subarray(0, source.length);
    out.set(source);
    return out;
  };
  const next = self.requestAnimationFrame ? (f) => requestAnimationFrame(f) : (f) => setTimeout(f, 16);

  // Sizes the canvas to the largest of the picture's shape that fits the
  // space the page has for it, in device pixels.
  const resize = () => {
    if (!size || backend.fixedSize) return false;
    const { width, height, aspect } = size;
    const w = Math.max(1, Math.round(Math.min(width, height * aspect)));
    const h = Math.max(1, Math.round(Math.min(height, width / aspect)));
    if (canvas.width === w && canvas.height === h) return false;
    canvas.width = w;
    canvas.height = h;
    return true;
  };

  // Runs the newest frame of GPU work the module has put in its ring, and
  // passes over the ones before it: each frame stands alone, and only one
  // can be shown each time the display refreshes.
  const drain = () => {
    if (!gpu) return;
    const buffer = gpu.memory.buffer;
    if (gpu.buffer !== buffer) {
      gpu.buffer = buffer;
      gpu.words = new Uint32Array(buffer, gpu.ring.ptr, gpu.ring.bytes / 4);
      gpu.head = new Int32Array(buffer, gpu.ring.ptr, GPU.HEADER);
    }
    const w = gpu.words, size = w[2];
    const write = Atomics.load(gpu.head, 0);
    // Where the newest frame starts: after the frame before it.
    let read = Atomics.load(gpu.head, 1), newest = -1;
    for (let at = read, start = read; at !== write;) {
      if (w[GPU.HEADER + at] === GPU.WRAP) {
        if (start === at) start = 0;
        at = 0;
        continue;
      }
      const op = w[GPU.HEADER + at];
      at = (at + w[GPU.HEADER + at + 1]) % size;
      if (op === GPU.FRAME) {
        newest = start;
        start = at;
      }
    }
    if (newest < 0) return;
    read = newest;
    while (read !== write) {
      const at = GPU.HEADER + read, op = w[at];
      if (op === GPU.WRAP) {
        read = 0;
        continue;
      }
      const len = w[at + 1];
      const bytes = (from, n) => copyOut(new Uint8Array(buffer, gpu.ring.ptr + (at + from) * 4, n));
      switch (op) {
        case GPU.TEXTURE:
          gpu.formats.set(w[at + 2], w[at + 5]);
          backend.texture(w[at + 2], w[at + 3], w[at + 4], w[at + 5]);
          break;
        case GPU.WRITE_TEXTURE: {
          const [id, x, y, width, height] = w.subarray(at + 2, at + 7);
          backend.writeTexture(id, x, y, width, height, bytes(7, width * height * texelBytes(gpu.formats.get(id))));
          break;
        }
        case GPU.UNIFORMS:
          backend.uniforms(w[at + 2], bytes(3, (len - 3) * 4));
          break;
        case GPU.DRAW:
          backend.draw(w[at + 2], w[at + 3], Array.from(w.subarray(at + 5, at + 5 + w[at + 4])));
          break;
        case GPU.PRESENT:
          gpu.presented = w[at + 2];
          backend.present(gpu.presented);
          break;
        case GPU.FRAME:
          backend.submit();
          dirty = true;
          if (gpu.check) check(w[at + 2]);
          break;
      }
      read = (read + len) % size;
    }
    Atomics.store(gpu.head, 1, read);
  };

  // Compares frame `number`'s picture, as the GPU drew it, with the one
  // the module made itself, if that is the one shared.
  const check = (number) => {
    const frame = share?.read();
    if (!frame) return;
    if (frame.number !== number) {
      share.done();
      return;
    }
    const expected = frame.pixels.slice();
    share.done();
    backend.readback(gpu.presented).then((got) => {
      const pixels = expected.length / 4;
      let differ = 0;
      if (got?.length !== expected.length) {
        differ = pixels;
      } else {
        for (let i = 0; i < expected.length; i += 4) {
          if (got[i] !== expected[i] || got[i + 1] !== expected[i + 1]
            || got[i + 2] !== expected[i + 2] || got[i + 3] !== expected[i + 3]) differ++;
        }
      }
      postMessage({ type: "check", number, pixels, differ });
    });
  };

  const tick = () => {
    // First, so that no error below ends the loop.
    next(tick);
    if (!backend) return;
    if (gpu) {
      drain();
    } else {
      const frame = share?.read();
      if (frame && frame.number !== shown) {
        const pixels = copyOut(frame.pixels);
        share.done();
        shown = frame.number;
        backend.texture(FRAME_TEXTURE, frame.width, frame.height, GPU.RGBA8);
        backend.writeTexture(FRAME_TEXTURE, 0, 0, frame.width, frame.height, pixels);
        backend.present(FRAME_TEXTURE);
        backend.submit();
        dirty = true;
      } else if (frame) {
        share.done();
      }
    }
    if (resize()) dirty = true;
    if (dirty) backend.redraw();
    dirty = false;
  };

  onmessage = async ({ data }) => {
    switch (data.type) {
      case "canvas":
        canvas = data.canvas;
        try {
          backend = await pick(canvas, data.first);
          postMessage({ type: "backend", name: backend.name, level: backend.level });
          next(tick);
        } catch (err) {
          postMessage({ type: "failed", message: err.message });
        }
        break;
      // A new game: its worker talks to the screen through `port`.
      case "source":
        port?.close();
        port = data.port;
        share = null;
        shown = 0;
        gpu = null;
        backend?.reset();
        port.onmessage = ({ data: msg }) => {
          switch (msg.type) {
            // Shared frames: the pictures (at level 0), or the ones to
            // check the GPU's against.
            case "share":
              share = new FrameShare(msg.share);
              shown = 0;
              break;
            // The module draws on the GPU: where its ring is, and its shaders.
            case "gpu":
              gpu = {
                memory: msg.memory, ring: msg.ring, check: msg.check, formats: new Map(), buffer: null,
                shaders: JSON.parse(msg.shaders).shaders,
              };
              prepare();
              break;
          }
        };
        break;
      case "size":
        size = data;
        break;
    }
  };
}

// The page's side of the screen.
class Screen {
  // Starts the screen's worker on `canvas`. `first` names a backend to try
  // before the others ("webgpu", "webgl2" or "2d"), for testing them.
  constructor(canvas, first) {
    const source = `"use strict";\n${FrameShare}\n(${hoistScreen})();\n`;
    this.worker = new Worker(URL.createObjectURL(new Blob([source], { type: "text/javascript" })));
    this.backend = null;
    this.onbackend = null;
    // The GPU level the screen can offer a module, once it knows; fails if
    // there is no way to draw.
    let offer, fail;
    this.ready = new Promise((resolve, reject) => { [offer, fail] = [resolve, reject]; });
    this.ready.catch((err) => console.error(`screen: ${err.message}`));
    this.worker.onerror = (e) => fail(new Error(e.message || "the screen's worker did not start"));
    // Whether the graphics device is lost, until the screen has it back.
    this.lost = false;
    // Pictures the GPU drew and the module made alike, and ones that
    // differed (each with how many pixels did), in `?check` mode.
    this.checks = { same: 0, differ: [] };
    this.worker.onmessage = ({ data }) => {
      if (data.type === "backend") {
        this.backend = data.name;
        this.lost = false;
        offer(data.level);
        this.onbackend?.(data.name);
      } else if (data.type === "lost") {
        this.lost = true;
        console.warn(`screen: the graphics device was lost: ${data.message}`);
      } else if (data.type === "failed") {
        fail(new Error(data.message));
      } else if (data.type === "check") {
        if (data.differ) {
          this.checks.differ.push([data.number, data.differ]);
          console.warn(`screen: frame ${data.number}: ${data.differ} of ${data.pixels} pixels differ from the module's`);
        } else {
          this.checks.same++;
        }
      } else if (data.type === "skipped") {
        console.info(`screen: ${data.message}`);
      } else if (data.type === "error") {
        console.error(`screen: ${data.message}`);
      }
    };
    const offscreen = canvas.transferControlToOffscreen();
    this.worker.postMessage({ type: "canvas", canvas: offscreen, first }, [offscreen]);
    this.canvas = canvas;
    this.aspect = canvas.width / canvas.height;
    // The canvas's size in device pixels, which changes with the page's
    // zoom and the display as well as its layout: watched as such where the
    // browser can, else worked out from its CSS size.
    const observer = new ResizeObserver(([entry]) => {
      const box = entry.devicePixelContentBoxSize?.[0];
      this.space = box
        ? { width: box.inlineSize, height: box.blockSize }
        : { width: entry.contentRect.width * devicePixelRatio, height: entry.contentRect.height * devicePixelRatio };
      this.sendSize();
    });
    try {
      observer.observe(canvas, { box: "device-pixel-content-box" });
    } catch {
      observer.observe(canvas);
    }
  }

  sendSize() {
    if (this.space) this.worker.postMessage({ type: "size", ...this.space, aspect: this.aspect });
  }

  // Shows pictures at this width over their height.
  shape(aspect) {
    if (aspect === this.aspect) return;
    this.aspect = aspect;
    this.canvas.style.aspectRatio = aspect;
    this.sendSize();
  }

  // A port for a game's worker to send its frames through, replacing the
  // last game's.
  connect() {
    const channel = new MessageChannel();
    this.worker.postMessage({ type: "source", port: channel.port2 }, [channel.port2]);
    return channel.port1;
  }
}
