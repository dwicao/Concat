// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah and Concat contributors

//! 3D model files as media: glTF (.glb/.gltf), Wavefront OBJ (+MTL),
//! PLY (ascii/binary), STL (ascii/binary), COLLADA (.dae), USDZ
//! (stored-zip glTF) and binary FBX, parsed to flat-shaded triangles
//! and rasterised software-side into a still picture — the model's
//! canonical three-quarter view, fitted and centred with transparent
//! margins. The clip's own placement (including its 3D turn and depth)
//! then moves that picture in space like any other media.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use concat_core::frame::Frame;

/// Extensions recognised as 3D model media.
pub const MODEL_EXTENSIONS: &[&str] = &[
    "glb", "gltf", "obj", "stl", "ply", "dae", "usdz", "fbx", "x3db", "wrl",
];

/// Whether `path` names a 3D model file by extension.
pub fn is_model_path(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| MODEL_EXTENSIONS.contains(&e.to_ascii_lowercase().as_str()))
}

/// One triangle: three corners (model space, y-up), a colour and the
/// flat normal (model space, normalised-ish, may be zero).
pub type Tri = ([f32; 3], [f32; 3], [f32; 3], [u8; 3], [f32; 3]);

/// A parsed model: triangles plus its axis-aligned bounds.
#[derive(Clone, Debug, Default)]
pub struct Mesh {
    /// The triangles, in model space.
    pub tris: Vec<Tri>,
    /// Lowest corner of the axis-aligned bounds, model units.
    pub bounds_min: [f32; 3],
    /// Highest corner of the axis-aligned bounds, model units.
    pub bounds_max: [f32; 3],
}

impl Mesh {
    /// How many triangles the model holds.
    pub fn triangle_count(&self) -> usize {
        self.tris.len()
    }
    /// Bounds size in model units (x, y, z).
    pub fn size(&self) -> [f64; 3] {
        [
            (self.bounds_max[0] - self.bounds_min[0]) as f64,
            (self.bounds_max[1] - self.bounds_min[1]) as f64,
            (self.bounds_max[2] - self.bounds_min[2]) as f64,
        ]
    }
    fn push_tri(&mut self, a: [f32; 3], b: [f32; 3], c: [f32; 3], col: [u8; 3]) {
        let u = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
        let v = [c[0] - a[0], c[1] - a[1], c[2] - a[2]];
        let n = [
            u[1] * v[2] - u[2] * v[1],
            u[2] * v[0] - u[0] * v[2],
            u[0] * v[1] - u[1] * v[0],
        ];
        for p in [a, b, c] {
            for ((mn, mx), pv) in self
                .bounds_min
                .iter_mut()
                .zip(self.bounds_max.iter_mut())
                .zip(p.iter())
            {
                *mn = mn.min(*pv);
                *mx = mx.max(*pv);
            }
        }
        self.tris.push((a, b, c, col, n));
    }
}

/// Parse any supported model file. `Err` carries a plain reason.
pub fn parse_model(path: &Path) -> Result<Mesh, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    parse_model_bytes(path, &bytes)
}

/// Parse a model from memory; `path` supplies the format (by
/// extension) and the directory sidecar files (MTL, external glTF
/// buffers) resolve against.
pub fn parse_model_bytes(path: &Path, bytes: &[u8]) -> Result<Mesh, String> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "glb" => parse_glb(bytes),
        "gltf" => {
            let dir = path.parent().unwrap_or_else(|| Path::new("."));
            let root: serde_json::Value =
                serde_json::from_slice(bytes).map_err(|e| format!("gltf json: {e}"))?;
            parse_gltf(&root, &|uri| match uri {
                Some(u) if !u.is_empty() && !u.starts_with("data:") => {
                    std::fs::read(dir.join(u)).map_err(|e| format!("{u}: {e}"))
                }
                _ => Err("embedded buffer".into()),
            })
        }
        "obj" => parse_obj(path, bytes),
        "ply" => parse_ply(bytes),
        "stl" => parse_stl(bytes),
        "dae" => parse_dae(bytes),
        "usdz" => parse_usdz(bytes),
        "fbx" => parse_fbx(bytes),
        "x3db" | "wrl" => Err(format!(".{ext} VRML/X3D is not supported yet")),
        _ => Err(format!("unsupported 3D model extension .{ext}")),
    }
}

// ---------------------------------------------------------------- glTF
fn gltf_color(mat: Option<&serde_json::Value>) -> [u8; 3] {
    let Some(mat) = mat else {
        return [160, 160, 160];
    };
    let name = mat
        .get("name")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if let Some(fc) = mat
        .get("pbrMetallicRoughness")
        .and_then(|p| p.get("baseColorFactor"))
        .and_then(|v| v.as_array())
    {
        let rgb: Vec<f64> = fc.iter().filter_map(|c| c.as_f64()).collect();
        if rgb.len() >= 3 && rgb[..3].iter().any(|c| (*c - 1.0).abs() > 0.01) {
            return [rgb[0], rgb[1], rgb[2]].map(|c| (c.clamp(0.0, 1.0) * 255.0) as u8);
        }
    }
    for (key, col) in [
        ("bark", [110, 78, 48]),
        ("leaves", [66, 118, 58]),
        ("pine", [66, 118, 58]),
        ("darkwood", [96, 64, 38]),
        ("wood_light", [176, 132, 88]),
        ("wood", [150, 104, 62]),
        ("stone", [128, 128, 124]),
        ("metal", [120, 124, 130]),
        ("glass", [170, 210, 225]),
        ("plastic", [180, 80, 70]),
        ("chrome", [200, 205, 215]),
        ("gold", [205, 165, 70]),
    ] {
        if name.contains(key) {
            return col;
        }
    }
    [150, 150, 150]
}

type BufferSource<'a> = dyn Fn(Option<&str>) -> Result<Vec<u8>, String> + 'a;

fn parse_gltf(root: &serde_json::Value, read_buffer: &BufferSource) -> Result<Mesh, String> {
    let buffers: Vec<Vec<u8>> = root
        .get("buffers")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .map(|b| {
                    let uri = b.get("uri").and_then(|v| v.as_str());
                    read_buffer(uri).unwrap_or_default()
                })
                .collect()
        })
        .unwrap_or_default();
    let read_acc = |ai: usize| -> (Vec<[f32; 4]>, usize, u32) {
        let acc = &root["accessors"][ai];
        let bv = &root["bufferViews"][acc["bufferView"].as_u64().unwrap_or(0) as usize];
        let buf = &buffers[bv.get("buffer").and_then(|v| v.as_u64()).unwrap_or(0) as usize];
        let ctype = acc["componentType"].as_u64().unwrap_or(5126);
        let ncomp = match acc["type"].as_str().unwrap_or("SCALAR") {
            "VEC2" => 2,
            "VEC3" => 3,
            "VEC4" => 4,
            _ => 1,
        };
        let count = acc["count"].as_u64().unwrap_or(0) as usize;
        let start = bv.get("byteOffset").and_then(|v| v.as_u64()).unwrap_or(0) as usize
            + acc.get("byteOffset").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
        let (fmt_size, _fmt) = match ctype {
            5120 => (1, "i8"),
            5121 => (1, "u8"),
            5122 => (2, "i16"),
            5123 => (2, "u16"),
            5125 => (4, "u32"),
            _ => (4, "f32"),
        };
        let stride = bv
            .get("byteStride")
            .and_then(|v| v.as_u64())
            .unwrap_or((fmt_size * ncomp) as u64) as usize;
        let mut out = Vec::with_capacity(count);
        for i in 0..count {
            let at = start + i * stride;
            let mut vals = [0f32; 4];
            for (c, slot) in vals.iter_mut().enumerate().take(ncomp) {
                let o = at + c * fmt_size;
                if o + fmt_size > buf.len() {
                    *slot = 0.0;
                    continue;
                }
                let norm = acc
                    .get("normalized")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                *slot = match ctype {
                    5120 => buf[o] as i8 as f32,
                    5121 => buf[o] as f32 / if norm { 255.0 } else { 1.0 },
                    5122 => {
                        i16::from_le_bytes([buf[o], buf[o + 1]]) as f32
                            / if norm { 32767.0 } else { 1.0 }
                    }
                    5123 => {
                        u16::from_le_bytes([buf[o], buf[o + 1]]) as f32
                            / if norm { 65535.0 } else { 1.0 }
                    }
                    5125 => u32::from_le_bytes([buf[o], buf[o + 1], buf[o + 2], buf[o + 3]]) as f32,
                    _ => f32::from_le_bytes([buf[o], buf[o + 1], buf[o + 2], buf[o + 3]]),
                };
            }
            out.push(vals);
        }
        (out, count, ctype as u32)
    };

    fn mat4_mul(a: &[[f32; 4]; 4], b: &[[f32; 4]; 4]) -> [[f32; 4]; 4] {
        let mut o = [[0f32; 4]; 4];
        for i in 0..4 {
            for j in 0..4 {
                o[i][j] = (0..4).map(|k| a[i][k] * b[k][j]).sum();
            }
        }
        o
    }
    fn node_matrix(node: &serde_json::Value) -> [[f32; 4]; 4] {
        if let Some(m) = node.get("matrix").and_then(|v| v.as_array()) {
            let mut o = [[0f32; 4]; 4];
            for i in 0..4 {
                for j in 0..4 {
                    o[i][j] = m[j * 4 + i].as_f64().unwrap_or(0.0) as f32;
                }
            }
            return o;
        }
        let t = node.get("translation").and_then(|v| v.as_array());
        let (x, y, z, w) = node
            .get("rotation")
            .and_then(|v| v.as_array())
            .map(|q| {
                (
                    q[0].as_f64().unwrap_or(0.0) as f32,
                    q[1].as_f64().unwrap_or(0.0) as f32,
                    q[2].as_f64().unwrap_or(0.0) as f32,
                    q[3].as_f64().unwrap_or(0.0) as f32,
                )
            })
            .unwrap_or((0.0, 0.0, 0.0, 1.0));
        let s = node.get("scale").and_then(|v| v.as_array());
        let (sx, sy, sz) = (
            s.map(|v| v[0].as_f64().unwrap_or(1.0) as f32)
                .unwrap_or(1.0),
            s.map(|v| v[1].as_f64().unwrap_or(1.0) as f32)
                .unwrap_or(1.0),
            s.map(|v| v[2].as_f64().unwrap_or(1.0) as f32)
                .unwrap_or(1.0),
        );
        let r = [
            [
                1.0 - 2.0 * (y * y + z * z),
                2.0 * (x * y - z * w),
                2.0 * (x * z + y * w),
                0.0,
            ],
            [
                2.0 * (x * y + z * w),
                1.0 - 2.0 * (x * x + z * z),
                2.0 * (y * z - x * w),
                0.0,
            ],
            [
                2.0 * (x * z - y * w),
                2.0 * (y * z + x * w),
                1.0 - 2.0 * (x * x + y * y),
                0.0,
            ],
            [0.0, 0.0, 0.0, 1.0],
        ];
        let mut o = r;
        o[0][0] *= sx;
        o[0][1] *= sx;
        o[0][2] *= sx;
        o[1][0] *= sy;
        o[1][1] *= sy;
        o[1][2] *= sy;
        o[2][0] *= sz;
        o[2][1] *= sz;
        o[2][2] *= sz;
        o[0][3] = t
            .map(|v| v[0].as_f64().unwrap_or(0.0) as f32)
            .unwrap_or(0.0);
        o[1][3] = t
            .map(|v| v[1].as_f64().unwrap_or(0.0) as f32)
            .unwrap_or(0.0);
        o[2][3] = t
            .map(|v| v[2].as_f64().unwrap_or(0.0) as f32)
            .unwrap_or(0.0);
        o
    }

    let mut mesh = Mesh::default();
    fn walk(
        root: &serde_json::Value,
        read_acc: &dyn Fn(usize) -> (Vec<[f32; 4]>, usize, u32),
        node_i: usize,
        parent: &[[f32; 4]; 4],
        mesh: &mut Mesh,
    ) {
        let node = &root["nodes"][node_i];
        let m = mat4_mul(parent, &node_matrix(node));
        if let Some(mi) = node.get("mesh").and_then(|v| v.as_u64()) {
            let prims = root["meshes"][mi as usize]["primitives"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            for prim in &prims {
                let Some(pos_ai) = prim["attributes"]["POSITION"].as_u64() else {
                    continue;
                };
                let (pos, _, _) = read_acc(pos_ai as usize);
                let vcol: Option<Vec<[f32; 4]>> = prim["attributes"]["COLOR_0"]
                    .as_u64()
                    .map(|ai| read_acc(ai as usize).0);
                let base_col = prim
                    .get("material")
                    .and_then(|v| v.as_u64())
                    .and_then(|idx| root["materials"].get(idx as usize))
                    .map(|m| gltf_color(Some(m)))
                    .unwrap_or([150, 150, 150]);
                let world: Vec<[f32; 3]> = pos
                    .iter()
                    .map(|p| {
                        [
                            m[0][0] * p[0] + m[0][1] * p[1] + m[0][2] * p[2] + m[0][3],
                            m[1][0] * p[0] + m[1][1] * p[1] + m[1][2] * p[2] + m[1][3],
                            m[2][0] * p[0] + m[2][1] * p[1] + m[2][2] * p[2] + m[2][3],
                        ]
                    })
                    .collect();
                let face_col = |tri: [usize; 3]| -> [u8; 3] {
                    if let Some(vc) = &vcol {
                        let c: Vec<f64> = (0..3)
                            .map(|ch| {
                                tri.iter()
                                    .map(|&i| vc.get(i).map(|v| v[ch] as f64).unwrap_or(0.0))
                                    .sum::<f64>()
                                    / 3.0
                            })
                            .collect();
                        let lum = (c[0] + c[1] + c[2]) / 3.0;
                        if lum > 0.92 {
                            return base_col;
                        }
                        if lum < 0.22 {
                            return [0, 1, 2].map(|ch| {
                                ((c[ch] * 0.45 + base_col[ch] as f64 / 255.0 * 0.55)
                                    .clamp(0.0, 1.0)
                                    * 255.0) as u8
                            });
                        }
                        return [c[0], c[1], c[2]].map(|v| (v.clamp(0.0, 1.0) * 255.0) as u8);
                    }
                    base_col
                };
                let push_tri = |a: usize, b: usize, c: usize, mesh: &mut Mesh| {
                    mesh.push_tri(world[a], world[b], world[c], face_col([a, b, c]));
                };
                match prim.get("indices").and_then(|v| v.as_u64()) {
                    Some(ii) => {
                        let (idx, n, _ct) = read_acc(ii as usize);
                        let ints: Vec<usize> = idx.iter().map(|v| v[0] as usize).collect();
                        let _ = n;
                        for t in ints.chunks_exact(3) {
                            if t.iter().all(|&i| i < world.len()) {
                                push_tri(t[0], t[1], t[2], mesh);
                            }
                        }
                    }
                    None => {
                        for t in (0..world.len()).step_by(3) {
                            if t + 2 < world.len() {
                                push_tri(t, t + 1, t + 2, mesh);
                            }
                        }
                    }
                }
            }
        }
        if let Some(children) = node.get("children").and_then(|v| v.as_array()) {
            for ch in children {
                if let Some(ci) = ch.as_u64() {
                    walk(root, read_acc, ci as usize, &m, mesh);
                }
            }
        }
    }
    let scene_i = root.get("scene").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
    let roots: Vec<usize> = root["scenes"][scene_i]["nodes"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_u64())
                .map(|v| v as usize)
                .collect()
        })
        .unwrap_or_default();
    let ident = [
        [1.0, 0.0, 0.0, 0.0],
        [0.0, 1.0, 0.0, 0.0],
        [0.0, 0.0, 1.0, 0.0],
        [0.0, 0.0, 0.0, 1.0],
    ];
    for r in roots {
        walk(root, &read_acc, r, &ident, &mut mesh);
    }
    if mesh.tris.is_empty() {
        return Err("no triangles in model".into());
    }
    Ok(mesh)
}

fn parse_glb(bytes: &[u8]) -> Result<Mesh, String> {
    if bytes.len() < 20 || &bytes[0..4] != b"glTF" {
        return Err("not a GLB file".into());
    }
    let jlen = u32::from_le_bytes(bytes[12..16].try_into().unwrap()) as usize;
    let root: serde_json::Value =
        serde_json::from_slice(&bytes[20..20 + jlen]).map_err(|e| format!("glb json: {e}"))?;
    let mut bin = Vec::new();
    let mut off = 20 + jlen;
    if bytes.len() >= off + 8 && &bytes[off + 4..off + 8] == b"BIN\0" {
        let blen = u32::from_le_bytes(bytes[off..off + 4].try_into().unwrap()) as usize;
        bin = bytes[off + 8..(off + 8 + blen).min(bytes.len())].to_vec();
        let _ = &mut off;
    }
    parse_gltf(&root, &|_uri| Ok(bin.clone()))
}

// ---------------------------------------------------------------- OBJ
fn parse_obj(path: &Path, bytes: &[u8]) -> Result<Mesh, String> {
    let text = String::from_utf8_lossy(bytes);
    let mut mats: HashMap<String, [u8; 3]> = HashMap::new();
    if let Some(mtllib) = text.lines().find_map(|l| l.strip_prefix("mtllib ")) {
        let mp = path.parent().unwrap_or(Path::new(".")).join(mtllib.trim());
        if let Ok(mt) = std::fs::read_to_string(&mp) {
            let mut cur: Option<String> = None;
            for line in mt.lines() {
                let mut it = line.split_whitespace();
                match it.next() {
                    Some("newmtl") => cur = it.next().map(str::to_string),
                    Some("Kd") => {
                        let rgb: Vec<f32> = it.filter_map(|v| v.parse().ok()).collect();
                        if rgb.len() >= 3
                            && let Some(name) = &cur
                        {
                            mats.insert(
                                name.clone(),
                                [rgb[0], rgb[1], rgb[2]]
                                    .map(|c| (c.clamp(0.0, 1.0) * 255.0) as u8),
                            );
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    let mut verts: Vec<[f32; 3]> = Vec::new();
    let mut mesh = Mesh::default();
    let mut mat = [150u8, 150, 150];
    let idx_of = |tok: &str, n: usize| -> Option<usize> {
        let head = tok.split('/').next()?;
        let v: i64 = head.parse().ok()?;
        let i = if v > 0 { v - 1 } else { n as i64 + v };
        (i >= 0 && (i as usize) < n).then_some(i as usize)
    };
    for line in text.lines() {
        let mut it = line.split_whitespace();
        match it.next() {
            Some("usemtl") => {
                if let Some(name) = it.next()
                    && let Some(c) = mats.get(name)
                {
                    mat = *c;
                }
            }
            Some("v") => {
                let p: Vec<f32> = it.filter_map(|v| v.parse().ok()).collect();
                if p.len() >= 3 {
                    verts.push([p[0], p[1], p[2]]);
                }
            }
            Some("f") => {
                let face: Vec<usize> = it.filter_map(|tok| idx_of(tok, verts.len())).collect();
                for i in 1..face.len().saturating_sub(1) {
                    mesh.push_tri(verts[face[0]], verts[face[i]], verts[face[i + 1]], mat);
                }
            }
            _ => {}
        }
    }
    if mesh.tris.is_empty() {
        return Err("no faces in OBJ".into());
    }
    Ok(mesh)
}

// ---------------------------------------------------------------- PLY
fn parse_ply(bytes: &[u8]) -> Result<Mesh, String> {
    let text_start = bytes
        .windows(10)
        .position(|w| w == b"end_header")
        .ok_or("PLY header not terminated")?;
    let header_end = text_start
        + 10
        + if bytes.get(text_start + 10) == Some(&b'\r') {
            2
        } else if bytes.get(text_start + 10) == Some(&b'\n') {
            1
        } else {
            0
        };
    let header = String::from_utf8_lossy(&bytes[..header_end]).to_string();
    let binary = header.contains("format binary_little_endian")
        || header.contains("format binary_big_endian");
    let be = header.contains("binary_big_endian");
    let mut nv = 0usize;
    let mut nf = 0usize;
    let mut vprops: Vec<String> = Vec::new();
    let mut in_vertex = false;
    for line in header.lines() {
        let mut it = line.split_whitespace();
        match (it.next(), it.next(), it.next()) {
            (Some("element"), Some("vertex"), Some(n)) => {
                nv = n.parse().unwrap_or(0);
                in_vertex = true;
            }
            (Some("element"), Some("face"), Some(n)) => {
                nf = n.parse().unwrap_or(0);
                in_vertex = false;
            }
            (Some("property"), Some(_t), Some(name)) if in_vertex => vprops.push(name.to_string()),
            (Some("property"), Some(_lt), Some(_n)) if !in_vertex => {}
            _ => {}
        }
    }
    let xi = vprops.iter().position(|p| p == "x").unwrap_or(0);
    let yi = vprops.iter().position(|p| p == "y").unwrap_or(1);
    let zi = vprops.iter().position(|p| p == "z").unwrap_or(2);
    let ri = vprops.iter().position(|p| p == "red");
    let gi = vprops.iter().position(|p| p == "green");
    let bi = vprops.iter().position(|p| p == "blue");
    let mut verts: Vec<[f32; 3]> = Vec::with_capacity(nv);
    let mut vcols: Vec<[u8; 3]> = Vec::with_capacity(nv);
    let mut faces: Vec<Vec<usize>> = Vec::with_capacity(nf);
    if binary {
        // Fixed per-vertex stride from property types (f32 assumed for xyz;
        // colour props may be uchar — detected by name with the common
        // layouts handled by scanning floats when colour props absent).
        let has_color = ri.is_some();
        let stride = if has_color { 15 } else { 12 };
        let mut off = header_end;
        let rd32 = |b: &[u8], o: usize, be: bool| -> f32 {
            let x = [b[o], b[o + 1], b[o + 2], b[o + 3]];
            if be {
                f32::from_be_bytes(x)
            } else {
                f32::from_le_bytes(x)
            }
        };
        for _ in 0..nv {
            if off + stride > bytes.len() {
                break;
            }
            let get = |i: usize| rd32(bytes, off + i * 4, be);
            verts.push([get(xi), get(yi), get(zi)]);
            if has_color {
                let base = off + (6 * 4);
                vcols.push([bytes[base], bytes[base + 1], bytes[base + 2]]);
                let _ = base;
            }
            off += stride;
        }
        // Faces follow; count-prefixed index lists (uchar count, int32 idx).
        for _ in 0..nf {
            if off >= bytes.len() {
                break;
            }
            let cnt = bytes[off] as usize;
            off += 1;
            let mut f = Vec::with_capacity(cnt);
            for _ in 0..cnt {
                if off + 4 > bytes.len() {
                    break;
                }
                let v = if be {
                    i32::from_be_bytes(bytes[off..off + 4].try_into().unwrap())
                } else {
                    i32::from_le_bytes(bytes[off..off + 4].try_into().unwrap())
                };
                f.push(v.max(0) as usize);
                off += 4;
            }
            faces.push(f);
        }
    } else {
        let body = String::from_utf8_lossy(&bytes[header_end..]).to_string();
        let mut lines = body.lines().filter(|l| !l.trim().is_empty());
        for _ in 0..nv {
            let Some(line) = lines.next() else { break };
            let nums: Vec<f32> = line
                .split_whitespace()
                .filter_map(|v| v.parse().ok())
                .collect();
            if nums.len() < 3 {
                continue;
            }
            verts.push([nums[xi], nums[yi], nums[zi]]);
            if let (Some(r), Some(g), Some(b)) = (ri, gi, bi) {
                vcols.push([
                    nums[r].clamp(0.0, 255.0) as u8,
                    nums[g].clamp(0.0, 255.0) as u8,
                    nums[b].clamp(0.0, 255.0) as u8,
                ]);
            }
        }
        for _ in 0..nf {
            let Some(line) = lines.next() else { break };
            let mut it = line.split_whitespace();
            let Some(cnt) = it.next().and_then(|v| v.parse::<usize>().ok()) else {
                continue;
            };
            faces.push(it.filter_map(|v| v.parse().ok()).take(cnt).collect());
        }
    }
    let mut mesh = Mesh::default();
    for f in &faces {
        if f.len() < 3 {
            continue;
        }
        for wi in 1..f.len().saturating_sub(1) {
            let (a, b, c) = (f[0], f[wi], f[wi + 1]);
            let _ = wi;
            if a < verts.len() && b < verts.len() && c < verts.len() {
                let col = if vcols.len() == verts.len() {
                    [
                        (vcols[a][0] as u32 + vcols[b][0] as u32 + vcols[c][0] as u32) as u8 / 3,
                        (vcols[a][1] as u32 + vcols[b][1] as u32 + vcols[c][1] as u32) as u8 / 3,
                        (vcols[a][2] as u32 + vcols[b][2] as u32 + vcols[c][2] as u32) as u8 / 3,
                    ]
                } else {
                    [150, 150, 150]
                };
                mesh.push_tri(verts[a], verts[b], verts[c], col);
            }
        }
    }
    if mesh.tris.is_empty() {
        return Err("no faces in PLY".into());
    }
    Ok(mesh)
}

// ---------------------------------------------------------------- STL
fn parse_stl(bytes: &[u8]) -> Result<Mesh, String> {
    let mut mesh = Mesh::default();
    let is_ascii = bytes.starts_with(b"solid") && bytes.windows(5).any(|w| w == b"facet");
    if is_ascii {
        let text = String::from_utf8_lossy(bytes);
        let mut verts: Vec<[f32; 3]> = Vec::new();
        for line in text.lines() {
            let t: Vec<&str> = line.split_whitespace().collect();
            if t.first() == Some(&"vertex")
                && t.len() >= 4
                && let (Ok(x), Ok(y), Ok(z)) = (
                    t[1].parse::<f32>(),
                    t[2].parse::<f32>(),
                    t[3].parse::<f32>(),
                ) {
                    verts.push([x, y, z]);
                }
        }
        for t in verts.chunks_exact(3) {
            mesh.push_tri(t[0], t[1], t[2], [150, 150, 150]);
        }
    } else if bytes.len() >= 84 {
        let n = u32::from_le_bytes(bytes[80..84].try_into().unwrap()) as usize;
        let mut off = 84;
        for _ in 0..n {
            if off + 50 > bytes.len() {
                break;
            }
            let rd = |o: usize| f32::from_le_bytes(bytes[o..o + 4].try_into().unwrap());
            let v = |k: usize| {
                [
                    rd(off + 12 + k * 12),
                    rd(off + 16 + k * 12),
                    rd(off + 20 + k * 12),
                ]
            };
            mesh.push_tri(v(0), v(1), v(2), [150, 150, 150]);
            off += 50;
        }
    }
    if mesh.tris.is_empty() {
        return Err("no triangles in STL".into());
    }
    Ok(mesh)
}

// ---------------------------------------------------------------- DAE (COLLADA, subset)
fn parse_dae(bytes: &[u8]) -> Result<Mesh, String> {
    let text = String::from_utf8_lossy(bytes).to_string();
    let floats = |tag: &str| -> Vec<f32> {
        text.split(&format!("<{tag}"))
            .nth(1)
            .and_then(|rest| rest.split('>').nth(1))
            .and_then(|inner| inner.split('<').next())
            .map(|inner| {
                inner
                    .split_whitespace()
                    .filter_map(|v| v.parse().ok())
                    .collect()
            })
            .unwrap_or_default()
    };
    let positions = floats("float_array");
    let mut mesh = Mesh::default();
    if positions.len() >= 9 {
        let verts: Vec<[f32; 3]> = positions
            .chunks_exact(3)
            .map(|c| [c[0], c[1], c[2]])
            .collect();
        // first <p> index list (polylist/polygons share it)
        let idx: Vec<i64> = text
            .split("<p>")
            .nth(1)
            .and_then(|rest| rest.split('<').next())
            .map(|inner| {
                inner
                    .split_whitespace()
                    .filter_map(|v| v.parse().ok())
                    .collect()
            })
            .unwrap_or_default();
        // stride: number of inputs in the primitive sharing this <p> is
        // commonly 1 (positions only) or 2 (positions+normals interleaved)
        let stride = if text.contains("<input semantic=\"NORMAL\"") {
            2
        } else {
            1
        };
        for t in idx.chunks_exact(3 * stride.max(1)) {
            let (a, b, c) = (t[0], t[stride], t[2 * stride]);
            let ok = |i: i64| i >= 0 && (i as usize) < verts.len();
            if ok(a) && ok(b) && ok(c) {
                mesh.push_tri(
                    verts[a as usize],
                    verts[b as usize],
                    verts[c as usize],
                    [150, 150, 150],
                );
            }
        }
        if mesh.tris.is_empty() && verts.len() >= 3 {
            for t in verts.chunks_exact(3) {
                mesh.push_tri(t[0], t[1], t[2], [150, 150, 150]);
            }
        }
    }
    if mesh.tris.is_empty() {
        return Err("no triangles in DAE".into());
    }
    Ok(mesh)
}

// ---------------------------------------------------------------- USDZ (stored zip)
fn parse_usdz(bytes: &[u8]) -> Result<Mesh, String> {
    // USDZ is a zip archive with stored (uncompressed) entries; walk
    // local file headers directly — no zip dependency needed.
    let mut off = 0usize;
    let mut glb: Option<Vec<u8>> = None;
    let mut gltf_json: Option<Vec<u8>> = None;
    let mut entries: HashMap<String, Vec<u8>> = HashMap::new();
    while off + 30 <= bytes.len() {
        if &bytes[off..off + 4] != b"PK\x03\x04" {
            break;
        }
        let method = u16::from_le_bytes(bytes[off + 8..off + 10].try_into().unwrap());
        let csize = u32::from_le_bytes(bytes[off + 18..off + 22].try_into().unwrap()) as usize;
        let nlen = u16::from_le_bytes(bytes[off + 26..off + 28].try_into().unwrap()) as usize;
        let elen = u16::from_le_bytes(bytes[off + 28..off + 30].try_into().unwrap()) as usize;
        let name = String::from_utf8_lossy(&bytes[off + 30..off + 30 + nlen]).to_string();
        let data_at = off + 30 + nlen + elen;
        if method != 0 {
            return Err(format!(
                "USDZ entry {name} is compressed ({method}); only stored entries are supported"
            ));
        }
        let data = bytes[data_at..(data_at + csize).min(bytes.len())].to_vec();
        if name.ends_with(".glb") && glb.is_none() {
            glb = Some(data.clone());
        } else if name.ends_with(".gltf") && gltf_json.is_none() {
            gltf_json = Some(data.clone());
        }
        entries.insert(name, data);
        off = data_at + csize;
    }
    if let Some(g) = glb {
        return parse_glb(&g);
    }
    if let Some(j) = gltf_json {
        let root: serde_json::Value =
            serde_json::from_slice(&j).map_err(|e| format!("usdz gltf: {e}"))?;
        let mut sorted: Vec<(&String, &Vec<u8>)> = entries.iter().collect();
        sorted.sort_by_key(|(n, _)| *n);
        return parse_gltf(&root, &|uri| match uri {
            Some(u) => entries
                .get(u.rsplit('/').next().unwrap_or(u))
                .cloned()
                .or_else(|| entries.get(u).cloned())
                .ok_or_else(|| format!("usdz entry {u} missing")),
            None => Err("no buffer uri".into()),
        });
    }
    Err("no .glb/.gltf inside USDZ".into())
}

// ---------------------------------------------------------------- FBX (binary, subset)
struct FbxNode {
    name: String,
    props: Vec<FbxProp>,
    children: Vec<FbxNode>,
}
enum FbxProp {
    I(i64),
    F(f64),
    S(String),
    Arr(Vec<f64>),
    IArr(Vec<i32>),
}

fn fbx_read_array(
    data: &[u8],
    off: &mut usize,
    elem: usize,
    count: usize,
    total: usize,
) -> Vec<u8> {
    let _ = total;
    let raw = data[*off..*off + count * elem].to_vec();
    *off += count * elem;
    raw
}

fn fbx_parse(data: &[u8], off: &mut usize, end: usize, ver: u32) -> Vec<FbxNode> {
    let mut nodes = Vec::new();
    loop {
        if *off + 13 > end {
            break;
        }
        let (eoff, nprops, plen, nlen) = if ver >= 7500 {
            if *off + 25 > end {
                break;
            }
            (
                u64::from_le_bytes(data[*off..*off + 8].try_into().unwrap()) as usize,
                u32::from_le_bytes(data[*off + 8..*off + 12].try_into().unwrap()),
                u32::from_le_bytes(data[*off + 12..*off + 16].try_into().unwrap()),
                data[*off + 24] as usize,
            )
        } else {
            (
                u32::from_le_bytes(data[*off..*off + 4].try_into().unwrap()) as usize,
                u32::from_le_bytes(data[*off + 4..*off + 8].try_into().unwrap()),
                u32::from_le_bytes(data[*off + 8..*off + 12].try_into().unwrap()),
                data[*off + 12] as usize,
            )
        };
        let _ = plen;
        let hdr = if ver >= 7500 { 25 } else { 13 };
        if eoff == 0 || nlen == 0 {
            *off = end;
            break;
        }
        *off += hdr;
        let name = String::from_utf8_lossy(&data[*off..*off + nlen]).to_string();
        *off += nlen;
        let mut props = Vec::new();
        for _ in 0..nprops {
            if *off >= end {
                break;
            }
            let ty = data[*off] as char;
            *off += 1;
            match ty {
                'Y' => {
                    props.push(FbxProp::I(i16::from_le_bytes(
                        data[*off..*off + 2].try_into().unwrap(),
                    ) as i64));
                    *off += 2;
                }
                'C' => {
                    props.push(FbxProp::I(data[*off] as i64));
                    *off += 1;
                }
                'I' => {
                    props.push(FbxProp::I(i32::from_le_bytes(
                        data[*off..*off + 4].try_into().unwrap(),
                    ) as i64));
                    *off += 4;
                }
                'F' => {
                    props.push(FbxProp::F(f32::from_le_bytes(
                        data[*off..*off + 4].try_into().unwrap(),
                    ) as f64));
                    *off += 4;
                }
                'D' => {
                    props.push(FbxProp::F(f64::from_le_bytes(
                        data[*off..*off + 8].try_into().unwrap(),
                    )));
                    *off += 8;
                }
                'L' => {
                    props.push(FbxProp::I(i64::from_le_bytes(
                        data[*off..*off + 8].try_into().unwrap(),
                    )));
                    *off += 8;
                }
                'S' | 'R' => {
                    let l = u32::from_le_bytes(data[*off..*off + 4].try_into().unwrap()) as usize;
                    *off += 4;
                    props.push(FbxProp::S(
                        String::from_utf8_lossy(&data[*off..*off + l]).to_string(),
                    ));
                    *off += l;
                }
                'f' | 'd' | 'l' | 'i' | 'b' => {
                    let acount =
                        u32::from_le_bytes(data[*off..*off + 4].try_into().unwrap()) as usize;
                    let enc = u32::from_le_bytes(data[*off + 4..*off + 8].try_into().unwrap());
                    let alen =
                        u32::from_le_bytes(data[*off + 8..*off + 12].try_into().unwrap()) as usize;
                    *off += 12;
                    let elem = match ty {
                        'f' => 4,
                        'd' => 8,
                        'l' | 'i' => 4,
                        _ => 1,
                    };
                    let raw = if enc == 1 {
                        use std::io::Read as _;
                        let mut dec = flate2::read::ZlibDecoder::new(&data[*off..*off + alen]);
                        let mut out = vec![0u8; acount * elem];
                        dec.read_exact(&mut out).map_err(|_| ()).unwrap_or_default();
                        out
                    } else {
                        fbx_read_array(data, off, elem, acount, alen)
                    };
                    if enc == 0 {
                        *off += alen;
                    }
                    if ty == 'd' {
                        props.push(FbxProp::Arr(
                            raw.chunks_exact(8)
                                .map(|c| f64::from_le_bytes(c.try_into().unwrap()))
                                .collect(),
                        ));
                    } else if ty == 'f' {
                        props.push(FbxProp::Arr(
                            raw.chunks_exact(4)
                                .map(|c| f32::from_le_bytes(c.try_into().unwrap()) as f64)
                                .collect(),
                        ));
                    } else {
                        props.push(FbxProp::IArr(
                            raw.chunks_exact(4)
                                .map(|c| i32::from_le_bytes(c.try_into().unwrap()))
                                .collect(),
                        ));
                    }
                }
                _ => {
                    *off = end;
                    break;
                }
            }
        }
        let children = if *off < eoff {
            fbx_parse(data, off, eoff, ver)
        } else {
            Vec::new()
        };
        *off = eoff;
        nodes.push(FbxNode {
            name,
            props,
            children,
        });
    }
    nodes
}

fn fbx_child<'a>(node: &'a FbxNode, name: &str) -> Option<&'a FbxNode> {
    node.children.iter().find(|c| c.name == name)
}

fn parse_fbx(bytes: &[u8]) -> Result<Mesh, String> {
    if bytes.len() < 27 || &bytes[0..21] != b"Kaydara FBX Binary \x00" {
        return Err("not a binary FBX".into());
    }
    let ver = u32::from_le_bytes(bytes[23..27].try_into().unwrap());
    let mut off = 27;
    let top = fbx_parse(bytes, &mut off, bytes.len(), ver);
    let objects = top
        .iter()
        .find(|n| n.name == "Objects")
        .ok_or("FBX has no Objects")?;
    let mut mats: std::collections::HashMap<i64, [u8; 3]> = std::collections::HashMap::new();
    for m in objects.children.iter().filter(|c| c.name == "Material") {
        let id = m
            .props
            .first()
            .and_then(|p| {
                if let FbxProp::I(v) = p {
                    Some(*v)
                } else {
                    None
                }
            })
            .unwrap_or(0);
        let mut col = [150u8, 150, 150];
        if let Some(props) = fbx_child(m, "Properties70") {
            for p in &props.children {
                if p.name == "P"
                    && let (
                        Some(FbxProp::S(k)),
                        Some(FbxProp::F(r)),
                        Some(FbxProp::F(g)),
                        Some(FbxProp::F(b)),
                    ) = (
                        p.props.first(),
                        p.props.get(4),
                        p.props.get(5),
                        p.props.get(6),
                    ) {
                        if k == "Diffuse" {
                            col = [
                                (*r).clamp(0.0, 1.0),
                                (*g).clamp(0.0, 1.0),
                                (*b).clamp(0.0, 1.0),
                            ]
                            .map(|v| (v * 255.0) as u8);
                        }
                    }
                }
        }
        mats.insert(id, col);
    }
    let mut mesh = Mesh::default();
    for geo in objects.children.iter().filter(|c| c.name == "Geometry") {
        let (Some(FbxProp::Arr(verts)), Some(FbxProp::IArr(idxs))) = (
            fbx_child(geo, "Vertices").and_then(|n| n.props.first()),
            fbx_child(geo, "PolygonVertexIndex").and_then(|n| n.props.first()),
        ) else {
            continue;
        };
        let vlist: Vec<[f32; 3]> = verts
            .chunks_exact(3)
            .map(|c| [c[0] as f32, c[1] as f32, c[2] as f32])
            .collect();
        // material per polygon by LayerElementMaterial if present
        let mat_of_poly = |poly_i: usize, total: usize| -> [u8; 3] {
            let _ = total;
            if let Some(lem) = fbx_child(geo, "LayerElementMaterial") {
                let indices = fbx_child(lem, "Materials").and_then(|n| n.props.first());
                let mapping =
                    fbx_child(lem, "MappingInformationType").and_then(|n| n.props.first());
                if let (Some(FbxProp::IArr(midx)), Some(FbxProp::S(map))) = (indices, mapping)
                    && map == "ByPolygon"
                    && poly_i < midx.len()
                {
                        let key = midx[poly_i] as i64;
                        let keys: Vec<i64> = mats.keys().copied().collect();
                        if let Some(c) = keys.get(key as usize).and_then(|k| mats.get(k)) {
                            return *c;
                        }
                }
            }
            [150, 150, 150]
        };
        let mut poly: Vec<usize> = Vec::new();
        let mut poly_i = 0usize;
        for &raw in idxs {
            if raw < 0 {
                poly.push((!raw) as usize);
                if poly.len() >= 3 {
                    let col = mat_of_poly(poly_i, 0);
                    for w in poly.windows(3).skip(1) {
                        if [poly[0], w[0], w[1]].iter().all(|&i| i < vlist.len()) {
                            // FBX is right-handed z-up in some exports; we keep
                            // authored axes (y-up files dominate) — documents
                            // usually author y-up for scenes.
                            let (a, b, c) = (vlist[poly[0]], vlist[w[0]], vlist[w[1]]);
                            mesh.push_tri(a, b, c, col);
                        }
                    }
                }
                poly.clear();
                poly_i += 1;
            } else {
                poly.push(raw as usize);
            }
        }
    }
    if mesh.tris.is_empty() {
        return Err("no triangles in FBX".into());
    }
    Ok(mesh)
}

// ---------------------------------------------------------------- rasteriser
fn shade(col: [u8; 3], n: [f32; 3]) -> [u8; 3] {
    let len = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt().max(1e-6);
    let l = [0.5f32, 0.85, 0.65];
    let ll = (l[0] * l[0] + l[1] * l[1] + l[2] * l[2]).sqrt();
    let k = 0.48 + 0.52 * ((n[0] * l[0] + n[1] * l[1] + n[2] * l[2]) / (len * ll)).max(0.0);
    col.map(|c| (c as f32 * k).clamp(0.0, 255.0) as u8)
}

/// One projected triangle: three screen corners, view depth, flat colour.
type ProjTri = ([f32; 2], [f32; 2], [f32; 2], f32, [u8; 3]);

/// Render the model into a transparent frame of `w`x`h`: fitted to the
/// shorter dimension with margin, centred, canonical three-quarter
/// view (yaw -35°, pitch -18°), perspective focal for a 45° vertical
/// field of view in frame heights — the same projection the timeline
/// compositor applies to the clip afterwards.
pub fn render_model_frame(mesh: &Mesh, w: u32, h: u32) -> Frame {
    let mut frame = Frame::transparent(w.max(1), h.max(1));
    if mesh.tris.is_empty() || w == 0 || h == 0 {
        return frame;
    }
    let size = mesh.size();
    let maxdim = size.iter().cloned().fold(0.0f64, f64::max).max(1e-6);
    let centre = [
        (mesh.bounds_min[0] + mesh.bounds_max[0]) / 2.0,
        (mesh.bounds_min[1] + mesh.bounds_max[1]) / 2.0,
        (mesh.bounds_min[2] + mesh.bounds_max[2]) / 2.0,
    ];
    let yaw = (-35f32).to_radians();
    let pitch = (-18f32).to_radians();
    let (sy, cy) = yaw.sin_cos();
    let (sp, cp) = pitch.sin_cos();
    let focal = h as f32 * 1.207_106_8;
    let dist = maxdim as f32 * 3.2 + focal * 0.2;
    let project = |p: [f32; 3]| -> Option<([f32; 2], f32)> {
        let v0 = p[0] - centre[0];
        let v1 = p[1] - centre[1];
        let v2 = p[2] - centre[2];
        let x1 = v0 * cy + v2 * sy;
        let z1 = -v0 * sy + v2 * cy;
        let y2 = v1 * cp - z1 * sp;
        let z2 = v1 * sp + z1 * cp;
        let depth = dist - z2;
        if depth <= 0.1 {
            return None;
        }
        let f = focal / depth;
        Some(([x1 * f, -y2 * f], depth))
    };
    let mut projected: Vec<ProjTri> = Vec::with_capacity(mesh.tris.len());
    for (a, b, c, col, n) in &mesh.tris {
        let (Some(pa), Some(pb), Some(pc)) = (project(*a), project(*b), project(*c)) else {
            continue;
        };
        let nv = [
            n[0] * cy + n[2] * sy,
            n[1] * cp - (-n[0] * sy + n[2] * cy) * sp,
            n[1] * sp + (-n[0] * sy + n[2] * cy) * cp,
        ];
        let depth = (pa.1 + pb.1 + pc.1) / 3.0;
        projected.push((pa.0, pb.0, pc.0, depth, shade(*col, nv)));
    }
    // Normalise the projected bounds into the frame (86% of the
    // smaller dimension, centred) — perspective already applied, so
    // the model can never overflow however it was authored.
    if !projected.is_empty() {
        let (mut mnx, mut mxx, mut mny, mut mxy) = (
            f32::INFINITY,
            f32::NEG_INFINITY,
            f32::INFINITY,
            f32::NEG_INFINITY,
        );
        for (p0, p1, p2, _, _) in &projected {
            for p in [p0, p1, p2] {
                mnx = mnx.min(p[0]);
                mxx = mxx.max(p[0]);
                mny = mny.min(p[1]);
                mxy = mxy.max(p[1]);
            }
        }
        let bw = (mxx - mnx).max(1e-3);
        let bh = (mxy - mny).max(1e-3);
        let s = ((w as f32 * 0.86) / bw).min((h as f32 * 0.86) / bh);
        let ox = w as f32 / 2.0 - (mnx + mxx) / 2.0 * s;
        let oy = h as f32 / 2.0 - (mny + mxy) / 2.0 * s;
        for (p0, p1, p2, _, _) in projected.iter_mut() {
            for p in [p0, p1, p2] {
                p[0] = p[0] * s + ox;
                p[1] = p[1] * s + oy;
            }
        }
    }
    projected.sort_by(|x, y| y.3.partial_cmp(&x.3).unwrap_or(std::cmp::Ordering::Equal));
    let pixels = frame.pixels_mut();
    let stride = w as usize * 4;
    for (p0, p1, p2, _depth, col) in &projected {
        // barycentric fill (handles winding either way via signed area)
        let (x0, y0) = (p0[0], p0[1]);
        let (x1, y1) = (p1[0], p1[1]);
        let (x2, y2) = (p2[0], p2[1]);
        let area = (y1 - y2) * (x0 - x2) + (x2 - x1) * (y0 - y2);
        if area.abs() < 1e-6 {
            continue;
        }
        let minx = x0.min(x1).min(x2).floor().max(0.0) as i32;
        let maxx = x0.max(x1).max(x2).ceil().min(w as f32) as i32;
        let miny = y0.min(y1).min(y2).floor().max(0.0) as i32;
        let maxy = y0.max(y1).max(y2).ceil().min(h as f32) as i32;
        for yy in miny..maxy {
            for xx in minx..maxx {
                let px = xx as f32 + 0.5;
                let py = yy as f32 + 0.5;
                let w0 = ((y1 - y2) * (px - x2) + (x2 - x1) * (py - y2)) / area;
                let w1 = ((y2 - y0) * (px - x2) + (x0 - x2) * (py - y2)) / area;
                let w2 = 1.0 - w0 - w1;
                if w0 < 0.0 || w1 < 0.0 || w2 < 0.0 {
                    continue;
                }
                let at = yy as usize * stride + xx as usize * 4;
                pixels[at] = col[0];
                pixels[at + 1] = col[1];
                pixels[at + 2] = col[2];
                pixels[at + 3] = 255;
            }
        }
    }
    frame
}

thread_local! {
    static MODEL_CACHE: std::cell::RefCell<HashMap<(PathBuf, u32, u32), std::sync::Arc<Frame>>> =
        std::cell::RefCell::new(HashMap::new());
}

/// The model's picture at `w`x`h`, cached per thread; `None` when the
/// file does not parse as a supported model.
pub fn model_frame(path: &Path, w: u32, h: u32) -> Option<std::sync::Arc<Frame>> {
    let key = (path.to_path_buf(), w, h);
    if let Some(f) = MODEL_CACHE.with(|c| c.borrow().get(&key).cloned()) {
        return Some(f);
    }
    let mesh = parse_model(path).ok()?;
    let frame = std::sync::Arc::new(render_model_frame(&mesh, w, h));
    MODEL_CACHE.with(|c| c.borrow_mut().insert(key, frame.clone()));
    Some(frame)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write as _;

    fn tmp(ext: &str, bytes: &[u8]) -> PathBuf {
        let p =
            std::env::temp_dir().join(format!("concat-model-test-{}.{}", std::process::id(), ext));
        std::fs::write(&p, bytes).unwrap();
        p
    }

    #[test]
    fn parses_obj_ply_stl_and_renders() {
        let obj = tmp(
            "obj",
            b"v 0 0 0\nv 1 0 0\nv 0 1 0\nv 0 0 1\nf 1 2 3\nf 1 4 2\n",
        );
        let m = parse_model(&obj).expect("obj");
        assert_eq!(m.triangle_count(), 2);
        let f = render_model_frame(&m, 64, 64);
        assert!(
            f.pixels().iter().skip(3).step_by(4).any(|a| *a > 0),
            "obj renders opaque pixels"
        );

        let ply = tmp("ply", b"ply\nformat ascii 1.0\nelement vertex 4\nproperty float x\nproperty float y\nproperty float z\nelement face 2\nproperty list uchar int vertex_indices\nend_header\n0 0 0\n1 0 0\n0 1 0\n0 0 1\n3 0 1 2\n3 0 3 1\n");
        let m = parse_model(&ply).expect("ply");
        assert_eq!(m.triangle_count(), 2);

        // binary STL: 80-byte header, count, one triangle of 50 bytes
        let mut stl = vec![0u8; 84];
        stl[80..84].copy_from_slice(&1u32.to_le_bytes());
        let mut tri = vec![0u8; 50];
        let vals: [f32; 12] = [0.0, 0.0, 1.0, 0.0, 0.0, 1.0, 0.0, 0.0, 1.0, 2.0, 0.0, 0.0];
        // normal(3) + v0(3) + v1(3) + v2(3) interleaved below
        let seq: [f32; 12] = [0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0];
        for (i, v) in seq.iter().enumerate() {
            tri[i * 4..i * 4 + 4].copy_from_slice(&v.to_le_bytes());
        }
        let _ = vals;
        stl.extend_from_slice(&tri);
        let m = parse_model(&tmp("stl", &stl)).expect("stl");
        assert_eq!(m.triangle_count(), 1);
    }

    #[test]
    fn parses_minimal_glb() {
        // One triangle primitive, positions + indices, no materials.
        let gj = r#"{"asset":{"version":"2.0"},"scene":0,"scenes":[{"nodes":[0]}],
            "nodes":[{"mesh":0}],
            "meshes":[{"primitives":[{"attributes":{"POSITION":0},"indices":1}]}],
            "accessors":[
              {"bufferView":0,"componentType":5126,"count":3,"type":"VEC3","min":[0,0,0],"max":[1,1,0]},
              {"bufferView":1,"componentType":5123,"count":3,"type":"SCALAR"}],
            "bufferViews":[
              {"buffer":0,"byteOffset":0,"byteLength":36},
              {"buffer":0,"byteOffset":36,"byteLength":6}],
            "buffers":[{"byteLength":42}]}"#;
        let mut bin: Vec<u8> = Vec::new();
        for v in [0f32, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0] {
            bin.extend_from_slice(&v.to_le_bytes());
        }
        bin.extend_from_slice(&[0u8, 0, 1, 0, 2, 0]);
        let mut glb: Vec<u8> = Vec::new();
        let total = 12 + 8 + gj.len() + 8 + bin.len();
        glb.extend_from_slice(b"glTF");
        glb.extend_from_slice(&2u32.to_le_bytes());
        glb.extend_from_slice(&(total as u32).to_le_bytes());
        glb.extend_from_slice(&(gj.len() as u32).to_le_bytes());
        glb.extend_from_slice(b"JSON");
        glb.extend_from_slice(gj.as_bytes());
        glb.extend_from_slice(&(bin.len() as u32).to_le_bytes());
        glb.extend_from_slice(b"BIN\0");
        glb.extend_from_slice(&bin);
        let m = parse_glb(&glb).expect("glb");
        assert_eq!(m.triangle_count(), 1);
        let f = render_model_frame(&m, 32, 32);
        assert!(f.pixels().iter().skip(3).step_by(4).any(|a| *a > 0));
    }

    #[test]
    fn extension_gate() {
        for p in [
            "a.glb", "a.GLTF", "a.obj", "a.stl", "a.ply", "a.dae", "a.usdz", "a.fbx",
        ] {
            assert!(is_model_path(Path::new(p)), "{p}");
        }
        for p in ["a.mp4", "a.png", "a.mp3"] {
            assert!(!is_model_path(Path::new(p)), "{p}");
        }
    }
}
