//! 3D models in the chat: loading STL, OBJ, PLY, glTF/GLB and 3MF into one triangle mesh, and a
//! small software renderer (z-buffer, two-sided lighting) that draws it into an RGBA image.
//! Rendering on the CPU keeps it independent of the GPU backend and works for previews of
//! models up to a few hundred thousand triangles.

use std::io::Read;

use anyhow::{Context, Result, bail};

/// File extensions Kite can show in 3D.
pub const EXTENSIONS: &[&str] = &["stl", "obj", "ply", "gltf", "glb", "3mf"];

/// Largest model Kite will load (download and parse).
pub const MAX_BYTES: u64 = 300 * 1024 * 1024;

/// Above this, the preview draws an evenly spread subset of triangles.
const MAX_DRAWN: usize = 600_000;

pub fn is_model(name: &str) -> bool {
    std::path::Path::new(name)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| EXTENSIONS.iter().any(|x| x.eq_ignore_ascii_case(e)))
}

#[derive(Debug, Clone)]
pub struct Model {
    /// Centred on the origin and scaled to fit a unit sphere.
    pub positions: Vec<[f32; 3]>,
    pub triangles: Vec<[u32; 3]>,
    /// Size along x, y, z in the file's own units (millimetres for most 3D-printing files).
    pub size: [f32; 3],
}

impl Model {
    fn finish(mut positions: Vec<[f32; 3]>, triangles: Vec<[u32; 3]>) -> Result<Model> {
        let n = positions.len() as u32;
        let triangles: Vec<[u32; 3]> = triangles.into_iter().filter(|t| t.iter().all(|&i| i < n)).collect();
        if triangles.is_empty() {
            bail!("no triangles in the file");
        }
        let mut lo = [f32::INFINITY; 3];
        let mut hi = [f32::NEG_INFINITY; 3];
        for p in &positions {
            for k in 0..3 {
                if p[k].is_finite() {
                    lo[k] = lo[k].min(p[k]);
                    hi[k] = hi[k].max(p[k]);
                }
            }
        }
        let size = [hi[0] - lo[0], hi[1] - lo[1], hi[2] - lo[2]];
        let c = [(lo[0] + hi[0]) / 2.0, (lo[1] + hi[1]) / 2.0, (lo[2] + hi[2]) / 2.0];
        let r = positions
            .iter()
            .map(|p| ((p[0] - c[0]).powi(2) + (p[1] - c[1]).powi(2) + (p[2] - c[2]).powi(2)).sqrt())
            .filter(|d| d.is_finite())
            .fold(0.0f32, f32::max)
            .max(1e-9);
        for p in &mut positions {
            for k in 0..3 {
                p[k] = if p[k].is_finite() { (p[k] - c[k]) / r } else { 0.0 };
            }
        }
        Ok(Model { positions, triangles, size })
    }
}

/// Loads a model, picking the format from the file name (and the bytes, for STL).
pub fn load(name: &str, bytes: &[u8]) -> Result<Model> {
    let ext = std::path::Path::new(name).extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    match ext.as_str() {
        "stl" => stl(bytes),
        "obj" => obj(bytes),
        "ply" => ply(bytes),
        "gltf" | "glb" => gltf(bytes),
        "3mf" => three_mf(bytes),
        _ => bail!("not a 3D model Kite knows"),
    }
}

// ───────────────────────────── formats ─────────────────────────────

fn stl(b: &[u8]) -> Result<Model> {
    // Binary STL: 80-byte header, triangle count, 50 bytes per triangle. Some binary files start
    // with "solid" too, so trust the size check first.
    if b.len() >= 84 {
        let n = u32::from_le_bytes([b[80], b[81], b[82], b[83]]) as usize;
        if 84 + n * 50 == b.len() {
            let mut pos = Vec::with_capacity(n * 3);
            let mut tris = Vec::with_capacity(n);
            for i in 0..n {
                let t = &b[84 + i * 50..];
                for v in 0..3 {
                    let o = 12 + v * 12;
                    let f = |k: usize| f32::from_le_bytes([t[o + k * 4], t[o + k * 4 + 1], t[o + k * 4 + 2], t[o + k * 4 + 3]]);
                    pos.push([f(0), f(1), f(2)]);
                }
                let base = (i * 3) as u32;
                tris.push([base, base + 1, base + 2]);
            }
            return Model::finish(pos, tris);
        }
    }
    let text = std::str::from_utf8(b).context("not a valid STL file")?;
    let mut pos = Vec::new();
    for line in text.lines() {
        let mut it = line.split_whitespace();
        if it.next() == Some("vertex") {
            let v: Vec<f32> = it.filter_map(|s| s.parse().ok()).collect();
            if v.len() == 3 {
                pos.push([v[0], v[1], v[2]]);
            }
        }
    }
    let tris = (0..pos.len() as u32 / 3).map(|i| [i * 3, i * 3 + 1, i * 3 + 2]).collect();
    Model::finish(pos, tris)
}

fn obj(b: &[u8]) -> Result<Model> {
    let text = String::from_utf8_lossy(b);
    let mut pos: Vec<[f32; 3]> = Vec::new();
    let mut tris = Vec::new();
    for line in text.lines() {
        let mut it = line.split_whitespace();
        match it.next() {
            Some("v") => {
                let v: Vec<f32> = it.take(3).filter_map(|s| s.parse().ok()).collect();
                if v.len() == 3 {
                    pos.push([v[0], v[1], v[2]]);
                }
            }
            Some("f") => {
                // "f 1 2 3", "f 1/1/1 2/2/2 3/3/3", negative = from the end; fan out polygons.
                let idx: Vec<u32> = it
                    .filter_map(|s| s.split('/').next()?.parse::<i64>().ok())
                    .filter_map(|i| {
                        let i = if i < 0 { pos.len() as i64 + i } else { i - 1 };
                        (i >= 0).then_some(i as u32)
                    })
                    .collect();
                for k in 1..idx.len().saturating_sub(1) {
                    tris.push([idx[0], idx[k], idx[k + 1]]);
                }
            }
            _ => {}
        }
    }
    Model::finish(pos, tris)
}

fn ply(b: &[u8]) -> Result<Model> {
    let end = b.windows(10).position(|w| w == b"end_header").context("not a PLY file")?;
    let header = std::str::from_utf8(&b[..end]).context("bad PLY header")?;
    let mut body = &b[end + 10..];
    while let [b'\r' | b'\n', rest @ ..] = body {
        body = rest;
        if body.first() != Some(&b'\n') {
            break;
        }
    }
    #[derive(PartialEq)]
    enum Fmt {
        Ascii,
        Le,
        Be,
    }
    let mut fmt = Fmt::Ascii;
    // Elements in order: (name, count, properties as (type, list count type, name)).
    let mut elements: Vec<(String, usize, Vec<(String, Option<String>, String)>)> = Vec::new();
    for line in header.lines() {
        let w: Vec<&str> = line.split_whitespace().collect();
        match w.as_slice() {
            ["format", f, ..] => {
                fmt = match *f {
                    "ascii" => Fmt::Ascii,
                    "binary_little_endian" => Fmt::Le,
                    "binary_big_endian" => Fmt::Be,
                    _ => bail!("unknown PLY format"),
                }
            }
            ["element", name, count] => elements.push((name.to_string(), count.parse()?, Vec::new())),
            ["property", "list", ct, it, name] => {
                if let Some(e) = elements.last_mut() {
                    e.2.push((it.to_string(), Some(ct.to_string()), name.to_string()));
                }
            }
            ["property", t, name] => {
                if let Some(e) = elements.last_mut() {
                    e.2.push((t.to_string(), None, name.to_string()));
                }
            }
            _ => {}
        }
    }
    fn size_of(t: &str) -> usize {
        match t {
            "char" | "uchar" | "int8" | "uint8" => 1,
            "short" | "ushort" | "int16" | "uint16" => 2,
            "double" | "float64" => 8,
            _ => 4,
        }
    }
    let mut pos = Vec::new();
    let mut tris = Vec::new();
    let mut words = if fmt == Fmt::Ascii { Some(std::str::from_utf8(body).context("bad PLY body")?.split_ascii_whitespace()) } else { None };
    let mut off = 0usize;
    let mut read_bin = |t: &str| -> Result<f64> {
        let n = size_of(t);
        let s = body.get(off..off + n).context("PLY file is cut short")?;
        off += n;
        let mut a = [0u8; 8];
        a[..n].copy_from_slice(s);
        if fmt == Fmt::Be {
            a[..n].reverse();
        }
        Ok(match t {
            "char" | "int8" => a[0] as i8 as f64,
            "uchar" | "uint8" => a[0] as f64,
            "short" | "int16" => i16::from_le_bytes([a[0], a[1]]) as f64,
            "ushort" | "uint16" => u16::from_le_bytes([a[0], a[1]]) as f64,
            "int" | "int32" => i32::from_le_bytes([a[0], a[1], a[2], a[3]]) as f64,
            "uint" | "uint32" => u32::from_le_bytes([a[0], a[1], a[2], a[3]]) as f64,
            "double" | "float64" => f64::from_le_bytes(a),
            _ => f32::from_le_bytes([a[0], a[1], a[2], a[3]]) as f64,
        })
    };
    for (name, count, props) in &elements {
        for _ in 0..*count {
            let mut xyz = [0f32; 3];
            for (t, list, pname) in props {
                let mut next = |t: &str| -> Result<f64> {
                    match words.as_mut() {
                        Some(w) => w.next().context("PLY file is cut short")?.parse::<f64>().context("bad number in PLY"),
                        None => read_bin(t),
                    }
                };
                match list {
                    Some(ct) => {
                        let n = next(ct)? as usize;
                        let idx: Vec<u32> = (0..n).map(|_| next(t).map(|v| v as u32)).collect::<Result<_>>()?;
                        if name == "face" {
                            for k in 1..idx.len().saturating_sub(1) {
                                tris.push([idx[0], idx[k], idx[k + 1]]);
                            }
                        }
                    }
                    None => {
                        let v = next(t)? as f32;
                        if name == "vertex" {
                            match pname.as_str() {
                                "x" => xyz[0] = v,
                                "y" => xyz[1] = v,
                                "z" => xyz[2] = v,
                                _ => {}
                            }
                        }
                    }
                }
            }
            if name == "vertex" {
                pos.push(xyz);
            }
        }
    }
    Model::finish(pos, tris)
}

fn gltf(b: &[u8]) -> Result<Model> {
    let g = gltf::Gltf::from_slice(b).context("not a valid glTF file")?;
    let buffers = gltf::import_buffers(&g.document, None, g.blob.clone())
        .context("the glTF file refers to separate .bin files; send it as a single .glb instead")?;
    let mut pos = Vec::new();
    let mut tris = Vec::new();
    let scene = g.document.default_scene().or_else(|| g.document.scenes().next());
    let mut stack: Vec<(gltf::Node, [[f32; 4]; 4])> = match &scene {
        Some(s) => s.nodes().map(|n| (n, IDENTITY)).collect(),
        None => g.document.nodes().map(|n| (n, IDENTITY)).collect(),
    };
    while let Some((node, parent)) = stack.pop() {
        let m = mul(&parent, &node.transform().matrix());
        if let Some(mesh) = node.mesh() {
            for prim in mesh.primitives() {
                if prim.mode() != gltf::mesh::Mode::Triangles {
                    continue;
                }
                let r = prim.reader(|buf| buffers.get(buf.index()).map(|d| &d.0[..]));
                let Some(ps) = r.read_positions() else { continue };
                let base = pos.len() as u32;
                for p in ps {
                    pos.push(apply(&m, p));
                }
                let count = pos.len() as u32 - base;
                match r.read_indices() {
                    Some(ix) => {
                        let ix: Vec<u32> = ix.into_u32().collect();
                        for t in ix.chunks_exact(3) {
                            tris.push([base + t[0], base + t[1], base + t[2]]);
                        }
                    }
                    None => {
                        for i in (0..count / 3).map(|i| base + i * 3) {
                            tris.push([i, i + 1, i + 2]);
                        }
                    }
                }
            }
        }
        for c in node.children() {
            stack.push((c, m));
        }
    }
    Model::finish(pos, tris)
}

const IDENTITY: [[f32; 4]; 4] = [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [0.0, 0.0, 0.0, 1.0]];

/// Column-major 4×4 product (glTF's layout).
fn mul(a: &[[f32; 4]; 4], b: &[[f32; 4]; 4]) -> [[f32; 4]; 4] {
    let mut r = [[0.0; 4]; 4];
    for c in 0..4 {
        for row in 0..4 {
            r[c][row] = (0..4).map(|k| a[k][row] * b[c][k]).sum();
        }
    }
    r
}

fn apply(m: &[[f32; 4]; 4], p: [f32; 3]) -> [f32; 3] {
    let mut o = [0.0; 3];
    for (row, out) in o.iter_mut().enumerate() {
        *out = m[0][row] * p[0] + m[1][row] * p[1] + m[2][row] * p[2] + m[3][row];
    }
    o
}

fn three_mf(b: &[u8]) -> Result<Model> {
    use quick_xml::{Reader, events::Event};
    let mut zip = zip::ZipArchive::new(std::io::Cursor::new(b)).context("not a valid 3MF file")?;
    let mut pos = Vec::new();
    let mut tris = Vec::new();
    let names: Vec<String> = zip.file_names().flatten().filter(|n| n.to_ascii_lowercase().ends_with(".model")).map(|n| n.into_owned()).collect();
    if names.is_empty() {
        bail!("no model inside the 3MF file");
    }
    for name in names {
        let mut xml = String::new();
        zip.by_name(&name)?.take(MAX_BYTES * 4).read_to_string(&mut xml)?;
        let mut r = Reader::from_str(&xml);
        let mut base = pos.len() as u32;
        loop {
            match r.read_event() {
                Ok(Event::Start(e)) | Ok(Event::Empty(e)) => {
                    let attr = |k: &[u8]| -> Option<String> {
                        e.attributes().flatten().find(|a| a.key.local_name().as_ref() == k).and_then(|a| std::str::from_utf8(&a.value).ok().map(str::to_owned))
                    };
                    match e.local_name().as_ref() {
                        b"mesh" => base = pos.len() as u32,
                        b"vertex" => {
                            let f = |k: &[u8]| attr(k).and_then(|v| v.parse::<f32>().ok()).unwrap_or(0.0);
                            pos.push([f(b"x"), f(b"y"), f(b"z")]);
                        }
                        b"triangle" => {
                            let f = |k: &[u8]| attr(k).and_then(|v| v.parse::<u32>().ok()).unwrap_or(u32::MAX);
                            tris.push([base.saturating_add(f(b"v1")), base.saturating_add(f(b"v2")), base.saturating_add(f(b"v3"))]);
                        }
                        _ => {}
                    }
                }
                Ok(Event::Eof) => break,
                Err(e) => bail!("bad 3MF model: {e}"),
                _ => {}
            }
        }
    }
    Model::finish(pos, tris)
}

// ───────────────────────────── rendering ─────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct View {
    pub yaw: f32,
    pub pitch: f32,
    pub zoom: f32,
}

impl Default for View {
    fn default() -> Self {
        // A three-quarter view from slightly above; most files are Z-up (3D printing).
        View { yaw: 0.7, pitch: -1.05, zoom: 1.0 }
    }
}

/// Draws the model into `w`×`h` RGBA. `base` is the surface colour, `bg` the background.
pub fn render(model: &Model, view: View, w: u32, h: u32, base: [u8; 3], bg: [u8; 4]) -> Vec<u8> {
    let (w, h) = (w.max(1) as usize, h.max(1) as usize);
    let mut rgba = vec![0u8; w * h * 4];
    for px in rgba.chunks_exact_mut(4) {
        px.copy_from_slice(&bg);
    }
    let mut depth = vec![f32::INFINITY; w * h];
    let (sy, cy) = view.yaw.sin_cos();
    let (sp, cp) = view.pitch.sin_cos();
    // Rotate around Z (yaw), then X (pitch); camera looks down -Z of view space.
    let rot = |p: &[f32; 3]| -> [f32; 3] {
        let x = p[0] * cy - p[1] * sy;
        let y = p[0] * sy + p[1] * cy;
        let z = p[2];
        [x, y * cp - z * sp, y * sp + z * cp]
    };
    let dist = 3.0;
    let scale = (w.min(h) as f32) * 0.5 * 2.6 / dist * view.zoom.clamp(0.2, 20.0) * 1.12;
    let (cx, cyy) = (w as f32 / 2.0, h as f32 / 2.0);
    let view_pos: Vec<[f32; 3]> = model.positions.iter().map(rot).collect();
    let screen: Vec<[f32; 3]> = view_pos
        .iter()
        .map(|v| {
            let z = dist - v[2];
            let s = scale * dist / z.max(0.05);
            [cx + v[0] * s, cyy - v[1] * s, z]
        })
        .collect();
    let light = norm([0.35, 0.55, 0.75]);
    let step = model.triangles.len().div_ceil(MAX_DRAWN).max(1);
    for t in model.triangles.iter().step_by(step) {
        let (a, b, c) = (screen[t[0] as usize], screen[t[1] as usize], screen[t[2] as usize]);
        let (va, vb, vc) = (view_pos[t[0] as usize], view_pos[t[1] as usize], view_pos[t[2] as usize]);
        let n = norm(cross(sub(vb, va), sub(vc, va)));
        // Two-sided: many meshes have flipped or open faces.
        let lambert = (n[0] * light[0] + n[1] * light[1] + n[2] * light[2]).abs();
        let shade = 0.28 + 0.72 * lambert;
        let col = [(base[0] as f32 * shade) as u8, (base[1] as f32 * shade) as u8, (base[2] as f32 * shade) as u8];
        let area = (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0]);
        if area.abs() < 1e-6 {
            continue;
        }
        let x0 = a[0].min(b[0]).min(c[0]).floor().max(0.0) as usize;
        let x1 = (a[0].max(b[0]).max(c[0]).ceil() as usize).min(w - 1);
        let y0 = a[1].min(b[1]).min(c[1]).floor().max(0.0) as usize;
        let y1 = (a[1].max(b[1]).max(c[1]).ceil() as usize).min(h - 1);
        if x0 > x1 || y0 > y1 || a[0].max(b[0]).max(c[0]) < 0.0 || a[1].max(b[1]).max(c[1]) < 0.0 {
            continue;
        }
        let inv = 1.0 / area;
        for y in y0..=y1 {
            let py = y as f32 + 0.5;
            for x in x0..=x1 {
                let px = x as f32 + 0.5;
                let w0 = ((b[0] - px) * (c[1] - py) - (b[1] - py) * (c[0] - px)) * inv;
                let w1 = ((c[0] - px) * (a[1] - py) - (c[1] - py) * (a[0] - px)) * inv;
                let w2 = 1.0 - w0 - w1;
                if w0 < 0.0 || w1 < 0.0 || w2 < 0.0 {
                    continue;
                }
                let z = w0 * a[2] + w1 * b[2] + w2 * c[2];
                let i = y * w + x;
                if z < depth[i] {
                    depth[i] = z;
                    rgba[i * 4..i * 4 + 4].copy_from_slice(&[col[0], col[1], col[2], 255]);
                }
            }
        }
    }
    rgba
}

fn sub(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}

fn norm(v: [f32; 3]) -> [f32; 3] {
    let l = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt().max(1e-12);
    [v[0] / l, v[1] / l, v[2] / l]
}

#[cfg(test)]
mod tests {
    use super::*;

    const CUBE_OBJ: &str = "v 0 0 0\nv 10 0 0\nv 10 10 0\nv 0 10 0\nv 0 0 10\nv 10 0 10\nv 10 10 10\nv 0 10 10\n\
        f 1 2 3 4\nf 5 6 7 8\nf 1 2 6 5\nf 2 3 7 6\nf 3 4 8 7\nf 4 1 5 8\n";

    #[test]
    fn obj_cube() {
        let m = load("cube.obj", CUBE_OBJ.as_bytes()).unwrap();
        assert_eq!(m.triangles.len(), 12);
        assert_eq!(m.size, [10.0, 10.0, 10.0]);
        let img = render(&m, View::default(), 64, 64, [200, 200, 200], [0, 0, 0, 255]);
        let lit = img.chunks_exact(4).filter(|p| p[0] > 0).count();
        assert!(lit > 500, "cube should cover the middle of the image ({lit} px)");
    }

    #[test]
    fn stl_ascii_and_binary_agree() {
        let ascii = "solid t\nfacet normal 0 0 1\nouter loop\nvertex 0 0 0\nvertex 1 0 0\nvertex 0 1 0\nendloop\nendfacet\nendsolid t\n";
        let a = load("t.stl", ascii.as_bytes()).unwrap();
        let mut bin = vec![0u8; 80];
        bin.extend(1u32.to_le_bytes());
        bin.extend([0u8; 12]);
        for v in [[0f32, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]] {
            for c in v {
                bin.extend(c.to_le_bytes());
            }
        }
        bin.extend([0u8; 2]);
        let b = load("t.stl", &bin).unwrap();
        assert_eq!(a.triangles.len(), 1);
        assert_eq!(a.positions, b.positions);
    }

    #[test]
    fn ply_ascii_and_binary() {
        let ascii = "ply\nformat ascii 1.0\nelement vertex 3\nproperty float x\nproperty float y\nproperty float z\nelement face 1\nproperty list uchar int vertex_indices\nend_header\n0 0 0\n1 0 0\n0 1 0\n3 0 1 2\n";
        assert_eq!(load("t.ply", ascii.as_bytes()).unwrap().triangles.len(), 1);
        let mut bin = b"ply\nformat binary_little_endian 1.0\nelement vertex 3\nproperty float x\nproperty float y\nproperty float z\nelement face 1\nproperty list uchar int vertex_indices\nend_header\n".to_vec();
        for v in [[0f32, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]] {
            for c in v {
                bin.extend(c.to_le_bytes());
            }
        }
        bin.push(3);
        for i in [0i32, 1, 2] {
            bin.extend(i.to_le_bytes());
        }
        let m = load("t.ply", &bin).unwrap();
        assert_eq!(m.triangles, vec![[0, 1, 2]]);
    }

    #[test]
    fn three_mf_minimal() {
        let model = r#"<?xml version="1.0"?><model xmlns="http://schemas.microsoft.com/3dmanufacturing/core/2015/02"><resources><object id="1" type="model"><mesh><vertices><vertex x="0" y="0" z="0"/><vertex x="5" y="0" z="0"/><vertex x="0" y="5" z="0"/></vertices><triangles><triangle v1="0" v2="1" v3="2"/></triangles></mesh></object></resources><build><item objectid="1"/></build></model>"#;
        let mut buf = std::io::Cursor::new(Vec::new());
        {
            let mut z = zip::ZipWriter::new(&mut buf);
            z.start_file("3D/3dmodel.model", zip::write::SimpleFileOptions::default()).unwrap();
            std::io::Write::write_all(&mut z, model.as_bytes()).unwrap();
            z.finish().unwrap();
        }
        let m = load("part.3mf", buf.get_ref()).unwrap();
        assert_eq!(m.triangles.len(), 1);
        assert_eq!(m.size[0], 5.0);
    }

    #[test]
    fn rejects_garbage() {
        assert!(load("x.stl", b"hello").is_err());
        assert!(load("x.glb", b"hello").is_err());
    }
}

#[cfg(test)]
mod bench {
    /// `cargo test --release model3d::bench -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn big_model_render_time() {
        let (n, m) = (800usize, 320usize);
        let mut pos = Vec::new();
        let mut tris = Vec::new();
        for i in 0..n {
            for j in 0..m {
                let a = i as f32 / n as f32 * std::f32::consts::TAU;
                let b = j as f32 / m as f32 * std::f32::consts::TAU;
                pos.push([(3.0 + b.cos()) * a.cos(), (3.0 + b.cos()) * a.sin(), b.sin()]);
                let (p, q, r, s) = (i * m + j, ((i + 1) % n) * m + j, ((i + 1) % n) * m + (j + 1) % m, i * m + (j + 1) % m);
                tris.push([p as u32, q as u32, r as u32]);
                tris.push([p as u32, r as u32, s as u32]);
            }
        }
        let model = super::Model::finish(pos, tris).unwrap();
        for (w, h) in [(840, 520), (2000, 1200)] {
            let t = std::time::Instant::now();
            let _ = super::render(&model, super::View::default(), w, h, [200; 3], [0, 0, 0, 255]);
            println!("{} triangles at {w}x{h}: {:?}", model.triangles.len(), t.elapsed());
        }
    }
}
