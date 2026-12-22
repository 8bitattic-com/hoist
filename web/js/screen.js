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

  static create(bytes) {
    const share = new FrameShare(new SharedArrayBuffer(FrameShare.HEADER + 3 * bytes));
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
  // the frame's size, `dst` the canvas's.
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

  // Each backend: { name, frame(pixels, width, height), redraw() }; the
  // GPU ones draw at the canvas's size, which `resize` sets.
  async function webgpu(canvas) {
    const adapter = await navigator.gpu?.requestAdapter();
    const device = await adapter?.requestDevice();
    if (!device) return null;
    const context = canvas.getContext("webgpu");
    const format = navigator.gpu.getPreferredCanvasFormat();
    context.configure({ device, format, alphaMode: "opaque" });
    const module = device.createShaderModule({ code: WGSL });
    const pipeline = device.createRenderPipeline({
      layout: "auto",
      vertex: { module, entryPoint: "vs" },
      fragment: { module, entryPoint: "fs", targets: [{ format }] },
    });
    const sampler = device.createSampler({ magFilter: "linear", minFilter: "linear" });
    const sizes = device.createBuffer({ size: 16, usage: GPUBufferUsage.UNIFORM | GPUBufferUsage.COPY_DST });
    let texture = null, bind = null;
    const redraw = () => {
      if (!texture) return;
      device.queue.writeBuffer(sizes, 0, new Float32Array([texture.width, texture.height, canvas.width, canvas.height]));
      const encoder = device.createCommandEncoder();
      const pass = encoder.beginRenderPass({
        colorAttachments: [{ view: context.getCurrentTexture().createView(), loadOp: "clear", storeOp: "store" }],
      });
      pass.setPipeline(pipeline);
      pass.setBindGroup(0, bind);
      pass.draw(3);
      pass.end();
      device.queue.submit([encoder.finish()]);
    };
    return {
      name: "WebGPU",
      frame(pixels, width, height) {
        if (texture?.width !== width || texture?.height !== height) {
          texture?.destroy();
          texture = device.createTexture({
            size: [width, height], format: "rgba8unorm",
            usage: GPUTextureUsage.TEXTURE_BINDING | GPUTextureUsage.COPY_DST,
          });
          bind = device.createBindGroup({
            layout: pipeline.getBindGroupLayout(0),
            entries: [
              { binding: 0, resource: texture.createView() },
              { binding: 1, resource: sampler },
              { binding: 2, resource: { buffer: sizes } },
            ],
          });
        }
        device.queue.writeTexture({ texture }, pixels, { bytesPerRow: width * 4 }, [width, height]);
        redraw();
      },
      redraw,
    };
  }

  function webgl2(canvas) {
    const gl = canvas.getContext("webgl2", { alpha: false, antialias: false, depth: false });
    if (!gl) return null;
    const shader = (type, source) => {
      const s = gl.createShader(type);
      gl.shaderSource(s, source);
      gl.compileShader(s);
      if (!gl.getShaderParameter(s, gl.COMPILE_STATUS)) throw new Error(gl.getShaderInfoLog(s));
      return s;
    };
    const program = gl.createProgram();
    gl.attachShader(program, shader(gl.VERTEX_SHADER, GLSL_VERTEX));
    gl.attachShader(program, shader(gl.FRAGMENT_SHADER, GLSL_FRAGMENT));
    gl.linkProgram(program);
    if (!gl.getProgramParameter(program, gl.LINK_STATUS)) throw new Error(gl.getProgramInfoLog(program));
    gl.useProgram(program);
    const src = gl.getUniformLocation(program, "src"), dst = gl.getUniformLocation(program, "dst");
    gl.bindVertexArray(gl.createVertexArray());
    gl.bindTexture(gl.TEXTURE_2D, gl.createTexture());
    for (const [k, v] of [
      [gl.TEXTURE_MIN_FILTER, gl.LINEAR], [gl.TEXTURE_MAG_FILTER, gl.LINEAR],
      [gl.TEXTURE_WRAP_S, gl.CLAMP_TO_EDGE], [gl.TEXTURE_WRAP_T, gl.CLAMP_TO_EDGE],
    ]) gl.texParameteri(gl.TEXTURE_2D, k, v);
    let size = null;
    const redraw = () => {
      if (!size) return;
      gl.viewport(0, 0, canvas.width, canvas.height);
      gl.uniform2f(src, size[0], size[1]);
      gl.uniform2f(dst, canvas.width, canvas.height);
      gl.drawArrays(gl.TRIANGLES, 0, 3);
    };
    return {
      name: "WebGL2",
      frame(pixels, width, height) {
        if (size?.[0] !== width || size?.[1] !== height) {
          gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA8, width, height, 0, gl.RGBA, gl.UNSIGNED_BYTE, pixels);
          size = [width, height];
        } else {
          gl.texSubImage2D(gl.TEXTURE_2D, 0, 0, 0, width, height, gl.RGBA, gl.UNSIGNED_BYTE, pixels);
        }
        redraw();
      },
      redraw,
    };
  }

  // Draws frames at their own size; the page's CSS scales them.
  function canvas2d(canvas) {
    const ctx = canvas.getContext("2d");
    return {
      name: "2D",
      frame(pixels, width, height) {
        if (canvas.width !== width || canvas.height !== height) {
          canvas.width = width;
          canvas.height = height;
        }
        ctx.putImageData(new ImageData(new Uint8ClampedArray(pixels.buffer, 0, width * height * 4), width, height), 0, 0);
      },
      redraw() {},
      fixedSize: true,
    };
  }

  // Tries each backend in turn, from `first` (a name, to test one).
  async function pick(canvas, first) {
    const all = [["webgpu", webgpu], ["webgl2", webgl2], ["2d", canvas2d]];
    const from = Math.max(0, all.findIndex(([name]) => name === first));
    for (const [name, make] of all.slice(from)) {
      try {
        const backend = await make(canvas);
        if (backend) return backend;
        postMessage({ type: "skipped", message: `${name}: not available` });
      } catch (err) {
        postMessage({ type: "skipped", message: `${name}: ${err.message}` });
      }
    }
    throw new Error("the canvas has no context to draw with");
  }

  let canvas = null, backend = null, share = null, port = null;
  // The frame last drawn, a copy of it outside shared memory (which GPU
  // uploads may not read), and the canvas size the page last asked for.
  let shown = 0, copy = new Uint8Array(0), size = null;
  const next = self.requestAnimationFrame ? (f) => requestAnimationFrame(f) : (f) => setTimeout(f, 16);

  // Sizes the canvas to the largest of the frame's aspect that fits the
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

  const tick = () => {
    let drawn = false;
    const frame = share?.read();
    if (frame && frame.number !== shown) {
      const bytes = frame.pixels.length;
      if (copy.length < bytes) copy = new Uint8Array(bytes);
      const pixels = copy.subarray(0, bytes);
      pixels.set(frame.pixels);
      share.done();
      shown = frame.number;
      resize();
      backend.frame(pixels, frame.width, frame.height);
      drawn = true;
    } else if (frame) {
      share.done();
    }
    if (!drawn && resize()) backend.redraw();
    next(tick);
  };

  onmessage = async ({ data }) => {
    switch (data.type) {
      case "canvas":
        canvas = data.canvas;
        try {
          backend = await pick(canvas, data.first);
          postMessage({ type: "backend", name: backend.name });
          next(tick);
        } catch (err) {
          postMessage({ type: "error", message: err.message });
        }
        break;
      // A new game: its worker sends frames through `port`, each time it
      // needs a bigger share.
      case "source":
        port?.close();
        port = data.port;
        share = null;
        shown = 0;
        port.onmessage = ({ data: msg }) => {
          share = new FrameShare(msg.share);
          shown = 0;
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
    this.worker.onmessage = ({ data }) => {
      if (data.type === "backend") {
        this.backend = data.name;
        this.onbackend?.(data.name);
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

  // A port for a game's worker to send its frames through, replacing the
  // last game's; `width` and `height` give the picture's shape.
  connect(width, height) {
    this.aspect = width / height;
    this.canvas.style.aspectRatio = `${width} / ${height}`;
    this.sendSize();
    const channel = new MessageChannel();
    this.worker.postMessage({ type: "source", port: channel.port2 }, [channel.port2]);
    return channel.port1;
  }
}
