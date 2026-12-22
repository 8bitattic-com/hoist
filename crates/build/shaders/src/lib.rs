//! Shaders for a module's GPU work, written once in WGSL.
//!
//! A runtime's build script hands its shaders to [`shaders_json`], which
//! checks each and translates its two entry points to GLSL ES 3.00, for
//! hosts drawing with WebGL2. The module returns the result from
//! `hoist_gpu_shaders`; the host compiles whichever language it draws with.
//!
//! Every shader is a pass over its whole target: a vertex entry point that
//! covers it (from `vertex_index` alone, with no vertex buffers) and a
//! fragment entry point. Its inputs are bound in group 0, numbered from 0,
//! in the order a draw command lists them. GLSL has no binding numbers in
//! WebGL2, so the translation says which GLSL names each binding has
//! (`bindings`). Clip space is adjusted, so a pass draws into a texture
//! with its first row at the top in both languages.

use hoist_util::json::Value;
use naga::back::glsl;
use naga::valid::{Capabilities, ValidationFlags, Validator};
use std::collections::BTreeMap;

/// One shader: its name, WGSL source, and entry points.
pub struct Shader<'a> {
    pub name: &'a str,
    pub wgsl: &'a str,
    pub vertex: &'a str,
    pub fragment: &'a str,
}

/// What a binding is, as the host binds it.
fn kind(module: &naga::Module, var: &naga::GlobalVariable) -> &'static str {
    match var.space {
        naga::AddressSpace::Uniform => "uniform",
        _ => match module.types[var.ty].inner {
            naga::TypeInner::Sampler { .. } => "sampler",
            _ => "texture",
        },
    }
}

/// The shaders as the JSON `hoist_gpu_shaders` returns: for each, its
/// `name`, `wgsl`, entry points (`vertex`, `fragment`) and `glsl`: the two
/// stages' source, and `bindings`, each binding's number, `kind`
/// (`uniform` or `texture`) and the GLSL `names` it has in either stage.
pub fn shaders_json(shaders: &[Shader]) -> Result<String, String> {
    let mut out = Vec::new();
    for s in shaders {
        let fail =
            |what: &str, e: &dyn std::fmt::Display| format!("shader {}: {what}: {e}", s.name);
        let module = naga::front::wgsl::parse_str(s.wgsl)
            .map_err(|e| fail("parse", &e.emit_to_string(s.wgsl)))?;
        let info = Validator::new(ValidationFlags::all(), Capabilities::empty())
            .validate(&module)
            .map_err(|e| fail("validate", &e.emit_to_string(s.wgsl)))?;
        let options = glsl::Options {
            version: glsl::Version::Embedded {
                version: 300,
                is_webgl: true,
            },
            writer_flags: glsl::WriterFlags::ADJUST_COORDINATE_SPACE,
            ..Default::default()
        };
        // Binding number to its kind and GLSL names.
        let mut bindings: BTreeMap<u32, (&str, Vec<String>)> = BTreeMap::new();
        let mut stage = |shader_stage, entry_point: &str| -> Result<String, String> {
            let pipeline = glsl::PipelineOptions {
                shader_stage,
                entry_point: entry_point.into(),
                multiview: None,
            };
            let mut text = String::new();
            let reflection = glsl::Writer::new(
                &mut text,
                &module,
                &info,
                &options,
                &pipeline,
                naga::proc::BoundsCheckPolicies::default(),
            )
            .and_then(|mut w| w.write())
            .map_err(|e| fail(entry_point, &e))?;
            let mut name = |handle: naga::Handle<naga::GlobalVariable>, glsl_name: &str| {
                let var = &module.global_variables[handle];
                if let Some(b) = &var.binding {
                    let entry = bindings
                        .entry(b.binding)
                        .or_insert((kind(&module, var), Vec::new()));
                    if !entry.1.iter().any(|n| n == glsl_name) {
                        entry.1.push(glsl_name.to_string());
                    }
                }
            };
            for (glsl_name, mapping) in &reflection.texture_mapping {
                name(mapping.texture, glsl_name);
            }
            for (&handle, glsl_name) in &reflection.uniforms {
                name(handle, glsl_name);
            }
            Ok(text)
        };
        let vertex = stage(naga::ShaderStage::Vertex, s.vertex)?;
        let fragment = stage(naga::ShaderStage::Fragment, s.fragment)?;
        let bindings: Vec<Value> = bindings
            .into_iter()
            .map(|(binding, (kind, names))| {
                Value::object([
                    ("binding", (binding as f64).into()),
                    ("kind", kind.into()),
                    ("names", names.into()),
                ])
            })
            .collect();
        out.push(Value::object([
            ("name", s.name.into()),
            ("wgsl", s.wgsl.into()),
            ("vertex", s.vertex.into()),
            ("fragment", s.fragment.into()),
            (
                "glsl",
                Value::object([
                    ("vertex", vertex.into()),
                    ("fragment", fragment.into()),
                    ("bindings", Value::Array(bindings)),
                ]),
            ),
        ]));
    }
    Ok(Value::object([("shaders", Value::Array(out))]).to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    const PASS: &str = "
        struct Params { scale: vec4<u32> };
        @group(0) @binding(0) var<uniform> params: Params;
        @group(0) @binding(1) var source: texture_2d<u32>;
        struct Out { @builtin(position) pos: vec4f, @location(0) uv: vec2f };
        @vertex fn vs(@builtin(vertex_index) i: u32) -> Out {
            let p = vec2f(f32((i << 1u) & 2u), f32(i & 2u));
            return Out(vec4f(p * 2.0 - 1.0, 0.0, 1.0), vec2f(p.x, 1.0 - p.y));
        }
        @fragment fn fs(v: Out) -> @location(0) vec4f {
            let t = textureLoad(source, vec2i(v.uv), 0).r * params.scale.x;
            return vec4f(f32(t & 255u) / 255.0, 0.0, 0.0, 1.0);
        }";

    #[test]
    fn translates_with_binding_names() {
        let json = shaders_json(&[Shader {
            name: "pass",
            wgsl: PASS,
            vertex: "vs",
            fragment: "fs",
        }])
        .unwrap();
        let doc = hoist_util::json::parse(&json).unwrap();
        let shader = &doc.get("shaders").unwrap().as_array().unwrap()[0];
        let glsl = shader.get("glsl").unwrap();
        let fragment = glsl.get("fragment").unwrap().as_str().unwrap();
        assert!(fragment.starts_with("#version 300 es"), "{fragment}");
        assert!(fragment.contains("texelFetch"), "{fragment}");
        let bindings = glsl.get("bindings").unwrap().as_array().unwrap();
        assert_eq!(bindings.len(), 2);
        for (i, kind) in ["uniform", "texture"].iter().enumerate() {
            let b = &bindings[i];
            assert_eq!(b.get("kind").unwrap().as_str(), Some(*kind));
            let names = b.get("names").unwrap().as_array().unwrap();
            assert!(!names.is_empty());
            let name = names[0].as_str().unwrap();
            assert!(fragment.contains(name), "{name} in {fragment}");
        }
    }

    #[test]
    fn reports_bad_wgsl() {
        let e = shaders_json(&[Shader {
            name: "bad",
            wgsl: "fn",
            vertex: "vs",
            fragment: "fs",
        }])
        .unwrap_err();
        assert!(e.starts_with("shader bad: parse"), "{e}");
    }
}
