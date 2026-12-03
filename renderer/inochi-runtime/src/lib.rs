//! Bounded legacy INP/INX input preflight before the upstream parser allocates.
#![cfg(any(target_arch = "wasm32", test))]
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

const MAX_MODEL: usize = 64 * 1024 * 1024;
const MAX_JSON: usize = 32 * 1024 * 1024;
const MAX_PIXELS: u64 = 32 * 1024 * 1024;

fn take<'a>(input: &mut &'a [u8], n: usize) -> Result<&'a [u8], &'static str> {
    let (head, rest) = input.split_at_checked(n).ok_or("truncated model")?;
    *input = rest;
    Ok(head)
}

fn length(input: &mut &[u8]) -> Result<usize, &'static str> {
    Ok(u32::from_be_bytes(take(input, 4)?.try_into().unwrap()) as usize)
}

fn sized<'a>(input: &mut &'a [u8], cap: usize) -> Result<&'a [u8], &'static str> {
    let n = length(input)?;
    if n > cap {
        return Err("section too large");
    }
    take(input, n)
}

fn dimension(n: u32) -> Result<u64, &'static str> {
    if n == 0 || n > 4096 {
        return Err("unsupported texture dimension");
    }
    Ok(u64::from(n))
}

fn texture_pixels(data: &[u8], encoding: u8, budget: u64) -> Result<u64, &'static str> {
    match encoding {
        0 => {
            if data.len() < 24 || &data[..8] != b"\x89PNG\r\n\x1a\n" || &data[12..16] != b"IHDR" {
                return Err("invalid PNG texture");
            }
            let w = u32::from_be_bytes(data[16..20].try_into().unwrap());
            let h = u32::from_be_bytes(data[20..24].try_into().unwrap());
            let pixels = dimension(w)? * dimension(h)?;
            if pixels > budget {
                return Err("texture pixel budget exceeded");
            }
            // Validate complete PNG: upstream otherwise silently drops failed textures.
            image::load_from_memory_with_format(data, image::ImageFormat::Png)
                .map_err(|_| "invalid PNG texture")?;
            Ok(pixels)
        }
        1 => {
            // Restrict the upstream decoder to truecolor (the grayscale path
            // has an out-of-bounds bug). Check the allocation before decoding.
            if data.len() < 18
                || data[1] != 0
                || !matches!(data[2], 2 | 10)
                || !matches!(data[16], 24 | 32)
            {
                return Err("unsupported TGA texture");
            }
            let w = u16::from_le_bytes(data[12..14].try_into().unwrap());
            let h = u16::from_le_bytes(data[14..16].try_into().unwrap());
            let pixels = dimension(u32::from(w))? * dimension(u32::from(h))?;
            if pixels > budget {
                return Err("texture pixel budget exceeded");
            }
            simple_tga_reader::read_tga(&mut std::io::Cursor::new(data))
                .map_err(|_| "invalid TGA texture")?;
            Ok(pixels)
        }
        _ => Err("unsupported texture encoding (PNG or truecolor TGA required)"),
    }
}

fn walk_nodes<'a>(
    node: &'a Value,
    ids: &mut BTreeMap<u64, &'a Value>,
    depth: usize,
) -> Result<(), &'static str> {
    if depth > 64 || ids.len() >= 4096 {
        return Err("node limit exceeded");
    }
    let id = node["uuid"]
        .as_u64()
        .filter(|n| *n <= u32::MAX as u64)
        .ok_or("invalid node id")?;
    if ids.insert(id, node).is_some() {
        return Err("duplicate node id");
    }
    if !matches!(
        node["type"].as_str(),
        Some("Node" | "Part" | "Composite" | "SimplePhysics")
    ) {
        return Err("unsupported node type");
    }
    if node["type"] == "SimplePhysics"
        && !matches!(
            node["model_type"].as_str(),
            Some("Pendulum" | "SpringPendulum")
        )
    {
        return Err("unsupported physics type");
    }
    if let Some(children) = node["children"].as_array() {
        for child in children {
            if node["type"] == "Composite" && child["type"] == "Composite" {
                return Err("nested composites unsupported");
            }
            walk_nodes(child, ids, depth + 1)?;
        }
    }
    Ok(())
}

fn inspect(bytes: &[u8]) -> Result<Value, &'static str> {
    if bytes.len() > MAX_MODEL {
        return Err("model too large");
    }
    let mut input = bytes;
    if take(&mut input, 8)? != b"TRNSRTS\0" {
        return Err("unsupported legacy INP/INX magic");
    }
    let payload: Value =
        serde_json::from_slice(sized(&mut input, MAX_JSON)?).map_err(|_| "invalid model JSON")?;
    let mut ids = BTreeMap::new();
    if payload["nodes"]["type"] != "Node" {
        return Err("root must be a Node");
    }
    walk_nodes(&payload["nodes"], &mut ids, 0)?;
    let params = payload["param"]
        .as_array()
        .ok_or("invalid parameter list")?;
    if params.len() > 512 {
        return Err("too many parameters");
    }
    let mut names = BTreeSet::new();
    for param in params {
        let name = param["name"]
            .as_str()
            .filter(|s| !s.is_empty() && s.len() <= 256)
            .ok_or("invalid parameter name")?;
        if !names.insert(name) {
            return Err("duplicate parameter name");
        }
        let axes = param["axis_points"]
            .as_array()
            .filter(|a| a.len() == 2)
            .ok_or("invalid axes")?;
        for axis in axes {
            let values = axis
                .as_array()
                .filter(|a| !a.is_empty() && a.len() <= 256)
                .ok_or("invalid axis")?;
            let mut last = -1.0;
            for val in values {
                let n = val
                    .as_f64()
                    .filter(|n| n.is_finite() && (0.0..=1.0).contains(n))
                    .ok_or("invalid axis point")?;
                if n <= last {
                    return Err("unsorted axis");
                }
                last = n;
            }
            if values[0].as_f64() != Some(0.0) || (values.len() > 1 && last != 1.0) {
                return Err("axis must span range");
            }
        }
        for field in ["min", "max", "defaults"] {
            let arr = param[field]
                .as_array()
                .filter(|a| a.len() == 2)
                .ok_or("invalid parameter range")?;
            if arr
                .iter()
                .any(|v| !v.as_f64().is_some_and(|n| n.is_finite() && n.abs() <= 1e6))
            {
                return Err("invalid parameter value");
            }
        }
        for i in 0..2 {
            let lo = param["min"][i].as_f64().unwrap();
            let hi = param["max"][i].as_f64().unwrap();
            let d = param["defaults"][i].as_f64().unwrap();
            if lo > d || d > hi {
                return Err("invalid parameter range");
            }
        }
        let bindings = param["bindings"].as_array().ok_or("invalid bindings")?;
        if bindings.len() > 4096
            || bindings
                .iter()
                .any(|b| !b["node"].as_u64().is_some_and(|id| ids.contains_key(&id)))
        {
            return Err("invalid parameter binding");
        }
        for binding in bindings {
            let x = axes[0].as_array().unwrap().len();
            let y = axes[1].as_array().unwrap().len();
            for field in ["values", "isSet"] {
                let rows = binding[field]
                    .as_array()
                    .filter(|a| a.len() == x)
                    .ok_or("invalid binding matrix")?;
                if rows
                    .iter()
                    .any(|row| !row.as_array().is_some_and(|a| a.len() == y))
                {
                    return Err("invalid binding matrix");
                }
            }
            if binding["param_name"] == "deform" {
                let target = ids[&binding["node"].as_u64().unwrap()];
                let vertices = target["mesh"]["verts"]
                    .as_array()
                    .ok_or("deform target has no mesh")?
                    .len()
                    / 2;
                for row in binding["values"].as_array().unwrap() {
                    for cell in row.as_array().unwrap() {
                        if !cell.as_array().is_some_and(|a| {
                            a.len() == vertices
                                && a.iter().all(|v| {
                                    v.as_array()
                                        .is_some_and(|p| p.len() == 2 && p.iter().all(valid_float))
                                })
                        }) {
                            return Err("invalid deform matrix");
                        }
                    }
                }
            }
        }
    }
    if take(&mut input, 8)? != b"TEX_SECT" {
        return Err("missing texture section");
    }
    let count = length(&mut input)?;
    if count == 0 || count > 128 {
        return Err("texture count outside limits");
    }
    for node in ids.values() {
        if node["type"] == "Part" {
            let textures = node["textures"]
                .as_array()
                .filter(|a| !a.is_empty() && a.len() <= 3)
                .ok_or("invalid textures")?;
            for (i, texture) in textures.iter().enumerate() {
                if !texture
                    .as_u64()
                    .is_some_and(|id| id < count as u64 || (i != 0 && id == u32::MAX as u64))
                {
                    return Err("invalid texture index");
                }
            }
            let verts = node["mesh"]["verts"]
                .as_array()
                .filter(|a| !a.is_empty() && a.len() % 2 == 0 && a.len() <= 200_000)
                .ok_or("invalid mesh vertices")?;
            let uvs = node["mesh"]["uvs"]
                .as_array()
                .filter(|a| a.len() == verts.len())
                .ok_or("invalid mesh UVs")?;
            if !verts.iter().chain(uvs).all(valid_float) {
                return Err("invalid mesh coordinates");
            }
            let indices = node["mesh"]["indices"]
                .as_array()
                .filter(|a| a.len() % 3 == 0 && a.len() <= 600_000)
                .ok_or("invalid mesh indices")?;
            if indices
                .iter()
                .any(|v| !v.as_u64().is_some_and(|i| i < (verts.len() / 2) as u64))
            {
                return Err("invalid mesh index");
            }
        }
        if let Some(masks) = node["masks"].as_array()
            && (masks.len() > 16
                || masks.iter().any(|m| {
                    // The pinned renderer recurses through masks and cannot draw a
                    // Composite as a mask. Permit only non-masked Part sources.
                    !m["source"]
                        .as_u64()
                        .and_then(|id| ids.get(&id))
                        .is_some_and(|source| {
                            source["type"] == "Part"
                                && source["masks"].as_array().is_none_or(Vec::is_empty)
                        })
                }))
        {
            return Err("unsupported mask graph");
        }
    }
    let mut pixels = 0;
    for _ in 0..count {
        let n = length(&mut input)?;
        let encoding = take(&mut input, 1)?[0];
        let data = take(&mut input, n)?;
        pixels += texture_pixels(data, encoding, MAX_PIXELS - pixels)?;
    }
    if !input.is_empty() {
        if take(&mut input, 8)? != b"EXT_SECT" {
            return Err("invalid extension section");
        }
        let count = length(&mut input)?;
        if count > 128 {
            return Err("too many extensions");
        }
        for _ in 0..count {
            sized(&mut input, 1024)?;
            sized(&mut input, MAX_JSON)?;
        }
        if !input.is_empty() {
            return Err("unexpected trailing data");
        }
    }
    Ok(payload)
}

fn valid_float(v: &Value) -> bool {
    v.as_f64().is_some_and(|n| n.is_finite() && n.abs() <= 1e6)
}

#[cfg(target_arch = "wasm32")]
mod web {
    use super::*;
    use glam::Vec2;
    use inox2d::{formats::inp::parse_inp, puppet::Puppet, render::InoxRendererExt};
    use inox2d_opengl::OpenglRenderer;
    use std::collections::BTreeMap;
    use wasm_bindgen::{JsCast, prelude::*};
    use web_sys::{HtmlCanvasElement, WebGl2RenderingContext as Gl};

    fn error(msg: impl std::fmt::Display) -> JsValue {
        JsValue::from_str(&msg.to_string())
    }

    #[wasm_bindgen]
    pub struct PuppetRenderer {
        gl: Gl,
        renderer: OpenglRenderer,
        puppet: Puppet,
        params: Value,
        values: BTreeMap<String, Vec2>,
    }

    #[wasm_bindgen]
    impl PuppetRenderer {
        #[wasm_bindgen(constructor)]
        pub fn new(canvas: HtmlCanvasElement, bytes: &[u8]) -> Result<PuppetRenderer, JsValue> {
            let payload = inspect(bytes).map_err(error)?;
            let descriptors: Vec<Value> = payload["param"].as_array().unwrap().iter().map(|p| {
                serde_json::json!({"name": p["name"], "min": p["min"], "max": p["max"], "defaults": p["defaults"], "is_vec2": p["is_vec2"]})
            }).collect();
            let mut model = parse_inp(bytes).map_err(error)?;
            model.puppet.init_transforms();
            model.puppet.init_rendering();
            model.puppet.init_params();
            // Physics is deliberately disabled initially: its separate solver
            // can overwrite host-driven parameters in this upstream revision.
            let opts = js_sys::Object::new();
            for (key, value) in [
                ("alpha", true),
                ("stencil", true),
                ("premultipliedAlpha", true),
                ("antialias", true),
            ] {
                js_sys::Reflect::set(&opts, &key.into(), &value.into())?;
            }
            let gl: Gl = canvas
                .get_context_with_context_options("webgl2", &opts)?
                .ok_or_else(|| error("WebGL2 unavailable"))?
                .dyn_into()?;
            // Composite framebuffer uses RGBA32F.
            gl.get_extension("EXT_color_buffer_float")?
                .ok_or_else(|| error("EXT_color_buffer_float unavailable"))?;
            gl.get_extension("OES_texture_float_linear")?
                .ok_or_else(|| error("OES_texture_float_linear unavailable"))?;
            let renderer =
                OpenglRenderer::new(glow::Context::from_webgl2_context(gl.clone()), &model)
                    .map_err(error)?;
            // Upstream uses CLAMP_TO_BORDER for texture wrap on desktop GL.
            // WebGL rejects that enum and leaves the default wrap mode; clear
            // the known initialization error, then fail closed on draw errors.
            for _ in 0..8 {
                match gl.get_error() {
                    Gl::NO_ERROR => break,
                    Gl::INVALID_ENUM => continue,
                    _ => return Err(error("WebGL initialization failed")),
                }
            }
            gl.clear_color(0.0, 0.0, 0.0, 0.0);
            Ok(Self {
                gl,
                renderer,
                puppet: model.puppet,
                params: Value::Array(descriptors),
                values: BTreeMap::new(),
            })
        }
        pub fn parameters(&self) -> String {
            self.params.to_string()
        }
        pub fn set_parameter(&mut self, name: &str, x: f32, y: f32) -> Result<(), JsValue> {
            let p = self
                .params
                .as_array()
                .unwrap()
                .iter()
                .find(|p| p["name"] == name)
                .ok_or_else(|| error("unknown parameter"))?;
            if !x.is_finite() || !y.is_finite() {
                return Err(error("nonfinite parameter"));
            }
            let clamp = |v: f32, i: usize| {
                v.clamp(
                    p["min"][i].as_f64().unwrap() as f32,
                    p["max"][i].as_f64().unwrap() as f32,
                )
            };
            self.values
                .insert(name.to_owned(), Vec2::new(clamp(x, 0), clamp(y, 1)));
            Ok(())
        }
        pub fn set_camera(&mut self, x: f32, y: f32, scale: f32) -> Result<(), JsValue> {
            if !x.is_finite()
                || !y.is_finite()
                || !scale.is_finite()
                || !(0.001..=10.).contains(&scale)
            {
                return Err(error("invalid camera"));
            }
            self.renderer.camera.position = Vec2::new(x, y);
            self.renderer.camera.scale = Vec2::splat(scale);
            Ok(())
        }
        pub fn resize(&mut self, width: u32, height: u32) -> Result<(), JsValue> {
            if !(1..=4096).contains(&width) || !(1..=4096).contains(&height) {
                return Err(error("invalid viewport"));
            }
            self.renderer.resize(width, height);
            self.check_gl()
        }
        pub fn render(&mut self, dt: f32) -> Result<(), JsValue> {
            if !dt.is_finite() || self.gl.is_context_lost() {
                return Err(error("invalid frame"));
            }
            self.puppet.begin_frame();
            let ctx = self.puppet.param_ctx.as_mut().unwrap();
            for (name, value) in &self.values {
                ctx.set(name, *value).map_err(error)?;
            }
            self.puppet.end_frame(dt.clamp(0., 0.1));
            self.renderer.clear();
            self.renderer.on_begin_draw(&self.puppet);
            self.renderer.draw(&self.puppet);
            self.renderer.on_end_draw(&self.puppet);
            self.check_gl()
        }
        fn check_gl(&self) -> Result<(), JsValue> {
            if self.gl.is_context_lost() || self.gl.get_error() != Gl::NO_ERROR {
                Err(error("WebGL draw failed"))
            } else {
                Ok(())
            }
        }
    }
    impl Drop for PuppetRenderer {
        fn drop(&mut self) {
            // Upstream does not implement GL object deletion. Release the
            // dedicated canvas context and all its GPU resources on teardown.
            if let Ok(Some(ext)) = self.gl.get_extension("WEBGL_lose_context")
                && let Ok(ext) = ext.dyn_into::<web_sys::WebglLoseContext>()
            {
                ext.lose_context();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_truncated_and_oversized_sections() {
        assert!(inspect(b"INP2").is_err());
        assert!(inspect(b"TRNSRTS\0\xff\xff\xff\xff").is_err());
        assert!(inspect(b"TRNSRTS\0\x00\x00\x00\x03{}").is_err());
    }
    #[test]
    fn rejects_texture_bombs_and_unsupported_tga() {
        let mut tga = [0u8; 18];
        tga[2] = 10;
        tga[12..14].copy_from_slice(&4096u16.to_le_bytes());
        tga[14..16].copy_from_slice(&4096u16.to_le_bytes());
        tga[16] = 32;
        assert_eq!(
            texture_pixels(&tga, 1, 1),
            Err("texture pixel budget exceeded")
        );
        tga[2] = 11;
        assert_eq!(
            texture_pixels(&tga, 1, MAX_PIXELS),
            Err("unsupported TGA texture")
        );
        assert!(texture_pixels(&[], 0, MAX_PIXELS).is_err());
        assert!(texture_pixels(&[], 2, MAX_PIXELS).is_err());
    }
    #[test]
    fn rejects_duplicate_nodes_and_nested_composites() {
        let duplicate =
            serde_json::json!({"uuid":1,"type":"Node","children":[{"uuid":1,"type":"Node"}]});
        assert_eq!(
            walk_nodes(&duplicate, &mut BTreeMap::new(), 0),
            Err("duplicate node id")
        );
        let nested = serde_json::json!({"uuid":1,"type":"Composite","children":[{"uuid":2,"type":"Composite"}]});
        assert_eq!(
            walk_nodes(&nested, &mut BTreeMap::new(), 0),
            Err("nested composites unsupported")
        );
    }
}
