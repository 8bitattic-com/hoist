//! The runtime's shaders, for hosts that draw on their GPU: checked, and
//! translated for WebGL2, into `$OUT_DIR/shaders.json`.

fn main() {
    let wgsl = std::fs::read_to_string("src/vi.wgsl").expect("src/vi.wgsl");
    println!("cargo:rerun-if-changed=src/vi.wgsl");
    let json = hoist_shaders::shaders_json(&[hoist_shaders::Shader {
        name: "vi",
        wgsl: &wgsl,
        vertex: "vs",
        fragment: "fs",
    }])
    .unwrap_or_else(|e| panic!("{e}"));
    let out = std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("shaders.json");
    std::fs::write(out, json).expect("writing shaders.json");
}
