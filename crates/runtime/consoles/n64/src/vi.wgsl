// The VI on the host's GPU: the picture from the framebuffer's pixels,
// as `Vi::render` makes it. The module copies the pixels the picture
// shows into `pixels` as RDRAM holds them, big-endian, so each texel reads
// as its bytes swapped; this turns each into RGBA.

struct Params {
    // x: 2 for 16-bit pixels (5-5-5-1), 3 for 32-bit (8-8-8-8); y: 1 to
    // show black; z, w: the picture's width and height.
    vi: vec4<u32>,
};

@group(0) @binding(0) var<uniform> params: Params;
@group(0) @binding(1) var pixels: texture_2d<u32>;

struct Out {
    @builtin(position) pos: vec4f,
    @location(0) uv: vec2f,
};

// One triangle over the whole target; `uv` runs from 0 at its top left
// to 1 at its bottom right.
@vertex
fn vs(@builtin(vertex_index) i: u32) -> Out {
    let p = vec2f(f32((i << 1u) & 2u), f32(i & 2u));
    return Out(vec4f(p * 2.0 - 1.0, 0.0, 1.0), vec2f(p.x, 1.0 - p.y));
}

// A 5-bit component as 8 bits, its top bits repeated below.
fn c5(v: u32, shift: u32) -> u32 {
    let c = (v >> shift) & 31u;
    return (c << 3u) | (c >> 2u);
}

@fragment
fn fs(v: Out) -> @location(0) vec4f {
    if params.vi.y != 0u {
        return vec4f(0.0, 0.0, 0.0, 1.0);
    }
    let size = vec2f(f32(params.vi.z), f32(params.vi.w));
    let at = vec2i(floor(v.uv * size));
    let t = textureLoad(pixels, at, 0).r;
    var rgb: vec3<u32>;
    if params.vi.x == 3u {
        // R, G, B, A in memory order: the low byte first.
        rgb = vec3<u32>(t & 255u, (t >> 8u) & 255u, (t >> 16u) & 255u);
    } else {
        let p = ((t & 255u) << 8u) | (t >> 8u);
        rgb = vec3<u32>(c5(p, 11u), c5(p, 6u), c5(p, 1u));
    }
    return vec4f(vec3f(rgb) / 255.0, 1.0);
}
