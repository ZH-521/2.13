//! Reading the GLB models inside MSFS model libraries.
//!
//! They are glTF 2.0 binaries with Asobo's packing on top, which is why the
//! `gltf` crate's accessor readers cannot be used as they stand:
//!
//! - the JSON chunk is padded with NUL bytes, which strict JSON parsers reject;
//! - normals and tangents are signed bytes, and UVs and colours 16-bit values,
//!   all flagged `normalized: false` against the spec. Measured on 39 real
//!   models, the UVs and colours are IEEE half floats (they land in 0..1) and
//!   the normals are signed-normalised bytes (they come out unit length);
//! - image URIs are absolute paths on the author's build machine.
//!
//! So the JSON is read with serde and accessors are decoded here, by semantic.

use std::collections::{BTreeMap, HashMap, HashSet};

use rayon::prelude::*;
use serde_json::Value;

use super::anim;
use crate::bgl::behavior::{AnimDrive, ClockDrives, HideDrive, HideKind};

#[derive(thiserror::Error, Debug)]
pub enum ModelError {
    #[error("not a GLB file")]
    NotGlb,
    #[error("GLB truncated: {0}")]
    Truncated(String),
    #[error("GLB JSON is invalid: {0}")]
    Json(String),
    #[error("GLB is malformed: {0}")]
    Malformed(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Vertex {
    pub pos: [f32; 3],
    pub normal: [f32; 3],
    pub uv: [f32; 2],
}

#[derive(Debug, Clone, Default)]
pub struct Mesh {
    pub name: String,
    /// Index into [`Model::materials`].
    pub material: usize,
    pub vertices: Vec<Vertex>,
    /// Triangle list. X-Plane draws a culled triangle from the side its
    /// corners run clockwise seen from, the side the MSFS models measured
    /// face; vertex normals do not change it.
    pub indices: Vec<u32>,
    /// The innermost moving node (index into [`Model::parts`]) the mesh sits
    /// on or below; `None` when it stands still.
    pub part: Option<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AlphaMode {
    #[default]
    Opaque,
    Mask,
    Blend,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Material {
    pub name: String,
    /// Texture file names only, without the author's directory.
    pub base_color: Option<String>,
    pub normal: Option<String>,
    /// glTF metallic-roughness texture (MSFS "COMP": occlusion, roughness,
    /// metalness in red, green, blue).
    pub metal_rough: Option<String>,
    /// glTF metallicFactor and roughnessFactor, which scale `metal_rough`'s
    /// metalness and roughness (1 when not given, as glTF defaults them).
    pub metallic_factor: f32,
    pub roughness_factor: f32,
    /// glTF normalTexture.scale, the strength of the normal map (1 when not
    /// given): MSFS rides the Freezone's glass ripple at 0.03. Of the 27
    /// measured packs' 18,468 drawn materials with a normal map, 509 are
    /// under 1 and 67 under 0.1.
    pub normal_scale: f32,
    pub emissive: Option<String>,
    /// Strongest emissive factor component; 0 when the material does not glow
    /// (glTF's default emissive factor is black, even with a texture).
    pub emissive_strength: f32,
    /// glTF emissiveFactor, the colour of the glow; MSFS writes it in a
    /// nits-like range well above 1 ("emis white" is 62, 91, 100).
    pub emissive_factor: [f32; 3],
    pub base_color_factor: [f32; 4],
    pub alpha: AlphaMode,
    pub alpha_cutoff: f32,
    pub double_sided: bool,
    /// Asobo geometry decal: drawn slightly above the surface it sits on.
    pub decal: bool,
    /// MSFS glass (`ASOBO_material_glass`, its older name
    /// `ASOBO_material_kitty_glass`, or `ASOBO_material_windshield`, with or
    /// without a version suffix such as `_v3`; or a blended material that
    /// is not a decal and whose name or base texture names glass), which
    /// MSFS draws mostly by its reflection: the SDK has windshields set their
    /// base colour alpha to about 0.01.
    pub glass: bool,
    /// MSFS's day-night switch (`ASOBO_material_day_night_switch`): the
    /// material glows only at night. OMAA's lamp material "emis white"
    /// carries it.
    pub day_night_switch: bool,
    /// MSFS UV tiling, rotation and offset (ASOBO_material_UV_options).
    /// Tiling scales the source UVs, rotation turns them in radians, and
    /// offset is applied last.
    pub uv_tiling: [f32; 2],
    pub uv_rotation: f32,
    pub uv_offset: [f32; 2],
    /// MSFS's parallax window (`ASOBO_material_parallax_window`), which
    /// draws rooms behind the panes of the base texture; `None` without one
    /// or without its behind-window texture (see the `parallax_window` field for
    /// the extension alone).
    pub parallax: Option<Parallax>,
    /// Whether the material carries MSFS's parallax-window extension at
    /// all, with or without its behind-window texture (see [`Material::parallax`]).
    /// MSFS draws such a window as a surface over its rooms, never cut out
    /// by the window texture's alpha, so it is drawn opaque either way.
    pub parallax_window: bool,
}

/// An MSFS parallax window: rooms seen through the panes of a window
/// texture, drawn by MSFS with depth from a texture of room views. EDDF has
/// 193 such materials (109,167 triangles), on office and hangar windows.
#[derive(Debug, Clone, PartialEq)]
pub struct Parallax {
    /// The behind-window texture's file name (`behindWindowMapTexture`):
    /// an atlas of `rooms` room views a side, each a room seen straight on,
    /// back wall in the middle (EDDF's OFFICE_PARALLAX_001 is 4 x 4 rooms,
    /// each 512 x 256 texels).
    pub behind: String,
    /// `roomNumberXY`: rooms on a side of the behind-window texture, across
    /// U and V (1 when not given). It is one number in MSFS; EDDF's atlases
    /// hold that many rooms both ways (1, 2 and 4).
    pub rooms: [f32; 2],
    /// `roomSizeXScale` and `roomSizeYScale`: a room's width and height in
    /// UV units of the window texture (see the `parallax_window` function when one or
    /// both are not given). EDDF's office windows are 0.25 each way over
    /// 4 x 4 panes a UV unit, one room a pane, about 5.3 by 4.7 m on
    /// EDDF_S03_C.
    pub room_size: [f32; 2],
    /// `corridor`: the room is drawn as a corridor (5 of EDDF's materials).
    pub corridor: bool,
}

impl Default for Material {
    fn default() -> Self {
        Material {
            name: String::new(),
            base_color: None,
            normal: None,
            metal_rough: None,
            metallic_factor: 1.0,
            roughness_factor: 1.0,
            normal_scale: 1.0,
            emissive: None,
            emissive_strength: 0.0,
            emissive_factor: [0.0; 3],
            base_color_factor: [1.0; 4],
            alpha: AlphaMode::Opaque,
            alpha_cutoff: 0.5,
            double_sided: false,
            decal: false,
            glass: false,
            day_night_switch: false,
            uv_tiling: [1.0, 1.0],
            uv_rotation: 0.0,
            uv_offset: [0.0, 0.0],
            parallax: None,
            parallax_window: false,
        }
    }
}

/// A light's on and off rhythm, in seconds: lit from `phase_s` for `on_s` in
/// every `cycle_s`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Blink {
    pub cycle_s: f32,
    pub on_s: f32,
    pub phase_s: f32,
}

/// A light's turning about the vertical through it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Turn {
    /// Turns a minute; the sign is the direction.
    pub rpm: f32,
    /// The offset in seconds.
    pub phase_s: f32,
}

/// The shortest flash written, in seconds. X-Plane decides shown or hidden
/// once per frame, so a flash shorter than a frame can fall between two
/// frames; 0.05 s is one frame at 20 frames a second. Dubai's approach
/// flashers (0.038 s, 0.024 s apart along the row) light one or two at a
/// time in MSFS; raised to 0.1 s, four to five were lit at once, and at
/// 0.05 s two to three are.
pub const BLINK_MIN_ON_S: f32 = 0.05;

/// The seconds of one turn at `rpm` turns a minute (either way round);
/// `None` when the light does not turn, or one turn takes forever or less
/// than the millisecond it is written to.
pub fn turn_period_s(rpm: f32) -> Option<f32> {
    let period = 60.0 / rpm.abs();
    (period.is_finite() && period >= 0.001).then_some(period)
}

/// The rhythm of a light that flashes `per_minute` times a minute for
/// `duration_s`, starting `phase_s` into each cycle. MSFS's SDK calls the
/// rate "in a second", but its own example ("6 flash / 1 minute = one flash
/// every 10 seconds") and every package measured only blink when it is read
/// per minute. `None` when the light does not flash, or is lit for a whole
/// cycle or more.
pub fn blink(per_minute: f32, duration_s: f32, phase_s: f32) -> Option<Blink> {
    if !(per_minute > 0.0 && per_minute.is_finite()) {
        return None;
    }
    let cycle_s = 60.0 / per_minute;
    if !cycle_s.is_finite() {
        return None;
    }
    let lit = if duration_s.is_finite() { duration_s.max(0.0) } else { 0.0 };
    if lit >= cycle_s {
        return None;
    }
    let on_s = if lit < BLINK_MIN_ON_S {
        BLINK_MIN_ON_S.min(cycle_s / 2.0)
    } else {
        lit
    };
    let phase_s = if phase_s.is_finite() { phase_s.rem_euclid(cycle_s) } else { 0.0 };
    Some(Blink { cycle_s, on_s, phase_s })
}

/// A light MSFS attaches to a model node (`ASOBO_street_light`,
/// `ASOBO_macro_light` or `ASOBO_advanced_light`), in model space: the beam
/// runs along the node's +Z axis.
#[derive(Debug, Clone, PartialEq)]
pub struct LightPoint {
    pub pos: [f32; 3],
    /// Unit beam direction.
    pub dir: [f32; 3],
    pub color: [f32; 3],
    /// Candela, as MSFS's SDK defines `intensity` for both extensions.
    pub intensity: f32,
    /// Full cone angle in degrees; 360 shines every way.
    pub cone_deg: f32,
    /// Lights the ground (false for glare-only "flare" lights).
    pub spill: bool,
    /// Beacons and strobes; drawn as glare only.
    pub flashing: bool,
    /// The rhythm of a flashing light; `None` when it is steady, also for a
    /// `flashing` one lit for its whole cycle.
    pub blink: Option<Blink>,
    /// The turning of a beam (a cone under 360 degrees).
    pub turn: Option<Turn>,
    /// Whether the source asks for a visible flare (the glow seen at the
    /// lamp); `None` when it does not say.
    pub flare: Option<bool>,
    /// Whether the source gives the intensity in candela: MSFS 2024's
    /// street and advanced lights (the SDK: "This sets the intensity of the
    /// light, in candela"). A 2020 macro light's intensity has no unit, and
    /// `flood` raises such lights to light their surface.
    pub candela: bool,
    /// The innermost moving node (index into [`Model::parts`]) the light
    /// sits on or below; `None` when it stands still.
    pub part: Option<usize>,
}

/// A node MSFS moves by itself, in model space (the space vertices are baked into).
///
/// The vertices stay at the rest pose, and the motion is relative to it: a
/// point `p` of the part moves to `c(t) + Q(t) (p - pivot)`, with `c(t)` the
/// keyed origin (`pivot` when `slide` is empty) and `Q(t)` the turn of
/// `turn`'s degrees about `axis`. A part below another moves with it, the
/// parent's motion outermost.
#[derive(Debug, Clone, PartialEq)]
pub struct MovingPart {
    /// The nearest moving ancestor.
    pub parent: Option<usize>,
    /// The node's origin at rest.
    pub pivot: [f32; 3],
    /// Unit axis of the turn; meaningless when `turn` is empty.
    pub axis: [f32; 3],
    /// (seconds from the first key, degrees from the rest pose), ascending; empty when the node does not turn.
    pub turn: Vec<(f32, f32)>,
    /// (seconds from the first key, the node's origin), ascending; empty when the origin does not move.
    pub slide: Vec<(f32, [f32; 3])>,
    /// Seconds of one loop.
    pub loop_s: f32,
    /// The dataref that drives the part: the keys' times are its values, and
    /// no loop is written. `None` for a part MSFS plays by itself, which runs
    /// on the sim clock in a loop of `loop_s`.
    pub dataref: Option<&'static str>,
    /// Seconds within the loop during which the part is hidden (ascending,
    /// disjoint); empty for every part that is never hidden. A part with
    /// windows and no `turn` or `slide` only hides what rides on it.
    pub hidden: Vec<(f32, f32)>,
}

/// One part of a [`Rig`]: a node the sim moves by a dataref.
#[derive(Debug, Clone, PartialEq)]
pub struct RigPart {
    /// The glTF node the part moves with, by name: its origin is the pivot,
    /// and meshes and lights on or below it ride on it.
    pub node: String,
    /// The part it rides on: an earlier index into [`Rig::parts`].
    pub parent: Option<usize>,
    /// The dataref whose values the keys are given at.
    pub dataref: &'static str,
    /// Unit axis of the turn, or direction of the slide, in the rig's model
    /// space (after the turn and shift).
    pub axis: [f32; 3],
    /// Whether the part slides rather than turns.
    pub slides: bool,
    /// (dataref value, degrees) of a turn, or (dataref value, metres along
    /// `axis` from rest) of a slide, in ascending values.
    pub keys: Vec<(f32, f32)>,
}

/// Parts the sim drives (see [`load_glb_rigged`]). The whole model is first
/// turned `turn_deg` about +Y (right-handed, glTF's) and then moved by
/// `shift`, so that the rig's axes are the model's.
#[derive(Debug, Clone, PartialEq)]
pub struct Rig {
    pub turn_deg: f32,
    pub shift: [f32; 3],
    /// A parent before its children.
    pub parts: Vec<RigPart>,
    /// A fixed bridge whose bend by the extension is keyed from the size
    /// code's shortest length, so that its `1500` row parks it there (see
    /// `jetways::read_rig_noting`).
    pub fixed_bridge: bool,
}

#[derive(Debug, Clone, Default)]
pub struct Model {
    pub meshes: Vec<Mesh>,
    pub materials: Vec<Material>,
    pub warnings: Vec<String>,
    pub lights: Vec<LightPoint>,
    /// The nodes MSFS moves by itself, a parent before its children; empty
    /// unless loaded by [`load_glb_playing`].
    pub parts: Vec<MovingPart>,
}

impl Model {
    pub fn vertex_count(&self) -> usize {
        self.meshes.iter().map(|m| m.vertices.len()).sum()
    }

    pub fn triangle_count(&self) -> usize {
        self.meshes.iter().map(|m| m.indices.len() / 3).sum()
    }

    /// Axis-aligned bounds of every vertex, if there are any.
    pub fn bounds(&self) -> Option<([f32; 3], [f32; 3])> {
        let mut it = self.meshes.iter().flat_map(|m| m.vertices.iter());
        let first = it.next()?.pos;
        let (mut lo, mut hi) = (first, first);
        for v in it {
            for k in 0..3 {
                lo[k] = lo[k].min(v.pos[k]);
                hi[k] = hi[k].max(v.pos[k]);
            }
        }
        Some((lo, hi))
    }

    /// Turn the whole model about its origin by `r`: every vertex position
    /// and normal, every light's position and beam, and every moving part's
    /// pivot, axis and keyed origins. A part's turn keys stay as they are,
    /// degrees about its axis turned with it, so the part moves as the
    /// turned whole. A turning light (`LightPoint::turn`) is written as a
    /// turn about the vertical through it: its beam is turned here, the
    /// vertical it sweeps about is not.
    pub fn rotate(&mut self, r: &Rotation) {
        for v in self.meshes.iter_mut().flat_map(|m| &mut m.vertices) {
            v.pos = turned(r, v.pos);
            v.normal = turned(r, v.normal);
        }
        self.rotate_lights_and_parts(r);
    }

    /// [`Model::rotate`] for the lights and moving parts only: the meshes
    /// stay as they are.
    pub fn rotate_lights_and_parts(&mut self, r: &Rotation) {
        let turn = |p: [f32; 3]| turned(r, p);
        for l in &mut self.lights {
            l.pos = turn(l.pos);
            l.dir = turn(l.dir);
        }
        for p in &mut self.parts {
            p.pivot = turn(p.pivot);
            p.axis = turn(p.axis);
            for k in &mut p.slide {
                k.1 = turn(k.1);
            }
        }
    }
}

/// A turn of model space, as the rows of its matrix.
pub type Rotation = [[f64; 3]; 3];

/// `p` turned by `r`, in double precision.
fn turned(r: &Rotation, p: [f32; 3]) -> [f32; 3] {
    let p = p.map(f64::from);
    r.map(|row| (row[0] * p[0] + row[1] * p[1] + row[2] * p[2]) as f32)
}

fn le32(b: &[u8], at: usize) -> Option<u32> {
    b.get(at..at.checked_add(4)?)
        .map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

/// Split a GLB into its JSON and binary chunks.
fn glb_chunks(bytes: &[u8]) -> Result<(&[u8], &[u8]), ModelError> {
    if bytes.len() < 20 || &bytes[0..4] != b"glTF" {
        return Err(ModelError::NotGlb);
    }
    if le32(bytes, 4) != Some(2) {
        return Err(ModelError::Malformed("only glTF 2 is supported".into()));
    }
    let total = (le32(bytes, 8).unwrap_or(0) as usize).min(bytes.len());
    let (mut json, mut bin): (Option<&[u8]>, &[u8]) = (None, &[]);
    let mut pos = 12usize;
    while pos + 8 <= total {
        let len = le32(bytes, pos).unwrap_or(0) as usize;
        let kind = &bytes[pos + 4..pos + 8];
        let start = pos + 8;
        let end = start
            .checked_add(len)
            .filter(|&e| e <= total)
            .ok_or_else(|| ModelError::Truncated(format!("chunk at {pos} runs past the file")))?;
        match kind {
            b"JSON" => json = Some(&bytes[start..end]),
            b"BIN\0" => bin = &bytes[start..end],
            _ => {}
        }
        pos = (end + 3) & !3;
    }
    let json = json.ok_or_else(|| ModelError::Malformed("no JSON chunk".into()))?;
    Ok((json, bin))
}

/// IEEE 754 half precision to single precision.
pub fn f16_to_f32(h: u16) -> f32 {
    let sign = ((h >> 15) & 1) as u32;
    let exp = ((h >> 10) & 0x1F) as i32;
    let frac = (h & 0x3FF) as u32;
    let bits = match exp {
        0 if frac == 0 => sign << 31,
        0 => {
            // Subnormal: normalise the fraction.
            let mut e = -14i32;
            let mut f = frac;
            while f & 0x400 == 0 {
                f <<= 1;
                e -= 1;
            }
            (sign << 31) | (((e + 127) as u32) << 23) | ((f & 0x3FF) << 13)
        }
        0x1F => (sign << 31) | 0x7F80_0000 | (frac << 13),
        _ => (sign << 31) | (((exp - 15 + 127) as u32) << 23) | (frac << 13),
    };
    f32::from_bits(bits)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Semantic {
    Position,
    Normal,
    TexCoord,
    Color,
    Index,
}

struct Accessor<'a> {
    bytes: &'a [u8],
    stride: usize,
    count: usize,
    comps: usize,
    ctype: u64,
    normalized: bool,
}

fn comp_size(ctype: u64) -> Option<usize> {
    match ctype {
        5120 | 5121 => Some(1),
        5122 | 5123 => Some(2),
        5125 | 5126 => Some(4),
        _ => None,
    }
}

fn comp_count(kind: &str) -> Option<usize> {
    match kind {
        "SCALAR" => Some(1),
        "VEC2" => Some(2),
        "VEC3" => Some(3),
        "VEC4" => Some(4),
        "MAT4" => Some(16),
        _ => None,
    }
}

fn accessor<'a>(json: &Value, bin: &'a [u8], idx: usize) -> Result<Accessor<'a>, ModelError> {
    let acc = &json["accessors"][idx];
    if acc.is_null() {
        return Err(ModelError::Malformed(format!("accessor {idx} missing")));
    }
    if !acc["sparse"].is_null() {
        return Err(ModelError::Malformed(format!("accessor {idx} is sparse")));
    }
    let ctype = acc["componentType"].as_u64().unwrap_or(0);
    let csize = comp_size(ctype).ok_or_else(|| ModelError::Malformed(format!("component type {ctype}")))?;
    let comps = comp_count(acc["type"].as_str().unwrap_or(""))
        .ok_or_else(|| ModelError::Malformed(format!("accessor {idx} type")))?;
    let count = acc["count"].as_u64().unwrap_or(0) as usize;
    let bv_idx = acc["bufferView"]
        .as_u64()
        .ok_or_else(|| ModelError::Malformed(format!("accessor {idx} has no buffer view")))? as usize;
    let bv = &json["bufferViews"][bv_idx];
    if bv["buffer"].as_u64().unwrap_or(0) != 0 {
        return Err(ModelError::Malformed("external buffers are not supported".into()));
    }
    let elem = csize * comps;
    let stride = bv["byteStride"]
        .as_u64()
        .map(|s| s as usize)
        .filter(|&s| s >= elem)
        .unwrap_or(elem);
    let view_start = bv["byteOffset"].as_u64().unwrap_or(0) as usize;
    let view_len = bv["byteLength"].as_u64().unwrap_or(0) as usize;
    let start = view_start + acc["byteOffset"].as_u64().unwrap_or(0) as usize;
    let end = if count == 0 {
        start
    } else {
        start + (count - 1) * stride + elem
    };
    if end > bin.len() || end > view_start + view_len {
        return Err(ModelError::Truncated(format!("accessor {idx} runs past its buffer")));
    }
    Ok(Accessor {
        bytes: &bin[start..end.max(start)],
        stride,
        count,
        comps,
        ctype,
        normalized: acc["normalized"].as_bool().unwrap_or(false),
    })
}

fn component(a: &Accessor, raw: &[u8], sem: Semantic) -> f32 {
    let half_like = !a.normalized && matches!(sem, Semantic::TexCoord | Semantic::Color);
    match a.ctype {
        5126 => f32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]),
        5120 => {
            let v = raw[0] as i8 as f32;
            if a.normalized || sem == Semantic::Normal {
                (v / 127.0).max(-1.0)
            } else {
                v
            }
        }
        5121 => {
            let v = raw[0] as f32;
            if a.normalized || matches!(sem, Semantic::TexCoord | Semantic::Color) {
                v / 255.0
            } else {
                v
            }
        }
        5122 => {
            let bits = u16::from_le_bytes([raw[0], raw[1]]);
            if half_like {
                f16_to_f32(bits)
            } else if a.normalized || sem == Semantic::Normal {
                (bits as i16 as f32 / 32767.0).max(-1.0)
            } else {
                bits as i16 as f32
            }
        }
        5123 => {
            let bits = u16::from_le_bytes([raw[0], raw[1]]);
            if half_like {
                f16_to_f32(bits)
            } else if a.normalized {
                bits as f32 / 65535.0
            } else {
                bits as f32
            }
        }
        5125 => u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]) as f32,
        _ => 0.0,
    }
}

/// Decode row `i` of an accessor to `N` floats (extra components dropped,
/// missing ones zero).
fn read_row<const N: usize>(a: &Accessor, i: usize, sem: Semantic) -> [f32; N] {
    let csize = comp_size(a.ctype).unwrap_or(4);
    let mut row = [0.0f32; N];
    for (k, slot) in row.iter_mut().enumerate().take(a.comps.min(N)) {
        let at = i * a.stride + k * csize;
        if let Some(raw) = a.bytes.get(at..at + csize) {
            *slot = component(a, raw, sem);
        }
    }
    row
}

/// Decode an accessor to `count` rows of `N` floats (extra components dropped,
/// missing ones zero).
fn read_rows<const N: usize>(a: &Accessor, sem: Semantic) -> Vec<[f32; N]> {
    (0..a.count).map(|i| read_row(a, i, sem)).collect()
}

/// The vertex colours (COLOR_0) of the accessor's rows `rows`, as RGBA: a
/// VEC3 colour is opaque, and a row the accessor does not hold is white.
/// Only the rows a primitive uses are read: Asobo's primitives share one
/// vertex pool.
fn read_colours(a: &Accessor, rows: &[usize]) -> Vec<[f32; 4]> {
    rows.iter()
        .map(|&i| {
            if i >= a.count {
                return [1.0; 4];
            }
            let mut c = read_row::<4>(a, i, Semantic::Color);
            if a.comps < 4 {
                c[3] = 1.0;
            }
            c
        })
        .collect()
}

fn read_indices(a: &Accessor) -> Vec<u32> {
    let csize = comp_size(a.ctype).unwrap_or(4);
    (0..a.count)
        .filter_map(|i| {
            let raw = a.bytes.get(i * a.stride..i * a.stride + csize)?;
            Some(match a.ctype {
                5121 => raw[0] as u32,
                5123 => u16::from_le_bytes([raw[0], raw[1]]) as u32,
                5125 => u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]),
                _ => component(a, raw, Semantic::Index) as u32,
            })
        })
        .collect()
}

/// Column-major 4x4 matrix, as glTF stores it.
type M4 = [f64; 16];

const IDENTITY: M4 = [1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1.];

fn mul(a: &M4, b: &M4) -> M4 {
    let mut out = [0.0; 16];
    for c in 0..4 {
        for r in 0..4 {
            out[c * 4 + r] = (0..4).map(|k| a[k * 4 + r] * b[c * 4 + k]).sum();
        }
    }
    out
}

fn floats(v: &Value, n: usize) -> Option<Vec<f64>> {
    let arr = v.as_array()?;
    (arr.len() == n).then(|| arr.iter().map(|x| x.as_f64().unwrap_or(0.0)).collect())
}

/// A node's local matrix, and whether it mirrors geometry without the matrix
/// showing it.
///
/// GLBs rebuilt by the MSFS package builder (`optimized`, marked
/// `ASOBO_asset_optimized`) already carry each node's scale in their vertices,
/// divided by the mean of its magnitudes, and MSFS applies only that mean. So
/// such nodes scale uniformly here. A mirror is baked into the vertices and
/// normals too, but not into the index order, so the winding must still flip.
fn node_matrix(node: &Value, optimized: bool) -> (M4, bool) {
    if let Some(m) = floats(&node["matrix"], 16) {
        let mut out = [0.0; 16];
        out.copy_from_slice(&m);
        return (out, false);
    }
    let t = floats(&node["translation"], 3).unwrap_or(vec![0.0; 3]);
    let q = floats(&node["rotation"], 4).unwrap_or(vec![0.0, 0.0, 0.0, 1.0]);
    let mut s = floats(&node["scale"], 3).unwrap_or(vec![1.0; 3]);
    let mut mirrored = false;
    if optimized {
        mirrored = s[0] * s[1] * s[2] < 0.0;
        s = vec![s.iter().map(|c| c.abs()).sum::<f64>() / 3.0; 3];
    }
    let (x, y, z, w) = (q[0], q[1], q[2], q[3]);
    // Rotation matrix from a unit quaternion, scaled per axis.
    let r = [
        1.0 - 2.0 * (y * y + z * z),
        2.0 * (x * y + z * w),
        2.0 * (x * z - y * w),
        2.0 * (x * y - z * w),
        1.0 - 2.0 * (x * x + z * z),
        2.0 * (y * z + x * w),
        2.0 * (x * z + y * w),
        2.0 * (y * z - x * w),
        1.0 - 2.0 * (x * x + y * y),
    ];
    let m = [
        r[0] * s[0],
        r[1] * s[0],
        r[2] * s[0],
        0.0,
        r[3] * s[1],
        r[4] * s[1],
        r[5] * s[1],
        0.0,
        r[6] * s[2],
        r[7] * s[2],
        r[8] * s[2],
        0.0,
        t[0],
        t[1],
        t[2],
        1.0,
    ];
    (m, mirrored)
}

fn transform_point(m: &M4, p: [f32; 3]) -> [f32; 3] {
    let (x, y, z) = (p[0] as f64, p[1] as f64, p[2] as f64);
    [
        (m[0] * x + m[4] * y + m[8] * z + m[12]) as f32,
        (m[1] * x + m[5] * y + m[9] * z + m[13]) as f32,
        (m[2] * x + m[6] * y + m[10] * z + m[14]) as f32,
    ]
}

/// The matrix for normals: the inverse transpose of the upper 3x3, so that
/// non-uniform scale does not skew them. Also returns the determinant, whose
/// sign says whether the transform mirrors geometry.
fn normal_matrix(m: &M4) -> ([f64; 9], f64) {
    let a = [m[0], m[1], m[2], m[4], m[5], m[6], m[8], m[9], m[10]]; // columns
    let (a00, a10, a20, a01, a11, a21, a02, a12, a22) = (a[0], a[1], a[2], a[3], a[4], a[5], a[6], a[7], a[8]);
    let det = a00 * (a11 * a22 - a12 * a21) - a01 * (a10 * a22 - a12 * a20) + a02 * (a10 * a21 - a11 * a20);
    if det.abs() < 1e-12 {
        return ([a00, a10, a20, a01, a11, a21, a02, a12, a22], det);
    }
    // Cofactor matrix divided by the determinant is the inverse transpose.
    let inv_t = [
        (a11 * a22 - a12 * a21) / det,
        -(a01 * a22 - a02 * a21) / det,
        (a01 * a12 - a02 * a11) / det,
        -(a10 * a22 - a12 * a20) / det,
        (a00 * a22 - a02 * a20) / det,
        -(a00 * a12 - a02 * a10) / det,
        (a10 * a21 - a11 * a20) / det,
        -(a00 * a21 - a01 * a20) / det,
        (a00 * a11 - a01 * a10) / det,
    ];
    // Stored row-major: row r = (inv_t[r*3], inv_t[r*3+1], inv_t[r*3+2]) applied to (x,y,z).
    (
        [
            inv_t[0], inv_t[3], inv_t[6], inv_t[1], inv_t[4], inv_t[7], inv_t[2], inv_t[5], inv_t[8],
        ],
        det,
    )
}

fn transform_normal(nm: &[f64; 9], n: [f32; 3]) -> [f32; 3] {
    let (x, y, z) = (n[0] as f64, n[1] as f64, n[2] as f64);
    let v = [
        nm[0] * x + nm[1] * y + nm[2] * z,
        nm[3] * x + nm[4] * y + nm[5] * z,
        nm[6] * x + nm[7] * y + nm[8] * z,
    ];
    let len = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    if len < 1e-12 {
        [0.0, 1.0, 0.0]
    } else {
        [(v[0] / len) as f32, (v[1] / len) as f32, (v[2] / len) as f32]
    }
}

fn basename(uri: &str) -> String {
    uri.rsplit(['/', '\\']).next().unwrap_or(uri).to_string()
}

fn texture_file(json: &Value, texture_index: Option<u64>) -> Option<String> {
    let tex = &json["textures"][texture_index? as usize];
    let source = tex["extensions"]["MSFT_texture_dds"]["source"]
        .as_u64()
        .or_else(|| tex["source"].as_u64())?;
    json["images"][source as usize]["uri"].as_str().map(basename)
}

/// An MSFS glass extension: `ASOBO_material_glass`, its older name
/// `ASOBO_material_kitty_glass`, or `ASOBO_material_windshield`, each also
/// with a version suffix (UDYZ's `ASOBO_material_windshield_v3`).
fn glass_extension(key: &str) -> bool {
    let Some(kind) = key.strip_prefix("ASOBO_material_") else {
        return false;
    };
    ["glass", "kitty_glass", "windshield"].iter().any(|g| {
        kind.strip_prefix(g).is_some_and(|v| {
            v.is_empty() || v.strip_prefix("_v").is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
        })
    })
}

/// Whether a material or texture name says glass, in English, Spanish
/// (vidrio), French (verre, vitre, vitrage) or Russian (steklo). "Pane" and
/// "mirror" are left out: they name frames and metal as often as glass.
pub(crate) fn names_glass(name: &str) -> bool {
    let name = name.to_lowercase();
    ["glas", "windshield", "wind shield", "window", "vidrio", "verre", "vitr", "steklo"]
        .iter()
        .any(|w| name.contains(w))
}


/// Apply a glTF-style UV transform in scale -> rotation -> offset order.
/// This is the matrix specified by Khronos KHR_texture_transform: with glTF's
/// top-left UV origin, positive rotation is counter-clockwise in UV space
/// (equivalent to rotating the sampled image clockwise).
fn transform_uv(
    uv: [f32; 2],
    scale: [f32; 2],
    rotation: f32,
    offset: [f32; 2],
) -> [f32; 2] {
    let (u, v) = (uv[0] * scale[0], uv[1] * scale[1]);
    if rotation == 0.0 {
        return [u + offset[0], v + offset[1]];
    }
    let (sin, cos) = rotation.sin_cos();
    [
        cos * u + sin * v + offset[0],
        -sin * u + cos * v + offset[1],
    ]
}

/// The base-colour texture may select a UV set of its own. KHR_texture_transform
/// can override the TextureInfo's texCoord, so that override takes precedence.
fn texture_info_tex_coord(texture_info: &Value) -> usize {
    let transform = &texture_info["extensions"]["KHR_texture_transform"];
    transform["texCoord"]
        .as_u64()
        .or_else(|| texture_info["texCoord"].as_u64())
        .and_then(|n| usize::try_from(n).ok())
        .unwrap_or(0)
}

/// Apply the standard KHR_texture_transform extension attached to one
/// TextureInfo. It is per-texture, unlike ASOBO_material_UV_options which is
/// material-wide. The KHR transform is applied first; the MSFS-wide transform
/// is applied afterwards when the vertex is assembled.
fn transform_texture_info_uv(uv: [f32; 2], texture_info: &Value) -> [f32; 2] {
    let transform = &texture_info["extensions"]["KHR_texture_transform"];
    if !transform.is_object() {
        return uv;
    }
    let number = |value: &Value, default: f32| value.as_f64().map(|x| x as f32).unwrap_or(default);
    let pair = |key: &str, default: [f32; 2]| {
        [
            number(&transform[key][0], default[0]),
            number(&transform[key][1], default[1]),
        ]
    };
    transform_uv(
        uv,
        pair("scale", [1.0, 1.0]),
        number(&transform["rotation"], 0.0),
        pair("offset", [0.0, 0.0]),
    )
}

/// Apply MSFS's material-wide UV options. Keeping this at GLB vertex loading
/// makes projected polygons and ordinary OBJ meshes use the same coordinates.
fn transform_material_uv(
    uv: [f32; 2],
    tiling: [f32; 2],
    rotation: f32,
    offset: [f32; 2],
) -> [f32; 2] {
    transform_uv(uv, tiling, rotation, offset)
}

fn material(json: &Value, m: &Value) -> (Material, bool) {
    let pbr = &m["pbrMetallicRoughness"];
    let mut factor = floats(&pbr["baseColorFactor"], 4)
        .map(|v| [v[0] as f32, v[1] as f32, v[2] as f32, v[3] as f32])
        .unwrap_or([1.0; 4]);
    let ext = &m["extensions"];
    let name = m["name"].as_str().unwrap_or_default().to_string();
    // Geometry decals: Asobo's exporter writes them as
    // ASOBO_material_blend_gbuffer; ASOBO_material_geometry_decal is read too.
    let decal = ["ASOBO_material_blend_gbuffer", "ASOBO_material_geometry_decal"]
        .iter()
        .map(|k| &ext[*k])
        .find(|d| !d.is_null());
    let colour_blend = decal.and_then(|d| d["baseColorBlendFactor"].as_f64());
    // Hidden in MSFS: invisible materials, and geometry decals that blend no
    // colour (they only change the surface's normals or roughness, so their
    // texture would show here as stray patches). X-Plane cannot change the
    // surface under an object that draws no colour, so they are left out
    // rather than drawn see-through.
    let colourless = colour_blend == Some(0.0);
    let invisible = !ext["ASOBO_material_invisible"].is_null() || colourless;
    let alpha = match m["alphaMode"].as_str() {
        Some("MASK") => AlphaMode::Mask,
        Some("BLEND") => AlphaMode::Blend,
        _ => AlphaMode::Opaque,
    };
    // A blended decal lays that share of its colour over the surface.
    if let Some(b) = colour_blend.filter(|_| alpha == AlphaMode::Blend) {
        factor[3] *= b.clamp(0.0, 1.0) as f32;
    }
    let uv = &ext["ASOBO_material_UV_options"];
    let uv_num = |k: &str, default: f64| uv[k].as_f64().unwrap_or(default) as f32;
    let base_color = texture_file(json, pbr["baseColorTexture"]["index"].as_u64());
    let emissive_factor = floats(&m["emissiveFactor"], 3).map_or([0.0; 3], |v| [v[0] as f32, v[1] as f32, v[2] as f32]);
    // Blended glass without a glass extension (OMAA's "MSFS_glass_opacity.001",
    // or "Material #213" on INI_OMAA_JETWAY_GLASS_ALBD.DDS) says so in its
    // material or texture name. Decals over glass (dirt, streaks) are not glass.
    let named_glass = alpha == AlphaMode::Blend
        && decal.is_none()
        && (names_glass(&name) || base_color.as_deref().is_some_and(|t| names_glass(t.split('.').next().unwrap_or(t))));
    let parallax = parallax_window(json, &ext["ASOBO_material_parallax_window"]);
    (
        Material {
            base_color,
            normal: texture_file(json, m["normalTexture"]["index"].as_u64()),
            metal_rough: texture_file(json, pbr["metallicRoughnessTexture"]["index"].as_u64()),
            metallic_factor: pbr["metallicFactor"].as_f64().unwrap_or(1.0) as f32,
            roughness_factor: pbr["roughnessFactor"].as_f64().unwrap_or(1.0) as f32,
            normal_scale: m["normalTexture"]["scale"].as_f64().unwrap_or(1.0) as f32,
            emissive: texture_file(json, m["emissiveTexture"]["index"].as_u64()),
            emissive_strength: emissive_factor.iter().fold(0.0f32, |a, &x| a.max(x)),
            emissive_factor,
            base_color_factor: factor,
            alpha,
            alpha_cutoff: m["alphaCutoff"].as_f64().unwrap_or(0.5) as f32,
            double_sided: m["doubleSided"].as_bool().unwrap_or(false),
            decal: decal.is_some(),
            glass: ext.as_object().is_some_and(|e| e.keys().any(|k| glass_extension(k))) || named_glass,
            day_night_switch: !ext["ASOBO_material_day_night_switch"].is_null(),
            uv_tiling: [uv_num("UVTilingU", 1.0), uv_num("UVTilingV", 1.0)],
            uv_rotation: uv_num("UVRotation", 0.0),
            uv_offset: [uv_num("UVOffsetU", 0.0), uv_num("UVOffsetV", 0.0)],
            parallax,
            parallax_window: !ext["ASOBO_material_parallax_window"].is_null(),
            name,
        },
        invisible,
    )
}

/// The parallax window `ext` (`ASOBO_material_parallax_window`) describes,
/// `None` when the material has none or names no behind-window texture.
/// The rooms a side not given are 1, and the corridor off (EDDF writes it
/// only when it is on). A room size not given is the other one when that
/// is given, so rooms stay square, else 1: 46 of EDDF's 193 materials leave
/// one out, whose default the data does not show, 25 of them the width
/// beside a height of 0.25 over the 4 x 4 office atlas, which then lays one
/// room a pane as the materials giving both do.
fn parallax_window(json: &Value, ext: &Value) -> Option<Parallax> {
    let behind = texture_file(json, ext["behindWindowMapTexture"]["index"].as_u64())?;
    let num = |k: &str| ext[k].as_f64().map(|v| v as f32);
    let rooms = num("roomNumberXY").unwrap_or(1.0);
    let (x, y) = (num("roomSizeXScale"), num("roomSizeYScale"));
    Some(Parallax {
        behind,
        rooms: [rooms, rooms],
        room_size: [x.or(y).unwrap_or(1.0), y.or(x).unwrap_or(1.0)],
        corridor: ext["corridor"].as_bool().unwrap_or(false),
    })
}

/// Flat per-vertex normals for primitives that ship without any.
fn generate_normals(verts: &mut [Vertex], indices: &[u32]) {
    let mut acc = vec![[0.0f32; 3]; verts.len()];
    for t in indices.chunks_exact(3) {
        let (Some(a), Some(b), Some(c)) = (
            verts.get(t[0] as usize),
            verts.get(t[1] as usize),
            verts.get(t[2] as usize),
        ) else {
            continue;
        };
        let u = [b.pos[0] - a.pos[0], b.pos[1] - a.pos[1], b.pos[2] - a.pos[2]];
        let v = [c.pos[0] - a.pos[0], c.pos[1] - a.pos[1], c.pos[2] - a.pos[2]];
        let n = [
            u[1] * v[2] - u[2] * v[1],
            u[2] * v[0] - u[0] * v[2],
            u[0] * v[1] - u[1] * v[0],
        ];
        for &i in t {
            for k in 0..3 {
                acc[i as usize][k] += n[k];
            }
        }
    }
    for (v, n) in verts.iter_mut().zip(acc) {
        let len = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
        v.normal = if len > 1e-12 {
            [n[0] / len, n[1] / len, n[2] / len]
        } else {
            [0.0, 1.0, 0.0]
        };
    }
}

/// A quaternion, x y z w.
type Quat = [f64; 4];

fn q_mul(a: Quat, b: Quat) -> Quat {
    [
        a[3] * b[0] + a[0] * b[3] + a[1] * b[2] - a[2] * b[1],
        a[3] * b[1] - a[0] * b[2] + a[1] * b[3] + a[2] * b[0],
        a[3] * b[2] + a[0] * b[1] - a[1] * b[0] + a[2] * b[3],
        a[3] * b[3] - a[0] * b[0] - a[1] * b[1] - a[2] * b[2],
    ]
}

fn q_conj(q: Quat) -> Quat {
    [-q[0], -q[1], -q[2], q[3]]
}

fn q_unit(q: Quat) -> Quat {
    let n = q.iter().map(|c| c * c).sum::<f64>().sqrt();
    if n > 1e-12 && n.is_finite() {
        q.map(|c| c / n)
    } else {
        [0.0, 0.0, 0.0, 1.0]
    }
}

/// The angle in degrees between two orientations (`q` and `-q` are one).
fn q_angle_deg(a: Quat, b: Quat) -> f64 {
    let d = q_mul(a, q_conj(b));
    let v = (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt();
    2.0 * v.atan2(d[3].abs()).to_degrees()
}

/// The unit quaternion of a rotation matrix given by its columns.
fn q_of_columns(c: [[f64; 3]; 3]) -> Quat {
    let m = |r: usize, k: usize| c[k][r];
    let trace = m(0, 0) + m(1, 1) + m(2, 2);
    let q = if trace > 0.0 {
        let s = (trace + 1.0).sqrt() * 2.0;
        [(m(2, 1) - m(1, 2)) / s, (m(0, 2) - m(2, 0)) / s, (m(1, 0) - m(0, 1)) / s, 0.25 * s]
    } else if m(0, 0) > m(1, 1) && m(0, 0) > m(2, 2) {
        let s = (1.0 + m(0, 0) - m(1, 1) - m(2, 2)).sqrt() * 2.0;
        [0.25 * s, (m(0, 1) + m(1, 0)) / s, (m(0, 2) + m(2, 0)) / s, (m(2, 1) - m(1, 2)) / s]
    } else if m(1, 1) > m(2, 2) {
        let s = (1.0 + m(1, 1) - m(0, 0) - m(2, 2)).sqrt() * 2.0;
        [(m(0, 1) + m(1, 0)) / s, 0.25 * s, (m(1, 2) + m(2, 1)) / s, (m(0, 2) - m(2, 0)) / s]
    } else {
        let s = (1.0 + m(2, 2) - m(0, 0) - m(1, 1)).sqrt() * 2.0;
        [(m(0, 2) + m(2, 0)) / s, (m(1, 2) + m(2, 1)) / s, 0.25 * s, (m(1, 0) - m(0, 1)) / s]
    };
    q_unit(q)
}

/// The changing keys the self-playing animations give one node, in the
/// node's own terms: seconds and glTF values.
#[derive(Debug, Default)]
struct NodeKeys {
    rotation: Option<Vec<(f32, Quat)>>,
    translation: Option<Vec<(f32, [f32; 3])>>,
}

/// The keys the animations named `clips` (in any letter case) give each
/// node, leaving out the joints of skins and channels that never change
/// (see [`anim::STILL_DEG`] and its neighbours); `Err` with the reason when
/// the model cannot move as rigid parts in one loop.
///
/// The channels of one animation that change are held at their end values
/// out to the span of that animation's changing channels, as glTF holds
/// them, so that its parts keep in step. The playing animations must all span
/// the same key times (within 1 ms): MSFS loops each over its own length, and
/// one loop cannot play a 2 s slide twice in a 4 s turn.
fn playing_keys(json: &Value, bin: &[u8], clips: &[String]) -> Result<HashMap<usize, NodeKeys>, String> {
    let mut span: Option<(f32, f32)> = None;
    let joints: HashSet<u64> = json["skins"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or(&[])
        .iter()
        .flat_map(|s| s["joints"].as_array().map(Vec::as_slice).unwrap_or(&[]).iter().filter_map(Value::as_u64))
        .collect();
    let mut keys: HashMap<usize, NodeKeys> = HashMap::new();
    for clip in json["animations"].as_array().map(Vec::as_slice).unwrap_or(&[]) {
        let name = clip["name"].as_str().unwrap_or_default();
        if !clips.iter().any(|c| c.eq_ignore_ascii_case(name)) {
            continue;
        }
        // Node, path, key times and values.
        type Channel<'a> = (usize, &'a str, Vec<f32>, Vec<[f32; 4]>);
        let mut changing: Vec<Channel> = Vec::new();
        for channel in clip["channels"].as_array().map(Vec::as_slice).unwrap_or(&[]) {
            let target = &channel["target"];
            let (Some(node), Some(path)) = (target["node"].as_u64(), target["path"].as_str()) else {
                continue;
            };
            if !matches!(path, "translation" | "rotation" | "scale") || joints.contains(&node) {
                continue;
            }
            let sampler = channel["sampler"].as_u64().map(|s| &clip["samplers"][s as usize]);
            let (Some(input), Some(output)) = (
                sampler.and_then(|s| s["input"].as_u64()),
                sampler.and_then(|s| s["output"].as_u64()),
            ) else {
                return Err("an animation channel has no keys".into());
            };
            let unreadable = |e: ModelError| format!("an animation's keys cannot be read ({e})");
            let times: Vec<f32> = read_rows::<1>(&accessor(json, bin, input as usize).map_err(unreadable)?, Semantic::Position)
                .into_iter()
                .map(|r| r[0])
                .collect();
            let mut values: Vec<[f32; 4]> =
                read_rows::<4>(&accessor(json, bin, output as usize).map_err(unreadable)?, Semantic::Position);
            let interpolation = sampler.and_then(|s| s["interpolation"].as_str()).unwrap_or("LINEAR");
            if interpolation == "CUBICSPLINE" {
                // In-tangent, value, out-tangent per key.
                values = values.chunks_exact(3).map(|c| c[1]).collect();
            }
            let ascending = times.windows(2).all(|w| w[1] > w[0]);
            let finite = times.iter().all(|t| t.is_finite()) && values.iter().flatten().all(|v| v.is_finite());
            if times.is_empty() || times.len() != values.len() || !ascending || !finite {
                return Err("an animation's keys are malformed".into());
            }
            let first = values[0];
            let changes = match path {
                "rotation" => {
                    let q = |v: [f32; 4]| q_unit(v.map(f64::from));
                    values.iter().any(|&v| q_angle_deg(q(v), q(first)) > anim::STILL_DEG)
                }
                "translation" => values.iter().any(|v| {
                    let d: f64 = (0..3).map(|k| (f64::from(v[k]) - f64::from(first[k])).powi(2)).sum();
                    d.sqrt() > anim::STILL_M
                }),
                _ => values.iter().any(|v| (0..3).any(|k| (f64::from(v[k]) - f64::from(first[k])).abs() > anim::STILL_SCALE)),
            };
            if !changes {
                continue;
            }
            if interpolation != "LINEAR" {
                return Err(format!("a part moves by {interpolation} keys, not straight between them"));
            }
            if path == "scale" {
                return Err("a part changes its size".into());
            }
            changing.push((node as usize, path, times, values));
        }
        if changing.is_empty() {
            continue;
        }
        let start = changing.iter().map(|c| c.2[0]).fold(f32::INFINITY, f32::min);
        let end = changing.iter().map(|c| c.2[c.2.len() - 1]).fold(f32::NEG_INFINITY, f32::max);
        match span {
            None => span = Some((start, end)),
            Some((s, e)) if (start - s).abs() > 1e-3 || (end - e).abs() > 1e-3 => {
                return Err("its animations loop over different lengths".into());
            }
            Some(_) => {}
        }
        for (node, path, mut times, mut values) in changing {
            if times[0] > start + 1e-4 {
                times.insert(0, start);
                values.insert(0, values[0]);
            }
            if times[times.len() - 1] < end - 1e-4 {
                times.push(end);
                values.push(values[values.len() - 1]);
            }
            let entry = keys.entry(node).or_default();
            let twice = || "two animations move one part the same way".to_string();
            if path == "rotation" {
                if entry.rotation.is_some() {
                    return Err(twice());
                }
                entry.rotation = Some(times.into_iter().zip(values.into_iter().map(|v| v.map(f64::from))).collect());
            } else {
                if entry.translation.is_some() {
                    return Err(twice());
                }
                entry.translation = Some(times.into_iter().zip(values.into_iter().map(|v| [v[0], v[1], v[2]])).collect());
            }
        }
    }
    Ok(keys)
}

/// The point `u` (0 to 1) of the way from `a` to `b` on the shorter arc.
fn q_slerp(a: Quat, mut b: Quat, u: f64) -> Quat {
    let mut dot: f64 = (0..4).map(|k| a[k] * b[k]).sum();
    if dot < 0.0 {
        b = b.map(|c| -c);
        dot = -dot;
    }
    if dot > 0.9995 {
        return q_unit(std::array::from_fn(|k| a[k] + (b[k] - a[k]) * u));
    }
    let theta = dot.min(1.0).acos();
    let (wa, wb) = (((1.0 - u) * theta).sin() / theta.sin(), (u * theta).sin() / theta.sin());
    q_unit(std::array::from_fn(|k| a[k] * wa + b[k] * wb))
}

/// The keys the clock drives' clips give each node: each clip named by a
/// drive is resampled at the drive's frames, `frames[i]` (0 to 1) of the way
/// through the clip's changing channels' span, spread evenly over `period`
/// seconds (translation straight, rotation by slerp). A clip the file lacks
/// is skipped; `Err` with the reason when a changing channel scales or is
/// not LINEAR, or one node is moved the same way by two drives.
fn drive_keys(json: &Value, bin: &[u8], anims: &[AnimDrive], period: f32) -> Result<HashMap<usize, NodeKeys>, String> {
    let joints: HashSet<u64> = json["skins"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or(&[])
        .iter()
        .flat_map(|s| s["joints"].as_array().map(Vec::as_slice).unwrap_or(&[]).iter().filter_map(Value::as_u64))
        .collect();
    let mut keys: HashMap<usize, NodeKeys> = HashMap::new();
    for drive in anims {
        let Some(clip) = json["animations"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or(&[])
            .iter()
            .find(|c| c["name"].as_str().is_some_and(|n| n.eq_ignore_ascii_case(&drive.clip)))
        else {
            continue;
        };
        if drive.frames.len() < 2 {
            return Err(format!("the drive of {} has no frames", drive.clip));
        }
        type Channel<'a> = (usize, &'a str, Vec<f32>, Vec<[f32; 4]>);
        let mut changing: Vec<Channel> = Vec::new();
        for channel in clip["channels"].as_array().map(Vec::as_slice).unwrap_or(&[]) {
            let target = &channel["target"];
            let (Some(node), Some(path)) = (target["node"].as_u64(), target["path"].as_str()) else {
                continue;
            };
            if !matches!(path, "translation" | "rotation" | "scale") || joints.contains(&node) {
                continue;
            }
            let sampler = channel["sampler"].as_u64().map(|s| &clip["samplers"][s as usize]);
            let (Some(input), Some(output)) = (
                sampler.and_then(|s| s["input"].as_u64()),
                sampler.and_then(|s| s["output"].as_u64()),
            ) else {
                return Err("an animation channel has no keys".into());
            };
            let unreadable = |e: ModelError| format!("an animation's keys cannot be read ({e})");
            let times: Vec<f32> = read_rows::<1>(&accessor(json, bin, input as usize).map_err(unreadable)?, Semantic::Position)
                .into_iter()
                .map(|r| r[0])
                .collect();
            let mut values: Vec<[f32; 4]> =
                read_rows::<4>(&accessor(json, bin, output as usize).map_err(unreadable)?, Semantic::Position);
            let interpolation = sampler.and_then(|s| s["interpolation"].as_str()).unwrap_or("LINEAR");
            if interpolation == "CUBICSPLINE" {
                values = values.chunks_exact(3).map(|c| c[1]).collect();
            }
            let ascending = times.windows(2).all(|w| w[1] > w[0]);
            let finite = times.iter().all(|t| t.is_finite()) && values.iter().flatten().all(|v| v.is_finite());
            if times.is_empty() || times.len() != values.len() || !ascending || !finite {
                return Err("an animation's keys are malformed".into());
            }
            let first = values[0];
            let changes = match path {
                "rotation" => {
                    let q = |v: [f32; 4]| q_unit(v.map(f64::from));
                    values.iter().any(|&v| q_angle_deg(q(v), q(first)) > anim::STILL_DEG)
                }
                "translation" => values.iter().any(|v| {
                    let d: f64 = (0..3).map(|k| (f64::from(v[k]) - f64::from(first[k])).powi(2)).sum();
                    d.sqrt() > anim::STILL_M
                }),
                _ => values.iter().any(|v| (0..3).any(|k| (f64::from(v[k]) - f64::from(first[k])).abs() > anim::STILL_SCALE)),
            };
            if !changes {
                continue;
            }
            if interpolation != "LINEAR" {
                return Err(format!("a part moves by {interpolation} keys, not straight between them"));
            }
            if path == "scale" {
                return Err("a part changes its size".into());
            }
            changing.push((node as usize, path, times, values));
        }
        if changing.is_empty() {
            continue;
        }
        let start = changing.iter().map(|c| c.2[0]).fold(f32::INFINITY, f32::min);
        let end = changing.iter().map(|c| c.2[c.2.len() - 1]).fold(f32::NEG_INFINITY, f32::max);
        let last = (drive.frames.len() - 1) as f32;
        let stamps: Vec<f32> = (0..drive.frames.len()).map(|i| period * i as f32 / last).collect();
        for (node, path, times, values) in changing {
            // The channel's value `f` of the way through the clip's span,
            // held at its end values beyond its own keys.
            let at = |f: f32| -> ([f32; 4], [f32; 4], f64) {
                let time = f64::from(start) + f64::from(f.clamp(0.0, 1.0)) * f64::from(end - start);
                let after = times.partition_point(|&t| f64::from(t) <= time);
                if after == 0 {
                    return (values[0], values[0], 0.0);
                }
                if after >= times.len() {
                    let v = values[values.len() - 1];
                    return (v, v, 0.0);
                }
                let (t0, t1) = (f64::from(times[after - 1]), f64::from(times[after]));
                (values[after - 1], values[after], (time - t0) / (t1 - t0))
            };
            let entry = keys.entry(node).or_default();
            let twice = || "two animations move one part the same way".to_string();
            if path == "rotation" {
                if entry.rotation.is_some() {
                    return Err(twice());
                }
                entry.rotation = Some(
                    drive
                        .frames
                        .iter()
                        .zip(&stamps)
                        .map(|(&f, &t)| {
                            let (a, b, u) = at(f);
                            (t, q_slerp(q_unit(a.map(f64::from)), q_unit(b.map(f64::from)), u))
                        })
                        .collect(),
                );
            } else {
                if entry.translation.is_some() {
                    return Err(twice());
                }
                entry.translation = Some(
                    drive
                        .frames
                        .iter()
                        .zip(&stamps)
                        .map(|(&f, &t)| {
                            let (a, b, u) = at(f);
                            (t, std::array::from_fn(|k| (f64::from(a[k]) + (f64::from(b[k]) - f64::from(a[k])) * u) as f32))
                        })
                        .collect(),
                );
            }
        }
    }
    Ok(keys)
}

/// The moving part of a node with `keys`, under its parent's rest world
/// matrix `parent` (as the walk builds it, with the mean-scale rule of
/// optimized files) and the parent's innermost moving part; `None` when it
/// turns out not to move. `Err` with the reason when its motion cannot be
/// written as one turn and one slide.
fn moving_part(node: &Value, parent: &M4, keys: &NodeKeys, above: Option<usize>) -> Result<Option<MovingPart>, String> {
    if !node["matrix"].is_null() {
        return Err("a moving part stores a matrix".into());
    }
    // The parent must be a turn times one uniform scale, or the part's turn
    // would not stay a turn in model space.
    let cols = [0, 4, 8].map(|c| [parent[c], parent[c + 1], parent[c + 2]]);
    let len = cols.map(|c| (c[0] * c[0] + c[1] * c[1] + c[2] * c[2]).sqrt());
    let dot = |a: [f64; 3], b: [f64; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
    let cross = |a: [f64; 3], b: [f64; 3]| [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]];
    let uniform = len[0] > 1e-12 && len.iter().all(|l| (l - len[0]).abs() <= 1e-4 * len[0]);
    let square = uniform
        && [(0, 1), (0, 2), (1, 2)].iter().all(|&(i, j)| dot(cols[i], cols[j]).abs() <= 1e-4 * len[i] * len[j])
        && dot(cross(cols[0], cols[1]), cols[2]) > 0.0;
    if !square {
        return Err("a part sits under a squashed, sheared or mirrored parent".into());
    }
    let turned = q_of_columns([0, 1, 2].map(|k| cols[k].map(|c| c / len[k])));
    let t0 = floats(&node["translation"], 3).map_or([0.0; 3], |t| [t[0] as f32, t[1] as f32, t[2] as f32]);
    let q0 = q_unit(floats(&node["rotation"], 4).map_or([0.0, 0.0, 0.0, 1.0], |q| [q[0], q[1], q[2], q[3]]));
    let pivot = transform_point(parent, t0);
    let (mut axis, mut turn) = ([0.0, 1.0, 0.0], Vec::new());
    if let Some(rotation) = &keys.rotation {
        // Q(t) = Rp R(t) R0^-1 Rp^-1: the turn from the rest pose, in model axes.
        let from_rest: Vec<(f32, Quat)> = rotation
            .iter()
            .map(|&(t, q)| (t, q_mul(q_mul(turned, q_mul(q_unit(q), q_conj(q0))), q_conj(turned))))
            .collect();
        (axis, turn) = anim::one_axis(&from_rest)
            .ok_or("a part turns about more than one axis, or 170 degrees or more between two keys")?;
    }
    let mut slide: Vec<(f32, [f32; 3])> = keys
        .translation
        .iter()
        .flatten()
        .map(|&(t, p)| (t, transform_point(parent, p)))
        .collect();
    let Some(loop_s) = anim::settle_loop(&mut turn, &mut slide) else {
        return Ok(None);
    };
    // Keys closer than 0.1 ms are one time to `settle_loop`, and the loop is
    // written to 0.1 ms: a loop this short could come out as 0.
    if loop_s < 1e-3 {
        return Err("a part loops in less than a millisecond".into());
    }
    let (turn, slide) = (anim::thin_turn(&turn, anim::THIN_DEG), anim::thin_slide(&slide, anim::THIN_M));
    if turn.len().max(slide.len()) > anim::MAX_KEYS {
        return Err(format!(
            "a part needs {} keys, more than the {} written",
            turn.len().max(slide.len()),
            anim::MAX_KEYS
        ));
    }
    Ok(Some(MovingPart {
        parent: above,
        pivot,
        axis: axis.map(|c| c as f32),
        turn,
        slide,
        loop_s,
        dataref: None,
        hidden: Vec::new(),
    }))
}

/// Where a rig's parts sit in a glTF.
struct RigNodes {
    /// The rig parts on each node, in rig order.
    on: HashMap<usize, Vec<usize>>,
}

/// The matrix that turns a model `rig.turn_deg` about +Y and then moves it by
/// `rig.shift`.
fn rig_root(rig: &Rig) -> M4 {
    let (s, c) = f64::from(rig.turn_deg).to_radians().sin_cos();
    let t = rig.shift.map(f64::from);
    [c, 0.0, -s, 0.0, 0.0, 1.0, 0.0, 0.0, s, 0.0, c, 0.0, t[0], t[1], t[2], 1.0]
}

/// Find a rig's nodes in a glTF; `Err` naming the first that is missing.
fn rig_nodes(json: &Value, rig: &Rig) -> Result<RigNodes, String> {
    let nodes = json["nodes"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    let mut on: HashMap<usize, Vec<usize>> = HashMap::new();
    for (k, p) in rig.parts.iter().enumerate() {
        let i = nodes
            .iter()
            .position(|n| n["name"].as_str() == Some(p.node.as_str()))
            .ok_or_else(|| format!("the model has no node {}", p.node))?;
        on.entry(i).or_default().push(k);
    }
    Ok(RigNodes { on })
}

/// A rig part as a moving part whose node's origin is `pivot`.
fn rig_part(p: &RigPart, pivot: [f32; 3]) -> MovingPart {
    let (turn, slide) = if p.slides {
        let along = |d: f32| [pivot[0] + p.axis[0] * d, pivot[1] + p.axis[1] * d, pivot[2] + p.axis[2] * d];
        (Vec::new(), p.keys.iter().map(|&(v, d)| (v, along(d))).collect())
    } else {
        (p.keys.clone(), Vec::new())
    };
    MovingPart {
        parent: p.parent,
        pivot,
        axis: p.axis,
        turn,
        slide,
        loop_s: 0.0,
        dataref: Some(p.dataref),
        hidden: Vec::new(),
    }
}

/// Each node's parent.
fn node_parents(json: &Value) -> HashMap<usize, usize> {
    let mut parent = HashMap::new();
    for (i, n) in json["nodes"].as_array().into_iter().flatten().enumerate() {
        for c in n["children"].as_array().into_iter().flatten().filter_map(Value::as_u64) {
            parent.insert(c as usize, i);
        }
    }
    parent
}

/// Where a rigged model's skinned node `node` lies, by the frame rule
/// measured on iniBuilds' jetways (2026-10-03, `examples/jetwayfit.rs`): its
/// stored positions in the frame of the parent of its skin's `skeleton`
/// root, `root` when that has no parent. Only for a skin with the mark of
/// that export: the skeleton root's joint matrix (its world matrix times its
/// inverse bind matrix) equals the node's own world matrix, within 1 cm and
/// 0.05 in the 3x3 part (where a node's non-uniform scale shows, which
/// optimized files average). A skin naming no usable `skeleton` (glTF leaves
/// it out; Zvartnots' jetway has none, Fukuoka's write -1, 2026-10-04) has
/// the mark tested on its topmost joint, the first whose parent is no joint
/// of the skin, and lies in the frame of the parent of its joints' closest
/// common ancestor (an armature offset by minus that parent's place).
/// `None` without the mark or when the skin cannot be read.
fn skin_frame(json: &Value, bin: &[u8], skin: usize, node: usize, worlds: &[Option<M4>], parent: &HashMap<usize, usize>, root: &M4) -> Option<M4> {
    let s = &json["skins"][skin];
    let nodes = json["nodes"].as_array().map_or(0, Vec::len);
    let (skeleton, top) = match s["skeleton"].as_u64().map(|k| k as usize).filter(|&k| k < nodes) {
        Some(k) => (k, k),
        None => {
            let joints: Vec<usize> = s["joints"].as_array()?.iter().filter_map(Value::as_u64).map(|j| j as usize).collect();
            let topmost = *joints.iter().find(|&j| !parent.get(j).is_some_and(|p| joints.contains(p)))?;
            let lines: Vec<Vec<usize>> = joints.iter().map(|&j| ancestry(j, parent)).collect();
            let common = *lines.first()?.iter().find(|a| lines.iter().all(|l| l.contains(a)))?;
            (topmost, common)
        }
    };
    let k = s["joints"].as_array()?.iter().position(|j| j.as_u64() == Some(skeleton as u64))?;
    let acc = accessor(json, bin, s["inverseBindMatrices"].as_u64()? as usize).ok().filter(|a| a.comps == 16)?;
    let inverse_bind = read_rows::<16>(&acc, Semantic::Position).get(k)?.map(f64::from);
    let joint = mul(&(*worlds.get(skeleton)?)?, &inverse_bind);
    let own = (*worlds.get(node)?)?;
    let near = |entries: &[usize], tol: f64| entries.iter().all(|&i| (joint[i] - own[i]).abs() <= tol);
    if !(near(&[12, 13, 14], 0.01) && near(&[0, 1, 2, 4, 5, 6, 8, 9, 10], 0.05)) {
        return None;
    }
    match parent.get(&top) {
        Some(&p) => *worlds.get(p)?,
        None => Some(*root),
    }
}

/// Node `n` and its ancestors, nearest first; at most 65, as `node_worlds`
/// walks, so a looped file ends.
fn ancestry(mut n: usize, parent: &HashMap<usize, usize>) -> Vec<usize> {
    let mut line = vec![n];
    while let Some(&p) = parent.get(&n) {
        if line.len() > 64 {
            break;
        }
        line.push(p);
        n = p;
    }
    line
}

/// The skin weight of the vertices `used` of a primitive with attributes
/// `attrs`, by the rig part (`node_part`) of the joint (`joints`, the skin's
/// nodes) each weight hangs on. A weight on a joint index past the skin's list
/// hangs on no joint and rides on `own`, the skinned node's own part.
/// `None` without joints or weights.
fn skin_weights(json: &Value, bin: &[u8], attrs: &Value, joints: &[usize], used: &[usize], node_part: &[Option<usize>], own: Option<usize>) -> Option<HashMap<Option<usize>, f64>> {
    let read = |name: &str| {
        let a = accessor(json, bin, attrs[name].as_u64()? as usize).ok()?;
        Some(read_rows::<4>(&a, Semantic::Index))
    };
    let (js, ws) = (read("JOINTS_0")?, read("WEIGHTS_0")?);
    let mut by: HashMap<Option<usize>, f64> = HashMap::new();
    for &v in used {
        let (Some(j), Some(w)) = (js.get(v), ws.get(v)) else { continue };
        for k in 0..4 {
            if w[k] > 0.0 {
                let part = match joints.get(j[k] as usize) {
                    Some(&n) => node_part.get(n).copied().flatten(),
                    None => own,
                };
                *by.entry(part).or_default() += f64::from(w[k]);
            }
        }
    }
    Some(by)
}

/// The rig part a skinned primitive rides on: the deepest part that carries
/// at least half of its skin weight on itself or on parts riding on it;
/// `None` when no part does. Heathrow's hood and door ride on the cab, the
/// pins on the section or the pitch part their trolley or anchor pulls
/// hardest, and the wire, stretched by MSFS over three parts, on the pitch
/// part (85% at or below it, 44% on the first section).
fn skin_part(weights: &HashMap<Option<usize>, f64>, rig: &Rig) -> Option<usize> {
    let total: f64 = weights.values().sum();
    let chain = |mut k: usize| {
        let mut up = vec![k];
        while let Some(p) = rig.parts.get(k).and_then(|p| p.parent).filter(|&p| p < k) {
            up.push(p);
            k = p;
        }
        up
    };
    let mut best: Option<(usize, usize, f64)> = None;
    for c in 0..rig.parts.len() {
        let held: f64 = weights
            .iter()
            .filter(|(p, _)| p.is_some_and(|q| chain(q).contains(&c)))
            .map(|(_, w)| w)
            .sum();
        let depth = chain(c).len();
        if total > 0.0 && held >= total / 2.0 - 1e-9 && best.is_none_or(|b| (depth, held) > (b.1, b.2)) {
            best = Some((c, depth, held));
        }
    }
    best.map(|b| b.0)
}

/// Each node's world matrix as the walk in `load_with` builds it from the
/// scene's roots, with `root` above them; `None` for a node the scene never
/// reaches. A skinned mesh needs its joints' matrices, which the walk may
/// meet only after the mesh.
fn node_worlds(json: &Value, roots: &[usize], root: &M4, optimized: bool) -> Vec<Option<M4>> {
    let count = json["nodes"].as_array().map_or(0, Vec::len);
    let mut worlds: Vec<Option<M4>> = vec![None; count];
    let mut stack: Vec<(usize, M4, usize)> = roots.iter().rev().map(|&r| (r, *root, 0)).collect();
    while let Some((i, parent, depth)) = stack.pop() {
        if depth > 64 || i >= count || worlds[i].is_some() {
            continue;
        }
        let node = &json["nodes"][i];
        let world = mul(&parent, &node_matrix(node, optimized).0);
        worlds[i] = Some(world);
        for c in node["children"].as_array().into_iter().flatten().filter_map(Value::as_u64) {
            stack.push((c as usize, world, depth + 1));
        }
    }
    worlds
}

/// The joints of skin `skin` as they move its vertices at rest: each
/// joint's world matrix (from `worlds`) times its inverse bind matrix
/// (identity when the skin gives none). `None` when a joint is outside the
/// scene or the matrices cannot be read.
fn joint_matrices(json: &Value, bin: &[u8], skin: usize, worlds: &[Option<M4>]) -> Option<Vec<M4>> {
    let s = &json["skins"][skin];
    let joints: Vec<usize> = s["joints"]
        .as_array()?
        .iter()
        .map(|j| j.as_u64().map(|j| j as usize))
        .collect::<Option<_>>()?;
    let inverse_binds: Vec<M4> = match s["inverseBindMatrices"].as_u64() {
        Some(a) => {
            let acc = accessor(json, bin, a as usize).ok().filter(|acc| acc.comps == 16)?;
            read_rows::<16>(&acc, Semantic::Position).iter().map(|m| m.map(f64::from)).collect()
        }
        None => vec![IDENTITY; joints.len()],
    };
    if inverse_binds.len() < joints.len() {
        return None;
    }
    joints
        .iter()
        .zip(&inverse_binds)
        .map(|(&j, ibm)| Some(mul(&(*worlds.get(j)?)?, ibm)))
        .collect()
}

/// Each of the first `count` vertices' skinning matrix for a primitive with
/// attributes `attrs`: the matrices `joints` of the joints `JOINTS_0` names
/// (u8 or u16), blended by `WEIGHTS_0` (f32, or normalised u8 or u16) scaled
/// to sum to one. `None` when the primitive has no joints or weights, or
/// names a joint the skin lacks.
fn vertex_skins(json: &Value, bin: &[u8], attrs: &Value, joints: &[M4], count: usize) -> Option<Vec<M4>> {
    let read = |name: &str| {
        let a = accessor(json, bin, attrs[name].as_u64()? as usize).ok()?;
        Some(read_rows::<4>(&a, Semantic::Index))
    };
    let (js, ws) = (read("JOINTS_0")?, read("WEIGHTS_0")?);
    if js.len() < count || ws.len() < count {
        return None;
    }
    (0..count)
        .map(|v| {
            let total: f32 = ws[v].iter().filter(|w| **w > 0.0).sum();
            let mut m = [0.0f64; 16];
            for k in 0..4 {
                // A vertex with no weight hangs on its first joint.
                let w = match total > 0.0 {
                    true => ws[v][k].max(0.0) / total,
                    false => f32::from(k == 0),
                };
                if w == 0.0 {
                    continue;
                }
                let joint = joints.get(js[v][k] as usize)?;
                for (a, b) in m.iter_mut().zip(joint) {
                    *a += f64::from(w) * b;
                }
            }
            Some(m)
        })
        .collect()
}

/// One skinned primitive as [`skin_shifts`] measures it: its mesh's name,
/// its vertex count, and its two shifts in metres.
pub type SkinShift = (String, usize, f32, Option<f32>);

/// For each skinned primitive of a GLB that its skin places: its mesh's
/// name, its vertex count, how far its vertices placed by their node's world
/// matrix lie from where their skin puts them at rest (glTF's rule), and
/// from where they lie taken in the frame of the parent of the skin's
/// `skeleton` root (`None` without one), at most, in metres. A diagnostic
/// (`examples/skinshift.rs`); the loader places skinned meshes by their
/// node.
pub fn skin_shifts(bytes: &[u8]) -> Result<Vec<SkinShift>, ModelError> {
    let (json_chunk, bin) = glb_chunks(bytes)?;
    let end = json_chunk.iter().rposition(|&c| c != 0 && c != b' ').map_or(0, |p| p + 1);
    let json: Value = serde_json::from_slice(&json_chunk[..end]).map_err(|e| ModelError::Json(e.to_string()))?;
    let scene = json["scene"].as_u64().unwrap_or(0) as usize;
    let roots: Vec<usize> = match json["scenes"][scene]["nodes"].as_array() {
        Some(nodes) => nodes.iter().filter_map(|n| n.as_u64().map(|v| v as usize)).collect(),
        None => (0..json["nodes"].as_array().map_or(0, Vec::len)).collect(),
    };
    let optimized = !json["asset"]["extensions"]["ASOBO_asset_optimized"].is_null();
    let worlds = node_worlds(&json, &roots, &IDENTITY, optimized);
    let mut parent: HashMap<usize, usize> = HashMap::new();
    for (i, n) in json["nodes"].as_array().into_iter().flatten().enumerate() {
        for c in n["children"].as_array().into_iter().flatten().filter_map(Value::as_u64) {
            parent.insert(c as usize, i);
        }
    }
    let dist = |a: [f32; 3], b: [f32; 3]| (0..3).map(|k| (a[k] - b[k]).powi(2)).sum::<f32>().sqrt();
    let mut out = Vec::new();
    for (i, world) in worlds.iter().enumerate() {
        let node = &json["nodes"][i];
        let (Some(world), Some(mesh), Some(skin)) = (world, node["mesh"].as_u64(), node["skin"].as_u64()) else {
            continue;
        };
        let Some(joints) = joint_matrices(&json, bin, skin as usize, &worlds) else { continue };
        // The frame of the skeleton root's parent (the model's root when it
        // has none).
        let frame: Option<M4> = json["skins"][skin as usize]["skeleton"]
            .as_u64()
            .map(|s| parent.get(&(s as usize)).and_then(|&p| worlds.get(p).copied().flatten()).unwrap_or(IDENTITY));
        let mesh = &json["meshes"][mesh as usize];
        let name = mesh["name"].as_str().or(node["name"].as_str()).unwrap_or_default();
        for prim in mesh["primitives"].as_array().map(Vec::as_slice).unwrap_or(&[]) {
            let attrs = &prim["attributes"];
            let Some(Ok(a)) = attrs["POSITION"].as_u64().map(|p| accessor(&json, bin, p as usize)) else { continue };
            let positions: Vec<[f32; 3]> = read_rows(&a, Semantic::Position);
            let Some(skins) = vertex_skins(&json, bin, attrs, &joints, positions.len()) else { continue };
            let shift = positions
                .iter()
                .zip(&skins)
                .map(|(p, s)| dist(transform_point(world, *p), transform_point(s, *p)))
                .fold(0.0f32, f32::max);
            let in_frame = frame.map(|f| {
                positions
                    .iter()
                    .map(|p| dist(transform_point(world, *p), transform_point(&f, *p)))
                    .fold(0.0f32, f32::max)
            });
            out.push((name.to_string(), positions.len(), shift, in_frame));
        }
    }
    Ok(out)
}

/// Vertex colours on untextured materials are quantised to 32 levels a
/// channel, `(c × 31).round() / 31`, so OBJ8 can represent flat solid-colour
/// regions with material variants. Textured images are left unmodified.
const TINT_STEPS: f32 = 31.0;
/// A triangle whose quantised vertex colour is at least this level, 28/31,
/// in every channel (a colour from about 0.89) counts as white: it keeps its
/// material.
const WHITE_TINT_STEP: u8 = 28;
/// A primitive is split by colour only when at most this share of its
/// triangles is not flat, their corners' colours quantised apart. Those are
/// seams where flat parts of several colours, merged into one primitive,
/// share corners: 192 of the 31,374 triangles (0.6 %) of the primitive at
/// Frankfurt that holds the Lufthansa logo in 17 colours
/// (`EDDF_Terminal_North_C`; a textured atlas, which takes no tints). Past
/// it the colour is painted to vary across the faces, a gradient that one
/// colour a triangle would show as facets, and the primitive is left as it
/// was. The number of colours does not decide it: Terminal 2's glass at the
/// level drawn has 9 colours, all but 2 of its 13,252 triangles flat.
const MAX_VARYING_SHARE: f64 = 0.05;
/// The most solid-colour variants one untextured material gets in a model
/// (see [`split_by_vertex_colour`]).
const MAX_VERTEX_TINTS: usize = 8;

/// Flat glTF COLOR_0 values multiply the base colour for untextured materials.
/// OBJ8 has no per-vertex colour attribute, so represent those flat solid
/// colours as material variants. Textured materials are deliberately left as
/// their original images and materials: no RGB factor or vertex colour is
/// baked into, or used to create copies of, their source textures. Each
/// untextured source material gets at most `MAX_VERTEX_TINTS` variants.
/// A triangle's vertex colour, quantised (see [`TINT_STEPS`]); `None` for
/// white.
type Tint = Option<[u8; 3]>;

/// A colour quantised (see [`TINT_STEPS`]), `None` when white (see
/// [`WHITE_TINT_STEP`]); a channel that is not a number counts as white.
fn tint_of(c: [f32; 3]) -> Tint {
    // glTF COLOR_0 components and Material::base_color_factor are both
    // linear-light multipliers. Keep the vertex colour linear here: the
    // downstream OBJ8 material/texture writer performs the one required
    // linear-to-encoded conversion. Encoding here as well would store an
    // sRGB value in a linear field and encode it a second time, shifting
    // saturated artwork (notably red brand marks) and making tints too bright.
    let q = c.map(|x| {
        let linear = if x.is_finite() { x.clamp(0.0, 1.0) } else { 1.0 };
        (linear * TINT_STEPS).round() as u8
    });
    q.iter().any(|&s| s < WHITE_TINT_STEP).then_some(q)
}

/// Each triangle's vertex colour: the mean of its corners' RGB in `colours`
/// (by the primitive's vertex; alpha ignored), quantised. `None` for the
/// whole primitive when no triangle is tinted, or when more than
/// [`MAX_VARYING_SHARE`] of its triangles are not flat: a varying colour is
/// left as it was.
fn triangle_tints(indices: &[u32], colours: &[[f32; 4]]) -> Option<Vec<Tint>> {
    let rgb = |i: u32| colours.get(i as usize).map_or([1.0; 3], |c| [c[0], c[1], c[2]]);
    let mut varying = 0usize;
    let tints: Vec<Tint> = indices
        .chunks_exact(3)
        .map(|t| {
            let corners = [rgb(t[0]), rgb(t[1]), rgb(t[2])];
            let [a, b, c] = corners.map(tint_of);
            if a != b || b != c {
                varying += 1;
            }
            tint_of([0, 1, 2].map(|k| corners.iter().map(|p| p[k]).sum::<f32>() / 3.0))
        })
        .collect();
    let flat = varying as f64 <= MAX_VARYING_SHARE * tints.len() as f64;
    (flat && tints.iter().any(Option::is_some)).then_some(tints)
}

/// Move triangles of a flat glTF vertex colour (COLOR_0) onto material
/// variants for untextured materials only. Textured materials have `None` in
/// `tints` and retain their original texture and material RGB unchanged.
/// Returns how many triangles moved.
///
/// Colours are quantised (see [`TINT_STEPS`]), and an untextured material gets
/// at most [`MAX_VERTEX_TINTS`] variants, for its most-used colours. A rarer
/// colour is drawn in the nearest of those, or in the original material when
/// white is nearer. Per-triangle gradients are left alone rather than turned
/// into visible colour facets.
fn split_by_vertex_colour(model: &mut Model, tints: &[Option<Vec<Tint>>]) -> usize {
    debug_assert_eq!(tints.len(), model.meshes.len());
    if tints.iter().all(Option::is_none) {
        return 0;
    }
    // The triangles of each colour, by material.
    let mut counts: BTreeMap<usize, BTreeMap<[u8; 3], usize>> = BTreeMap::new();
    for (mesh, t) in model.meshes.iter().zip(tints) {
        for q in t.iter().flatten().flatten() {
            *counts.entry(mesh.material).or_default().entry(*q).or_default() += 1;
        }
    }
    // The material each colour of a material is drawn in.
    let mut drawn_in: HashMap<(usize, [u8; 3]), usize> = HashMap::new();
    for (material, colours) in counts {
        let mut ranked: Vec<([u8; 3], usize)> = colours.into_iter().collect();
        ranked.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        let mut kept = vec![([TINT_STEPS as u8; 3], material)];
        for (rank, &(q, _)) in ranked.iter().enumerate() {
            let at = if rank < MAX_VERTEX_TINTS {
                let base = &model.materials[material];
                let (f, c) = (base.base_color_factor, q.map(|s| f32::from(s) / TINT_STEPS));
                let copy = Material {
                    base_color_factor: [f[0] * c[0], f[1] * c[1], f[2] * c[2], f[3]],
                    ..base.clone()
                };
                model.materials.push(copy);
                kept.push((q, model.materials.len() - 1));
                model.materials.len() - 1
            } else {
                let apart = |p: [u8; 3]| (0..3).map(|k| (i32::from(p[k]) - i32::from(q[k])).pow(2)).sum::<i32>();
                kept.iter().min_by_key(|(p, _)| apart(*p)).map_or(material, |&(_, at)| at)
            };
            drawn_in.insert((material, q), at);
        }
    }
    let mut moved = 0;
    let meshes = std::mem::take(&mut model.meshes);
    for (mesh, t) in meshes.into_iter().zip(tints.iter().chain(std::iter::repeat(&None))) {
        let Some(t) = t else {
            model.meshes.push(mesh);
            continue;
        };
        let on: Vec<usize> = t
            .iter()
            .map(|q| q.and_then(|q| drawn_in.get(&(mesh.material, q)).copied()).unwrap_or(mesh.material))
            .collect();
        moved += on.iter().filter(|&&m| m != mesh.material).count();
        let mut materials = on.clone();
        materials.sort_unstable();
        materials.dedup();
        if let [only] = materials[..] {
            model.meshes.push(Mesh { material: only, ..mesh });
            continue;
        }
        for m in materials {
            let picked: Vec<bool> = on.iter().map(|&x| x == m).collect();
            model.meshes.push(Mesh {
                material: m,
                ..sub_mesh(&mesh, &picked, true)
            });
        }
    }
    moved
}

/// Load a GLB from memory, flattening its node hierarchy into world space.
/// No part moves: see [`load_glb_playing`].
pub fn load_glb(bytes: &[u8]) -> Result<Model, ModelError> {
    load_glb_playing(bytes, &[])
}

/// Load a GLB as [`load_glb`] does, and record the rigid parts that the
/// animations named `clips` (the model's self-playing ones, see
/// `bgl::modellib::autoplay_names`) move in a loop, in [`Model::parts`],
/// with each mesh and light on or below one naming it.
///
/// The whole model moves or none of it: when any part's motion cannot be
/// written (a changing scale, more than one axis, a step of 170 degrees or
/// more, a table longer than [`anim::MAX_KEYS`] after thinning, a parent
/// that is not a turn times one uniform scale, parts looping over different
/// lengths), the model comes out exactly as `load_glb` gives it, with one
/// warning more that says why.
pub fn load_glb_playing(bytes: &[u8], clips: &[String]) -> Result<Model, ModelError> {
    load_glb_clocked(bytes, clips, None)
}

/// [`load_glb_playing`], and also the parts the model's behaviour code
/// drives on the sim clock (`clock`, see `bgl::behavior::clock_drives`): a
/// clip named by a drive moves its nodes through the frames the drive gives,
/// and a node named by a hide drive becomes a part of its own whose
/// [`MovingPart::hidden`] holds the seconds it is hidden. Meshes at or below
/// ride on it; a light rides on the nearest part above that is not a hide
/// by emissive code (that code touches materials, not lights).
///
/// The drives are written whole or not at all, and never cost the
/// self-playing parts: when a drive cannot be written (a changing scale or
/// stepped keys, a node that moves under a clocked glow, a node a clip and
/// a drive both move the same way, more than one axis or too many keys),
/// the model is loaded again without them, with the warning
/// "behaviour clock not written: ...". A drive that names a clip or a node
/// the file lacks is skipped.
pub fn load_glb_clocked(bytes: &[u8], clips: &[String], clock: Option<&ClockDrives>) -> Result<Model, ModelError> {
    load_with(bytes, clips, None, clock)
}

/// Load a GLB as [`load_glb`] does, turned and shifted by `rig` first, with
/// [`Model::parts`] the rig's parts in its order, each driven by its
/// dataref: a mesh or light rides on the innermost part of the nearest node
/// at or above it that carries one. A skinned mesh whose skin has the mark
/// `skin_frame` reads lies rigid in its skeleton's frame, on the part
/// `skin_part` picks by its weights ("N skinned mesh(es) placed ..."); any
/// other is left out ("N skinned mesh(es) left out: ..."). A rig with a node the model
/// lacks or never reaches gives no parts and the warning
/// "jetway rig not written: ...".
pub fn load_glb_rigged(bytes: &[u8], rig: &Rig) -> Result<Model, ModelError> {
    load_with(bytes, &[], Some(rig), None)
}

/// [`load_glb_clocked`] with the clips `clips` and the drives `clock`, or
/// [`load_glb_rigged`] with `rig`.
fn load_with(bytes: &[u8], clips: &[String], rig: Option<&Rig>, clock: Option<&ClockDrives>) -> Result<Model, ModelError> {
    let (model, clock_unfit) = load_inner(bytes, clips, rig, clock)?;
    let Some(why) = clock_unfit else {
        return Ok(model);
    };
    let (mut model, _) = load_inner(bytes, clips, rig, None)?;
    model.warnings.push(format!("behaviour clock not written: {why}"));
    Ok(model)
}

/// One load; with the reason the clock's drives cannot be written when they
/// cannot (the model is then to be discarded and loaded again without them).
fn load_inner(
    bytes: &[u8],
    clips: &[String],
    rig: Option<&Rig>,
    clock: Option<&ClockDrives>,
) -> Result<(Model, Option<String>), ModelError> {
    let (json_chunk, bin) = glb_chunks(bytes)?;
    let end = json_chunk
        .iter()
        .rposition(|&c| c != 0 && c != b' ')
        .map_or(0, |p| p + 1);
    let json: Value = serde_json::from_slice(&json_chunk[..end]).map_err(|e| ModelError::Json(e.to_string()))?;

    let mut model = Model::default();
    let mut invisible = Vec::new();
    for m in json["materials"].as_array().map(Vec::as_slice).unwrap_or(&[]) {
        let (mat, hidden) = material(&json, m);
        model.materials.push(mat);
        invisible.push(hidden);
    }
    // Primitives without a material get a default one at the end.
    let default_material = model.materials.len();
    model.materials.push(Material {
        name: "default".into(),
        ..Default::default()
    });
    invisible.push(false);

    let scene = json["scene"].as_u64().unwrap_or(0) as usize;
    let roots: Vec<usize> = match json["scenes"][scene]["nodes"].as_array() {
        Some(nodes) => nodes.iter().filter_map(|n| n.as_u64().map(|v| v as usize)).collect(),
        None => (0..json["nodes"].as_array().map_or(0, Vec::len)).collect(),
    };

    let optimized = !json["asset"]["extensions"]["ASOBO_asset_optimized"].is_null();
    // The keys of the self-playing animations, and why the model cannot move
    // when it cannot.
    let (mut motion, mut unfit) = match clips {
        [] => (HashMap::new(), None),
        _ => match playing_keys(&json, bin, clips) {
            Ok(keys) => (keys, None),
            Err(why) => (HashMap::new(), Some(why)),
        },
    };
    // The sim-clock drives: their clips' keys join `motion`, and their hide
    // drives are filed by node. A model whose self-playing parts cannot be
    // written is cleared whole below, so its drives are not read.
    let clock = clock.filter(|_| unfit.is_none() && rig.is_none());
    let mut clock_unfit: Option<String> = None;
    let mut drive_nodes: HashSet<usize> = HashSet::new();
    let mut hides_by_node: HashMap<usize, Vec<&HideDrive>> = HashMap::new();
    let mut glow: HashSet<usize> = HashSet::new();
    if let Some(c) = clock {
        match drive_keys(&json, bin, &c.anims, c.period_s) {
            Ok(drive) => {
                let clash = drive.iter().any(|(n, d)| {
                    motion.get(n).is_some_and(|m| {
                        (m.rotation.is_some() && d.rotation.is_some()) || (m.translation.is_some() && d.translation.is_some())
                    })
                });
                if clash {
                    clock_unfit = Some("two animations move one part the same way".into());
                } else {
                    for (n, d) in drive {
                        drive_nodes.insert(n);
                        let m = motion.entry(n).or_default();
                        m.rotation = m.rotation.take().or(d.rotation);
                        m.translation = m.translation.take().or(d.translation);
                    }
                }
            }
            Err(why) => clock_unfit = Some(why),
        }
        for h in &c.hides {
            for (i, n) in json["nodes"].as_array().map(Vec::as_slice).unwrap_or(&[]).iter().enumerate() {
                if n["name"].as_str() == Some(h.node.as_str()) {
                    hides_by_node.entry(i).or_default().push(h);
                }
            }
        }
    }
    let period_s = clock.map_or(0.0, |c| c.period_s);
    // A rig's parts by node and the part of each skin, or why the rig cannot
    // be written; and its parts, as the walk meets their nodes.
    let rigged: Option<Result<RigNodes, String>> = rig.map(|r| rig_nodes(&json, r));
    let mut rig_parts: Vec<Option<MovingPart>> = vec![None; rig.map_or(0, |r| r.parts.len())];
    // A rigged model's skinned meshes lie in their skeleton's frame (see
    // `skin_frame`): every node's world matrix and parent, the rig's root,
    // and the innermost rig part at or above each node.
    let skinning = rig.map(|r| {
        let root = rig_root(r);
        let worlds = node_worlds(&json, &roots, &root, optimized);
        let parents = node_parents(&json);
        let on = match &rigged {
            Some(Ok(found)) => Some(&found.on),
            _ => None,
        };
        let node_part: Vec<Option<usize>> = (0..worlds.len())
            .map(|i| {
                let (mut at, mut steps) = (Some(i), 0);
                while let Some(n) = at.filter(|_| steps <= 64) {
                    if let Some(k) = on.and_then(|on| on.get(&n)).and_then(|ks| ks.last()) {
                        return Some(*k);
                    }
                    at = parents.get(&n).copied();
                    steps += 1;
                }
                None
            })
            .collect();
        (root, worlds, parents, node_part)
    });
    // Each entry carries whether its ancestors mirror geometry in a way their
    // matrices no longer show (see `node_matrix`), and the innermost moving
    // part above the node, and the part its lights ride on: the same unless
    // a part above only hides by emissive code (which dims materials, not
    // lights).
    type Entry = (usize, M4, bool, usize, Option<usize>, Option<usize>);
    let mut stack: Vec<Entry> =
        roots.into_iter().rev().map(|n| (n, rig.map_or(IDENTITY, rig_root), false, 0, None, None)).collect();
    let mut hidden_meshes = 0usize;
    let mut skinned_out = 0usize;
    let mut skinned_placed = 0usize;
    // Each mesh's triangles' vertex colours (see `triangle_tints`).
    let mut tints: Vec<Option<Vec<Tint>>> = Vec::new();
    while let Some((idx, parent, parent_mirrored, depth, above, lit_above)) = stack.pop() {
        if depth > 64 {
            model
                .warnings
                .push("node hierarchy deeper than 64 levels; truncated".into());
            continue;
        }
        let node = &json["nodes"][idx];
        if node.is_null() {
            continue;
        }
        // A node a visibility drive never shows loses its meshes, lights and
        // everything below.
        let hides = hides_by_node.get(&idx).map(Vec::as_slice).unwrap_or(&[]);
        if hides.iter().any(|h| h.kind == HideKind::Visibility && h.hidden == [(0.0, period_s)]) {
            continue;
        }
        let (local, mirrored) = node_matrix(node, optimized);
        let world = mul(&parent, &local);
        let mirrored = parent_mirrored != mirrored;
        let mut part = above;
        let mut lit = lit_above;
        if let (Some(keys), None) = (motion.get(&idx), &unfit) {
            if clock_unfit.is_none() && under_glow(&model.parts, above, &glow) {
                clock_unfit = Some("a part moves under a clocked glow".into());
            } else {
                match moving_part(node, &parent, keys, above) {
                    Ok(Some(p)) => {
                        model.parts.push(p);
                        part = Some(model.parts.len() - 1);
                        lit = part;
                    }
                    Ok(None) => {}
                    Err(why) if drive_nodes.contains(&idx) => clock_unfit = Some(why),
                    Err(why) => unfit = Some(why),
                }
            }
        }
        if clock_unfit.is_none() {
            for h in hides {
                model.parts.push(MovingPart {
                    parent: part,
                    pivot: transform_point(&world, [0.0; 3]),
                    axis: [0.0, 1.0, 0.0],
                    turn: Vec::new(),
                    slide: Vec::new(),
                    loop_s: period_s,
                    dataref: None,
                    hidden: h.hidden.clone(),
                });
                part = Some(model.parts.len() - 1);
                match h.kind {
                    HideKind::Emissive => {
                        glow.extend(part);
                    }
                    HideKind::Visibility => lit = part,
                }
            }
        }
        if let (Some(r), Some(Ok(nodes))) = (rig, &rigged) {
            let pivot = transform_point(&world, [0.0; 3]);
            for &k in nodes.on.get(&idx).map(Vec::as_slice).unwrap_or(&[]) {
                rig_parts[k] = Some(rig_part(&r.parts[k], pivot));
                part = Some(k);
                lit = part;
            }
        }
        if let Some(children) = node["children"].as_array() {
            for c in children.iter().rev().filter_map(Value::as_u64) {
                stack.push((c as usize, world, mirrored, depth + 1, part, lit));
            }
        }
        // Macro lights share every field read here with street lights except
        // `flare_only` and `flare_enabled`; their +Z beams point down on
        // SAWC's lamp posts. Advanced lights (Heathrow's Pier 5 masts, Doha's
        // hangars) are read the same way, their cone from `outer_cone_angle`
        // when they give no `cone_angle`; their `inner_cone_angle`,
        // `shape_type`, `source_radius` and `channel_*` have no X-Plane
        // counterpart and are ignored.
        let ext = &node["extensions"];
        // Street and advanced lights (MSFS 2024) give their intensity in
        // candela; a macro light (MSFS 2020) in no unit (see `flood`).
        let light = [("ASOBO_street_light", true), ("ASOBO_macro_light", false), ("ASOBO_advanced_light", true)]
            .into_iter()
            .find_map(|(key, candela)| ext[key].as_object().map(|sl| (sl, candela)));
        if let Some((sl, candela)) = light {
            let num = |k: &str, d: f64| sl.get(k).and_then(Value::as_f64).unwrap_or(d);
            let pos = transform_point(&world, [0.0, 0.0, 0.0]);
            let tip = transform_point(&world, [0.0, 0.0, 1.0]);
            let mut dir = [tip[0] - pos[0], tip[1] - pos[1], tip[2] - pos[2]];
            let len = (dir[0] * dir[0] + dir[1] * dir[1] + dir[2] * dir[2]).sqrt();
            if len > 1e-6 {
                for c in &mut dir {
                    *c /= len;
                }
            }
            let color = sl
                .get("color")
                .and_then(Value::as_array)
                .map(|c| {
                    let g = |i: usize| c.get(i).and_then(Value::as_f64).unwrap_or(1.0) as f32;
                    [g(0), g(1), g(2)]
                })
                .unwrap_or([1.0; 3]);
            // A component above 1 (an older exporter did not clamp: Banana
            // Island's Marriott crown lights are (0.073, 40.46, 0)) scales
            // the colour down by its largest, so the hue stays and the
            // brightness is the candela given.
            let peak = color.iter().copied().fold(0.0f32, f32::max);
            let color = if peak > 1.0 { color.map(|c| c / peak) } else { color };
            let flare_only = sl.get("flare_only").and_then(Value::as_bool).unwrap_or(false);
            let cone_deg = num("cone_angle", num("outer_cone_angle", 120.0)) as f32;
            let rpm = num("rotation_speed", 0.0) as f32;
            model.lights.push(LightPoint {
                pos,
                dir,
                color,
                intensity: num("intensity", 1000.0) as f32,
                cone_deg,
                spill: !flare_only,
                flashing: num("flash_frequency", 0.0) > 0.0,
                blink: blink(
                    num("flash_frequency", 0.0) as f32,
                    num("flash_duration", 0.0) as f32,
                    num("flash_phase", 0.0) as f32,
                ),
                turn: (turn_period_s(rpm).is_some() && cone_deg < 360.0).then(|| Turn {
                    rpm,
                    phase_s: Some(num("rotation_phase", 0.0) as f32)
                        .filter(|p| p.is_finite())
                        .unwrap_or(0.0),
                }),
                flare: if flare_only {
                    Some(true)
                } else {
                    sl.get("flare_enabled").and_then(Value::as_bool)
                },
                candela,
                part: lit,
            });
        }
        let Some(mesh_idx) = node["mesh"].as_u64() else {
            continue;
        };
        // A rigged model's skinned mesh, placed by its node, floats beyond
        // its part (Heathrow's jetway hood, door, wire and pins, measured
        // 2026-10-03). With the mark of iniBuilds' export it lies, rigid at
        // its stored pose, in its skeleton's frame, on the part holding most
        // of its weight; without it, it is left out.
        let mut place = world;
        let mut skin_joints: Option<Vec<usize>> = None;
        if let (Some((root, worlds, parents, _)), Some(skin)) = (&skinning, node["skin"].as_u64()) {
            match skin_frame(&json, bin, skin as usize, idx, worlds, parents, root) {
                Some(frame) => {
                    place = frame;
                    let joints = json["skins"][skin as usize]["joints"].as_array();
                    skin_joints = Some(joints.into_iter().flatten().filter_map(Value::as_u64).map(|j| j as usize).collect());
                    skinned_placed += 1;
                }
                None => {
                    skinned_out += 1;
                    continue;
                }
            }
        }
        let mesh = &json["meshes"][mesh_idx as usize];
        let (nm, det) = normal_matrix(&place);
        let mesh_name = mesh["name"].as_str().or(node["name"].as_str()).unwrap_or_default();
        for prim in mesh["primitives"].as_array().map(Vec::as_slice).unwrap_or(&[]) {
            if prim["mode"].as_u64().unwrap_or(4) != 4 {
                model
                    .warnings
                    .push(format!("{mesh_name}: non-triangle primitive skipped"));
                continue;
            }
            let material = prim["material"]
                .as_u64()
                .map(|m| m as usize)
                .filter(|&m| m < default_material);
            let material = material.unwrap_or(default_material);
            if invisible[material] {
                hidden_meshes += 1;
                continue;
            }
            let attrs = &prim["attributes"];
            let Some(pos_idx) = attrs["POSITION"].as_u64() else {
                model
                    .warnings
                    .push(format!("{mesh_name}: primitive without positions skipped"));
                continue;
            };
            let positions: Vec<[f32; 3]> = match accessor(&json, bin, pos_idx as usize) {
                Ok(a) => read_rows(&a, Semantic::Position),
                Err(e) => {
                    model.warnings.push(format!("{mesh_name}: {e}"));
                    continue;
                }
            };
            let normals: Option<Vec<[f32; 3]>> = attrs["NORMAL"]
                .as_u64()
                .and_then(|i| accessor(&json, bin, i as usize).ok())
                .map(|a| read_rows(&a, Semantic::Normal));
            // Base-colour UVs are selected by TextureInfo.texCoord, with
            // KHR_texture_transform.texCoord taking precedence. The old reader
            // unconditionally consumed TEXCOORD_0, silently rotating or
            // sampling the wrong atlas chart when another set was selected.
            let base_colour_texture_info = json["materials"]
                .get(material)
                .map(|m| &m["pbrMetallicRoughness"]["baseColorTexture"])
                .filter(|t| !t.is_null());
            let requested_uv_set = base_colour_texture_info
                .map(texture_info_tex_coord)
                .unwrap_or(0);
            let requested_uv_attribute = format!("TEXCOORD_{requested_uv_set}");
            let uv_accessor = attrs
                .get(requested_uv_attribute.as_str())
                .and_then(Value::as_u64)
                .or_else(|| {
                    if requested_uv_set != 0 {
                        model.warnings.push(format!(
                            "{mesh_name}: base-colour texture selects {requested_uv_attribute}, but the primitive has no such UV set; falling back to TEXCOORD_0"
                        ));
                        attrs["TEXCOORD_0"].as_u64()
                    } else {
                        None
                    }
                });
            let uvs: Option<Vec<[f32; 2]>> = uv_accessor
                .and_then(|i| accessor(&json, bin, i as usize).ok())
                .map(|a| read_rows(&a, Semantic::TexCoord));
            let mut indices: Vec<u32> = match prim["indices"].as_u64() {
                Some(i) => match accessor(&json, bin, i as usize) {
                    Ok(a) => read_indices(&a),
                    Err(e) => {
                        model.warnings.push(format!("{mesh_name}: {e}"));
                        continue;
                    }
                },
                None => (0..positions.len() as u32).collect(),
            };
            // MSFS packs many primitives into one vertex pool and one index
            // list; each primitive's share is given only in
            // extras.ASOBO_primitive. Without it every primitive would read the
            // whole list and join vertices of unrelated parts.
            if let Some(ap) = prim["extras"]["ASOBO_primitive"].as_object() {
                let start = ap.get("StartIndex").and_then(Value::as_u64).unwrap_or(0) as usize;
                let base = ap.get("BaseVertexIndex").and_then(Value::as_u64).unwrap_or(0) as u32;
                let end = match ap.get("PrimitiveCount").and_then(Value::as_u64) {
                    Some(n) => start.saturating_add(n as usize * 3),
                    None => indices.len(),
                };
                if start > end || end > indices.len() {
                    model
                        .warnings
                        .push(format!("{mesh_name}: primitive range outside its index list; skipped"));
                    continue;
                }
                indices = indices[start..end].iter().map(|&i| i.saturating_add(base)).collect();
            }
            indices.truncate(indices.len() / 3 * 3);
            if indices.iter().any(|&i| i as usize >= positions.len()) {
                model
                    .warnings
                    .push(format!("{mesh_name}: index out of range; primitive skipped"));
                continue;
            }
            // Keep only the vertices this primitive uses, renumbered in order
            // of first use.
            let mut remap = vec![u32::MAX; positions.len()];
            let mut used: Vec<usize> = Vec::new();
            for i in indices.iter_mut() {
                let old = *i as usize;
                if remap[old] == u32::MAX {
                    remap[old] = used.len() as u32;
                    used.push(old);
                }
                *i = remap[old];
            }
            // A mirroring transform flips which side faces front, whether the
            // matrix or the baked vertices carry the mirror.
            if (det < 0.0) != mirrored {
                for t in indices.chunks_exact_mut(3) {
                    t.swap(1, 2);
                }
            }
            let mat = &model.materials[material];
            let (tile, rotation, shift) = (mat.uv_tiling, mat.uv_rotation, mat.uv_offset);
            let mut vertices: Vec<Vertex> = used
                .iter()
                .map(|&i| (i, &positions[i]))
                .map(|(i, p)| Vertex {
                    pos: transform_point(&place, *p),
                    normal: normals
                        .as_ref()
                        .and_then(|n| n.get(i))
                        .map(|n| transform_normal(&nm, *n))
                        .unwrap_or([0.0, 1.0, 0.0]),
                    uv: uvs
                        .as_ref()
                        .and_then(|u| u.get(i))
                        .map(|u| {
                            let per_texture = base_colour_texture_info
                                .map(|info| transform_texture_info_uv(*u, info))
                                .unwrap_or(*u);
                            transform_material_uv(per_texture, tile, rotation, shift)
                        })
                        .unwrap_or([0.0, 0.0]),
                })
                .collect();
            if normals.is_none() {
                generate_normals(&mut vertices, &indices);
            }
            // A placed skin rides on the part holding most of its weight;
            // one whose weights cannot be read, on its node's.
            let part = match (&skin_joints, &skinning, rig) {
                (Some(joints), Some((_, _, _, node_part)), Some(r)) => {
                    skin_weights(&json, bin, attrs, joints, &used, node_part, part).map_or(part, |w| skin_part(&w, r))
                }
                _ => part,
            };
            // Only textureless materials use COLOR_0 as a source of solid
            // material variants. Textured materials retain their original
            // image and RGB exactly; no baseColorFactor/COLOR_0 pixel tint or
            // separate tinted texture copy is generated for them.
            let triangle_tint = if model.materials[material].base_color.is_none() {
                attrs["COLOR_0"]
                    .as_u64()
                    .and_then(|i| accessor(&json, bin, i as usize).ok())
                    .map(|a| read_colours(&a, &used))
                    .as_deref()
                    .and_then(|colours| triangle_tints(&indices, colours))
            } else {
                None
            };
            tints.push(triangle_tint);
            model.meshes.push(Mesh {
                name: mesh_name.to_string(),
                material,
                vertices,
                indices,
                part,
            });
        }
    }
    if hidden_meshes > 0 {
        model
            .warnings
            .push(format!("{hidden_meshes} invisible primitive(s) skipped"));
    }
    if skinned_out > 0 {
        model
            .warnings
            .push(format!("{skinned_out} skinned mesh(es) left out: their place cannot be read"));
    }
    if skinned_placed > 0 {
        model
            .warnings
            .push(format!("{skinned_placed} skinned mesh(es) placed in their skeleton's frame, rigid at rest"));
    }
    // A rig is written whole or not at all.
    let mut rig_unfit = None;
    if let Some(found) = rigged {
        let parts = found.and_then(|_| {
            rig_parts
                .into_iter()
                .collect::<Option<Vec<_>>>()
                .ok_or_else(|| "a part's node is not in the model's scene".to_string())
        });
        match parts {
            Ok(parts) => model.parts = parts,
            Err(why) => rig_unfit = Some(why),
        }
    }
    // MSFS plays its animations together: parts on other loops would drift
    // apart.
    if let Some(first) = model.parts.first().map(|p| p.loop_s) {
        if unfit.is_none() && model.parts.iter().any(|p| (p.loop_s - first).abs() > 1e-3) {
            unfit = Some("its parts loop over different lengths".into());
        }
    }
    if unfit.is_some() || rig_unfit.is_some() {
        model.parts.clear();
        for m in &mut model.meshes {
            m.part = None;
        }
        for l in &mut model.lights {
            l.part = None;
        }
    }
    let tinted = split_by_vertex_colour(&mut model, &tints);
    if tinted > 0 {
        model.warnings.push(format!(
            "{tinted} triangle(s) of untextured flat vertex colour moved to solid material variants"
        ));
    }
    let covered = drop_covered_coplanar_triangles(&mut model);
    if covered > 0 {
        model.warnings.push(format!(
            "{covered} blended triangle(s) under another of their material in the same plane dropped"
        ));
    }
    let copies = drop_validator_default_copies(&mut model);
    if copies > 0 {
        model.warnings.push(format!(
            "{copies} triangle(s) of the glTF validator's default material lying on textured faces or glass dropped"
        ));
    }
    let culled = cull_back_to_back_double_sided_triangles(&mut model);
    if culled > 0 {
        model.warnings.push(format!(
            "{culled} two-sided triangle(s) back to back with other faces in their plane drawn one-sided"
        ));
    }
    let (lifted, capped) = lift_covered_stickers(&mut model);
    if lifted > 0 {
        model.warnings.push(format!(
            "{lifted} triangle(s) lying on solid faces of another look in their plane lifted off them, 2 mm a level up to {MAX_LIFT_LEVELS} levels, {capped} capped"
        ));
    }
    if let Some(why) = unfit {
        model.warnings.push(format!("self-playing animation not written: {why}"));
    }
    if let Some(why) = rig_unfit {
        model.warnings.push(format!("jetway rig not written: {why}"));
    }
    Ok((model, clock_unfit))
}

/// Whether `at`, or a part above it, only hides by emissive code.
fn under_glow(parts: &[MovingPart], mut at: Option<usize>, glow: &HashSet<usize>) -> bool {
    let mut steps = 0;
    while let Some(k) = at.filter(|_| steps <= 64) {
        if glow.contains(&k) {
            return true;
        }
        at = parts.get(k).and_then(|p| p.parent);
        steps += 1;
    }
    false
}

/// Triangles within this distance of another's plane lie in it.
const COPLANAR_GAP: f64 = 1e-3;
/// And their faces turn from each other by at most about 0.06 degrees
/// (1 - cos of 1e-3 radians).
const COPLANAR_COS: f64 = 1.0 - 5e-7;
/// How far faces joined in one patch (see [`patches`]) may turn from each
/// other, about 0.8 degrees: f32 rounding turns the halves of thin quads far
/// from a model's origin further apart than `COPLANAR_COS` allows.
const PATCH_COS: f64 = 1.0 - 1e-4;
/// Triangles are filed by their unit normal in cells this wide per
/// component, each under every cell within `NORMAL_SLACK` of its normal,
/// which holds every normal `COPLANAR_COS` allows.
const NORMAL_CELL: f64 = 0.01;
const NORMAL_SLACK: f64 = 1e-3;
/// The sine of the most a triangle filed under a normal cell turns from
/// the cell's axis (see [`cell_axes`]): half a cell's diagonal and
/// `NORMAL_SLACK`, about 0.0104, with room to spare.
const CELL_TILT: f64 = 0.02;
/// How far a triangle's corners and edge midpoints are pulled toward its
/// centroid before they are tested, so that the edges it shares with the
/// triangles over it do not count against it.
const COVER_INSET: f64 = 1e-3;
/// How far outside a triangle a point may lie and still count as over it:
/// f32 rounding of coordinates 1 km from the model's origin.
const COVER_SLACK: f64 = 5e-5;
/// How far outside the faces back to back with a two-sided triangle a
/// point of it may lie and still count as backed: the faces of OBBI's
/// portal frames and their twins run 8 mm and 3.8 cm apart along one edge,
/// as modelled. Seen from the twin's side, at most a strip this wide is
/// then left undrawn; any wider and the face stays two-sided.
const TWIN_SLACK: f64 = 5e-2;
/// Texture coordinates this close show the same texels (a 256th of the
/// texture, beyond the rounding of Asobo's half-float UVs near 1).
const SAME_TEXEL: f64 = 1.0 / 256.0;
/// Triangles spanning more grid cells than this cover nothing (they are
/// still dropped when others cover them): a glass roof hundreds of times
/// the model's usual triangle would fill the grid for little gain.
const MAX_COVER_CELLS: usize = 1 << 16;
/// How far [`lift_covered_stickers`] lifts a face off the ones it lies on, a
/// level: twice `COPLANAR_GAP`, and still 2 mm once positions are written to
/// 0.1 mm.
const LIFT: f64 = 2e-3;
/// The most levels [`lift_covered_stickers`] lifts a face, 8 mm: a face that
/// would go higher stays at this level.
const MAX_LIFT_LEVELS: u32 = 4;
/// How many of a triangle's seven sample points must be covered for
/// [`lift_covered_stickers`] to lift it.
const STICKER_SAMPLES: usize = 5;
/// How far off the faces a triangle partly lies on its other sample points
/// may lie and still count as covered: a sticker may overhang its base by a
/// few mm (8 mm on Riyadh's HSBC logo), while `TWIN_SLACK`'s 5 cm would count
/// small trim that only reaches onto a face as lying on it.
const STICKER_SLACK: f64 = 1.5e-2;
/// About how many spans [`lift_covered_stickers`] searches at once, which
/// bounds the memory its search takes on models of millions of triangles.
const STICKER_BATCH: usize = 1 << 18;

type V3 = [f64; 3];

fn v_sub(a: V3, b: V3) -> V3 {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn v_dot(a: V3, b: V3) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn v_cross(a: V3, b: V3) -> V3 {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}

fn v_unit(a: V3) -> Option<V3> {
    let len = v_dot(a, a).sqrt();
    (len > 1e-12 && len.is_finite()).then(|| a.map(|x| x / len))
}

/// A triangle, as the searches for ones drawn twice see it.
struct Facet {
    mesh: usize,
    /// Its place among its mesh's triangles.
    tri: usize,
    material: usize,
    corners: [V3; 3],
    uv: [[f64; 2]; 3],
    /// The side its corners run counter-clockwise from, its back: X-Plane
    /// draws the clockwise side. Triangles wound alike face alike by it.
    normal: V3,
    /// `normal · p` for every point p of its plane.
    offset: f64,
    /// Each edge's unit normal in the plane, pointing inside, with its
    /// offset: a point lies over the triangle when `m · p - h` is at least 0
    /// for every edge (m, h). Edges run a-b, b-c, c-a.
    edges: [(V3, f64); 3],
    /// How far the corner facing each edge lies from it (c, a, b).
    heights: [f64; 3],
}

impl Facet {
    /// None for degenerate or non-finite triangles, which cover nothing.
    fn new(mesh: usize, tri: usize, material: usize, corners: [V3; 3], uv: [[f64; 2]; 3]) -> Option<Facet> {
        let [a, b, c] = corners;
        if !corners.iter().flatten().chain(uv.iter().flatten()).all(|x| x.is_finite()) {
            return None;
        }
        let normal = v_unit(v_cross(v_sub(b, a), v_sub(c, a)))?;
        let edge = |p: V3, q: V3| v_unit(v_cross(normal, v_sub(q, p))).map(|m| (m, v_dot(m, p)));
        let edges = [edge(a, b)?, edge(b, c)?, edge(c, a)?];
        let height = |k: usize, p: V3| v_dot(edges[k].0, p) - edges[k].1;
        let heights = [height(0, c), height(1, a), height(2, b)];
        if heights.iter().any(|&h| h <= 1e-9) {
            return None;
        }
        Some(Facet {
            mesh,
            tri,
            material,
            corners,
            uv,
            normal,
            offset: v_dot(normal, a),
            edges,
            heights,
        })
    }

    fn longest_edge(&self) -> f64 {
        let [a, b, c] = self.corners;
        [v_sub(b, a), v_sub(c, b), v_sub(a, c)]
            .map(|e| v_dot(e, e).sqrt())
            .into_iter()
            .fold(0.0, f64::max)
    }

    /// How far `p` lies inside edge `k`, in the plane.
    fn inside(&self, k: usize, p: V3) -> f64 {
        let (m, h) = self.edges[k];
        v_dot(m, p) - h
    }

    /// Whether `p` lies over this triangle, within `COPLANAR_GAP` of its plane.
    fn holds(&self, p: V3) -> bool {
        (v_dot(self.normal, p) - self.offset).abs() <= COPLANAR_GAP && (0..3).all(|k| self.inside(k, p) >= -COVER_SLACK)
    }

    /// The texture coordinates this triangle gives the point of its plane
    /// under `p`.
    fn uv_at(&self, p: V3) -> [f64; 2] {
        // Each corner weighs by how far p lies inside the edge facing it.
        let [wc, wa, wb] = [0, 1, 2].map(|k| self.inside(k, p) / self.heights[k]);
        let [a, b, c] = self.uv;
        [0, 1].map(|k| wa * a[k] + wb * b[k] + wc * c[k])
    }

    /// Whether `p` lies over this triangle or within `slack` of it (in its
    /// plane), within `COPLANAR_GAP` of its plane.
    fn holds_within(&self, p: V3, slack: f64) -> bool {
        if self.holds(p) {
            return true;
        }
        let off = v_dot(self.normal, p) - self.offset;
        if off.abs() > COPLANAR_GAP || (0..3).any(|k| self.inside(k, p) < -slack) {
            return false;
        }
        // Outside it, so nearest to one of its edges: near a sharp corner
        // that can be further off than how far it lies outside each edge.
        let p = [0, 1, 2].map(|k| p[k] - self.normal[k] * off);
        (0..3).any(|k| {
            let (a, b) = (self.corners[k], self.corners[(k + 1) % 3]);
            let (ab, ap) = (v_sub(b, a), v_sub(p, a));
            let t = (v_dot(ap, ab) / v_dot(ab, ab)).clamp(0.0, 1.0);
            let d = v_sub(ap, ab.map(|x| x * t));
            v_dot(d, d) <= slack * slack
        })
    }

    /// The points that must all lie over other triangles for this one to be
    /// covered, with this triangle's texture coordinates there: its centroid
    /// first (the likeliest to be bare), then its corners and edge
    /// midpoints pulled `COVER_INSET` toward the centroid (at most halfway,
    /// so they stay inside slivers).
    fn samples(&self) -> [(V3, [f64; 2]); 7] {
        // Position and texture coordinates move together.
        let [a, b, c] = [0, 1, 2].map(|k| {
            let (p, t) = (self.corners[k], self.uv[k]);
            [p[0], p[1], p[2], t[0], t[1]]
        });
        let g: [f64; 5] = std::array::from_fn(|k| (a[k] + b[k] + c[k]) / 3.0);
        let mid = |p: [f64; 5], q: [f64; 5]| -> [f64; 5] { std::array::from_fn(|k| (p[k] + q[k]) / 2.0) };
        let inset = |p: [f64; 5]| -> [f64; 5] {
            let len = (0..3).map(|k| (g[k] - p[k]).powi(2)).sum::<f64>().sqrt();
            let t = if len > 0.0 { (COVER_INSET / len).min(0.5) } else { 0.0 };
            std::array::from_fn(|k| p[k] + (g[k] - p[k]) * t)
        };
        [g, inset(a), inset(b), inset(c), inset(mid(a, b)), inset(mid(b, c)), inset(mid(c, a))]
            .map(|s| ([s[0], s[1], s[2]], [s[3], s[4]]))
    }
}

/// The normal cell a unit normal falls in.
fn normal_cell(n: V3) -> [i32; 3] {
    n.map(|x| (x / NORMAL_CELL).round() as i32)
}

/// Every normal cell within `NORMAL_SLACK` of a unit normal in each
/// component (usually just its own).
fn normal_cells_near(n: V3) -> Vec<[i32; 3]> {
    let cell = |x: f64| (x / NORMAL_CELL).round() as i32;
    let span = |x: f64| cell(x - NORMAL_SLACK)..=cell(x + NORMAL_SLACK);
    let mut out = Vec::new();
    for i in span(n[0]) {
        for j in span(n[1]) {
            for k in span(n[2]) {
                out.push([i, j, k]);
            }
        }
    }
    out
}

/// Axes for the triangles of a normal cell: two across the cell's normal
/// and the normal itself. The triangles are nearly flat in the first two,
/// so a grid on these axes files each one under few cells however it is
/// turned, and the third measures how far apart parallel planes lie.
fn cell_axes(cell: [i32; 3]) -> [V3; 3] {
    let n = v_unit(cell.map(f64::from)).unwrap_or([0.0, 0.0, 1.0]);
    let k = (0..3).min_by(|&i, &j| n[i].abs().total_cmp(&n[j].abs())).unwrap_or(0);
    let mut helper = [0.0; 3];
    helper[k] = 1.0;
    let u = v_unit(v_cross(n, helper)).unwrap_or([1.0, 0.0, 0.0]);
    [u, v_cross(n, u), n]
}

/// The grid cells (u, v, w) of `size` a triangle given in cell axes covers,
/// grown by `reach`: row by row in v, only as far along u as the triangle
/// reaches in that row, so a long diagonal strip (a painted line) takes
/// the cells along it and not its whole bounding box. None past `limit`.
fn footprint(q: [V3; 3], size: f64, reach: f64, limit: usize) -> Option<Vec<[i32; 3]>> {
    let lo = |k: usize| q.iter().map(|p| p[k]).fold(f64::MAX, f64::min) - reach;
    let hi = |k: usize| q.iter().map(|p| p[k]).fold(f64::MIN, f64::max) + reach;
    let cell = |x: f64| (x / size).floor() as i32;
    let (rows, layers) = (cell(lo(1))..=cell(hi(1)), cell(lo(2))..=cell(hi(2)));
    let mut out = Vec::new();
    for r in rows {
        // The triangle's extent along u within this row's slab of v.
        let (v0, v1) = (f64::from(r) * size - reach, f64::from(r + 1) * size + reach);
        let (mut u0, mut u1) = (f64::MAX, f64::MIN);
        for k in 0..3 {
            let (p, s) = (q[k], q[(k + 1) % 3]);
            if (v0..=v1).contains(&p[1]) {
                (u0, u1) = (u0.min(p[0]), u1.max(p[0]));
            }
            for line in [v0, v1] {
                if (p[1] - line) * (s[1] - line) < 0.0 {
                    let u = p[0] + (s[0] - p[0]) * (line - p[1]) / (s[1] - p[1]);
                    (u0, u1) = (u0.min(u), u1.max(u));
                }
            }
        }
        if u0 > u1 {
            continue;
        }
        for u in cell(u0 - reach)..=cell(u1 + reach) {
            for w in layers.clone() {
                out.push([u, r, w]);
            }
        }
        if out.len() > limit {
            return None;
        }
    }
    Some(out)
}

/// Drop blended triangles that other blended triangles of their material
/// already draw: lying in the same plane, facing the same way, and showing
/// the same texels. Returns how many were dropped.
///
/// Drzewiecki's UUEE Sheremetyevo models Terminal C's outer glass
/// (`TERMINALC_szkloOUT`) twice in one primitive: a full-height pane and,
/// exactly in its plane, one pane per floor. MSFS draws blended glass
/// without writing depth, so the doubled panes only look a little darker;
/// X-Plane z-fights them into flickering diagonal stripes. A triangle is
/// dropped when its centroid and its (slightly inset) corners and edge
/// midpoints all lie over triangles still kept, walking in index order: of
/// two identical triangles exactly one goes, and the full pane stays while
/// the floor panes it covers go.
///
/// Only the same facing counts: glass seen from both sides is often two
/// panes back to back (UUEE's inner and outer layers face opposite ways, 6
/// to 10 mm apart). On a textured material the covering triangle must show
/// the same texels there too: UUEE's ground layer lays tyre marks and
/// painted lines of one material over one another in one plane, each from
/// its own part of the texture. Opaque and masked surfaces are not dropped:
/// they write depth in MSFS too, and one lying on another that looks
/// different there is lifted off it instead (see [`lift_covered_stickers`]).
/// Covering is sampled, not exact, so a triangle whose cover has a hole
/// between those seven points would go too; authored glass does not come
/// that way.
fn drop_covered_coplanar_triangles(model: &mut Model) -> usize {
    let facets = facets_of(model, |m| m.alpha == AlphaMode::Blend);
    if facets.len() < 2 {
        return 0;
    }
    let textured: Vec<bool> = model.materials.iter().map(has_texture).collect();

    let grid = CoverGrid::new(&facets, COVER_SLACK, |f| f.material);
    let mut dropped = vec![false; facets.len()];
    for (i, f) in facets.iter().enumerate() {
        let cell = normal_cell(f.normal);
        let axes = cell_axes(cell);
        let same_texels = |c: &Facet, p: V3, uv: [f64; 2]| {
            !textured[f.material] || c.uv_at(p).iter().zip(uv).all(|(a, b)| (a - b).abs() <= SAME_TEXEL)
        };
        let covered = f.samples().iter().all(|&(p, uv)| {
            grid.near(f.material, cell, &axes, p).any(|j| {
                let c = &facets[j];
                let parallel = v_dot(c.normal, f.normal) >= COPLANAR_COS;
                j != i && !dropped[j] && parallel && c.holds(p) && same_texels(c, p, uv)
            })
        });
        dropped[i] = covered;
    }
    let gone: Vec<&Facet> = facets.iter().zip(&dropped).filter(|(_, &d)| d).map(|(f, _)| f).collect();
    split_off(model, &gone);
    gone.len()
}

/// Whether a material's texels differ from place to place: it has any
/// texture.
fn has_texture(m: &Material) -> bool {
    m.base_color.is_some() || m.emissive.is_some() || m.normal.is_some() || m.metal_rough.is_some()
}

/// The triangles of the model's meshes on the materials `wanted` accepts
/// (degenerate ones left out).
fn facets_of(model: &Model, wanted: impl Fn(&Material) -> bool + Sync) -> Vec<Facet> {
    model
        .meshes
        .par_iter()
        .enumerate()
        .filter(|(_, mesh)| model.materials.get(mesh.material).is_some_and(&wanted))
        .flat_map_iter(|(mi, mesh)| {
            mesh.indices.chunks_exact(3).enumerate().filter_map(move |(ti, t)| {
                let v = [0, 1, 2].map(|k| &mesh.vertices[t[k] as usize]);
                let (corners, uv) = (v.map(|v| v.pos.map(f64::from)), v.map(|v| v.uv.map(f64::from)));
                Facet::new(mi, ti, mesh.material, corners, uv)
            })
        })
        .collect()
}

/// Triangles filed under the grid cells they (slightly grown) cover, per
/// group and normal cell: the triangles over a point are then found where
/// it falls, with no pairwise search.
struct CoverGrid {
    /// Cells are as wide as the filed triangles' longest edges on average:
    /// on UUEE's ground layer (338,000 blended triangles, many of them long
    /// painted lines) that is 9.7 m, which files each triangle under 5 cells
    /// and finds covers twice as fast as 3.4 m cells (twice the mean square
    /// root of their areas), which file each under 13.
    size: f64,
    /// The facets filed, cell by cell, each cell's in index order.
    filed: Vec<u32>,
    /// Where each cell's facets lie in `filed`.
    cells: FxMap<GridCell, (u32, u32)>,
}

/// A grid cell: a group, a normal cell and a cell along its axes.
type GridCell = (usize, [i32; 3], [i32; 3]);

/// The hash rustc uses (FxHash): the grids' keys are a few small integers,
/// which it hashes several times faster than the standard hash, and they
/// need no guard against keys made to collide.
#[derive(Default)]
pub(crate) struct FxHasher(u64);

impl std::hash::Hasher for FxHasher {
    fn write(&mut self, bytes: &[u8]) {
        for chunk in bytes.chunks(8) {
            let mut word = [0u8; 8];
            word[..chunk.len()].copy_from_slice(chunk);
            self.write_u64(u64::from_le_bytes(word));
        }
    }

    fn write_u64(&mut self, word: u64) {
        self.0 = (self.0.rotate_left(5) ^ word).wrapping_mul(0x51_7c_c1_b7_27_22_0a_95);
    }

    fn write_usize(&mut self, word: usize) {
        self.write_u64(word as u64);
    }

    fn finish(&self) -> u64 {
        self.0
    }
}

pub(crate) type FxMap<K, V> = HashMap<K, V, std::hash::BuildHasherDefault<FxHasher>>;

impl CoverGrid {
    /// File `facets`, each under the group `group` gives it, grown to be
    /// found from points within `slack` of them.
    fn new(facets: &[Facet], slack: f64, group: impl Fn(&Facet) -> usize + Sync) -> CoverGrid {
        let typical = facets.iter().map(Facet::longest_edge).sum::<f64>() / facets.len().max(1) as f64;
        let size = typical.clamp(0.25, 64.0);
        let reach = COPLANAR_GAP + slack + 1e-6;
        // Listed in parallel and sorted, which fills the map far faster than
        // filing them one by one (OBBI's terminal files 287,000 triangles).
        let mut entries: Vec<(GridCell, u32)> = facets
            .par_iter()
            .enumerate()
            .flat_map_iter(|(i, f)| {
                let g = group(f);
                normal_cells_near(f.normal).into_iter().flat_map(move |cell| {
                    let axes = cell_axes(cell);
                    let q = f.corners.map(|p| axes.map(|a| v_dot(a, p)));
                    let at = footprint(q, size, reach, MAX_COVER_CELLS).unwrap_or_default();
                    at.into_iter().map(move |at| ((g, cell, at), i as u32))
                })
            })
            .collect();
        entries.par_sort_unstable();
        let mut cells = FxMap::default();
        let mut start = 0;
        while let Some(&(key, _)) = entries.get(start) {
            let end = start + entries[start..].partition_point(|e| e.0 == key);
            cells.insert(key, (start as u32, end as u32));
            start = end;
        }
        let filed = entries.into_iter().map(|(_, i)| i).collect();
        CoverGrid { size, filed, cells }
    }

    /// The facets of `group` filed where `p` falls in normal cell `cell`,
    /// whose axes are `axes` (see [`cell_axes`]): every one turned within
    /// `NORMAL_SLACK` of that cell's normals, and some more.
    fn near(&self, group: usize, cell: [i32; 3], axes: &[V3; 3], p: V3) -> impl Iterator<Item = usize> + '_ {
        let at = axes.map(|a| (v_dot(a, p) / self.size).floor() as i32);
        let (start, end) = self.cells.get(&(group, cell, at)).copied().unwrap_or((0, 0));
        self.filed[start as usize..end as usize].iter().map(|&j| j as usize)
    }
}

/// Split the triangles `facets` name off their meshes. Each mesh keeps the
/// others, and those split off from it are returned as a mesh of their own,
/// with the index of the mesh they came from.
fn split_off(model: &mut Model, facets: &[&Facet]) -> Vec<(usize, Mesh)> {
    let mut picked: BTreeMap<usize, Vec<bool>> = BTreeMap::new();
    for f in facets {
        let count = model.meshes[f.mesh].indices.len() / 3;
        picked.entry(f.mesh).or_insert_with(|| vec![false; count])[f.tri] = true;
    }
    picked
        .into_iter()
        .map(|(mi, pick)| {
            let mesh = &mut model.meshes[mi];
            let split = sub_mesh(mesh, &pick, true);
            *mesh = sub_mesh(mesh, &pick, false);
            (mi, split)
        })
        .collect()
}

/// The triangles of `mesh` whose entry in `picked` is `which`, with only the
/// vertices they use, renumbered in order of first use as when the
/// primitive was read.
fn sub_mesh(mesh: &Mesh, picked: &[bool], which: bool) -> Mesh {
    let mut remap = vec![u32::MAX; mesh.vertices.len()];
    let (mut vertices, mut indices) = (Vec::new(), Vec::new());
    for (tri, _) in mesh.indices.chunks_exact(3).zip(picked).filter(|(_, &p)| p == which) {
        for &i in tri {
            let slot = &mut remap[i as usize];
            if *slot == u32::MAX {
                *slot = vertices.len() as u32;
                vertices.push(mesh.vertices[i as usize]);
            }
            indices.push(*slot);
        }
    }
    Mesh {
        name: mesh.name.clone(),
        material: mesh.material,
        vertices,
        indices,
        part: mesh.part,
    }
}

/// Which way the triangles over a triangle must face to count, as
/// multiples of its normal.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Facing {
    /// Back to back with it.
    Opposite,
    /// Either way.
    Either,
}

impl Facing {
    fn turns(self) -> &'static [f64] {
        match self {
            Facing::Opposite => &[-1.0],
            Facing::Either => &[1.0, -1.0],
        }
    }

    /// Whether unit normals with this dot product face this way.
    fn holds(self, dot: f64) -> bool {
        match self {
            Facing::Opposite => dot <= -COPLANAR_COS,
            Facing::Either => dot.abs() >= COPLANAR_COS,
        }
    }
}

/// The planes some triangles lie in, as spans along the axis of each
/// normal cell (see [`cell_axes`]) they turn to, so that the far more
/// triangles lying in none of them are passed over at little cost: OBBI's
/// terminal has 7.2M triangles, and only some of them can lie on its
/// two-sided ones.
struct Planes(FxMap<[i32; 3], Spans>);

/// A normal cell's axis, and spans along it, in order and apart.
type Spans = (V3, Vec<(f64, f64)>);

impl Planes {
    /// The planes of `facets` as the triangles facing them `facing` way
    /// see them, grown by `reach`.
    fn new(facets: &[Facet], facing: Facing, reach: f64) -> Planes {
        let mut spans: Vec<([i32; 3], f64, f64)> = facets
            .par_iter()
            .flat_map_iter(|f| {
                let turned = facing.turns().iter().map(|&turn| f.normal.map(|x| x * turn));
                turned.flat_map(normal_cells_near).map(|cell| {
                    let axis = cell_axes(cell)[2];
                    let w = f.corners.map(|p| v_dot(axis, p));
                    (cell, w[0].min(w[1]).min(w[2]) - reach, w[0].max(w[1]).max(w[2]) + reach)
                })
            })
            .collect();
        spans.par_sort_unstable_by(|a, b| a.0.cmp(&b.0).then(a.1.total_cmp(&b.1)));
        // Merged, cell by cell, so that their ends are in order too.
        let mut cells: FxMap<[i32; 3], Spans> = FxMap::default();
        for (cell, lo, hi) in spans {
            let (_, merged) = cells.entry(cell).or_insert_with(|| (cell_axes(cell)[2], Vec::new()));
            match merged.last_mut() {
                Some(last) if lo <= last.1 => last.1 = last.1.max(hi),
                _ => merged.push((lo, hi)),
            }
        }
        Planes(cells)
    }

    /// Whether a triangle with these corners and unit normal may lie in one
    /// of the planes.
    fn meet(&self, corners: &[V3; 3], normal: V3) -> bool {
        let Some((axis, spans)) = self.0.get(&normal_cell(normal)) else {
            return false;
        };
        let w = corners.map(|p| v_dot(*axis, p));
        let (lo, hi) = (w[0].min(w[1]).min(w[2]), w[0].max(w[1]).max(w[2]));
        let first = spans.partition_point(|s| s.1 < lo);
        spans.get(first).is_some_and(|s| s.0 <= hi)
    }
}

/// Which of `tested` lie wholly on triangles of the model's meshes whose
/// material `covers` accepts, facing `facing` way in their plane: their
/// sample points (see [`Facet::samples`]) all lie over such triangles, or
/// within `slack` of them. No triangle covers itself.
fn covered_by(
    model: &Model,
    tested: &[Facet],
    facing: Facing,
    slack: f64,
    covers: impl Fn(&Material) -> bool + Sync,
) -> Vec<bool> {
    // A point `slack` off a triangle in its plane lies at most that much
    // times its tilt off the triangle along the cell's axis.
    let planes = Planes::new(tested, facing, COPLANAR_GAP + slack * CELL_TILT + 1e-6);
    let found: Vec<Facet> = model
        .meshes
        .par_iter()
        .enumerate()
        .filter(|(_, mesh)| model.materials.get(mesh.material).is_some_and(&covers))
        .flat_map_iter(|(mi, mesh)| {
            let planes = &planes;
            mesh.indices.chunks_exact(3).enumerate().filter_map(move |(ti, t)| {
                let v = [0, 1, 2].map(|k| &mesh.vertices[t[k] as usize]);
                let corners = v.map(|v| v.pos.map(f64::from));
                let normal = v_unit(v_cross(v_sub(corners[1], corners[0]), v_sub(corners[2], corners[0])))?;
                if !planes.meet(&corners, normal) {
                    return None;
                }
                Facet::new(mi, ti, mesh.material, corners, v.map(|v| v.uv.map(f64::from)))
            })
        })
        .collect();
    if found.is_empty() {
        return vec![false; tested.len()];
    }
    let grid = CoverGrid::new(&found, slack, |_| 0);
    tested
        .par_iter()
        .map(|f| {
            let looks: Vec<([i32; 3], [V3; 3])> = facing
                .turns()
                .iter()
                .map(|&turn| {
                    let cell = normal_cell(f.normal.map(|x| x * turn));
                    (cell, cell_axes(cell))
                })
                .collect();
            f.samples().iter().all(|&(p, _)| {
                looks.iter().any(|(cell, axes)| {
                    grid.near(0, *cell, axes, p).any(|j| {
                        let c = &found[j];
                        let other = (c.mesh, c.tri) != (f.mesh, f.tri);
                        facing.holds(v_dot(c.normal, f.normal)) && other && c.holds_within(p, slack)
                    })
                })
            })
        })
        .collect()
}

/// The material the Khronos glTF validator adds for primitives that have
/// none, "glTFValidator_Added_Default_Material" (in any case, and perhaps
/// numbered as Blender numbers copies: ".001"), untextured: glTF's default
/// material, plain white, not the author's.
fn validator_default(m: &Material) -> bool {
    let name = m.name.to_ascii_lowercase();
    let Some(rest) = name.strip_prefix("gltfvalidator_added_default_material") else {
        return false;
    };
    let numbered = rest
        .strip_prefix(['.', '_'])
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
    let untextured = m.base_color.is_none() && m.normal.is_none() && m.metal_rough.is_none() && m.emissive.is_none();
    (rest.is_empty() || numbered) && untextured
}

/// Drop triangles of the glTF validator's default material (see
/// [`validator_default`]) lying on textured faces or blended glass, facing
/// either way. Returns how many were dropped.
///
/// Tuwaiq Designs' OBBI terminal has 44,458 triangles on it at LOD1, many
/// of them copies of textured faces exactly in place: 5,223 m² of its
/// WHITEBAHRAINAIRPORTCCCC roof, 3,848 m² of its gate glass frames, and
/// 896 and 895 m² under its main glass, facing each way. An artefact of
/// the validator, not the author's surface: X-Plane z-fights the plain
/// white copies with the textured faces. Copies on untextured materials
/// stay (which surface the author meant is not clear there), as do
/// triangles lying on nothing else, which may be all there is of that
/// surface.
fn drop_validator_default_copies(model: &mut Model) -> usize {
    let tested = facets_of(model, validator_default);
    if tested.is_empty() {
        return 0;
    }
    // Textured faces that hide what lies under them, and glass.
    let covers = |m: &Material| {
        !m.decal
            && if m.alpha == AlphaMode::Blend {
                m.glass
            } else {
                m.base_color.is_some()
            }
    };
    let covered = covered_by(model, &tested, Facing::Either, COVER_SLACK, covers);
    let gone: Vec<&Facet> = tested.iter().zip(&covered).filter(|(_, &c)| c).map(|(f, _)| f).collect();
    split_off(model, &gone);
    gone.len()
}

/// Draw one-sided the triangles of two-sided opaque and masked materials
/// that opaque or masked faces lie back to back with, in their plane.
/// Returns how many.
///
/// Every face of the portal frames of Tuwaiq Designs' OBBI terminal is
/// modelled twice back to back, on one two-sided material (4,234 m² across
/// OBBI). MSFS lights the back of a two-sided face as its front, so the
/// doubling does not show there. X-Plane draws both faces from either side
/// at one depth and lights the one turned away dark: the frames flicker
/// dark. One-sided, each face shows its own lit front, and from behind the
/// face back to back with it. They move to a copy of their material that
/// differs only in being one-sided, and so still share its object. A
/// two-sided face with nothing behind it, or only glass, stays two-sided;
/// blended faces and decals are left alone.
fn cull_back_to_back_double_sided_triangles(model: &mut Model) -> usize {
    let solid = |m: &Material| m.alpha != AlphaMode::Blend && !m.decal;
    let tested = facets_of(model, |m| m.double_sided && solid(m));
    if tested.is_empty() {
        return 0;
    }
    let backed = covered_by(model, &tested, Facing::Opposite, TWIN_SLACK, solid);
    let backed: Vec<&Facet> = tested.iter().zip(&backed).filter(|(_, &b)| b).map(|(f, _)| f).collect();
    // The name stays, so rules that go by it treat the copy as the material.
    let mut one_sided: HashMap<usize, usize> = HashMap::new();
    for (_, mut mesh) in split_off(model, &backed) {
        let material = mesh.material;
        mesh.material = *one_sided.entry(material).or_insert_with(|| {
            let copy = Material {
                double_sided: false,
                ..model.materials[material].clone()
            };
            model.materials.push(copy);
            model.materials.len() - 1
        });
        model.meshes.push(mesh);
    }
    backed.len()
}

/// A triangle's span along the axis of a normal cell it may be filed under:
/// the cell, the span's ends, and the triangle's number, counted through
/// the meshes in order.
type PlaneSpan = ([i32; 3], f64, f64, u32);

/// Lift solid faces lying on solid faces of another look, in their plane and
/// facing their way, off them toward the side X-Plane draws, the one their
/// corners run clockwise from (see [`lift`]). Returns how many triangles were
/// lifted, and how many patches were held at `MAX_LIFT_LEVELS`.
///
/// Riyadh's crystal towers lay the red triangles of an HSBC logo exactly on
/// its white square, in one primitive on one opaque material, each showing
/// texels of its own (one overhangs the square by 8 mm). Nothing in the
/// model says which to draw on top, and X-Plane z-fights them.
///
/// A sample point of a triangle (see [`Facet::samples`]) is covered when it
/// lies over a solid triangle facing its way in its plane that looks
/// different there: on another material (a one-sided copy that
/// [`cull_back_to_back_double_sided_triangles`] makes counts as the one it
/// copies), or showing other texels of a textured one. So is a point within
/// `STICKER_SLACK` of a triangle covering another of its points, as where a
/// sticker overhangs its base. A triangle lies on the triangles under it when
/// its centroid lies over one of them and `STICKER_SAMPLES` of its seven
/// points are covered: panels overlapping their neighbours along their edges
/// do not. Faces are lifted by patch, a mesh's triangles in one plane joined
/// through shared corners (see [`same_plane`]), each corner once, so that
/// none splits. A patch beats another when it has a greater share of its
/// points covered, or an equal share and its last triangle comes later. A
/// patch is lifted when a triangle of it lies on triangles of patches it
/// beats, `LIFT` a level, one level above the highest of those (one left in
/// place is level 0), and at most `MAX_LIFT_LEVELS`. So a small sticker
/// leaves the large face it half covers, a large one a finely split face,
/// the later of two copies the earlier, and of two stickers overlapping on a
/// face both leave it, the later above the earlier. Faces of the glTF
/// validator's default material (see [`validator_default`]) are never
/// lifted, only lifted off: they are not the author's. Blended faces and
/// decals are neither lifted nor lifted off, and faces turned the other way
/// are left alone.
fn lift_covered_stickers(model: &mut Model) -> (usize, usize) {
    let solid = |m: &Material| m.alpha != AlphaMode::Blend && !m.decal;
    // Materials the same but for being two-sided look alike.
    let one_sided: Vec<Material> = model
        .materials
        .iter()
        .map(|m| Material { double_sided: false, ..m.clone() })
        .collect();
    let look: Vec<usize> = (0..one_sided.len())
        .map(|i| one_sided.iter().position(|m| *m == one_sided[i]).unwrap_or(i))
        .collect();
    let textured: Vec<bool> = model.materials.iter().map(has_texture).collect();
    let base_only: Vec<bool> = model.materials.iter().map(validator_default).collect();
    let firsts: Vec<usize> = model
        .meshes
        .iter()
        .scan(0, |next, mesh| {
            let first = *next;
            *next += mesh.indices.len() / 3;
            Some(first)
        })
        .collect();
    let total: usize = model.meshes.iter().map(|m| m.indices.len() / 3).sum();
    let number = |f: &Facet| firsts[f.mesh] + f.tri;
    let at = |n: usize| {
        let mi = firsts.partition_point(|&first| first <= n) - 1;
        (mi, n - firsts[mi])
    };

    // Only triangles in planes they share are searched: runs of spans in
    // one normal cell that overlap, spanned as `Planes` spans them.
    let reach = COPLANAR_GAP + COVER_SLACK + 1e-6;
    let mut spans: Vec<PlaneSpan> = model
        .meshes
        .par_iter()
        .enumerate()
        .filter(|(_, mesh)| model.materials.get(mesh.material).is_some_and(solid))
        .flat_map_iter(|(mi, mesh)| {
            let first = firsts[mi];
            mesh.indices.chunks_exact(3).enumerate().flat_map(move |(ti, t)| {
                let corners = [0, 1, 2].map(|k| mesh.vertices[t[k] as usize].pos.map(f64::from));
                let normal = v_unit(v_cross(v_sub(corners[1], corners[0]), v_sub(corners[2], corners[0])));
                normal.into_iter().flat_map(normal_cells_near).map(move |cell| {
                    let axis = cell_axes(cell)[2];
                    let w = corners.map(|p| v_dot(axis, p));
                    (cell, w[0].min(w[1]).min(w[2]) - reach, w[0].max(w[1]).max(w[2]) + reach, (first + ti) as u32)
                })
            })
        })
        .collect();
    spans.par_sort_unstable_by(|a, b| a.0.cmp(&b.0).then(a.1.total_cmp(&b.1)));
    let mut shared: Vec<std::ops::Range<usize>> = Vec::new();
    let mut start = 0;
    while start < spans.len() {
        let (cell, _, mut hi, _) = spans[start];
        let mut end = start + 1;
        while end < spans.len() && spans[end].0 == cell && spans[end].1 <= hi {
            hi = hi.max(spans[end].2);
            end += 1;
        }
        if end - start > 1 {
            shared.push(start..end);
        }
        start = end;
    }

    // How many sample points of each triangle are covered, and the
    // triangles under those that may be lifted.
    let mut covered = vec![0u8; total];
    let mut candidates: Vec<(usize, Vec<usize>)> = Vec::new();
    let mut runs = shared.into_iter().peekable();
    while let Some(run) = runs.next() {
        let mut size = run.len();
        let mut batch = vec![run];
        while let Some(run) = runs.next_if(|r| size + r.len() <= STICKER_BATCH) {
            size += run.len();
            batch.push(run);
        }
        let batch: Vec<&PlaneSpan> = batch.into_iter().flat_map(|r| &spans[r]).collect();
        let mut numbers: Vec<usize> = batch.iter().map(|s| s.3 as usize).collect();
        numbers.sort_unstable();
        numbers.dedup();
        let facets: Vec<Facet> = numbers
            .par_iter()
            .filter_map(|&n| {
                let (mi, ti) = at(n);
                facet(model, mi, ti)
            })
            .collect();
        // Each triangle is searched in the batch holding its span in its
        // own normal's cell, where every triangle that may cover it is.
        let mut searched = vec![false; facets.len()];
        for s in &batch {
            if let Ok(k) = facets.binary_search_by_key(&(s.3 as usize), number) {
                searched[k] |= normal_cell(facets[k].normal) == s.0;
            }
        }
        let grid = CoverGrid::new(&facets, COVER_SLACK, |_| 0);
        let found: Vec<(usize, u8, Option<Vec<usize>>)> = facets
            .par_iter()
            .zip(searched.par_iter())
            .filter(|(_, &s)| s)
            .filter_map(|(f, _)| {
                let cell = normal_cell(f.normal);
                let axes = cell_axes(cell);
                let differs = |c: &Facet, p: V3, uv: [f64; 2]| {
                    look[c.material] != look[f.material]
                        || textured[f.material] && c.uv_at(p).iter().zip(uv).any(|(a, b)| (a - b).abs() > SAME_TEXEL)
                };
                let samples = f.samples();
                let over: Vec<Vec<usize>> = samples
                    .iter()
                    .map(|&(p, uv)| {
                        grid.near(0, cell, &axes, p)
                            .filter(|&j| {
                                let c = &facets[j];
                                let other = (c.mesh, c.tri) != (f.mesh, f.tri);
                                other && v_dot(c.normal, f.normal) >= COPLANAR_COS && c.holds(p) && differs(c, p, uv)
                            })
                            .collect()
                    })
                    .collect();
                let mut under = over.concat();
                under.sort_unstable();
                under.dedup();
                let hits = samples
                    .iter()
                    .zip(&over)
                    .filter(|&(&(p, uv), o)| {
                        !o.is_empty()
                            || under.iter().any(|&j| facets[j].holds_within(p, STICKER_SLACK) && differs(&facets[j], p, uv))
                    })
                    .count();
                if hits == 0 {
                    return None;
                }
                // The first point is the centroid, which must lie on a face.
                let under = (hits >= STICKER_SAMPLES && !over[0].is_empty() && !base_only[f.material])
                    .then(|| under.iter().map(|&j| number(&facets[j])).collect());
                Some((number(f), hits as u8, under))
            })
            .collect();
        for (n, hits, under) in found {
            covered[n] = hits;
            if let Some(under) = under {
                candidates.push((n, under));
            }
        }
    }

    // The patch of every triangle that may be lifted or lies under one.
    let mut wanted: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for (n, under) in &candidates {
        for &k in std::iter::once(n).chain(under) {
            let (mi, ti) = at(k);
            wanted.entry(mi).or_default().push(ti);
        }
    }
    let found: Vec<(usize, Patches)> = wanted
        .into_par_iter()
        .map(|(mi, tris)| {
            let first = firsts[mi];
            let count = model.meshes[mi].indices.len() / 3;
            (mi, patches(model, mi, &tris, &covered[first..first + count]))
        })
        .collect();
    // Each patch's mesh, triangles and covered share, as covered and all
    // sample points.
    let mut all: Vec<(usize, Vec<usize>, (u64, u64))> = Vec::new();
    let mut patch_of: HashMap<usize, usize> = HashMap::new();
    for (mi, (found, of)) in found {
        let start = all.len();
        patch_of.extend(of.into_iter().map(|(ti, p)| (firsts[mi] + ti, start + p)));
        all.extend(found.into_iter().map(|(tris, share)| (mi, tris, share)));
    }
    let last: Vec<usize> = all.iter().map(|(mi, tris, _)| firsts[*mi] + tris.iter().max().unwrap_or(&0)).collect();
    // Greater when patch p beats patch q. Patches are decided in this order,
    // so that every patch one beats is decided before it.
    let order = |p: usize, q: usize| {
        let ((hits, points), (their_hits, their_points)) = (all[p].2, all[q].2);
        (hits * their_points).cmp(&(their_hits * points)).then(last[p].cmp(&last[q]))
    };
    let mut below: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for (n, under) in &candidates {
        let p = patch_of[n];
        below.entry(p).or_default().extend(under.iter().map(|c| patch_of[c]).filter(|&q| q != p));
    }
    let mut decided: Vec<usize> = below.keys().copied().collect();
    decided.sort_unstable_by(|&p, &q| order(p, q));
    let mut levels = vec![0u32; all.len()];
    for p in decided {
        let beaten = below[&p].iter().filter(|&&q| order(p, q).is_gt());
        if let Some(top) = beaten.map(|&q| levels[q]).max() {
            levels[p] = top + 1;
        }
    }
    let (mut count, mut capped) = (0, 0);
    let mut lifted: BTreeMap<usize, Vec<(&[usize], u32)>> = BTreeMap::new();
    for (p, &level) in levels.iter().enumerate().filter(|(_, &level)| level > 0) {
        let (mi, tris, _) = &all[p];
        count += tris.len();
        capped += usize::from(level > MAX_LIFT_LEVELS);
        lifted.entry(*mi).or_default().push((tris, level.min(MAX_LIFT_LEVELS)));
    }
    for (mi, patches) in lifted {
        lift(&mut model.meshes[mi], &patches);
    }
    (count, capped)
}

/// Triangle `tri` of mesh `mesh`, unless it is degenerate.
fn facet(model: &Model, mesh: usize, tri: usize) -> Option<Facet> {
    let m = &model.meshes[mesh];
    let v = [0, 1, 2].map(|k| &m.vertices[m.indices[tri * 3 + k] as usize]);
    Facet::new(mesh, tri, m.material, v.map(|v| v.pos.map(f64::from)), v.map(|v| v.uv.map(f64::from)))
}

/// Whether two triangles face the same way in one plane, as far as patches
/// go: they turn from each other by at most `PATCH_COS`, and each one's
/// corners lie within `COPLANAR_GAP` of the other's plane.
fn same_plane(a: &Facet, b: &Facet) -> bool {
    let on = |f: &Facet, g: &Facet| g.corners.iter().all(|&p| (v_dot(f.normal, p) - f.offset).abs() <= COPLANAR_GAP);
    v_dot(a.normal, b.normal) >= PATCH_COS && on(a, b) && on(b, a)
}

/// The patches of a mesh (see [`patches`]), each with its triangles and how
/// many of their sample points are covered and how many they have, and the
/// patch of each triangle asked for.
type Patches = (Vec<(Vec<usize>, (u64, u64))>, Vec<(usize, usize)>);

/// The patches of mesh `mi` holding its triangles `tris`, with how many of
/// their sample points `covered` (by triangle of the mesh) counts: a patch
/// is the mesh's triangles in one plane joined through shared corners (see
/// [`same_plane`]).
fn patches(model: &Model, mi: usize, tris: &[usize], covered: &[u8]) -> Patches {
    let mesh = &model.meshes[mi];
    // Each corner with a triangle using it, by corner.
    let mut users: Vec<(u32, usize)> = mesh
        .indices
        .chunks_exact(3)
        .enumerate()
        .flat_map(|(t, tri)| tri.iter().map(move |&i| (i, t)))
        .collect();
    users.sort_unstable();
    let mut patch_of: HashMap<usize, usize> = HashMap::new();
    let mut patches: Vec<(Vec<usize>, (u64, u64))> = Vec::new();
    let mut out = Vec::with_capacity(tris.len());
    for &t in tris {
        if !patch_of.contains_key(&t) {
            let patch = patches.len();
            let (mut members, mut share) = (Vec::new(), (0, 0));
            patch_of.insert(t, patch);
            let mut todo = vec![t];
            while let Some(x) = todo.pop() {
                let Some(fx) = facet(model, mi, x) else { continue };
                members.push(x);
                share.0 += u64::from(covered[x]);
                share.1 += 7;
                for &i in &mesh.indices[x * 3..x * 3 + 3] {
                    let from = users.partition_point(|u| u.0 < i);
                    for &(_, y) in users[from..].iter().take_while(|u| u.0 == i) {
                        if !patch_of.contains_key(&y) && facet(model, mi, y).is_some_and(|fy| same_plane(&fx, &fy)) {
                            patch_of.insert(y, patch);
                            todo.push(y);
                        }
                    }
                }
            }
            patches.push((members, share));
        }
        out.push((t, patch_of[&t]));
    }
    (patches, out)
}

/// Lift each patch of `mesh` in `patches`, its triangles by number with its
/// level, `LIFT` a level off its plane toward the side X-Plane draws, the one
/// its corners run clockwise from, whatever its vertex normals say. Each
/// corner of a patch moves once, along the mean of the clockwise normals of
/// the patch's triangles using it, so that no step opens in a patch bent by
/// rounding. A corner shared with triangles that stay, or with another lifted
/// patch, is copied rather than moved.
fn lift(mesh: &mut Mesh, patches: &[(&[usize], u32)]) {
    let mut lifted = vec![false; mesh.indices.len() / 3];
    for &t in patches.iter().flat_map(|&(tris, _)| tris) {
        lifted[t] = true;
    }
    let mut kept = vec![false; mesh.vertices.len()];
    for (tri, _) in mesh.indices.chunks_exact(3).zip(&lifted).filter(|(_, &l)| !l) {
        for &i in tri {
            kept[i as usize] = true;
        }
    }
    // The normals of each patch's triangles, before any corner moves.
    let normals: Vec<Vec<Option<V3>>> = patches
        .iter()
        .map(|&(tris, _)| {
            tris.iter()
                .map(|&t| {
                    let c = [0, 1, 2].map(|k| mesh.vertices[mesh.indices[t * 3 + k] as usize].pos.map(f64::from));
                    v_unit(v_cross(v_sub(c[2], c[0]), v_sub(c[1], c[0])))
                })
                .collect()
        })
        .collect();
    // Each corner a patch moved in place, as it was.
    let mut original: HashMap<u32, Vertex> = HashMap::new();
    for (&(tris, level), normals) in patches.iter().zip(&normals) {
        let rise = LIFT * f64::from(level);
        // The sum of the normals of the patch's triangles using each corner.
        let mut sums: HashMap<u32, V3> = HashMap::new();
        for (&t, n) in tris.iter().zip(normals) {
            let Some(n) = n else { continue };
            for &i in &mesh.indices[t * 3..t * 3 + 3] {
                let sum = sums.entry(i).or_insert([0.0; 3]);
                sum.iter_mut().zip(n).for_each(|(s, x)| *s += x);
            }
        }
        // Where each corner of the patch went.
        let mut to: HashMap<u32, u32> = HashMap::new();
        for (&t, &n) in tris.iter().zip(normals) {
            let Some(n) = n else { continue };
            for k in 0..3 {
                let i = mesh.indices[t * 3 + k];
                let j = *to.entry(i).or_insert_with(|| {
                    let along = v_unit(sums[&i]).unwrap_or(n);
                    let before = original.get(&i).copied();
                    let mut v = before.unwrap_or(mesh.vertices[i as usize]);
                    v.pos = std::array::from_fn(|a| (f64::from(v.pos[a]) + along[a] * rise) as f32);
                    if kept[i as usize] || before.is_some() {
                        mesh.vertices.push(v);
                        (mesh.vertices.len() - 1) as u32
                    } else {
                        original.insert(i, mesh.vertices[i as usize]);
                        mesh.vertices[i as usize] = v;
                        i
                    }
                });
                mesh.indices[t * 3 + k] = j;
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::model3d::obj8::{split_by_texture, write_obj8, ObjOptions};

    fn f32_to_f16(x: f32) -> u16 {
        // Enough for test values: normal numbers only.
        let b = x.to_bits();
        let sign = ((b >> 16) & 0x8000) as u16;
        let exp = ((b >> 23) & 0xFF) as i32 - 127 + 15;
        let frac = ((b >> 13) & 0x3FF) as u16;
        if x == 0.0 {
            sign
        } else {
            sign | ((exp as u16) << 10) | frac
        }
    }

    /// A GLB with one triangle in Asobo's packing: f32 positions, i8 normals,
    /// half-float UVs, u16 indices, inside a node translated by (10, 0, 0).
    pub(crate) fn asobo_triangle(extra_json: &str) -> Vec<u8> {
        asobo_triangle_with_base_colour_texture(r#""index":0"#, extra_json)
    }

    fn asobo_triangle_with_base_colour_texture(base_colour_texture: &str, extra_json: &str) -> Vec<u8> {
        let mut bin = Vec::new();
        let tri = [[0.0f32, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 0.0, -1.0]];
        for v in tri {
            for c in v {
                bin.extend_from_slice(&c.to_le_bytes());
            }
            bin.extend_from_slice(&[0u8, 127, 0, 127]); // normal +Y
            let uv = [f32_to_f16(0.25), f32_to_f16(0.75)];
            bin.extend_from_slice(&uv[0].to_le_bytes());
            bin.extend_from_slice(&uv[1].to_le_bytes());
        }
        let idx_off = bin.len();
        for i in [0u16, 1, 2, 0] {
            bin.extend_from_slice(&i.to_le_bytes()); // 4th is padding
        }
        // A second UV set lets tests prove that TextureInfo.texCoord and the
        // KHR_texture_transform override are actually honoured by the loader.
        let uv1_off = bin.len();
        for _ in 0..3 {
            bin.extend_from_slice(&0.8f32.to_le_bytes());
            bin.extend_from_slice(&0.2f32.to_le_bytes());
        }
        let json = format!(
            r#"{{"asset":{{"version":"2.0"}},"scene":0,"scenes":[{{"nodes":[0]}}],
            "nodes":[{{"mesh":0,"translation":[10,0,0]}}],
            "meshes":[{{"name":"tri","primitives":[{{"attributes":{{"POSITION":0,"NORMAL":1,"TEXCOORD_0":2,"TEXCOORD_1":4}},"indices":3,"material":0}}]}}],
            "materials":[{{"name":"m","alphaMode":"MASK","doubleSided":true,"pbrMetallicRoughness":{{"baseColorTexture":{{{base_colour_texture}}}}}{extra_json}}}],
            "textures":[{{"extensions":{{"MSFT_texture_dds":{{"source":0}}}}}}],
            "images":[{{"uri":"D:\\PROJECT\\OMDB\\TEXTURE\\GATE_ALBD.PNG.KTX2"}}],
            "buffers":[{{"byteLength":{bl}}}],
            "bufferViews":[{{"buffer":0,"byteOffset":0,"byteLength":{vl},"byteStride":20}},{{"buffer":0,"byteOffset":{io},"byteLength":8}},{{"buffer":0,"byteOffset":{uv1},"byteLength":24,"byteStride":8}}],
            "accessors":[
              {{"bufferView":0,"componentType":5126,"count":3,"type":"VEC3"}},
              {{"bufferView":0,"byteOffset":12,"componentType":5120,"count":3,"type":"VEC4"}},
              {{"bufferView":0,"byteOffset":16,"componentType":5122,"count":3,"type":"VEC2"}},
              {{"bufferView":1,"componentType":5123,"count":3,"type":"SCALAR"}},
              {{"bufferView":2,"componentType":5126,"count":3,"type":"VEC2"}}]}}"#,
            bl = bin.len(),
            vl = idx_off,
            io = idx_off,
            uv1 = uv1_off
        );
        let mut jbytes = json.into_bytes();
        while jbytes.len() % 4 != 0 {
            jbytes.push(0); // NUL padding, as Asobo writes it
        }
        jbytes.extend_from_slice(&[0, 0, 0, 0]);
        let mut out = b"glTF".to_vec();
        out.extend_from_slice(&2u32.to_le_bytes());
        let total = 12 + 8 + jbytes.len() + 8 + bin.len();
        out.extend_from_slice(&(total as u32).to_le_bytes());
        out.extend_from_slice(&(jbytes.len() as u32).to_le_bytes());
        out.extend_from_slice(b"JSON");
        out.extend_from_slice(&jbytes);
        out.extend_from_slice(&(bin.len() as u32).to_le_bytes());
        out.extend_from_slice(b"BIN\0");
        out.extend_from_slice(&bin);
        out
    }

    /// Wrap a JSON document and binary chunk into a GLB file.
    fn pack_glb(json: String, bin: Vec<u8>) -> Vec<u8> {
        let mut jbytes = json.into_bytes();
        while jbytes.len() % 4 != 0 {
            jbytes.push(b' ');
        }
        let mut out = b"glTF".to_vec();
        out.extend_from_slice(&2u32.to_le_bytes());
        let total = 12 + 8 + jbytes.len() + 8 + bin.len();
        out.extend_from_slice(&(total as u32).to_le_bytes());
        out.extend_from_slice(&(jbytes.len() as u32).to_le_bytes());
        out.extend_from_slice(b"JSON");
        out.extend_from_slice(&jbytes);
        out.extend_from_slice(&(bin.len() as u32).to_le_bytes());
        out.extend_from_slice(b"BIN\0");
        out.extend_from_slice(&bin);
        out
    }

    /// A GLB of bare nodes (a JSON array), with node 0 the scene's only root.
    pub(crate) fn nodes_glb(nodes: &str) -> Vec<u8> {
        let json = format!(r#"{{"asset":{{"version":"2.0"}},"scene":0,"scenes":[{{"nodes":[0]}}],"nodes":{nodes}}}"#);
        pack_glb(json, Vec::new())
    }

    /// A GLB whose mesh 0 has f32 positions and normals, under the given nodes
    /// (a JSON array, node 0 the scene's only root). `optimized` marks it as
    /// rebuilt by the MSFS package builder (`ASOBO_asset_optimized`).
    fn mesh_glb(optimized: bool, nodes: &str, verts: &[([f32; 3], [f32; 3])], indices: &[u16]) -> Vec<u8> {
        let mut bin = Vec::new();
        for (p, n) in verts {
            for c in p.iter().chain(n) {
                bin.extend_from_slice(&c.to_le_bytes());
            }
        }
        let io = bin.len();
        for i in indices {
            bin.extend_from_slice(&i.to_le_bytes());
        }
        while bin.len() % 4 != 0 {
            bin.push(0);
        }
        let ext = if optimized {
            r#","extensions":{"ASOBO_asset_optimized":{"MajorVersion":4,"MinorVersion":4}}"#
        } else {
            ""
        };
        let json = format!(
            r#"{{"asset":{{"version":"2.0"{ext}}},"scene":0,"scenes":[{{"nodes":[0]}}],"nodes":{nodes},
            "meshes":[{{"primitives":[{{"attributes":{{"POSITION":0,"NORMAL":1}},"indices":2}}]}}],
            "buffers":[{{"byteLength":{bl}}}],
            "bufferViews":[{{"buffer":0,"byteOffset":0,"byteLength":{io},"byteStride":24}},{{"buffer":0,"byteOffset":{io},"byteLength":{il}}}],
            "accessors":[
              {{"bufferView":0,"componentType":5126,"count":{n},"type":"VEC3"}},
              {{"bufferView":0,"byteOffset":12,"componentType":5126,"count":{n},"type":"VEC3"}},
              {{"bufferView":1,"componentType":5123,"count":{ni},"type":"SCALAR"}}]}}"#,
            bl = bin.len(),
            il = indices.len() * 2,
            n = verts.len(),
            ni = indices.len()
        );
        pack_glb(json, bin)
    }

    /// SAWC's canopy roof (terminal node Plane.076): a quad 2.1305 m either side
    /// of its node along X, under a strongly non-uniform node scale.
    fn canopy_glb(optimized: bool) -> Vec<u8> {
        let up = [0.0, 1.0, 0.0];
        mesh_glb(
            optimized,
            r#"[{"mesh":0,"translation":[53.1386,0,0],"scale":[17.8716,3.6107,4.8082]}]"#,
            &[
                ([-2.1305, 0.0, 1.0], up),
                ([2.1305, 0.0, 1.0], up),
                ([2.1305, 0.0, -1.0], up),
                ([-2.1305, 0.0, -1.0], up),
            ],
            &[0, 1, 2, 0, 2, 3],
        )
    }

    fn x_max(m: &Model) -> f32 {
        m.bounds().unwrap().1[0]
    }

    #[test]
    fn optimized_glbs_scale_nodes_by_their_mean_scale() {
        // The package builder has already baked the node's non-uniform scale
        // into the vertices (divided by its mean), and MSFS applies only that
        // mean: the canopy ends at 71.81 m, not 91.21 m.
        let m = load_glb(&canopy_glb(true)).unwrap();
        let mean = (17.8716 + 3.6107 + 4.8082) / 3.0;
        let want = 53.1386 + 2.1305 * mean;
        assert!((x_max(&m) - want).abs() < 1e-3, "x max {} (want {want})", x_max(&m));
    }

    #[test]
    fn plain_glbs_keep_the_full_node_scale() {
        let m = load_glb(&canopy_glb(false)).unwrap();
        let want = 53.1386 + 2.1305 * 17.8716;
        assert!((x_max(&m) - want).abs() < 1e-3, "x max {} (want {want})", x_max(&m));
    }

    #[test]
    fn optimized_glbs_only_rotate_normals() {
        // The stored normals already suit the baked vertices; a node turned 90
        // degrees about Y maps (x, y, z) to (z, y, -x).
        let n = [0.6, 0.8, 0.0];
        let glb = mesh_glb(
            true,
            r#"[{"mesh":0,"rotation":[0,0.70710678,0,0.70710678],"scale":[17.8716,3.6107,4.8082]}]"#,
            &[([0.0, 0.0, 0.0], n), ([1.0, 0.0, 0.0], n), ([0.0, 0.0, -1.0], n)],
            &[0, 1, 2],
        );
        let got = load_glb(&glb).unwrap().meshes[0].vertices[0].normal;
        let want = [0.0, 0.8, -0.6];
        assert!((0..3).all(|k| (got[k] - want[k]).abs() < 1e-4), "{got:?}");
    }

    /// Counter-clockwise face normal of each triangle, dotted with its first
    /// vertex's normal: positive when the front face is the side the normal
    /// points to.
    fn facing(m: &Mesh) -> Vec<f32> {
        m.indices
            .chunks_exact(3)
            .map(|t| {
                let [a, b, c] = [0, 1, 2].map(|k| m.vertices[t[k] as usize].pos);
                let u = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
                let v = [c[0] - a[0], c[1] - a[1], c[2] - a[2]];
                let f = [
                    u[1] * v[2] - u[2] * v[1],
                    u[2] * v[0] - u[0] * v[2],
                    u[0] * v[1] - u[1] * v[0],
                ];
                let n = m.vertices[t[0] as usize].normal;
                f[0] * n[0] + f[1] * n[1] + f[2] * n[2]
            })
            .collect()
    }

    #[test]
    fn optimized_mirrored_nodes_face_their_normals() {
        // Scale [-1, 2, 3] is baked in: the stored triangle is already mirrored
        // and its normal already points out (-Y), but its index order is the
        // author's, so its counter-clockwise side faces +Y until flipped.
        let down = [0.0, -1.0, 0.0];
        let glb = mesh_glb(
            true,
            r#"[{"mesh":0,"scale":[-1,2,3]}]"#,
            &[
                ([0.0, 0.0, 0.0], down),
                ([1.0, 0.0, 0.0], down),
                ([0.0, 0.0, -1.0], down),
            ],
            &[0, 1, 2],
        );
        let m = load_glb(&glb).unwrap();
        let f = facing(&m.meshes[0]);
        assert!(f.iter().all(|&d| d > 0.0), "faces against their normals: {f:?}");
    }

    #[test]
    fn optimized_mirrors_combine_down_the_hierarchy() {
        let up = [0.0, 1.0, 0.0];
        let tri = [([0.0, 0.0, 0.0], up), ([1.0, 0.0, 0.0], up), ([0.0, 0.0, -1.0], up)];
        let indices = |nodes: &str| {
            let m = load_glb(&mesh_glb(true, nodes, &tri, &[0, 1, 2])).unwrap();
            m.meshes[0].indices.clone()
        };
        assert_eq!(
            indices(r#"[{"scale":[-1,1,1],"children":[1]},{"mesh":0}]"#),
            vec![0, 2, 1],
            "a mirrored parent flips its child"
        );
        assert_eq!(
            indices(r#"[{"scale":[-1,1,1],"children":[1]},{"mesh":0,"scale":[1,1,-2]}]"#),
            vec![0, 1, 2],
            "two mirrors cancel"
        );
    }

    #[test]
    fn macro_lights_are_placed_in_world_space() {
        // A lamp-post spot from SAWC's calaf_farol1 (turned 110 degrees about X,
        // so its +Z beam points down and out), with a floodlight's warm white,
        // under a parent turned 90 degrees about Y and moved 10 m along X.
        let glb = nodes_glb(
            r#"[{"translation":[10,0,0],"rotation":[0,0.70710678,0,0.70710678],"children":[1]},
            {"name":"Spot","rotation":[0.8192631602287292,0.0,0.0,0.5734177827835083],"translation":[0.0,7.286890506744385,-1.327635407447815],
             "extensions":{"ASOBO_macro_light":{"color":[1,0.9576401710510254,0.9893094301223756],"cone_angle":45.00000125223908,"day_night_cycle":false,
             "flash_duration":0,"flash_frequency":0,"flash_phase":0,"has_simmetry":false,"intensity":10,"rotation_speed":0}}}]"#,
        );
        let m = load_glb(&glb).unwrap();
        assert_eq!(m.lights.len(), 1, "{:?}", m.lights);
        let l = &m.lights[0];
        let near = |a: [f32; 3], b: [f32; 3]| (0..3).all(|k| (a[k] - b[k]).abs() < 1e-3);
        // The parent's turn maps (x, y, z) to (z, y, -x).
        assert!(near(l.pos, [8.6724, 7.2869, 0.0]), "{:?}", l.pos);
        assert!(near(l.dir, [-0.3424, -0.9396, 0.0]), "{:?}", l.dir);
        assert!(near(l.color, [1.0, 0.9576, 0.9893]), "{:?}", l.color);
        assert!(l.intensity == 10.0 && (l.cone_deg - 45.0).abs() < 1e-3, "{l:?}");
        assert!(l.spill && !l.flashing);
        assert!(!l.candela, "a macro light has no unit: {l:?}");
    }

    #[test]
    fn advanced_lights_are_read_like_street_lights() {
        // Heathrow's Pier 5 mast lamp, node 1 of ini_EGLL_T3_Pier5_m1,
        // verbatim (L1 report, 2026-10-03).
        let glb = nodes_glb(
            r#"[{"name":"Lamp","rotation":[-0.97185,0.11688,-0.11688,-0.16787],"translation":[7.825,20.040,-0.913],
             "extensions":{"ASOBO_advanced_light":{"channel_exterior":true,"channel_interior":false,"color":[1,0.9095314741134644,0.8467227816581726],"day_night_cycle":true,"inner_cone_angle":100,"intensity":4000,"outer_cone_angle":140,"shape_type":1,"source_radius":50},"ASOBO_unique_id":{"id":"MSFS2024 Street Light.004"}}}]"#,
        );
        let m = load_glb(&glb).unwrap();
        assert_eq!(m.lights.len(), 1, "{:?}", m.lights);
        let l = &m.lights[0];
        assert!(close(l.pos, [7.825, 20.040, -0.913]), "{:?}", l.pos);
        assert!(close(l.color, [1.0, 0.909_531_5, 0.846_722_8]), "{:?}", l.color);
        assert_eq!((l.intensity, l.cone_deg), (4000.0, 140.0), "candela, and the outer cone: {l:?}");
        assert!(l.spill && !l.flashing && l.blink.is_none(), "{l:?}");
        assert!(l.candela, "{l:?}");
    }

    #[test]
    fn street_and_advanced_lights_are_given_in_candela() {
        // Banana Island's Tornado Tower, node 0 of OTHH_LM_TornadoTower_lights,
        // verbatim: a 1,000 cd accent light shining every way.
        let glb = nodes_glb(
            r#"[{"name":"Root","children":[1,2,3]},
            {"name":"MSFS2024 Street Light.468","translation":[26.878,7.397,0.0],
             "extensions":{"ASOBO_street_light":{"color":[0.5972016453742981,0.05780492350459099,0.9046609997749328],"cone_angle":360,"day_night_cycle":true,"flash_duration":0.2,"flash_frequency":0,"flash_phase":0,"has_symmetry":false,"intensity":1000,"random_phase":true,"rotation_phase":0,"rotation_speed":0}}},
            {"name":"Lamp","extensions":{"ASOBO_advanced_light":{"intensity":4000,"outer_cone_angle":140}}},
            {"name":"Old","extensions":{"ASOBO_macro_light":{"intensity":10,"cone_angle":45}}}]"#,
        );
        let m = load_glb(&glb).unwrap();
        let candela: Vec<(f32, bool)> = m.lights.iter().map(|l| (l.intensity, l.candela)).collect();
        assert_eq!(candela, [(1000.0, true), (4000.0, true), (10.0, false)], "{:?}", m.lights);
    }

    #[test]
    fn a_light_colour_above_one_is_scaled_by_its_peak() {
        // Banana Island's Marriott crown lights, written by an exporter that
        // did not clamp: (0.073, 40.46, 0) at 10,000 cd. The hue stays, the
        // brightness is the candela given. Grey 40.46 is white.
        let glb = nodes_glb(
            r#"[{"name":"Root","children":[1,2,3]},
            {"name":"A","extensions":{"ASOBO_street_light":{"color":[0.073,40.46,0],"intensity":10000}}},
            {"name":"B","extensions":{"ASOBO_street_light":{"color":[40.46,40.46,40.46],"intensity":1000}}},
            {"name":"C","extensions":{"ASOBO_street_light":{"color":[0.5,0.25,1],"intensity":1000}}}]"#,
        );
        let m = load_glb(&glb).unwrap();
        let colours: Vec<[f32; 3]> = m.lights.iter().map(|l| l.color).collect();
        assert!(close(colours[0], [0.073 / 40.46, 1.0, 0.0]), "{colours:?}");
        assert!(close(colours[1], [1.0; 3]), "{colours:?}");
        assert!(close(colours[2], [0.5, 0.25, 1.0]), "in range, as given: {colours:?}");
        assert_eq!(m.lights[0].intensity, 10000.0, "the candela is not changed");
    }

    #[test]
    fn an_advanced_light_with_a_cone_angle_keeps_it() {
        let glb = nodes_glb(
            r#"[{"name":"Root","children":[1,2]},
            {"name":"Lamp","extensions":{"ASOBO_advanced_light":{"cone_angle":60,"outer_cone_angle":140,"intensity":90}}},
            {"name":"Bare","extensions":{"ASOBO_advanced_light":{"intensity":90}}}]"#,
        );
        let m = load_glb(&glb).unwrap();
        let cones: Vec<f32> = m.lights.iter().map(|l| l.cone_deg).collect();
        assert_eq!(cones, [60.0, 120.0], "cone_angle first, the default without either");
    }

    #[test]
    fn flashing_macro_lights_are_marked_flashing() {
        let glb = nodes_glb(
            r#"[{"name":"Point","translation":[0,38,0],
             "extensions":{"ASOBO_macro_light":{"color":[1,0,0],"cone_angle":360,"day_night_cycle":false,
             "flash_duration":0.5,"flash_frequency":40,"flash_phase":0,"has_simmetry":false,"intensity":90,"rotation_speed":0}}}]"#,
        );
        let m = load_glb(&glb).unwrap();
        assert_eq!(m.lights.len(), 1, "{:?}", m.lights);
        assert!(m.lights[0].flashing);
    }

    #[test]
    fn flashing_lights_keep_their_rhythm() {
        // A: Bahrain's tower flasher, 50 a minute, lit 0.25 s.
        // B: a Dubai approach flasher, 100 a minute, lit 0.038 s (raised to
        //    the shortest flash written), its offset one cycle and 0.024 s on.
        // C: lit for longer than its cycle, so it never goes dark.
        // D: no duration given.
        let glb = nodes_glb(
            r#"[{"name":"A","children":[1,2,3],
             "extensions":{"ASOBO_macro_light":{"cone_angle":360,"flash_frequency":50,"flash_duration":0.25,"flash_phase":0,"intensity":100}}},
            {"name":"B","extensions":{"ASOBO_macro_light":{"cone_angle":180,"flash_frequency":100,"flash_duration":0.038,"flash_phase":0.624,"intensity":10000}}},
            {"name":"C","extensions":{"ASOBO_macro_light":{"cone_angle":360,"flash_frequency":50,"flash_duration":5,"intensity":10}}},
            {"name":"D","extensions":{"ASOBO_macro_light":{"cone_angle":360,"flash_frequency":40,"intensity":10}}}]"#,
        );
        let m = load_glb(&glb).unwrap();
        assert_eq!(m.lights.len(), 4, "{:?}", m.lights);
        assert!(m.lights.iter().all(|l| l.flashing && l.turn.is_none()), "{:?}", m.lights);
        let near = |b: Option<Blink>, cycle: f32, on: f32, phase: f32| {
            b.is_some_and(|b| (b.cycle_s - cycle).abs() < 1e-4 && (b.on_s - on).abs() < 1e-4 && (b.phase_s - phase).abs() < 1e-4)
        };
        assert!(near(m.lights[0].blink, 1.2, 0.25, 0.0), "{:?}", m.lights[0].blink);
        assert!(near(m.lights[1].blink, 0.6, 0.05, 0.024), "{:?}", m.lights[1].blink);
        assert_eq!(m.lights[2].blink, None, "lit all the time");
        assert!(near(m.lights[3].blink, 1.5, 0.05, 0.0), "{:?}", m.lights[3].blink);
    }

    #[test]
    fn a_short_flash_never_fills_more_than_half_its_cycle() {
        // 1200 a minute is a 0.05 s cycle: the shortest flash written (0.05 s)
        // would fill it, so the flash is half the cycle.
        let b = blink(1200.0, 0.0, 0.0).unwrap();
        assert!((b.cycle_s - 0.05).abs() < 1e-6 && (b.on_s - 0.025).abs() < 1e-6, "{b:?}");
        assert_eq!(blink(0.0, 0.5, 0.0), None, "no flashing asked for");
        assert_eq!(blink(-3.0, 0.5, 0.0), None);
    }

    #[test]
    fn odd_durations_and_offsets_are_read_as_none_given() {
        let rhythm = |d: f32, p: f32| blink(50.0, d, p).map(|b| (b.cycle_s, b.on_s, b.phase_s));
        let near = |got: Option<(f32, f32, f32)>, on: f32, phase: f32| {
            got.is_some_and(|(c, o, p)| (c - 1.2).abs() < 1e-5 && (o - on).abs() < 1e-5 && (p - phase).abs() < 1e-5)
        };
        // A negative or non-finite duration counts as none: the shortest flash.
        for d in [-1.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert!(near(rhythm(d, 0.0), BLINK_MIN_ON_S, 0.0), "duration {d}: {:?}", rhythm(d, 0.0));
        }
        // A negative offset wraps into the cycle; a non-finite one is 0.
        assert!(near(rhythm(0.25, -0.3), 0.25, 0.9), "{:?}", rhythm(0.25, -0.3));
        for p in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert!(near(rhythm(0.25, p), 0.25, 0.0), "offset {p}: {:?}", rhythm(0.25, p));
        }
        // No rate, or a rate so small that its cycle is not a number.
        for f in [f32::NAN, f32::INFINITY, 1e-40] {
            assert_eq!(blink(f, 0.25, 0.0), None, "rate {f}");
        }
    }

    #[test]
    fn turning_lights_keep_their_direction_and_drop_absurd_values() {
        // Turning the other way keeps its sign. A phase beyond f32 range is
        // read as 0; a speed so small that one turn takes forever, or beyond
        // f32 range, does not turn.
        let glb = nodes_glb(
            r#"[{"name":"Back","children":[1,2,3],
             "extensions":{"ASOBO_macro_light":{"cone_angle":30,"intensity":100,"rotation_speed":-15.3,"rotation_phase":0.5}}},
            {"name":"HugePhase","extensions":{"ASOBO_macro_light":{"cone_angle":30,"intensity":100,"rotation_speed":15,"rotation_phase":1e40}}},
            {"name":"Crawl","extensions":{"ASOBO_macro_light":{"cone_angle":30,"intensity":100,"rotation_speed":1e-40}}},
            {"name":"Spin","extensions":{"ASOBO_macro_light":{"cone_angle":30,"intensity":100,"rotation_speed":1e40}}}]"#,
        );
        let m = load_glb(&glb).unwrap();
        assert_eq!(m.lights.len(), 4, "{:?}", m.lights);
        assert_eq!(m.lights[0].turn, Some(Turn { rpm: -15.3, phase_s: 0.5 }));
        assert_eq!(m.lights[1].turn, Some(Turn { rpm: 15.0, phase_s: 0.0 }));
        assert_eq!(m.lights[2].turn, None, "one turn would take forever");
        assert_eq!(m.lights[3].turn, None, "a speed beyond f32 range");
        assert_eq!(turn_period_s(15.0), Some(4.0));
        assert_eq!(turn_period_s(-15.0), Some(4.0));
        for rpm in [0.0, f32::NAN, f32::INFINITY, 1e-40] {
            assert_eq!(turn_period_s(rpm), None, "{rpm}");
        }
    }

    #[test]
    fn turning_lights_keep_their_speed() {
        // A Warsaw stadium beam: a 30.3 degree cone at 15.3 turns a minute.
        // A light shining every way has nothing to turn.
        let glb = nodes_glb(
            r#"[{"name":"Beam","children":[1,2],
             "extensions":{"ASOBO_macro_light":{"cone_angle":30.3,"flash_frequency":0,"intensity":3000,"rotation_speed":15.3,"rotation_phase":0.5}}},
            {"name":"Round","extensions":{"ASOBO_macro_light":{"cone_angle":360,"intensity":100,"rotation_speed":12}}},
            {"name":"Still","extensions":{"ASOBO_macro_light":{"cone_angle":45,"intensity":100,"rotation_speed":0}}}]"#,
        );
        let m = load_glb(&glb).unwrap();
        assert_eq!(m.lights.len(), 3, "{:?}", m.lights);
        assert_eq!(m.lights[0].turn, Some(Turn { rpm: 15.3, phase_s: 0.5 }));
        assert!(!m.lights[0].flashing && m.lights[0].blink.is_none());
        assert_eq!(m.lights[1].turn, None, "a full cone does not turn");
        assert_eq!(m.lights[2].turn, None);
    }

    #[test]
    fn street_lights_keep_flare_only_and_win_over_macro_lights() {
        // A jetway lamp as inibuilds' OMDB ships it, made flare-only; its child
        // carries both extensions, and the street light's values are the ones used.
        let glb = nodes_glb(
            r#"[{"name":"Lamp","translation":[0,4,0],"children":[1],
             "extensions":{"ASOBO_street_light":{"color":[1.0,1.0,1.0],"cone_angle":90.0,"day_night_cycle":true,"flare_enabled":true,"flare_only":true,
             "flash_duration":0.2,"flash_frequency":0.0,"flash_phase":0.0,"has_symmetry":false,"intensity":60.0,"random_phase":true,"rotation_phase":0.0,"rotation_speed":0.0}}},
            {"name":"Both","extensions":{
             "ASOBO_street_light":{"color":[1.0,0.9418593,0.992291152],"cone_angle":360.0,"flare_only":false,"flash_frequency":0.0,"intensity":600.0},
             "ASOBO_macro_light":{"color":[1,0,0],"cone_angle":45,"flash_frequency":40,"intensity":10}}}]"#,
        );
        let m = load_glb(&glb).unwrap();
        assert_eq!(m.lights.len(), 2, "{:?}", m.lights);
        let (lamp, both) = (&m.lights[0], &m.lights[1]);
        assert!(!lamp.spill && !lamp.flashing, "flare-only: {lamp:?}");
        assert!(lamp.intensity == 60.0 && lamp.cone_deg == 90.0, "{lamp:?}");
        assert_eq!(lamp.pos, [0.0, 4.0, 0.0]);
        assert!(both.spill && !both.flashing, "{both:?}");
        assert!(both.intensity == 600.0 && both.cone_deg == 360.0, "{both:?}");
        assert!((both.color[1] - 0.9419).abs() < 1e-3, "{both:?}");
    }

    #[test]
    fn lights_keep_whether_their_source_asks_for_a_flare() {
        // A street light says so by `flare_enabled`, and a flare-only one
        // asks for its flare; a macro light, and a street light without the
        // field, say nothing.
        let glb = nodes_glb(
            r#"[{"name":"Off","children":[1,2,3,4],
             "extensions":{"ASOBO_street_light":{"color":[0.88,0.88,0.88],"cone_angle":180,"flare_enabled":false,"flare_only":false,"intensity":70000}}},
            {"name":"On","extensions":{"ASOBO_street_light":{"cone_angle":90.0,"flare_enabled":true,"flare_only":false,"intensity":60.0}}},
            {"name":"Only","extensions":{"ASOBO_street_light":{"cone_angle":90.0,"flare_only":true,"intensity":60.0}}},
            {"name":"Silent","extensions":{"ASOBO_street_light":{"cone_angle":90.0,"intensity":60.0}}},
            {"name":"Macro","extensions":{"ASOBO_macro_light":{"color":[1.0,0.445,0.0],"cone_angle":180.0,"flash_frequency":0,"intensity":120.0}}}]"#,
        );
        let m = load_glb(&glb).unwrap();
        let flares: Vec<Option<bool>> = m.lights.iter().map(|l| l.flare).collect();
        assert_eq!(flares, vec![Some(false), Some(true), Some(true), None, None], "{:?}", m.lights);
    }

    #[test]
    fn asobo_primitives_take_their_own_slice_of_shared_buffers() {
        // Two triangles in one vertex pool and one index list, as MSFS packs
        // them: the second primitive starts at index 3 with base vertex 3.
        let mut bin = Vec::new();
        let verts = [
            [0.0f32, 0.0, 0.0],
            [1.0, 0.0, 0.0],
            [0.0, 0.0, -1.0],
            [100.0, 0.0, 0.0],
            [101.0, 0.0, 0.0],
            [100.0, 0.0, -1.0],
        ];
        for v in verts {
            for c in v {
                bin.extend_from_slice(&c.to_le_bytes());
            }
        }
        let io = bin.len();
        for i in [0u16, 1, 2, 0, 1, 2] {
            bin.extend_from_slice(&i.to_le_bytes());
        }
        let json = format!(
            r#"{{"asset":{{"version":"2.0"}},"scene":0,"scenes":[{{"nodes":[0]}}],"nodes":[{{"mesh":0}}],
            "meshes":[{{"primitives":[
              {{"attributes":{{"POSITION":0}},"indices":1,"extras":{{"ASOBO_primitive":{{"PrimitiveCount":1,"VertexCount":3}}}}}},
              {{"attributes":{{"POSITION":0}},"indices":1,"extras":{{"ASOBO_primitive":{{"BaseVertexIndex":3,"StartIndex":3,"PrimitiveCount":1,"VertexCount":3}}}}}}]}}],
            "buffers":[{{"byteLength":{bl}}}],
            "bufferViews":[{{"buffer":0,"byteOffset":0,"byteLength":{io}}},{{"buffer":0,"byteOffset":{io},"byteLength":12}}],
            "accessors":[{{"bufferView":0,"componentType":5126,"count":6,"type":"VEC3"}},{{"bufferView":1,"componentType":5123,"count":6,"type":"SCALAR"}}]}}"#,
            bl = bin.len(),
            io = io
        );
        let m = load_glb(&pack_glb(json, bin)).unwrap();
        assert_eq!(m.meshes.len(), 2);
        assert_eq!(m.triangle_count(), 2, "each primitive reads only its own triangle");
        assert_eq!(m.meshes[0].vertices.len(), 3, "only the vertices a primitive uses are kept");
        assert_eq!(m.meshes[1].indices, vec![0, 1, 2]);
        assert_eq!(m.meshes[1].vertices[0].pos, [100.0, 0.0, 0.0], "base vertex is applied");
    }

    #[test]
    fn half_floats_decode() {
        assert_eq!(f16_to_f32(0x3C00), 1.0);
        assert_eq!(f16_to_f32(0x3800), 0.5);
        assert_eq!(f16_to_f32(0xC000), -2.0);
        assert_eq!(f16_to_f32(0x0000), 0.0);
        assert!((f16_to_f32(0x0001) - 5.96e-8).abs() < 1e-9, "smallest subnormal");
        assert!(f16_to_f32(0x7C00).is_infinite());
    }

    /// The vertex colours of every row of an accessor over `bytes`.
    fn colours_of(bytes: &[u8], comps: usize, ctype: u64, normalized: bool) -> Vec<[f32; 4]> {
        let stride = comps * comp_size(ctype).unwrap();
        let a = Accessor {
            bytes,
            stride,
            count: bytes.len() / stride,
            comps,
            ctype,
            normalized,
        };
        read_colours(&a, &(0..a.count).collect::<Vec<_>>())
    }

    #[test]
    fn half_float_vertex_colours_are_read() {
        // Asobo's COLOR_0: 16-bit half floats flagged not normalised.
        let halves: Vec<u8> = [15360u16, 14336, 0, 15360].iter().flat_map(|h| h.to_le_bytes()).collect();
        assert_eq!(colours_of(&halves, 4, 5123, false), [[1.0, 0.5, 0.0, 1.0]]);
        // The spec's forms: floats as they are, a VEC3 opaque.
        let floats: Vec<u8> = [0.25f32, 0.5, 0.75].iter().flat_map(|f| f.to_le_bytes()).collect();
        assert_eq!(colours_of(&floats, 3, 5126, false), [[0.25, 0.5, 0.75, 1.0]]);
        // Normalised integers divided by their largest value.
        assert_eq!(colours_of(&[255, 0, 51, 255], 4, 5121, true), [[1.0, 0.0, 0.2, 1.0]]);
        let shorts: Vec<u8> = [65535u16, 0, 65535].iter().flat_map(|s| s.to_le_bytes()).collect();
        assert_eq!(colours_of(&shorts, 3, 5123, true), [[1.0, 0.0, 1.0, 1.0]]);
        // A row the accessor does not hold is white, not black.
        let a = Accessor {
            bytes: &halves,
            stride: 8,
            count: 1,
            comps: 4,
            ctype: 5123,
            normalized: false,
        };
        assert_eq!(read_colours(&a, &[0, 5]), [[1.0, 0.5, 0.0, 1.0], [1.0; 4]]);
    }

    #[test]
    fn byte_colours_without_the_normalised_flag_are_divided_by_255() {
        // The spec requires the flag on unsigned byte colours; read as 0 to
        // 255 they would all count as white.
        let json = serde_json::json!({
            "bufferViews": [{"buffer": 0, "byteOffset": 0, "byteLength": 8}],
            "accessors": [{"bufferView": 0, "componentType": 5121, "count": 2, "type": "VEC4"}]
        });
        let bin = [255u8, 0, 51, 255, 102, 102, 102, 128];
        let a = accessor(&json, &bin, 0).unwrap();
        assert!(!a.normalized, "no flag given");
        assert_eq!(read_colours(&a, &[0, 1]), [[1.0, 0.0, 0.2, 1.0], [0.4, 0.4, 0.4, 128.0 / 255.0]]);
    }

    #[test]
    fn primitives_sharing_a_colour_pool_take_their_own_colours() {
        // As Frankfurt packs them: one vertex pool and one index list for two
        // primitives, each finding its share by StartIndex and
        // BaseVertexIndex. Vertices 0 to 2 are red padding no primitive uses;
        // the first primitive starts at index 3 on vertex 6 (grey 0.6), the
        // second at index 6 on vertex 3 (grey 0.2), both indexing 0, 1, 2.
        let corner = |x: f32| [[x, 0.0, 0.0], [x + 1.0, 0.0, 0.0], [x, 0.0, -1.0]];
        let positions: Vec<[f32; 3]> = [0.0, 50.0, 100.0].into_iter().flat_map(corner).collect();
        let colours = [[0.9, 0.1, 0.1, 1.0], [0.2, 0.2, 0.2, 1.0], [0.6, 0.6, 0.6, 1.0]];
        let mut bin = Vec::new();
        for p in &positions {
            for c in p {
                bin.extend_from_slice(&c.to_le_bytes());
            }
        }
        let co = bin.len();
        for c in colours.iter().flat_map(|&c| [c; 3]) {
            for x in c {
                bin.extend_from_slice(&f32_to_f16(x).to_le_bytes());
            }
        }
        let io = bin.len();
        for i in [0u16, 1, 2, 0, 1, 2, 0, 1, 2, 0] {
            bin.extend_from_slice(&i.to_le_bytes()); // the last is padding
        }
        let json = format!(
            r#"{{"asset":{{"version":"2.0"}},"scene":0,"scenes":[{{"nodes":[0]}}],"nodes":[{{"mesh":0}}],
            "materials":[{{"name":"wall"}}],
            "meshes":[{{"primitives":[
              {{"attributes":{{"POSITION":0,"COLOR_0":1}},"indices":2,"material":0,
                "extras":{{"ASOBO_primitive":{{"BaseVertexIndex":6,"StartIndex":3,"PrimitiveCount":1,"VertexCount":3}}}}}},
              {{"attributes":{{"POSITION":0,"COLOR_0":1}},"indices":2,"material":0,
                "extras":{{"ASOBO_primitive":{{"BaseVertexIndex":3,"StartIndex":6,"PrimitiveCount":1,"VertexCount":3}}}}}}]}}],
            "buffers":[{{"byteLength":{bl}}}],
            "bufferViews":[{{"buffer":0,"byteOffset":0,"byteLength":{co}}},
              {{"buffer":0,"byteOffset":{co},"byteLength":{cl}}},
              {{"buffer":0,"byteOffset":{io},"byteLength":18}}],
            "accessors":[{{"bufferView":0,"componentType":5126,"count":9,"type":"VEC3"}},
              {{"bufferView":1,"componentType":5123,"normalized":false,"count":9,"type":"VEC4"}},
              {{"bufferView":2,"componentType":5123,"count":9,"type":"SCALAR"}}]}}"#,
            bl = bin.len(),
            cl = io - co
        );
        let m = load_glb(&pack_glb(json, bin)).unwrap();
        assert_eq!(m.meshes.len(), 2);
        let first = &m.meshes[0];
        assert_eq!(first.vertices[0].pos, [100.0, 0.0, 0.0], "the first primitive's own vertices");
        assert_eq!(m.materials[first.material].base_color_factor, [level(0.6), level(0.6), level(0.6), 1.0]);
        let second = &m.meshes[1];
        assert_eq!(second.vertices[0].pos, [50.0, 0.0, 0.0]);
        assert_eq!(m.materials[second.material].base_color_factor, [level(0.2), level(0.2), level(0.2), 1.0]);
    }

    /// A GLB with one primitive per entry of `prims`: triangles on the
    /// material of that index in `materials` (a JSON array; texture 0 is
    /// `WALL.PNG.DDS`), each given by its corners' vertex colours, laid 2 m
    /// apart along X and facing up. The colours are written as Asobo writes
    /// them: COLOR_0 VEC4 of half floats flagged not normalised.
    fn coloured_glb(materials: &str, prims: &[(usize, Vec<[[f32; 4]; 3]>)]) -> Vec<u8> {
        const STRIDE: usize = 32;
        let (mut verts, mut idx) = (Vec::new(), Vec::new());
        let (mut accessors, mut primitives) = (Vec::new(), Vec::new());
        let (mut first_vertex, mut x) = (0usize, 0.0f32);
        for (material, tris) in prims {
            let first_index = idx.len() / 2;
            for (k, tri) in tris.iter().enumerate() {
                let corners = [[x, 0.0, 0.0], [x + 1.0, 0.0, 0.0], [x, 0.0, -1.0]];
                x += 2.0;
                for (p, c) in corners.iter().zip(tri) {
                    for f in p.iter().chain(&[0.0, 1.0, 0.0]) {
                        verts.extend_from_slice(&f.to_le_bytes());
                    }
                    for f in c {
                        verts.extend_from_slice(&f32_to_f16(*f).to_le_bytes());
                    }
                }
                for i in 0..3 {
                    idx.extend_from_slice(&((k * 3 + i) as u16).to_le_bytes());
                }
            }
            let count = tris.len() * 3;
            let a = accessors.len();
            for (offset, ctype, kind) in [(0, 5126, "VEC3"), (12, 5126, "VEC3"), (24, 5123, "VEC4")] {
                accessors.push(format!(
                    r#"{{"bufferView":0,"byteOffset":{},"componentType":{ctype},"normalized":false,"count":{count},"type":"{kind}"}}"#,
                    first_vertex * STRIDE + offset
                ));
            }
            accessors.push(format!(
                r#"{{"bufferView":1,"byteOffset":{},"componentType":5123,"count":{count},"type":"SCALAR"}}"#,
                first_index * 2
            ));
            primitives.push(format!(
                r#"{{"attributes":{{"POSITION":{a},"NORMAL":{},"COLOR_0":{}}},"indices":{},"material":{material}}}"#,
                a + 1,
                a + 2,
                a + 3
            ));
            first_vertex += count;
        }
        let io = verts.len();
        let mut bin = verts;
        bin.extend_from_slice(&idx);
        while bin.len() % 4 != 0 {
            bin.push(0);
        }
        let json = format!(
            r#"{{"asset":{{"version":"2.0"}},"scene":0,"scenes":[{{"nodes":[0]}}],"nodes":[{{"mesh":0}}],
            "materials":{materials},
            "textures":[{{"source":0}}],
            "images":[{{"uri":"WALL.PNG.DDS"}}],
            "meshes":[{{"name":"coloured","primitives":[{}]}}],
            "buffers":[{{"byteLength":{bl}}}],
            "bufferViews":[{{"buffer":0,"byteOffset":0,"byteLength":{io},"byteStride":{STRIDE}}},{{"buffer":0,"byteOffset":{io},"byteLength":{il}}}],
            "accessors":[{}]}}"#,
            primitives.join(","),
            accessors.join(","),
            bl = bin.len(),
            il = idx.len()
        );
        pack_glb(json, bin)
    }

    /// One triangle with every corner of colour `c`.
    fn flat(c: [f32; 4]) -> [[f32; 4]; 3] {
        [c; 3]
    }

    /// The untextured, two-sided material "wall" with a base colour factor of
    /// white at alpha `alpha`: every flat vertex colour tints it.
    fn wall(alpha: f32) -> String {
        format!(
            r#"[{{"name":"wall","doubleSided":true,"pbrMetallicRoughness":{{"baseColorFactor":[1,1,1,{alpha}]}}}}]"#
        )
    }

    /// A colour as quantised for a tint (see `triangle_tints`).
    fn level(c: f32) -> f32 {
        (c * 31.0).round() / 31.0
    }

    #[test]
    fn a_flat_vertex_colour_tints_a_copy_of_the_material() {
        let m = load_glb(&coloured_glb(&wall(1.0), &[(0, vec![flat([0.5, 0.5, 0.5, 1.0]); 2])])).unwrap();
        assert_eq!(m.materials.len(), 3, "wall, the default material and one copy");
        assert_eq!(m.meshes.len(), 1);
        let (original, copy) = (&m.materials[0], &m.materials[m.meshes[0].material]);
        assert_ne!(m.meshes[0].material, 0);
        assert_eq!(original.base_color_factor, [1.0; 4], "the original stays for other primitives");
        // 0.5 quantised to 32 levels is 16/31, which the whole pack shares.
        assert_eq!(copy.base_color_factor, [level(0.5), level(0.5), level(0.5), 1.0]);
        assert!((copy.base_color_factor[0] - 0.5).abs() <= 0.5 / 31.0);
        assert_eq!(copy.name, "wall", "rules that go by the name see the material");
        let same_but_colour = Material {
            base_color_factor: original.base_color_factor,
            ..copy.clone()
        };
        assert_eq!(&same_but_colour, original);
        assert_eq!(m.meshes[0].name, "coloured");
        assert_eq!(m.triangle_count(), 2);
    }

    #[test]
    fn a_flat_vertex_colour_does_not_recolour_a_textured_material() {
        let material = r#"[{"name":"painted atlas","pbrMetallicRoughness":{"baseColorTexture":{"index":0}}}]"#;
        let m = load_glb(&coloured_glb(material, &[(0, vec![flat([0.5, 0.5, 0.5, 1.0]); 2])])).unwrap();
        assert_eq!(m.meshes.len(), 1);
        assert_eq!(m.meshes[0].material, 0, "textured COLOR_0 does not create a material variant");
        let original = &m.materials[m.meshes[0].material];
        assert_eq!(original.base_color.as_deref(), Some("WALL.PNG.DDS"));
        assert_eq!(original.base_color_factor, [1.0; 4], "textured material RGB factor remains untouched");
        assert_eq!(original.name, "painted atlas");
    }

    #[test]
    fn near_white_vertex_colours_change_nothing() {
        let m = load_glb(&coloured_glb(&wall(1.0), &[(0, vec![flat([0.95, 0.92, 0.9, 1.0]); 2])])).unwrap();
        assert_eq!(m.materials.len(), 2, "no copy");
        assert_eq!(m.meshes.len(), 1);
        assert_eq!(m.meshes[0].material, 0);
    }

    #[test]
    fn white_triangles_beside_tinted_ones_keep_their_material() {
        let tris = vec![flat([1.0; 4]), flat([0.2, 0.3, 0.4, 1.0]), flat([1.0; 4])];
        let m = load_glb(&coloured_glb(&wall(1.0), &[(0, tris)])).unwrap();
        assert_eq!(m.materials.len(), 3);
        let on = |material: usize| {
            m.meshes.iter().filter(|x| x.material == material).map(|x| x.indices.len() / 3).sum::<usize>()
        };
        assert_eq!((on(0), on(2)), (2, 1));
        assert_eq!(m.materials[2].base_color_factor, [level(0.2), level(0.3), level(0.4), 1.0]);
    }

    #[test]
    fn two_flat_colours_split_a_primitive() {
        let (gold, grey) = ([0.70, 0.46, 0.01, 1.0], [0.61, 0.62, 0.64, 1.0]);
        let tris = vec![flat(gold), flat(grey), flat(gold), flat(grey)];
        let m = load_glb(&coloured_glb(&wall(1.0), &[(0, tris)])).unwrap();
        assert_eq!(m.meshes.len(), 2);
        assert_eq!(m.materials.len(), 4, "two copies");
        assert!(m.meshes.iter().all(|x| x.indices.len() == 6 && x.material >= 2 && x.name == "coloured"));
        assert_eq!(m.meshes.iter().map(|x| x.indices.len()).sum::<usize>(), 12, "every index kept");
        // Each keeps only the vertices its triangles use.
        assert!(m.meshes.iter().all(|x| x.vertices.len() == 6));
        let mut tints: Vec<[f32; 4]> = m.meshes.iter().map(|x| m.materials[x.material].base_color_factor).collect();
        tints.sort_by(|a, b| a[0].total_cmp(&b[0]));
        assert_eq!(tints, [[level(0.61), level(0.62), level(0.64), 1.0], [level(0.70), level(0.46), level(0.01), 1.0]]);
    }

    #[test]
    fn varying_vertex_colours_leave_the_primitive_alone() {
        // A painted gradient: the colour changes across each triangle, from
        // 0.1 to 0.8 over eight; one colour a triangle would show facets.
        let grey = |c: f32| [c, c, c, 1.0];
        let gradient: Vec<_> = (1..=8)
            .map(|k| {
                let c = k as f32 / 10.0;
                [grey(c), grey(c + 0.1), grey(c)]
            })
            .collect();
        let m = load_glb(&coloured_glb(&wall(1.0), &[(0, gradient)])).unwrap();
        assert_eq!(m.materials.len(), 2, "no copies");
        assert_eq!(m.meshes.len(), 1);
        assert_eq!(m.meshes[0].material, 0);
        assert_eq!(m.triangle_count(), 8);
    }

    #[test]
    fn many_flat_colours_in_one_primitive_are_split() {
        // Frankfurt's logo primitive holds 17 flat colours: parts of many
        // colours merged into one primitive, each part flat.
        let colours = (1..=6).map(|k| flat([k as f32 / 10.0, 0.2, 0.3, 1.0])).collect();
        let m = load_glb(&coloured_glb(&wall(1.0), &[(0, colours)])).unwrap();
        assert_eq!(m.materials.len(), 2 + 6);
        assert_eq!(m.meshes.len(), 6);
        assert!(m.meshes.iter().all(|x| x.material >= 2 && x.indices.len() == 3));
    }

    #[test]
    fn seams_between_flat_parts_do_not_stop_the_split() {
        // Twenty flat triangles, and one whose corners join the two colours:
        // within the share of seams allowed, it takes its mean colour.
        let (dark, light) = ([0.2, 0.2, 0.2, 1.0], [0.6, 0.6, 0.6, 1.0]);
        let mut tris = vec![flat(dark); 10];
        tris.extend(vec![flat(light); 10]);
        tris.push([dark, light, light]);
        let m = load_glb(&coloured_glb(&wall(1.0), &[(0, tris.clone())])).unwrap();
        assert_eq!(m.materials.len(), 2 + 3, "dark, light and the seam's mean");
        assert_eq!(m.triangle_count(), 21);
        // Two such seams in twenty-two triangles are a gradient.
        tris.push([light, dark, dark]);
        let m = load_glb(&coloured_glb(&wall(1.0), &[(0, tris)])).unwrap();
        assert_eq!(m.materials.len(), 2, "left as it was");
    }

    #[test]
    fn vertex_tints_per_material_are_capped() {
        // Twelve greys by level of 31 in four primitives, three each: eight
        // with three triangles and four rarer ones with one, each a level
        // from one of the eight.
        let grey = |l: u8| flat([f32::from(l) / 31.0, f32::from(l) / 31.0, f32::from(l) / 31.0, 1.0]);
        let prim = |a: u8, b: u8, rare: u8| (0, vec![grey(a), grey(a), grey(a), grey(b), grey(b), grey(b), grey(rare)]);
        let prims = [prim(1, 4, 2), prim(7, 10, 12), prim(13, 16, 20), prim(19, 22, 24)];
        let m = load_glb(&coloured_glb(&wall(1.0), &prims)).unwrap();
        assert_eq!(m.materials.len(), 2 + MAX_VERTEX_TINTS, "eight copies at most");
        let mut on: BTreeMap<u32, usize> = BTreeMap::new();
        for x in &m.meshes {
            let l = (m.materials[x.material].base_color_factor[0] * 31.0).round() as u32;
            *on.entry(l).or_default() += x.indices.len() / 3;
        }
        // The rarer colours drawn in the nearest kept one: 2 in 1, 12 in 13,
        // 20 in 19 and 24 in 22.
        let want: BTreeMap<u32, usize> = [(1, 4), (4, 3), (7, 3), (10, 3), (13, 4), (16, 3), (19, 4), (22, 4)].into();
        assert_eq!(on, want);
    }

    #[test]
    fn clones_share_one_copy_per_quantised_colour() {
        let prims = [(0, vec![flat([0.5, 0.5, 0.5, 1.0])]), (0, vec![flat([0.505, 0.505, 0.505, 1.0])])];
        let m = load_glb(&coloured_glb(&wall(1.0), &prims)).unwrap();
        assert_eq!(m.materials.len(), 3, "one copy");
        assert_eq!(m.meshes.len(), 2);
        assert!(m.meshes.iter().all(|x| x.material == 2));
    }

    #[test]
    fn vertex_colour_alpha_is_ignored() {
        let m = load_glb(&coloured_glb(&wall(0.8), &[(0, vec![flat([0.5, 0.5, 0.5, 0.3])])])).unwrap();
        assert_eq!(m.materials.len(), 3);
        assert_eq!(m.materials[m.meshes[0].material].base_color_factor[3], 0.8);
        let m = load_glb(&coloured_glb(&wall(1.0), &[(0, vec![flat([1.0, 1.0, 1.0, 0.3])])])).unwrap();
        assert_eq!(m.materials.len(), 2, "white at any alpha tints nothing");
    }

    #[test]
    fn only_untextured_vertex_colours_become_solid_material_variants() {
        // A textured wall, textured blended glass and an untextured part,
        // each with a grey vertex colour, and the wall once more in gold.
        // The two textured materials keep their RGB and source atlas intact.
        let materials = r#"[{"name":"wall","pbrMetallicRoughness":{"baseColorTexture":{"index":0}}},
            {"name":"facade glass","alphaMode":"BLEND","pbrMetallicRoughness":{"baseColorTexture":{"index":0}}},
            {"name":"plain"}]"#;
        let (grey, gold) = ([0.5, 0.5, 0.5, 1.0], [0.70, 0.46, 0.01, 1.0]);
        let prims = [(0, vec![flat(grey)]), (1, vec![flat(grey)]), (2, vec![flat(grey)]), (0, vec![flat(gold)])];
        let m = load_glb(&coloured_glb(materials, &prims)).unwrap();
        assert_eq!(m.materials.len(), 4 + 1, "only the untextured plain material gets a solid colour variant");
        let on: Vec<(&str, [f32; 4])> = m
            .meshes
            .iter()
            .map(|x| (m.materials[x.material].name.as_str(), m.materials[x.material].base_color_factor))
            .collect();
        let g = level(0.5);
        assert_eq!(on[0], ("wall", [1.0; 4]), "textured wall colour factor is not changed");
        assert_eq!(on[1], ("facade glass", [1.0; 4]), "textured glass colour factor is not changed");
        assert_eq!(on[2], ("plain", [g, g, g, 1.0]), "untextured solid colour is retained");
        assert_eq!(on[3], ("wall", [1.0; 4]), "textured vertex colour does not create a gold copy");
    }

    #[test]
    fn loads_asobo_packing_and_bakes_transforms() {
        let m = load_glb(&asobo_triangle("")).unwrap();
        assert_eq!(m.meshes.len(), 1);
        let v = &m.meshes[0].vertices;
        assert_eq!(v[1].pos, [11.0, 0.0, 0.0], "node translation is baked in");
        assert!((v[0].normal[1] - 1.0).abs() < 1e-6, "i8 normals are signed-normalised");
        assert!(
            (v[0].uv[0] - 0.25).abs() < 1e-3 && (v[0].uv[1] - 0.75).abs() < 1e-3,
            "UVs are half floats"
        );
        assert_eq!(m.meshes[0].indices, vec![0, 1, 2]);
        let mat = &m.materials[0];
        assert_eq!(
            mat.base_color.as_deref(),
            Some("GATE_ALBD.PNG.KTX2"),
            "author path stripped"
        );
        assert_eq!(mat.alpha, AlphaMode::Mask);
        assert!(mat.double_sided);
        assert_eq!(m.triangle_count(), 1);
    }

    #[test]
    fn invisible_materials_are_skipped() {
        let m = load_glb(&asobo_triangle(r#","extensions":{"ASOBO_material_invisible":{}}"#)).unwrap();
        assert!(m.meshes.is_empty());
        assert!(m.warnings.iter().any(|w| w.contains("invisible")));
    }

    #[test]
    fn mirroring_transforms_flip_winding() {
        let mut glb = asobo_triangle("");
        // Rewrite the node to mirror X, byte for byte so the binary chunk and all
        // lengths stay intact.
        let from = br#""translation":[10,0,0]"#;
        let to = br#""scale":[-1,1,1]      "#;
        let at = glb.windows(from.len()).position(|w| w == from).unwrap();
        glb[at..at + from.len()].copy_from_slice(to);
        let m = load_glb(&glb).unwrap();
        assert_eq!(m.meshes[0].indices, vec![0, 2, 1]);
    }

    #[test]
    fn garbage_is_rejected_cleanly() {
        assert!(matches!(
            load_glb(b"not a glb at all, just text"),
            Err(ModelError::NotGlb)
        ));
        let mut glb = asobo_triangle("");
        glb.truncate(glb.len() - 30);
        assert!(load_glb(&glb).is_err());
    }

    /// Load every GLB in `MSFS2XP_GLB_DIR` (real models extracted from a library).
    #[test]
    #[ignore]
    fn real_models_load() {
        let Ok(dir) = std::env::var("MSFS2XP_GLB_DIR") else {
            return;
        };
        let (mut ok, mut tris) = (0, 0);
        for entry in std::fs::read_dir(&dir).unwrap().filter_map(Result::ok) {
            let bytes = std::fs::read(entry.path()).unwrap();
            let m = load_glb(&bytes).unwrap_or_else(|e| panic!("{}: {e}", entry.path().display()));
            assert!(m
                .meshes
                .iter()
                .all(|x| x.vertices.iter().all(|v| v.pos.iter().all(|c| c.is_finite()))));
            tris += m.triangle_count();
            ok += 1;
        }
        eprintln!("{ok} models, {tris} triangles");
    }

    #[test]
    fn msfs_uv_tiling_repeats_the_texture() {
        let glb = asobo_triangle(r#","extensions":{"ASOBO_material_UV_options":{"UVTilingU":10.0,"UVTilingV":4.0}}"#);
        let m = load_glb(&glb).unwrap();
        let uv = m.meshes[0].vertices[0].uv;
        assert!((uv[0] - 2.5).abs() < 1e-2 && (uv[1] - 3.0).abs() < 1e-2, "{uv:?}");
    }

    #[test]
    fn khr_texture_rotation_all_quarter_turns_keep_the_specified_direction() {
        let cases = [
            (0.0, [1.0, 0.0]),
            (std::f32::consts::FRAC_PI_2, [0.0, -1.0]),
            (std::f32::consts::PI, [-1.0, 0.0]),
            (3.0 * std::f32::consts::FRAC_PI_2, [0.0, 1.0]),
        ];
        for (rotation, expected) in cases {
            let got = transform_uv([1.0, 0.0], [1.0, 1.0], rotation, [0.0, 0.0]);
            assert!((got[0] - expected[0]).abs() < 1e-5, "rotation {rotation}: {got:?}");
            assert!((got[1] - expected[1]).abs() < 1e-5, "rotation {rotation}: {got:?}");
        }
    }

    #[test]
    fn khr_texture_rotation_positive_quarter_turn_matches_khronos_matrix() {
        // KHR_texture_transform defines M = T * R * S. For positive pi/2,
        // R maps (u, v) to (v, -u) in glTF's top-left UV coordinate system.
        let got = transform_uv(
            [0.25, 0.75],
            [2.0, 4.0],
            std::f32::consts::FRAC_PI_2,
            [1.0, -2.0],
        );
        assert!((got[0] - 4.0).abs() < 1e-5, "{got:?}");
        assert!((got[1] + 2.5).abs() < 1e-5, "{got:?}");
    }

    #[test]
    fn msfs_uv_rotation_uses_the_khronos_uv_matrix_and_runs_after_tiling() {
        // The fixture UV is [0.25, 0.75]. Scale it to [0.5, 3.0], then apply
        // the Khronos matrix: +90° maps it to [3.0, -0.5] before offset.
        let glb = asobo_triangle(
            r#","extensions":{"ASOBO_material_UV_options":{"UVTilingU":2.0,"UVTilingV":4.0,"UVOffsetU":1.0,"UVOffsetV":-2.0,"UVRotation":1.5707963267948966}}"#,
        );
        let m = load_glb(&glb).unwrap();
        assert!((m.materials[0].uv_rotation - std::f32::consts::FRAC_PI_2).abs() < 1e-6);
        let uv = m.meshes[0].vertices[0].uv;
        assert!((uv[0] - 4.0).abs() < 1e-5 && (uv[1] + 2.5).abs() < 1e-5, "{uv:?}");
    }

    #[test]
    fn khr_texture_transform_selects_its_uv_set_and_overrides_texture_info() {
        // baseColorTexture asks for UV1, but KHR_texture_transform overrides
        // that with UV0 and applies its own scale, Khronos +90-degree rotation,
        // and offset before the identity ASOBO material-wide transform.
        let glb = asobo_triangle_with_base_colour_texture(
            r#""index":0,"texCoord":1,"extensions":{"KHR_texture_transform":{"texCoord":0,"scale":[2.0,4.0],"rotation":1.5707963267948966,"offset":[1.0,-2.0]}}"#,
            "",
        );
        let m = load_glb(&glb).unwrap();
        let uv = m.meshes[0].vertices[0].uv;
        assert!((uv[0] - 4.0).abs() < 1e-5 && (uv[1] + 2.5).abs() < 1e-5, "{uv:?}");
    }

    #[test]
    fn base_colour_texture_can_select_texcoord_one() {
        let glb = asobo_triangle_with_base_colour_texture(r#""index":0,"texCoord":1"#, "");
        let m = load_glb(&glb).unwrap();
        let uv = m.meshes[0].vertices[0].uv;
        assert!((uv[0] - 0.8).abs() < 1e-5 && (uv[1] - 0.2).abs() < 1e-5, "{uv:?}");
    }

    #[test]
    fn blend_gbuffer_decals_are_geometry_decals() {
        // Asobo's exporter writes geometry decals as
        // ASOBO_material_blend_gbuffer (Dubai: 94 materials, 39 of them
        // blending no colour, like Golden Mile's "NormalDetail_01").
        let glb = asobo_triangle(r#","extensions":{"ASOBO_material_blend_gbuffer":{"enabled":true,"baseColorBlendFactor":0.0}}"#);
        let m = load_glb(&glb).unwrap();
        assert!(m.meshes.is_empty(), "no colour, nothing drawn");
        assert!(m.warnings.iter().any(|w| w.contains("invisible")));
        let glb = asobo_triangle(r#","extensions":{"ASOBO_material_blend_gbuffer":{"enabled":true,"baseColorBlendFactor":1.0}}"#);
        let m = load_glb(&glb).unwrap();
        assert_eq!(m.meshes.len(), 1);
        assert!(m.materials[0].decal, "drawn above its surface");
    }

    #[test]
    fn decals_blend_only_part_of_their_colour() {
        // A BLEND decal lays its colour over the surface at
        // baseColorBlendFactor, so its alpha is scaled by it.
        let json = serde_json::json!({});
        for ext in ["ASOBO_material_blend_gbuffer", "ASOBO_material_geometry_decal"] {
            let blend = serde_json::json!({
                "alphaMode": "BLEND",
                "pbrMetallicRoughness": {"baseColorFactor": [1.0, 0.5, 0.25, 0.8]},
                "extensions": {ext: {"baseColorBlendFactor": 0.5}}
            });
            let (mat, hidden) = material(&json, &blend);
            assert!(!hidden && mat.decal, "{ext}");
            assert_eq!(mat.base_color_factor, [1.0, 0.5, 0.25, 0.4], "{ext}");
        }
        let plain = serde_json::json!({
            "alphaMode": "BLEND",
            "pbrMetallicRoughness": {"baseColorFactor": [1.0, 0.5, 0.25, 0.8]}
        });
        assert_eq!(material(&json, &plain).0.base_color_factor[3], 0.8, "not a decal");
    }

    #[test]
    fn metallic_and_roughness_factors_are_read() {
        let json = serde_json::json!({});
        let m = serde_json::json!({"pbrMetallicRoughness": {"metallicFactor": 0.5, "roughnessFactor": 0.25}});
        let (mat, _) = material(&json, &m);
        assert_eq!((mat.metallic_factor, mat.roughness_factor), (0.5, 0.25));
        let (mat, _) = material(&json, &serde_json::json!({"pbrMetallicRoughness": {}}));
        assert_eq!((mat.metallic_factor, mat.roughness_factor), (1.0, 1.0), "glTF defaults");
    }

    #[test]
    fn normal_texture_scale_is_read() {
        // The Dubai Freezone's "Windows" ride a glass normal map at 3%.
        let json = serde_json::json!({"textures": [{"source": 0}], "images": [{"uri": "MAT_GLASS_NORMAL_01.PNG.DDS"}]});
        let m = serde_json::json!({"normalTexture": {"index": 0, "scale": 0.03}});
        let (mat, _) = material(&json, &m);
        assert_eq!((mat.normal.as_deref(), mat.normal_scale), (Some("MAT_GLASS_NORMAL_01.PNG.DDS"), 0.03));
        let (mat, _) = material(&json, &serde_json::json!({"normalTexture": {"index": 0}}));
        assert_eq!(mat.normal_scale, 1.0, "glTF's default");
        assert_eq!(material(&json, &serde_json::json!({})).0.normal_scale, 1.0, "no normal map");
    }

    #[test]
    fn emissive_factors_are_read_per_channel() {
        // OMAA's "emis org": an emissiveFactor and no emissiveTexture, in
        // MSFS's nits-like range above 1.
        let json = serde_json::json!({});
        let (mat, _) = material(&json, &serde_json::json!({"emissiveFactor": [100.0, 55.835, 0.0]}));
        assert_eq!(mat.emissive_factor, [100.0, 55.835, 0.0]);
        assert_eq!((mat.emissive.as_deref(), mat.emissive_strength), (None, 100.0));
        let (mat, _) = material(&json, &serde_json::json!({}));
        assert_eq!(mat.emissive_factor, [0.0; 3], "glTF's default is black");
    }

    #[test]
    fn the_day_night_switch_is_read() {
        // OMAA's "emis white" carries ASOBO_material_day_night_switch.
        let json = serde_json::json!({});
        let switched = serde_json::json!({
            "emissiveFactor": [61.9, 91.5, 100.0],
            "extensions": {"ASOBO_material_day_night_switch": {}}
        });
        assert!(material(&json, &switched).0.day_night_switch);
        let plain = serde_json::json!({"emissiveFactor": [61.9, 91.5, 100.0]});
        assert!(!material(&json, &plain).0.day_night_switch);
    }

    #[test]
    fn parallax_window_materials_are_read() {
        // EDDF's office windows: OFFICEBUILDINGS_TILE_WINDOWS_001 over the
        // 4 x 4 room atlas OFFICE_PARALLAX_001, a room a quarter of the
        // window texture's UV unit each way.
        let json = serde_json::json!({
            "textures": [{"source": 0}, {"extensions": {"MSFT_texture_dds": {"source": 1}}}],
            "images": [{"uri": "TEXTURE\\WINDOW.PNG.DDS"}, {"uri": "TEXTURE\\ROOMS.PNG.DDS"}]
        });
        let parallax = |ext: Value| {
            let m = serde_json::json!({
                "pbrMetallicRoughness": {"baseColorTexture": {"index": 0}},
                "extensions": {"ASOBO_material_parallax_window": ext}
            });
            let mat = material(&json, &m).0;
            assert!(mat.parallax_window, "the flag is set whenever the extension is present");
            mat.parallax
        };
        let office = parallax(serde_json::json!({
            "parallaxScale": 0.5,
            "roomSizeXScale": 0.25,
            "roomSizeYScale": 0.5,
            "roomNumberXY": 2.0,
            "corridor": false,
            "behindWindowMapTexture": {"index": 1}
        }));
        let want = Parallax {
            behind: "ROOMS.PNG.DDS".into(),
            rooms: [2.0, 2.0],
            room_size: [0.25, 0.5],
            corridor: false,
        };
        assert_eq!(office, Some(want));
        // Only roomNumberXY given (EDDF's PARALLAX-OFFICE-SMALL): rooms one
        // UV unit each way; a corridor is read.
        let small = parallax(serde_json::json!({
            "parallaxScale": 0.51,
            "roomNumberXY": 2.0,
            "corridor": true,
            "behindWindowMapTexture": {"index": 1}
        }));
        let want = Parallax {
            behind: "ROOMS.PNG.DDS".into(),
            rooms: [2.0, 2.0],
            room_size: [1.0, 1.0],
            corridor: true,
        };
        assert_eq!(small, Some(want));
        // One room size given (EDDF's 25 office windows with only the
        // height): the other is the same.
        let tall = parallax(serde_json::json!({
            "roomNumberXY": 4.0,
            "roomSizeYScale": 0.25,
            "behindWindowMapTexture": {"index": 1}
        }));
        assert_eq!(tall.map(|p| (p.rooms, p.room_size)), Some(([4.0, 4.0], [0.25, 0.25])));
        // No rooms to draw without a behind-window texture (2 of EDDF's 193).
        assert_eq!(parallax(serde_json::json!({"parallaxScale": 1.0, "roomNumberXY": 1.0})), None);
        let plain = serde_json::json!({"pbrMetallicRoughness": {"baseColorTexture": {"index": 0}}});
        assert_eq!(material(&json, &plain).0.parallax, None);
    }

    #[test]
    fn a_parallax_window_without_a_room_texture_is_still_a_parallax_window() {
        // Banana Island's Marriott towers: the extension with its room
        // settings and no behindWindowMapTexture, MASK over a glass texture
        // whose alpha is 0.15 everywhere. No rooms to draw, but no cut-out
        // either.
        let json = serde_json::json!({
            "textures": [{"extensions": {"MSFT_texture_dds": {"source": 0}}}],
            "images": [{"uri": "..\\..\\TEXTURES\\GLASS_FS_ALBD.PNG.KTX2"}]
        });
        let m = serde_json::json!({
            "name": "Parallax", "alphaMode": "MASK",
            "pbrMetallicRoughness": {"baseColorTexture": {"index": 0}},
            "extensions": {"ASOBO_material_parallax_window": {"parallaxScale": 0.4, "roomNumberXY": 4.0, "roomSizeXScale": 0.25, "roomSizeYScale": 0.25}}
        });
        let (mat, _) = material(&json, &m);
        assert!(mat.parallax_window && mat.parallax.is_none(), "{mat:?}");
        assert_eq!(mat.alpha, AlphaMode::Mask);
        let plain = serde_json::json!({"pbrMetallicRoughness": {"baseColorTexture": {"index": 0}}});
        assert!(!material(&json, &plain).0.parallax_window);
    }

    /// Whether `m` loads as glass, with `json` holding its textures.
    fn is_glass(json: &Value, m: Value) -> bool {
        material(json, &m).0.glass
    }

    #[test]
    fn numbered_glass_extensions_are_glass() {
        // UDYZ's 25 terminal glass materials are ASOBO_material_windshield_v3.
        let json = serde_json::json!({});
        for ext in [
            "ASOBO_material_windshield_v3",
            "ASOBO_material_glass_v2",
            "ASOBO_material_kitty_glass_v10",
            "ASOBO_material_windshield",
        ] {
            for alpha in ["BLEND", "MASK", "OPAQUE"] {
                let m = serde_json::json!({"name": "Terminal_ARR", "alphaMode": alpha, "extensions": {ext: {}}});
                assert!(is_glass(&json, m), "{ext} {alpha}");
            }
        }
        for ext in ["ASOBO_material_windshield_v", "ASOBO_material_windshield_vx", "ASOBO_material_glassy"] {
            let m = serde_json::json!({"name": "Terminal_ARR", "alphaMode": "BLEND", "extensions": {ext: {}}});
            assert!(!is_glass(&json, m), "{ext}");
        }
    }

    #[test]
    fn blended_materials_named_as_glass_are_glass() {
        // OMAA's "MSFS_glass_opacity.001" has no glass extension.
        let json = serde_json::json!({});
        for name in [
            "MSFS_glass_opacity.001",
            "Wind Shield",
            "WINDSHIELD_2",
            "Window_01",
            "VIDRIO_LARGO",
            "verre_bleu",
            "Vitrage",
            "Steklo",
        ] {
            assert!(is_glass(&json, serde_json::json!({"name": name, "alphaMode": "BLEND"})), "{name}");
        }
        for name in ["chainlink_fence", "pane", "mirror", "Material #213"] {
            assert!(!is_glass(&json, serde_json::json!({"name": name, "alphaMode": "BLEND"})), "{name}");
        }
    }

    #[test]
    fn blended_materials_on_a_glass_texture_are_glass() {
        // OMAA's jetway glass is "Material #213" on INI_OMAA_JETWAY_GLASS_ALBD.DDS.
        let json = serde_json::json!({
            "textures": [{"source": 0}],
            "images": [{"uri": "TEXTURE\\INI_OMAA_JETWAY_GLASS_ALBD.DDS"}]
        });
        let m = serde_json::json!({
            "name": "Material #213",
            "alphaMode": "BLEND",
            "pbrMetallicRoughness": {"baseColorTexture": {"index": 0}}
        });
        assert!(is_glass(&json, m));
    }

    #[test]
    fn only_blended_undecorated_materials_are_glass_by_name() {
        let json = serde_json::json!({});
        let dirt = serde_json::json!({
            "name": "glass_dirt",
            "alphaMode": "BLEND",
            "extensions": {"ASOBO_material_blend_gbuffer": {"enabled": true, "baseColorBlendFactor": 1.0}}
        });
        assert!(!is_glass(&json, dirt), "a decal on glass");
        for alpha in ["MASK", "OPAQUE"] {
            assert!(!is_glass(&json, serde_json::json!({"name": "window", "alphaMode": alpha})), "{alpha}");
        }
        assert!(!is_glass(&json, serde_json::json!({"name": "window"})), "OPAQUE by default");
    }

    #[test]
    fn decals_that_paint_no_colour_are_left_out() {
        let glb = asobo_triangle(r#","extensions":{"ASOBO_material_geometry_decal":{"baseColorBlendFactor":0.0}}"#);
        assert!(load_glb(&glb).unwrap().meshes.is_empty());
        let glb = asobo_triangle(r#","extensions":{"ASOBO_material_geometry_decal":{}}"#);
        assert_eq!(load_glb(&glb).unwrap().meshes.len(), 1, "ordinary decals stay");
    }

    /// Four corners of a flat quad.
    type Quad = [[f32; 3]; 4];

    /// A GLB with one primitive per entry of `prims`: quads on the material of
    /// that index in `materials` (a JSON array), each drawn as two triangles.
    /// A quad's corners run counter-clockwise seen from the side it faces,
    /// and its f32 normals point that way.
    fn quads_glb(materials: &str, prims: &[(usize, Vec<Quad>)]) -> Vec<u8> {
        let prims: Vec<_> = prims.iter().map(|(m, q)| (*m, [0.0, 0.0], q.clone())).collect();
        quads_glb_mapped(materials, &prims)
    }

    /// [`quads_glb`] with each primitive's texture shifted by the given UV:
    /// the texture is laid flat over x and y, 5 m by 12 m, so quads of one
    /// shift show the same texels where they overlap. Texture 0 is the tyre
    /// marks of UUEE's ground layer.
    fn quads_glb_mapped(materials: &str, prims: &[(usize, [f32; 2], Vec<Quad>)]) -> Vec<u8> {
        const STRIDE: usize = 32;
        let (mut verts, mut idx) = (Vec::new(), Vec::new());
        let (mut accessors, mut primitives) = (Vec::new(), Vec::new());
        let mut first_vertex = 0usize;
        for (material, shift, quads) in prims {
            let first_index = idx.len() / 2;
            for q in quads {
                let [a, b, c] = [q[0], q[1], q[2]];
                let (u, v) = ([b[0] - a[0], b[1] - a[1], b[2] - a[2]], [c[0] - a[0], c[1] - a[1], c[2] - a[2]]);
                let n = [u[1] * v[2] - u[2] * v[1], u[2] * v[0] - u[0] * v[2], u[0] * v[1] - u[1] * v[0]];
                let len = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
                let base = (verts.len() / STRIDE - first_vertex) as u16;
                for p in q {
                    let uv = [p[0] / 5.0 + shift[0], p[1] / 12.0 + shift[1]];
                    for c in p.iter().chain(&n.map(|x| x / len)).chain(&uv) {
                        verts.extend_from_slice(&c.to_le_bytes());
                    }
                }
                for i in [0u16, 1, 2, 0, 2, 3] {
                    idx.extend_from_slice(&(base + i).to_le_bytes());
                }
            }
            let (count, n_idx) = (quads.len() * 4, quads.len() * 6);
            let a = accessors.len();
            for (offset, kind) in [(0, "VEC3"), (12, "VEC3"), (24, "VEC2")] {
                accessors.push(format!(
                    r#"{{"bufferView":0,"byteOffset":{},"componentType":5126,"count":{count},"type":"{kind}"}}"#,
                    first_vertex * STRIDE + offset
                ));
            }
            accessors.push(format!(
                r#"{{"bufferView":1,"byteOffset":{},"componentType":5123,"count":{n_idx},"type":"SCALAR"}}"#,
                first_index * 2
            ));
            primitives.push(format!(
                r#"{{"attributes":{{"POSITION":{a},"NORMAL":{},"TEXCOORD_0":{}}},"indices":{},"material":{material}}}"#,
                a + 1,
                a + 2,
                a + 3
            ));
            first_vertex += count;
        }
        let io = verts.len();
        let mut bin = verts;
        bin.extend_from_slice(&idx);
        while bin.len() % 4 != 0 {
            bin.push(0);
        }
        let json = format!(
            r#"{{"asset":{{"version":"2.0"}},"scene":0,"scenes":[{{"nodes":[0]}}],"nodes":[{{"mesh":0}}],
            "materials":{materials},
            "textures":[{{"source":0}}],
            "images":[{{"uri":"UUEE_GND_TIRES_DIRT.PNG.DDS"}}],
            "meshes":[{{"primitives":[{}]}}],
            "buffers":[{{"byteLength":{bl}}}],
            "bufferViews":[{{"buffer":0,"byteOffset":0,"byteLength":{io},"byteStride":{STRIDE}}},{{"buffer":0,"byteOffset":{io},"byteLength":{il}}}],
            "accessors":[{}]}}"#,
            primitives.join(","),
            accessors.join(","),
            bl = bin.len(),
            il = idx.len()
        );
        pack_glb(json, bin)
    }

    /// A pane 5 m wide in the plane z = `z`, from `y0` up to `y1`, facing +Z.
    fn pane(y0: f32, y1: f32, z: f32) -> Quad {
        [[0.0, y0, z], [5.0, y0, z], [5.0, y1, z], [0.0, y1, z]]
    }

    /// The same pane facing the other way.
    fn turned(mut q: Quad) -> Quad {
        q.reverse();
        q
    }

    /// UUEE Terminal C's outer glass, a wall and a masked fence.
    const GLASS_WALL_FENCE: &str = r#"[
        {"name":"TERMINALC_szkloOUT","alphaMode":"BLEND","extensions":{"ASOBO_material_kitty_glass":{}}},
        {"name":"wall"},
        {"name":"fence","alphaMode":"MASK"}]"#;

    fn triangles(m: &Mesh) -> usize {
        m.indices.len() / 3
    }

    /// Lowest and highest y of the corners of a mesh's triangles in the plane z = 0.
    fn y_span_at_z0(m: &Mesh) -> (f32, f32) {
        m.indices
            .iter()
            .map(|&i| m.vertices[i as usize].pos)
            .filter(|p| p[2] == 0.0)
            .fold((f32::MAX, f32::MIN), |(lo, hi), p| (lo.min(p[1]), hi.max(p[1])))
    }

    #[test]
    fn coplanar_duplicate_glass_panes_draw_once() {
        // Drzewiecki's UUEE Terminal C (TERMINALC_szkloOUT) models its outer
        // glass twice in one primitive: a full-height pane and, exactly in its
        // plane and facing the same way, one pane per floor. MSFS blends both
        // without writing depth, so they only look a little darker; X-Plane
        // z-fights them into flickering diagonal stripes. The full pane stays.
        let full = pane(4.977, 16.957, 0.0);
        let glass = vec![full, pane(5.961, 10.828, 0.0), pane(11.838, 16.957, 0.0), pane(5.961, 10.828, 0.01)];
        let m = load_glb(&quads_glb(GLASS_WALL_FENCE, &[(0, glass), (1, vec![full]), (2, vec![full, full])])).unwrap();
        assert_eq!(triangles(&m.meshes[0]), 4, "the full pane and the pane 1 cm in front of it");
        assert_eq!(y_span_at_z0(&m.meshes[0]), (4.977, 16.957), "the full pane is the one kept");
        assert_eq!(triangles(&m.meshes[1]), 2, "an opaque copy of the glass is left alone");
        assert_eq!(triangles(&m.meshes[2]), 4, "masked surfaces write depth in MSFS too; left alone");

        // Of two identical panes exactly one is drawn.
        let m = load_glb(&quads_glb(GLASS_WALL_FENCE, &[(0, vec![full, full])])).unwrap();
        assert_eq!(triangles(&m.meshes[0]), 2);
        assert_eq!(m.meshes[0].vertices.len(), 4, "the dropped copy's corners go with it");

        // A pane facing the other way in the same plane shows from the other side.
        let m = load_glb(&quads_glb(GLASS_WALL_FENCE, &[(0, vec![full, turned(full)])])).unwrap();
        assert_eq!(triangles(&m.meshes[0]), 4);
    }

    #[test]
    fn glass_covered_by_another_primitive_of_its_material_draws_once() {
        // The per-floor panes may come first, and in a primitive of their own.
        let floors = vec![pane(5.961, 10.828, 0.0), pane(11.838, 16.957, 0.0)];
        let glb = quads_glb(GLASS_WALL_FENCE, &[(0, floors), (0, vec![pane(4.977, 16.957, 0.0)])]);
        let m = load_glb(&glb).unwrap();
        assert_eq!((triangles(&m.meshes[0]), triangles(&m.meshes[1])), (0, 2));
        assert_eq!(y_span_at_z0(&m.meshes[1]), (4.977, 16.957));
    }

    /// The tyre marks of UUEE's ground layer, on texture 0 of `quads_glb_mapped`.
    const TYRE_MARKS: &str = r#"[
        {"name":"UUEE_Tires_dirt_24","alphaMode":"BLEND","pbrMetallicRoughness":{"baseColorTexture":{"index":0}}}]"#;

    #[test]
    fn overlapping_decals_showing_different_texels_are_all_kept() {
        // UUEE's ground layer lays 12,500 tyre marks (UUEE_Tires_dirt_24) over
        // one another in one plane, each showing its own part of the texture:
        // none is drawn twice. Only a copy showing the same texels goes.
        let mark = pane(0.0, 12.0, 0.0);
        let glb = quads_glb_mapped(
            TYRE_MARKS,
            &[(0, [0.0, 0.0], vec![mark]), (0, [0.5, 0.0], vec![mark]), (0, [0.0, 0.0], vec![mark])],
        );
        let m = load_glb(&glb).unwrap();
        assert!(m.materials[0].base_color.is_some());
        assert_eq!(m.meshes.iter().map(triangles).collect::<Vec<_>>(), vec![0, 2, 2]);
    }

    #[test]
    fn grid_footprints_follow_long_diagonal_strips() {
        // A painted line on UUEE's ground layer: 100 m long at 45 degrees and
        // 20 cm wide, in 1 m cells (in the middle of a layer, which it would
        // otherwise also file under the next). Its bounding box holds 5,000.
        let q = [[0.0, 0.0, 0.5], [70.0, 70.0, 0.5], [-0.14, 0.14, 0.5]];
        let cells = footprint(q, 1.0, 1e-3, 1 << 16).unwrap();
        assert!(cells.len() < 400, "{} cells", cells.len());
        for i in 0..=50 {
            for j in 0..=50 - i {
                let [a, b] = [f64::from(i) / 50.0, f64::from(j) / 50.0];
                let p: V3 = std::array::from_fn(|k| q[0][k] * (1.0 - a - b) + q[1][k] * a + q[2][k] * b);
                let at = p.map(|x| x.floor() as i32);
                assert!(cells.contains(&at), "{p:?} is in no cell");
            }
        }
        assert!(footprint(q, 1.0, 1e-3, 100).is_none(), "too many cells to file");
    }

    #[test]
    fn doubled_glass_is_found_on_any_heading_and_slope_far_from_the_origin() {
        // UUEE's doubled panes stand about 250 m from the model's origin, on
        // every heading, where f32 corners are rounded to about 0.02 mm.
        for slope in [0.0f64, 12.0, 33.0] {
            for heading in (0..360).step_by(5).map(f64::from) {
                let (h, s) = (heading.to_radians(), slope.to_radians());
                let place = |q: Quad| {
                    q.map(|p| {
                        let [x, y, z] = p.map(f64::from);
                        // Lean back about X, then turn about Y, then move out.
                        let (y, z) = (y * s.cos() - z * s.sin(), y * s.sin() + z * s.cos());
                        let (x, z) = (x * h.cos() + z * h.sin(), -x * h.sin() + z * h.cos());
                        [(x + 250.0) as f32, (y + 5.0) as f32, (z - 240.0) as f32]
                    })
                };
                let full = place(pane(4.977, 16.957, 0.0));
                let glass = vec![
                    full,
                    place(pane(5.961, 10.828, 0.0)),
                    place(pane(11.838, 16.957, 0.0)),
                    place(pane(5.961, 10.828, 0.01)),
                    place(turned(pane(4.977, 16.957, 0.0))),
                ];
                let m = load_glb(&quads_glb(GLASS_WALL_FENCE, &[(0, glass), (1, vec![full])])).unwrap();
                let got = (triangles(&m.meshes[0]), triangles(&m.meshes[1]));
                assert_eq!(got, (6, 2), "heading {heading}, slope {slope}");
            }
        }
    }

    /// A quad given in X-Plane object axes, as the converted OBJ lists it
    /// (X and Z negated), in model axes.
    fn from_xplane(q: Quad) -> Quad {
        q.map(|[x, y, z]| [-x, y, -z])
    }

    /// Tuwaiq Designs' OBBI terminal (`bahrainairportmainterm`, LOD1): the
    /// inner faces of the two walls of a 26 m portal frame on its two-sided
    /// roof base material, each with its twin back to back with it, as the
    /// converted OBJ lists them. At x = 27.061 the twin reaches 8 mm further
    /// along z; at x = -1.3074 the face reaches 3.8 cm further, and the
    /// twin is split along the other diagonal.
    const OBBI_TWINS: [Quad; 4] = [
        [
            [27.0610, -1.5619, 169.2392],
            [27.0610, -1.5619, 159.279],
            [27.0610, 24.6080, 159.279],
            [27.0610, 24.6080, 169.2391],
        ],
        [
            [27.0610, 24.6080, 159.271],
            [27.0610, -1.5620, 159.271],
            [27.0610, -1.5619, 169.2392],
            [27.0610, 24.6080, 169.2391],
        ],
        [
            [-1.3074, 24.6080, 158.7903],
            [-1.3074, 24.6080, 169.2391],
            [-1.3074, -1.5619, 169.2392],
            [-1.3074, -1.5620, 158.7904],
        ],
        [
            [-1.3074, -1.5619, 158.8286],
            [-1.3074, -1.5619, 169.2392],
            [-1.3074, 24.6080, 169.2391],
            [-1.3074, 24.6080, 158.8286],
        ],
    ];

    /// Two-sided materials: OBBI's opaque roof base, blended glass and a
    /// masked fence.
    const TWO_SIDED: &str = r#"[
        {"name":"roofbaseforcheckingthingbahrainairport","doubleSided":true,"pbrMetallicRoughness":{"baseColorTexture":{"index":0}}},
        {"name":"glassvisibleroofbahrainairport","alphaMode":"BLEND","doubleSided":true,"extensions":{"ASOBO_material_glass":{}}},
        {"name":"fence","alphaMode":"MASK","doubleSided":true},
        {"name":"wall"}]"#;

    /// Each triangle of a model's meshes, by the X-Plane x of its first
    /// corner, with whether its material is two-sided.
    fn sides_by_x(m: &Model) -> Vec<(f32, bool)> {
        let mut out: Vec<(f32, bool)> = m
            .meshes
            .iter()
            .flat_map(|mesh| {
                let two_sided = m.materials[mesh.material].double_sided;
                mesh.indices.chunks_exact(3).map(move |t| (-mesh.vertices[t[0] as usize].pos[0], two_sided))
            })
            .collect();
        out.sort_by(|a, b| a.0.total_cmp(&b.0));
        out
    }

    #[test]
    fn back_to_back_double_sided_faces_are_culled() {
        // Every face of OBBI's portal frame is modelled twice back to back on
        // one two-sided material. MSFS lights a two-sided face's back as its
        // front; X-Plane draws both faces from either side at one depth and
        // lights the one turned away dark, so the frame flickers dark. Drawn
        // one-sided, each shows its own lit front. A lone two-sided face,
        // with nothing behind it, stays two-sided.
        let lone = [[60.0, 0.0, 150.0], [60.0, 0.0, 140.0], [60.0, 10.0, 140.0], [60.0, 10.0, 150.0]];
        let mut quads = OBBI_TWINS.to_vec();
        quads.push(lone);
        let quads: Vec<Quad> = quads.into_iter().map(from_xplane).collect();
        let m = load_glb(&quads_glb(TWO_SIDED, &[(0, quads)])).unwrap();
        let x = |x: f32| (x * 1e4).round() / 1e4;
        let sides: Vec<(f32, bool)> = sides_by_x(&m).into_iter().map(|(p, s)| (x(p), s)).collect();
        let mut want = vec![(-1.3074, false); 4];
        want.extend([(27.061, false); 4]);
        want.extend([(60.0, true); 2]);
        assert_eq!(sides, want);
        let (twins, lone) = (m.meshes.iter().find(|m| m.indices.len() == 24).unwrap(), &m.meshes[0]);
        let (culled, kept) = (&m.materials[twins.material], &m.materials[lone.material]);
        assert_eq!(culled, &Material { double_sided: false, ..kept.clone() }, "otherwise the same material");
        assert_eq!(split_by_texture(&m, false, |_| false).len(), 1, "so they share one object");

        // In the object every face is culled: the twins as they are, and the
        // lone two-sided face written both ways.
        let all: Vec<usize> = (0..m.meshes.len()).collect();
        let obj = write_obj8(&m, &all, &ObjOptions::default());
        let (mut corners, mut idx, mut cull, mut drawn) = (Vec::new(), Vec::new(), true, Vec::new());
        for line in obj.lines() {
            let w: Vec<&str> = line.split_whitespace().collect();
            match w.first().copied() {
                Some("VT") => corners.push(w[1].parse::<f32>().unwrap()),
                Some("IDX10" | "IDX") => idx.extend(w[1..].iter().map(|i| i.parse::<usize>().unwrap())),
                Some("ATTR_cull") => cull = true,
                Some("ATTR_no_cull") => cull = false,
                Some("TRIS") => {
                    let [first, count] = [w[1], w[2]].map(|n| n.parse::<usize>().unwrap());
                    drawn.extend(idx[first..first + count].chunks_exact(3).map(|t| (x(corners[t[0]]), !cull)));
                }
                _ => {}
            }
        }
        drawn.sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut want = want[..8].to_vec();
        want.extend([(60.0, false); 4]);
        assert_eq!(drawn, want, "{obj}");
    }

    #[test]
    fn double_sided_faces_facing_the_same_way_or_backed_by_glass_stay_double_sided() {
        // Only an opaque or masked face turned the other way shows what a
        // two-sided face's back would. The same face twice, facing the same
        // way, draws the same from both sides; glass behind a face is seen
        // through; and blended faces are left as they are.
        let face = from_xplane(OBBI_TWINS[0]);
        let away = turned(face);
        let m = load_glb(&quads_glb(TWO_SIDED, &[(0, vec![face, face]), (1, vec![away])])).unwrap();
        assert!(m.meshes.iter().all(|mesh| m.materials[mesh.material].double_sided), "same way, and glass");
        let m = load_glb(&quads_glb(TWO_SIDED, &[(1, vec![face, away])])).unwrap();
        assert!(sides_by_x(&m).iter().all(|&(_, two_sided)| two_sided), "blended twins");

        // Masked faces are culled like opaque ones, and a one-sided face of
        // another material backs a two-sided one as well as its twin would.
        let m = load_glb(&quads_glb(TWO_SIDED, &[(2, vec![face, away]), (3, vec![face]), (0, vec![away])])).unwrap();
        assert_eq!(m.triangle_count(), 8);
        assert!(sides_by_x(&m).iter().all(|&(_, two_sided)| !two_sided), "{:?}", sides_by_x(&m));
    }

    /// OBBI's WHITEBAHRAINAIRPORTCCCC roof, and the glTF validator's default
    /// material, which OBBI's terminal copies it onto.
    const WHITE_AND_DEFAULT: &str = r#"[
        {"name":"whitebahrainairportcccc","pbrMetallicRoughness":{"baseColorTexture":{"index":0}}},
        {"name":"glTFValidator_Added_Default_Material"},
        {"name":"glassvisiblemainbahrainairport","alphaMode":"BLEND","extensions":{"ASOBO_material_glass":{}}},
        {"name":"blackalumbahrainairport","pbrMetallicRoughness":{"baseColorFactor":[0.02,0.02,0.02,1]}},
        {"name":"GLTFVALIDATOR_ADDED_DEFAULT_MATERIAL.001"}]"#;

    /// One of OBBI's 338 m² roof panels (with the 275 m² one beside it), in
    /// X-Plane object axes, facing up.
    const OBBI_ROOF: Quad = [
        [508.7596, 16.9841, 129.5237],
        [482.3964, 16.9841, 129.5237],
        [487.3369, 16.9029, 155.2043],
        [508.7596, 16.9029, 155.2043],
    ];

    #[test]
    fn validator_default_copies_under_textured_faces_are_dropped() {
        // OBBI's terminal LOD1 copies 5,223 m² of its textured roof
        // (WHITEBAHRAINAIRPORTCCCC) onto "glTFValidator_Added_Default_Material",
        // the plain white material the Khronos glTF validator adds for
        // primitives without one. X-Plane z-fights the copy with the roof.
        // A copy lying on nothing else is all there is of that surface and
        // stays.
        let roof = from_xplane(OBBI_ROOF);
        let elsewhere = roof.map(|[x, y, z]| [x, y + 20.0, z]);
        let m = load_glb(&quads_glb(WHITE_AND_DEFAULT, &[(0, vec![roof]), (1, vec![roof, elsewhere])])).unwrap();
        assert_eq!((triangles(&m.meshes[0]), triangles(&m.meshes[1])), (2, 2));
        let (_, hi) = y_span(&m.meshes[1]);
        assert!(hi > 30.0, "the copy on the roof went, not the one elsewhere");
    }

    /// Lowest and highest y of the corners of a mesh's triangles.
    fn y_span(m: &Mesh) -> (f32, f32) {
        m.indices
            .iter()
            .map(|&i| m.vertices[i as usize].pos[1])
            .fold((f32::MAX, f32::MIN), |(lo, hi), y| (lo.min(y), hi.max(y)))
    }

    #[test]
    fn validator_default_copies_under_glass_go_but_not_under_plain_colours() {
        // OBBI also copies its main glass onto the default material, facing
        // either way (895 and 896 m²): that goes too. On an untextured
        // material it is not clear which surface the author meant, so both
        // stay. The name is matched in any case and with a number after it.
        let roof = from_xplane(OBBI_ROOF);
        let prims = [(2, vec![roof]), (1, vec![roof, turned(roof)]), (3, vec![roof]), (4, vec![roof])];
        let m = load_glb(&quads_glb(WHITE_AND_DEFAULT, &prims)).unwrap();
        assert_eq!(m.meshes.iter().map(triangles).collect::<Vec<_>>(), vec![2, 0, 2, 0]);
        let prims = [(3, vec![roof]), (1, vec![roof])];
        let m = load_glb(&quads_glb(WHITE_AND_DEFAULT, &prims)).unwrap();
        assert_eq!(m.meshes.iter().map(triangles).collect::<Vec<_>>(), vec![2, 2], "a plain colour");
        let named = |name: &str| Material { name: name.into(), ..Default::default() };
        assert!(!validator_default(&named("glTFValidator_Added_Default_Material_old")));
        let textured = Material { base_color: Some("A.PNG".into()), ..named("glTFValidator_Added_Default_Material") };
        assert!(!validator_default(&textured), "given a texture, it is the author's");
    }

    /// A mesh on material `material` of these corners (position and texture
    /// coordinates) and triangles.
    fn mesh_of(material: usize, corners: &[([f32; 3], [f32; 2])], indices: &[u32]) -> Mesh {
        Mesh {
            name: "m".into(),
            material,
            vertices: corners.iter().map(|&(pos, uv)| Vertex { pos, normal: [0.0, 0.0, 1.0], uv }).collect(),
            indices: indices.to_vec(),
            part: None,
        }
    }

    /// A model of these meshes on one textured opaque material.
    fn textured_model(meshes: Vec<Mesh>) -> Model {
        let facade = Material { name: "facade".into(), base_color: Some("FACADE.PNG.DDS".into()), ..Default::default() };
        Model { meshes, materials: vec![facade], ..Default::default() }
    }

    /// The corners of a mesh's triangles, triangle by triangle.
    fn corners_of(m: &Mesh) -> Vec<[f32; 3]> {
        m.indices.iter().map(|&i| m.vertices[i as usize].pos).collect()
    }

    /// The z of the corners of each mesh's triangles.
    fn z_of(m: &Model) -> Vec<Vec<f32>> {
        m.meshes.iter().map(|mesh| corners_of(mesh).iter().map(|p| p[2]).collect()).collect()
    }

    /// The HSBC logo on Riyadh's crystal towers (crystaltowerskafd_2.obj): in
    /// one primitive on one opaque material, a white square and, in its
    /// plane, a red triangle from its middle to its top edge (t4541) and one
    /// to 8 mm below its bottom edge (t4543), each on corners of its own and
    /// showing other texels. The vertex normals point to the side shown,
    /// about (0.999, 0, -0.048). Seen from there the corners run
    /// counter-clockwise, or clockwise as the model has them.
    fn hsbc_logo(clockwise: bool) -> Model {
        let [c0, c1, c2, c3] = [
            [93.4848, 123.6047, 22.3358],
            [93.4848, 130.416, 22.3358],
            [93.1164, 130.416, 15.5330],
            [93.1164, 123.6047, 15.5330],
        ];
        let apex = [93.3006, 127.0023, 18.9344];
        let (low_right, low_left) = ([93.4848, 123.5967, 22.3358], [93.1164, 123.5967, 15.5330]);
        let corners = [
            (c0, [0.25, 0.25]),
            (c3, [0.0, 0.25]),
            (c2, [0.0, 0.0]),
            (c1, [0.25, 0.0]),
            (apex, [0.625, 0.5]),
            (c2, [0.5, 0.75]),
            (c1, [0.75, 0.75]),
            (apex, [0.625, 0.5]),
            (low_right, [0.75, 0.25]),
            (low_left, [0.5, 0.25]),
        ];
        let mut indices = [0, 1, 2, 0, 2, 3, 4, 5, 6, 7, 8, 9];
        if clockwise {
            indices.chunks_exact_mut(3).for_each(<[u32]>::reverse);
        }
        let mut m = textured_model(vec![mesh_of(0, &corners, &indices)]);
        m.meshes[0].vertices.iter_mut().for_each(|v| v.normal = [0.999, 0.0, -0.048]);
        m
    }

    /// The triangles of a mesh, corner by corner.
    fn triangles_of(m: &Mesh) -> Vec<[V3; 3]> {
        corners_of(m).chunks_exact(3).map(|t| [t[0], t[1], t[2]].map(|p| p.map(f64::from))).collect()
    }

    /// A triangle's counter-clockwise side.
    fn counter_clockwise(t: [V3; 3]) -> V3 {
        Facet::new(0, 0, 0, t, [[0.0; 2]; 3]).unwrap().normal
    }

    /// The unit normal of the HSBC square's plane, across its edges, on the
    /// side its vertex normals point to.
    fn hsbc_normal() -> V3 {
        v_unit([6.8028, 0.0, -0.3684]).unwrap()
    }

    /// Lift the stickers of the HSBC logo: both reds must move 2 mm off the
    /// white square along `toward`, a unit normal of its plane, and the
    /// square must stay.
    fn assert_reds_lifted(mut m: Model, toward: V3) {
        let before = triangles_of(&m.meshes[0]);
        assert_eq!(lift_covered_stickers(&mut m), (2, 0));
        assert_eq!(m.triangle_count(), 4);
        let after = triangles_of(&m.meshes[0]);
        assert_eq!(after[..2], before[..2], "the white square stays");
        let area = |[a, b, c]: [V3; 3]| {
            let n = v_cross(v_sub(b, a), v_sub(c, a));
            v_dot(n, n).sqrt() / 2.0
        };
        for k in 2..4 {
            for j in 0..3 {
                let moved = v_sub(after[k][j], before[k][j]);
                assert!((0..3).all(|a| (moved[a] - toward[a] * 0.002).abs() < 2e-5), "triangle {k}: moved {moved:?}");
            }
            assert!((area(after[k]) - area(before[k])).abs() < 1e-3, "triangle {k}");
        }
    }

    #[test]
    fn stickers_are_lifted_off_the_face_they_lie_on() {
        // Nothing says which to draw on top, so X-Plane z-fights them. The
        // reds cover only part of the white and lie on it but for t4543's
        // 8 mm overhang, so they are lifted 2 mm off it, toward the side
        // X-Plane draws, the one their corners run clockwise from: here that
        // is against their normals.
        let m = hsbc_logo(false);
        let tris = triangles_of(&m.meshes[0]);
        let seen = |t: [V3; 3]| v_dot(counter_clockwise(t), [0.999, 0.0, -0.048]);
        assert!(tris.iter().all(|&t| seen(t) > 0.998), "all run counter-clockwise seen from the normals' side");
        // Of t4543's seven sample points, the three along its base lie off
        // the white.
        let face = |t: [V3; 3]| Facet::new(0, 0, 0, t, [[0.0; 2]; 3]).unwrap();
        let on_white = face(tris[3]).samples().iter().filter(|(p, _)| tris[..2].iter().any(|&w| face(w).holds(*p))).count();
        assert_eq!(on_white, 4);
        let back = hsbc_normal().map(|x| -x);
        assert_reds_lifted(m, back);
        // The same with no vertex normals.
        let mut m = hsbc_logo(false);
        m.meshes[0].vertices.iter_mut().for_each(|v| v.normal = [0.0; 3]);
        assert_reds_lifted(m, back);
    }

    #[test]
    fn stickers_are_lifted_toward_the_side_drawn() {
        // As the model has them, the logo's corners run clockwise seen from
        // the side its vertex normals point to, which is the side X-Plane
        // draws: the counter-clockwise side is its back.
        let m = hsbc_logo(true);
        let seen = |t: [V3; 3]| v_dot(counter_clockwise(t), [0.999, 0.0, -0.048]);
        assert!(triangles_of(&m.meshes[0]).iter().all(|&t| seen(t) < -0.998), "all run clockwise");
        assert_reds_lifted(m, hsbc_normal());
    }

    #[test]
    fn stickers_are_lifted_toward_the_side_drawn_not_their_normals() {
        // Vertex normals pointing to a face's back, the side its corners run
        // counter-clockwise from, do not change the side X-Plane draws.
        let mut m = hsbc_logo(true);
        m.meshes[0].vertices.iter_mut().for_each(|v| v.normal = [-0.999, 0.0, 0.048]);
        assert_reds_lifted(m, hsbc_normal());
    }

    #[test]
    fn a_trim_reaching_just_onto_a_face_is_not_lifted() {
        // A trim triangle 5 cm across reaches 5 mm onto a facade in its
        // plane: one of its sample points lies on the facade, the others 2
        // to 4.4 cm off it. It does not lie on the facade, so it stays.
        let at = |x: f32, y: f32, shift: f32| ([x, y, 0.0], [x / 5.0 + shift, y / 12.0]);
        let facade = [at(0.0, 0.0, 0.0), at(4.0, 0.0, 0.0), at(4.0, 4.0, 0.0), at(0.0, 4.0, 0.0)];
        let trim = [at(3.995, 1.0, 0.5), at(4.045, 0.97, 0.5), at(4.045, 1.03, 0.5)];
        let mut m = textured_model(vec![mesh_of(0, &facade, &[0, 1, 2, 0, 2, 3]), mesh_of(0, &trim, &[0, 1, 2])]);
        assert_eq!(lift_covered_stickers(&mut m), (0, 0));
        assert_eq!(z_of(&m), vec![vec![0.0; 6], vec![0.0; 3]]);
    }

    #[test]
    fn faces_of_the_validator_default_material_are_never_lifted() {
        // A plain colour copied onto the glTF validator's default material
        // (plain white, not the author's, see `validator_default`): the copy
        // is never lifted off the author's face, only the face off the copy.
        let panel = pane(0.0, 4.0, 0.0);
        for default in [1, 4] {
            let m = load_glb(&quads_glb(WHITE_AND_DEFAULT, &[(3, vec![panel]), (default, vec![panel])])).unwrap();
            assert_eq!(z_of(&m), vec![vec![0.0; 6]; 2], "the copy after the face, material {default}");
            let m = load_glb(&quads_glb(WHITE_AND_DEFAULT, &[(default, vec![panel]), (3, vec![panel])])).unwrap();
            assert_eq!(z_of(&m), vec![vec![0.0; 6], vec![-0.002; 6]], "the copy before the face, material {default}");
        }
    }

    /// A facade and a sign on one texture, blended shade, a decal, and the
    /// facade two-sided.
    const FACADE_AND_SIGNS: &str = r#"[
        {"name":"facade","pbrMetallicRoughness":{"baseColorTexture":{"index":0}}},
        {"name":"sign","pbrMetallicRoughness":{"baseColorTexture":{"index":0}}},
        {"name":"shade","alphaMode":"BLEND","pbrMetallicRoughness":{"baseColorTexture":{"index":0}}},
        {"name":"dirt","pbrMetallicRoughness":{"baseColorTexture":{"index":0}},"extensions":{"ASOBO_material_geometry_decal":{}}},
        {"name":"facade","doubleSided":true,"pbrMetallicRoughness":{"baseColorTexture":{"index":0}}}]"#;

    #[test]
    fn of_two_copies_showing_other_texels_the_later_is_lifted() {
        // Panes run counter-clockwise seen from +Z, so X-Plane draws their -Z
        // side and they are lifted down z.
        let panel = pane(0.0, 4.0, 0.0);
        let glb = quads_glb_mapped(FACADE_AND_SIGNS, &[(0, [0.0, 0.0], vec![panel]), (0, [0.5, 0.0], vec![panel])]);
        let m = load_glb(&glb).unwrap();
        assert_eq!(z_of(&m), vec![vec![0.0; 6], vec![-0.002; 6]]);
        assert!(m.warnings.iter().any(|w| w.starts_with("2 triangle(s)") && w.contains("lifted")), "{:?}", m.warnings);
    }

    #[test]
    fn a_sticker_is_lifted_off_a_finely_split_face() {
        // A sign over the middle of a facade of 4 x 4 quads on shared corners.
        // It comes first, so it is lifted for covering more of itself than
        // the facade does of itself, not for coming later.
        let at = |x: f32, y: f32, shift: f32| ([x, y, 0.0], [x / 5.0 + shift, y / 12.0]);
        let sign = [at(1.2, 1.2, 0.5), at(2.8, 1.2, 0.5), at(2.8, 2.8, 0.5), at(1.2, 2.8, 0.5)];
        let facade: Vec<_> = (0..25).map(|k| at((k % 5) as f32, (k / 5) as f32, 0.0)).collect();
        let cells: Vec<u32> = (0..4u32)
            .flat_map(|j| (0..4u32).map(move |i| j * 5 + i))
            .flat_map(|a| [a, a + 1, a + 6, a, a + 6, a + 5])
            .collect();
        let mut m = textured_model(vec![mesh_of(0, &sign, &[0, 1, 2, 0, 2, 3]), mesh_of(0, &facade, &cells)]);
        assert_eq!(lift_covered_stickers(&mut m), (2, 0));
        assert_eq!(z_of(&m), vec![vec![-0.002; 6], vec![0.0; 96]]);
    }

    #[test]
    fn copies_showing_the_same_texels_are_left_alone() {
        // Also when one is on a two-sided copy of the other's material: the
        // copies made one-sided for faces back to back are their material.
        let panel = pane(0.0, 4.0, 0.0);
        for material in [0, 4] {
            let glb = quads_glb_mapped(FACADE_AND_SIGNS, &[(0, [0.0, 0.0], vec![panel]), (material, [0.0, 0.0], vec![panel])]);
            let m = load_glb(&glb).unwrap();
            assert_eq!(z_of(&m), vec![vec![0.0; 6]; 2], "material {material}");
        }
    }

    #[test]
    fn blended_faces_and_decals_are_neither_lifted_nor_lifted_off() {
        let (panel, sign) = (pane(0.0, 4.0, 0.0), pane(1.0, 2.0, 0.0));
        let on_shade = [(2, [0.0, 0.0], vec![panel]), (0, [0.5, 0.0], vec![sign])];
        let decal = [(0, [0.0, 0.0], vec![panel]), (3, [0.5, 0.0], vec![sign])];
        for prims in [on_shade, decal] {
            let m = load_glb(&quads_glb_mapped(FACADE_AND_SIGNS, &prims)).unwrap();
            assert_eq!(z_of(&m), vec![vec![0.0; 6]; 2], "{prims:?}");
        }
    }

    #[test]
    fn faces_turned_the_other_way_are_not_lifted() {
        let (panel, sign) = (pane(0.0, 4.0, 0.0), pane(1.0, 2.0, 0.0));
        let prims = [(0, [0.0, 0.0], vec![panel]), (1, [0.5, 0.0], vec![turned(sign)])];
        let m = load_glb(&quads_glb_mapped(FACADE_AND_SIGNS, &prims)).unwrap();
        assert_eq!(z_of(&m), vec![vec![0.0; 6]; 2]);
    }

    #[test]
    fn corners_a_lifted_triangle_shares_stay_put_for_the_others() {
        // A sign's triangle over the facade shares an edge with one beside
        // it, off the facade and folded out of its plane: only the first is
        // lifted, on corners of its own.
        let at = |x: f32, y: f32, shift: f32| ([x, y, 0.0], [x / 5.0 + shift, y / 12.0]);
        let facade = [at(0.0, 0.0, 0.0), at(4.0, 0.0, 0.0), at(4.0, 4.0, 0.0), at(0.0, 4.0, 0.0)];
        let sign = [at(3.0, 1.0, 0.5), at(4.0, 1.0, 0.5), at(4.0, 2.0, 0.5), ([5.0, 1.0, 0.5], [1.5, 1.0 / 12.0])];
        let mut m = textured_model(vec![mesh_of(0, &facade, &[0, 1, 2, 0, 2, 3]), mesh_of(0, &sign, &[0, 1, 2, 1, 3, 2])]);
        assert_eq!(lift_covered_stickers(&mut m), (1, 0));
        let sign = &m.meshes[1];
        assert_eq!(corners_of(sign)[..3], [[3.0, 1.0, -0.002], [4.0, 1.0, -0.002], [4.0, 2.0, -0.002]]);
        assert_eq!(corners_of(sign)[3..], [[4.0, 1.0, 0.0], [5.0, 1.0, 0.5], [4.0, 2.0, 0.0]], "the neighbour's stay");
        assert_eq!(sign.vertices.len(), 6, "the two corners they share are copied");
        assert_eq!(z_of(&m)[0], vec![0.0; 6]);
    }

    /// The corners of a quad from (x0, y0) to (x1, y1) in the plane z = 0,
    /// counter-clockwise seen from +Z, with the texture of
    /// [`quads_glb_mapped`] shifted `shift` in u.
    fn flat_quad(x0: f32, y0: f32, x1: f32, y1: f32, shift: f32) -> [([f32; 3], [f32; 2]); 4] {
        let at = |x: f32, y: f32| ([x, y, 0.0], [x / 5.0 + shift, y / 12.0]);
        [at(x0, y0), at(x1, y0), at(x1, y1), at(x0, y1)]
    }

    #[test]
    fn stickers_overlapping_each_other_are_lifted_in_levels() {
        // Two pieces of a strip on a roof, overlapping by 0.5 m, each showing
        // texels of its own: both leave the roof, the later a level above the
        // earlier.
        let quad = [0, 1, 2, 0, 2, 3];
        let roof = flat_quad(0.0, 0.0, 4.0, 4.0, 0.0);
        let (first, second) = (flat_quad(0.5, 1.0, 2.5, 3.0, 0.5), flat_quad(2.0, 1.0, 3.5, 3.0, 0.25));
        let mut m = textured_model([roof, first, second].iter().map(|q| mesh_of(0, q, &quad)).collect());
        assert_eq!(lift_covered_stickers(&mut m), (4, 0));
        assert_eq!(z_of(&m), vec![vec![0.0; 6], vec![-0.002; 6], vec![-0.004; 6]]);
    }

    #[test]
    fn a_label_on_a_sticker_on_a_wall_is_lifted_a_level_above_the_sticker() {
        let quad = [0, 1, 2, 0, 2, 3];
        let wall = flat_quad(0.0, 0.0, 4.0, 4.0, 0.0);
        let sticker = flat_quad(1.0, 1.0, 3.0, 3.0, 0.5);
        let label = flat_quad(1.5, 1.5, 2.5, 2.5, 0.25);
        let mut m = textured_model([wall, sticker, label].iter().map(|q| mesh_of(0, q, &quad)).collect());
        assert_eq!(lift_covered_stickers(&mut m), (4, 0));
        assert_eq!(z_of(&m), vec![vec![0.0; 6], vec![-0.002; 6], vec![-0.004; 6]]);
    }

    #[test]
    fn corners_shared_across_lift_levels_are_copied() {
        // A label triangle on a sign shares a corner with it in one mesh, so
        // it is in the sign's patch and rises with it.
        let wall = flat_quad(0.0, 0.0, 4.0, 4.0, 0.0);
        let mut sign = flat_quad(1.0, 1.0, 3.0, 3.0, 0.5).to_vec();
        let at = |x: f32, y: f32| ([x, y, 0.0], [x / 5.0 + 0.25, y / 12.0]);
        sign.extend([at(2.8, 1.4), at(2.8, 2.2)]);
        let mut sign = mesh_of(0, &sign, &[0, 1, 2, 0, 2, 3, 0, 4, 5]);
        let mut m = textured_model(vec![mesh_of(0, &wall, &[0, 1, 2, 0, 2, 3]), sign.clone()]);
        assert_eq!(lift_covered_stickers(&mut m), (3, 0));
        assert_eq!(z_of(&m), vec![vec![0.0; 6], vec![-0.002; 9]]);
        assert_eq!(m.meshes[1].vertices.len(), 6);
        // Lifted a level above the sign, the label gets a copy of the corner.
        lift(&mut sign, &[(&[0, 1], 1), (&[2], 2)]);
        let mut want = vec![-0.002; 6];
        want.extend([-0.004; 3]);
        assert_eq!(corners_of(&sign).iter().map(|p| p[2]).collect::<Vec<_>>(), want);
        assert_eq!(sign.vertices.len(), 7, "the corner the label shares is copied");
    }

    #[test]
    fn a_label_listed_before_its_sticker_is_still_lifted_above_it() {
        // The sticker's patch has an arm reaching off the wall, so less of it
        // is covered than of the label, which beats it though it comes first.
        // The arm rises with the rest of the sticker.
        let quad = [0, 1, 2, 0, 2, 3];
        let label = flat_quad(1.5, 1.5, 2.5, 2.5, 0.25);
        let wall = flat_quad(0.0, 0.0, 3.5, 4.0, 0.0);
        let mut sticker = flat_quad(1.0, 1.0, 3.0, 3.0, 0.5).to_vec();
        sticker.push(([8.0, 1.0, 0.0], [8.0 / 5.0 + 0.5, 1.0 / 12.0]));
        let arm = [0, 1, 2, 0, 2, 3, 1, 4, 2];
        let mut m = textured_model(vec![mesh_of(0, &label, &quad), mesh_of(0, &wall, &quad), mesh_of(0, &sticker, &arm)]);
        assert_eq!(lift_covered_stickers(&mut m), (5, 0));
        assert_eq!(z_of(&m), vec![vec![-0.004; 6], vec![0.0; 6], vec![-0.002; 9]]);
    }

    #[test]
    fn panels_overlapping_their_neighbours_by_a_thin_band_are_not_lifted() {
        // Panels 1.76 m by 4.36 m, as on Riyadh's STC station, each showing
        // texels of its own and overlapping each neighbour by 8.8 cm, 5% of
        // its width. Inside a wall of them five sample points of a panel's
        // triangle lie on its neighbours, in a row four, but its centroid on
        // none: no panel lies on another.
        let (width, height, overlap) = (1.76, 4.36, 0.088);
        for rows in [1, 3] {
            let meshes = (0..rows * 3)
                .map(|k| {
                    let (x, y) = ((k % 3) as f32 * (width - overlap), (k / 3) as f32 * (height - overlap));
                    mesh_of(0, &flat_quad(x, y, x + width, y + height, k as f32 * 0.1), &[0, 1, 2, 0, 2, 3])
                })
                .collect();
            let mut m = textured_model(meshes);
            assert_eq!(lift_covered_stickers(&mut m), (0, 0), "{rows} row(s)");
            assert_eq!(z_of(&m), vec![vec![0.0; 6]; rows * 3]);
        }
    }

    #[test]
    fn a_sticker_is_lifted_whole_though_a_corner_hangs_off_its_base() {
        // One of a sign's two triangles reaches 3.5 m above the wall, so only
        // four of its sample points lie on it and it would not be lifted on
        // its own; its partner lies wholly on the wall. The sign is lifted
        // whole, and no step opens along its diagonal.
        let wall = flat_quad(0.0, 0.0, 4.0, 4.0, 0.0);
        let at = |x: f32, y: f32| ([x, y, 0.0], [x / 5.0 + 0.5, y / 12.0]);
        let sign = [at(1.0, 1.0), at(3.0, 1.0), at(3.0, 3.0), at(1.0, 7.5)];
        let quad = [0, 1, 2, 0, 2, 3];
        let mut m = textured_model(vec![mesh_of(0, &wall, &quad), mesh_of(0, &sign, &quad)]);
        let face = |t: [V3; 3]| Facet::new(0, 0, 0, t, [[0.0; 2]; 3]).unwrap();
        let walls = triangles_of(&m.meshes[0]);
        let on_wall = |t: [V3; 3]| face(t).samples().iter().filter(|(p, _)| walls.iter().any(|&w| face(w).holds(*p))).count();
        assert_eq!(triangles_of(&m.meshes[1]).into_iter().map(on_wall).collect::<Vec<_>>(), [7, 4]);
        assert_eq!(lift_covered_stickers(&mut m), (2, 0));
        assert_eq!(z_of(&m), vec![vec![0.0; 6], vec![-0.002; 6]]);
        assert_eq!(m.meshes[1].vertices.len(), 4, "the corners the two share move together");
    }

    #[test]
    fn stickers_stacked_on_stickers_rise_at_most_four_levels() {
        // Five stickers on a wall, each wholly on the one before and showing
        // other texels: each is lifted a level above the one under it, but
        // the fifth stays at the fourth level, 8 mm.
        let square = |a: f32, b: f32| [[a, a, 0.0], [b, a, 0.0], [b, b, 0.0], [a, b, 0.0]];
        let sizes = [(0.0, 10.0), (1.0, 9.0), (2.0, 8.0), (3.0, 7.0), (4.0, 6.0), (4.5, 5.5)];
        let prims: Vec<_> = sizes.iter().enumerate().map(|(k, &(a, b))| (0, [k as f32 * 0.1, 0.0], vec![square(a, b)])).collect();
        let m = load_glb(&quads_glb_mapped(FACADE_AND_SIGNS, &prims)).unwrap();
        let levels = [0.0, -0.002, -0.004, -0.006, -0.008, -0.008];
        assert_eq!(z_of(&m), levels.map(|z| vec![z; 6]));
        assert!(m.warnings.iter().any(|w| w.starts_with("10 triangle(s)") && w.ends_with(", 1 capped")), "{:?}", m.warnings);
    }

    /// A wall, and on it in a mesh of its own showing other texels a quad
    /// `length` by `width` whose corner only its second triangle uses is
    /// raised `off` out of the wall's plane.
    fn quad_on_a_wall(length: f32, width: f32, off: f32) -> Model {
        let quad = [0, 1, 2, 0, 2, 3];
        let wall = flat_quad(0.0, 0.0, 10.0, 10.0, 0.0);
        let mut sign = flat_quad(1.0, 1.0, 1.0 + length, 1.0 + width, 0.5);
        sign[3].0[2] = off;
        textured_model(vec![mesh_of(0, &wall, &quad), mesh_of(0, &sign, &quad)])
    }

    /// A triangle's clockwise side, the one X-Plane draws.
    fn clockwise(t: [V3; 3]) -> V3 {
        counter_clockwise(t).map(|x| -x)
    }

    #[test]
    fn a_quad_bent_by_rounding_is_lifted_whole() {
        // A strip 7.9 m by 3 cm, as on OBBI's terminal, with one corner 0.05
        // mm out of its plane, as f32 rounding leaves such strips 300 m from
        // the model's origin: its halves turn apart further than
        // `COPLANAR_COS` allows, so only the one in the wall's plane lies on
        // it. They are one patch all the same and rise together, each corner
        // once, 2 mm along the mean of the clockwise normals of the halves
        // using it.
        let mut m = quad_on_a_wall(7.9, 0.03, 5e-5);
        let before = triangles_of(&m.meshes[1]);
        let [a, b] = [before[0], before[1]].map(clockwise);
        let bend = 1.0 - v_dot(a, b);
        assert!(bend > 1.0 - COPLANAR_COS && bend < 1.0 - PATCH_COS, "1 - cos {bend}");
        assert!((7e-7..2e-6).contains(&bend), "1 - cos {bend}, as measured on OBBI");
        assert_eq!(lift_covered_stickers(&mut m), (2, 0));
        assert_eq!(m.meshes[1].vertices.len(), 4, "the corners the halves share move once");
        let after = triangles_of(&m.meshes[1]);
        assert_eq!((after[0][0], after[0][2]), (after[1][0], after[1][1]), "no step between the halves");
        let mean = v_unit([0, 1, 2].map(|k| a[k] + b[k])).unwrap();
        // The first half runs through the quad's corners 0, 1 and 2, the
        // second through 0, 2 and 3.
        for (t, k, n) in [(0, 0, mean), (0, 1, a), (0, 2, mean), (1, 0, mean), (1, 1, mean), (1, 2, b)] {
            let moved = v_sub(after[t][k], before[t][k]);
            assert!((0..3).all(|j| (moved[j] - n[j] * LIFT).abs() < 3e-7), "half {t}, corner {k}: moved {moved:?}");
        }
        assert_eq!(z_of(&m)[0], vec![0.0; 6], "the wall stays");
    }

    #[test]
    fn a_quad_folded_out_of_its_plane_is_lifted_only_where_it_lies_on_a_face() {
        // The strip with that corner 5 cm out of its plane is folded, and so
        // is a 6 m square: its halves turn apart by less than `PATCH_COS`
        // allows, but the corner lies 5 cm off the other half's plane. Each
        // half is a patch of its own, and only the one on the wall is lifted,
        // on copies of the corners it shares.
        let square = triangles_of(&quad_on_a_wall(6.0, 6.0, 0.05).meshes[1]);
        assert!(1.0 - v_dot(clockwise(square[0]), clockwise(square[1])) < 1.0 - PATCH_COS);
        for (length, width) in [(7.9, 0.03), (6.0, 6.0)] {
            let mut m = quad_on_a_wall(length, width, 0.05);
            let before = triangles_of(&m.meshes[1]);
            assert_eq!(lift_covered_stickers(&mut m), (1, 0), "{length} m by {width} m");
            let after = triangles_of(&m.meshes[1]);
            assert_eq!(z_of(&m), vec![vec![0.0; 6], vec![-0.002, -0.002, -0.002, 0.0, 0.0, 0.05]], "{length} m by {width} m");
            assert_eq!(after[1], before[1], "the folded half stays");
            assert_eq!(m.meshes[1].vertices.len(), 6, "the corners the halves share are copied");
        }
    }

    /// One channel of a test animation: its node, its path (`rotation`,
    /// `translation` or `scale`), and its key times and values.
    struct Chan {
        node: usize,
        path: &'static str,
        keys: Vec<(f32, Vec<f32>)>,
    }

    fn chan(node: usize, path: &'static str, keys: Vec<(f32, Vec<f32>)>) -> Chan {
        Chan { node, path, keys }
    }

    /// `glb` with its nodes replaced by `nodes` when given, with the
    /// animations `anims` (name, channels, interpolation) and the skins
    /// `skins` (a JSON array) added. The keys go in buffer views after its
    /// binary chunk.
    fn animated(glb: &[u8], nodes: Option<&str>, anims: &[(&str, Vec<Chan>)], skins: Option<&str>) -> Vec<u8> {
        animated_with(glb, nodes, anims, skins, "LINEAR")
    }

    fn animated_with(
        glb: &[u8],
        nodes: Option<&str>,
        anims: &[(&str, Vec<Chan>)],
        skins: Option<&str>,
        interpolation: &str,
    ) -> Vec<u8> {
        let (json, bin) = glb_chunks(glb).unwrap();
        let end = json.iter().rposition(|&c| c != 0 && c != b' ').map_or(0, |p| p + 1);
        let mut json: Value = serde_json::from_slice(&json[..end]).unwrap();
        let mut bin = bin.to_vec();
        if let Some(nodes) = nodes {
            json["nodes"] = serde_json::from_str(nodes).unwrap();
        }
        if let Some(skins) = skins {
            json["skins"] = serde_json::from_str(skins).unwrap();
        }
        let mut add = |json: &mut Value, data: Vec<f32>, kind: &str, count: usize| -> usize {
            while bin.len() % 4 != 0 {
                bin.push(0);
            }
            let offset = bin.len();
            for x in &data {
                bin.extend_from_slice(&x.to_le_bytes());
            }
            for key in ["bufferViews", "accessors"] {
                if !json[key].is_array() {
                    json[key] = Value::Array(Vec::new());
                }
            }
            let views = json["bufferViews"].as_array_mut().unwrap();
            views.push(serde_json::json!({"buffer":0,"byteOffset":offset,"byteLength":data.len() * 4}));
            let view = views.len() - 1;
            let accessors = json["accessors"].as_array_mut().unwrap();
            accessors.push(serde_json::json!({"bufferView":view,"componentType":5126,"count":count,"type":kind}));
            accessors.len() - 1
        };
        let mut animations = Vec::new();
        for (name, chans) in anims {
            let (mut channels, mut samplers) = (Vec::new(), Vec::new());
            for c in chans {
                let input = add(&mut json, c.keys.iter().map(|k| k.0).collect(), "SCALAR", c.keys.len());
                let kind = if c.path == "rotation" { "VEC4" } else { "VEC3" };
                let output = add(&mut json, c.keys.iter().flat_map(|k| k.1.clone()).collect(), kind, c.keys.len());
                channels.push(serde_json::json!({"sampler":samplers.len(),"target":{"node":c.node,"path":c.path}}));
                samplers.push(serde_json::json!({"input":input,"output":output,"interpolation":interpolation}));
            }
            animations.push(serde_json::json!({"name":name,"channels":channels,"samplers":samplers}));
        }
        json["animations"] = Value::Array(animations);
        json["buffers"] = serde_json::json!([{"byteLength": bin.len()}]);
        pack_glb(json.to_string(), bin)
    }

    /// A turn of `deg` degrees about the unit axis `u`, as glTF stores it.
    fn turn_of(u: [f32; 3], deg: f32) -> Vec<f32> {
        let h = (deg / 2.0).to_radians();
        vec![u[0] * h.sin(), u[1] * h.sin(), u[2] * h.sin(), h.cos()]
    }

    /// A whole turn about +Y in five keys a second apart.
    fn spin(node: usize) -> Chan {
        chan(node, "rotation", (0..5).map(|k| (k as f32, turn_of([0.0, 1.0, 0.0], 90.0 * k as f32))).collect())
    }

    const UP: [f32; 3] = [0.0, 1.0, 0.0];

    fn tri_glb(nodes: &str) -> Vec<u8> {
        mesh_glb(false, nodes, &[([0.0, 0.0, 0.0], UP), ([1.0, 0.0, 0.0], UP), ([0.0, 0.0, -1.0], UP)], &[0, 1, 2])
    }

    fn playing(glb: &[u8]) -> Model {
        load_glb_playing(glb, &["Spin".to_string()]).unwrap()
    }

    fn close(a: [f32; 3], b: [f32; 3]) -> bool {
        (0..3).all(|k| (a[k] - b[k]).abs() < 1e-4)
    }

    fn still(m: &Model) -> bool {
        m.parts.is_empty() && m.meshes.iter().all(|x| x.part.is_none()) && m.lights.iter().all(|l| l.part.is_none())
    }

    fn not_written(m: &Model) -> usize {
        m.warnings.iter().filter(|w| w.starts_with("self-playing animation not written")).count()
    }

    fn spinning_triangle() -> Vec<u8> {
        animated(&tri_glb(r#"[{"mesh":0,"translation":[1,2,3]}]"#), None, &[("Spin", vec![spin(0)])], None)
    }

    #[test]
    fn a_turning_node_becomes_a_part() {
        let glb = spinning_triangle();
        let m = playing(&glb);
        assert_eq!(m.parts.len(), 1, "{:?}", m.warnings);
        let p = &m.parts[0];
        assert_eq!(p.parent, None);
        assert_eq!(p.pivot, [1.0, 2.0, 3.0]);
        assert!(close(p.axis, [0.0, 1.0, 0.0]), "{p:?}");
        let turn: Vec<(f32, f32)> = p.turn.iter().map(|&(t, a)| ((t * 1e3).round() / 1e3, (a * 1e3).round() / 1e3)).collect();
        assert_eq!(turn, vec![(0.0, 0.0), (4.0, 360.0)], "{p:?}");
        assert!(p.slide.is_empty());
        assert_eq!(p.loop_s, 4.0);
        assert_eq!(m.meshes[0].part, Some(0));
        let plain = load_glb(&glb).unwrap();
        assert_eq!(m.meshes[0].vertices, plain.meshes[0].vertices, "vertices stay at the rest pose");
        assert_eq!(m.meshes[0].indices, plain.meshes[0].indices);
        assert_eq!(m.warnings, plain.warnings);
    }

    // ---- sim-clock drives (behaviour code) ----

    fn drives(period_s: f32, anims: Vec<AnimDrive>, hides: Vec<HideDrive>) -> ClockDrives {
        ClockDrives { period_s, step_s: 1.0 / 120.0, anims, hides, notes: Vec::new() }
    }

    fn hide(node: &str, kind: HideKind, hidden: Vec<(f32, f32)>) -> HideDrive {
        HideDrive { node: node.into(), kind, hidden }
    }

    fn anim(clip: &str, frames: &[f32]) -> AnimDrive {
        AnimDrive { clip: clip.into(), frames: frames.to_vec() }
    }

    fn clocked(glb: &[u8], clips: &[&str], c: &ClockDrives) -> Model {
        let clips: Vec<String> = clips.iter().map(|s| s.to_string()).collect();
        load_glb_clocked(glb, &clips, Some(c)).unwrap()
    }

    fn clock_not_written(m: &Model) -> Vec<&String> {
        m.warnings.iter().filter(|w| w.starts_with("behaviour clock not written")).collect()
    }

    const LIGHT: &str = r#""extensions":{"ASOBO_macro_light":{"cone_angle":360,"intensity":100}}"#;

    /// A clip "Hop" that slides node 0 one metre along +X in 2 s.
    fn hop_glb(nodes: &str) -> Vec<u8> {
        let hop = chan(0, "translation", vec![(0.0, vec![0.0; 3]), (2.0, vec![1.0, 0.0, 0.0])]);
        animated(&tri_glb(nodes), None, &[("Hop", vec![hop])], None)
    }

    #[test]
    fn a_drive_resamples_a_clip_at_its_frames() {
        let c = drives(4.0, vec![anim("Hop", &[0.0, 0.5, 1.0, 0.5, 0.0])], vec![]);
        let m = clocked(&hop_glb(r#"[{"mesh":0}]"#), &[], &c);
        assert_eq!(m.parts.len(), 1, "{:?}", m.warnings);
        let p = &m.parts[0];
        assert_eq!(p.slide.len(), 3, "{:?}", p.slide);
        assert!((p.slide[1].0 - 2.0).abs() < 1e-5 && close(p.slide[1].1, [1.0, 0.0, 0.0]), "{:?}", p.slide);
        assert!(close(p.slide[0].1, [0.0; 3]) && close(p.slide[2].1, [0.0; 3]), "{:?}", p.slide);
        assert!((p.loop_s - 4.0).abs() < 1e-5, "no closing key is added: {:?}", p.slide);
        assert!(p.turn.is_empty() && p.hidden.is_empty());
        assert_eq!(m.meshes[0].part, Some(0));
        assert!(clock_not_written(&m).is_empty());
    }

    #[test]
    fn a_drive_slerps_a_rotation_between_keys() {
        let keys = vec![(0.0, turn_of(UP, 0.0)), (2.0, turn_of(UP, 120.0))];
        let glb = animated(&tri_glb(r#"[{"mesh":0}]"#), None, &[("Hop", vec![chan(0, "rotation", keys)])], None);
        let c = drives(4.0, vec![anim("Hop", &[0.0, 0.5, 1.0, 0.5, 0.0])], vec![]);
        let m = clocked(&glb, &[], &c);
        assert_eq!(m.parts.len(), 1, "{:?}", m.warnings);
        let turn = &m.parts[0].turn;
        let top = turn.iter().find(|k| (k.0 - 2.0).abs() < 1e-5).expect("a key at 2 s");
        assert!((top.1.abs() - 120.0).abs() < 0.01, "{turn:?}");
        // The one-second sample is half way: 60 degrees, so a key there only
        // survives thinning if the table is not straight; the tables agree.
        assert!(turn.iter().all(|k| k.1.abs() <= 120.01), "{turn:?}");
        assert!((m.parts[0].loop_s - 4.0).abs() < 1e-5);
    }

    #[test]
    fn a_hop_like_arlandas_thins_to_under_28_keys_over_the_period() {
        // 101 keys, k/24 s: still at 0 to key 48, 0.364 m over to key 52, still after.
        let keys = (0..=100)
            .map(|k| {
                let x = if k <= 48 { 0.0 } else if k >= 52 { -0.364 } else { -0.364 * (k - 48) as f32 / 4.0 };
                (k as f32 / 24.0, vec![x, 0.0, 0.0])
            })
            .collect();
        let glb = animated(&tri_glb(r#"[{"mesh":0}]"#), None, &[("anim_light", vec![chan(0, "translation", keys)])], None);
        // The fixture's own clock: the frame follows two antiphase pulses of 0.65 s.
        let (_dir, home) = crate::bgl::behavior::tests::pair();
        let c = crate::bgl::behavior::clock_drives(crate::bgl::behavior::tests::MODEL, Some(&home)).unwrap().unwrap();
        assert_eq!(c.anims.len(), 1);
        let m = clocked(&glb, &[], &c);
        assert_eq!(m.parts.len(), 1, "{:?}", m.warnings);
        let p = &m.parts[0];
        assert!(p.slide.len() <= 28 && p.slide.len() >= 3, "{:?}", p.slide);
        assert!((p.loop_s - 1.3).abs() < 1e-4, "{}", p.loop_s);
        assert!(close(p.slide[0].1, p.slide[p.slide.len() - 1].1), "the loop closes by itself: {:?}", p.slide);
        let xs: Vec<f32> = p.slide.iter().map(|k| k.1[0]).collect();
        assert!(xs.iter().any(|x| x.abs() < 0.01) && xs.iter().any(|x| (x + 0.364).abs() < 0.01), "{xs:?}");
        assert!((p.slide[0].1[0] + 0.182).abs() < 0.01, "starts at the centre: {xs:?}");
        assert!(clock_not_written(&m).is_empty(), "{:?}", m.warnings);
    }

    #[test]
    fn a_light_below_a_driven_node_gets_its_part() {
        let nodes = format!(r#"[{{"children":[1]}},{{"translation":[0,0.7,0],{LIGHT}}}]"#);
        let c = drives(4.0, vec![anim("Hop", &[0.0, 0.5, 1.0, 0.5, 0.0])], vec![]);
        let m = clocked(&hop_glb(&nodes), &[], &c);
        assert_eq!(m.parts.len(), 1, "{:?}", m.warnings);
        assert_eq!(m.lights[0].part, Some(0));
    }

    const WINDOWS: [(f32, f32); 2] = [(0.0, 0.033), (0.617, 1.3)];

    #[test]
    fn a_node_under_an_emissive_drive_becomes_a_hide_part() {
        let c = drives(1.3, vec![], vec![hide("lens", HideKind::Emissive, WINDOWS.to_vec())]);
        let m = clocked(&tri_glb(r#"[{"name":"lens","mesh":0,"translation":[1,2,3]}]"#), &[], &c);
        assert_eq!(m.parts.len(), 1, "{:?}", m.warnings);
        let p = &m.parts[0];
        assert_eq!(p.hidden, WINDOWS.to_vec());
        assert!(p.turn.is_empty() && p.slide.is_empty() && p.dataref.is_none());
        assert_eq!((p.parent, p.loop_s, p.pivot), (None, 1.3, [1.0, 2.0, 3.0]));
        assert_eq!(m.meshes[0].part, Some(0));
        assert!(clock_not_written(&m).is_empty());
    }

    #[test]
    fn a_node_that_moves_and_hides_gets_a_hide_part_below_its_move() {
        let nodes = format!(r#"[{{"name":"lamp","mesh":0,{LIGHT}}}]"#);
        let c = drives(
            4.0,
            vec![anim("Hop", &[0.0, 0.5, 1.0, 0.5, 0.0])],
            vec![hide("lamp", HideKind::Emissive, vec![(0.0, 1.0)])],
        );
        let m = clocked(&hop_glb(&nodes), &[], &c);
        assert_eq!(m.parts.len(), 2, "{:?}", m.warnings);
        assert!(!m.parts[0].slide.is_empty() && m.parts[0].hidden.is_empty());
        assert_eq!(m.parts[1].parent, Some(0));
        assert_eq!(m.parts[1].hidden, vec![(0.0, 1.0)]);
        assert_eq!(m.meshes[0].part, Some(1));
        assert_eq!(m.lights[0].part, Some(0), "the light rides on the move, not the glow hide");
    }

    #[test]
    fn a_light_below_an_emissive_node_rides_above_it() {
        let nodes = format!(r#"[{{"name":"lens","mesh":0,"children":[1]}},{{{LIGHT}}}]"#);
        let c = drives(1.3, vec![], vec![hide("lens", HideKind::Emissive, WINDOWS.to_vec())]);
        let m = clocked(&tri_glb(&nodes), &[], &c);
        assert_eq!(m.parts.len(), 1, "{:?}", m.warnings);
        assert_eq!(m.meshes[0].part, Some(0));
        assert_eq!(m.lights[0].part, None);
    }

    #[test]
    fn a_visibility_node_hides_its_light_too() {
        let nodes = format!(r#"[{{"name":"lens","mesh":0,"children":[1]}},{{{LIGHT}}}]"#);
        let c = drives(1.3, vec![], vec![hide("lens", HideKind::Visibility, WINDOWS.to_vec())]);
        let m = clocked(&tri_glb(&nodes), &[], &c);
        assert_eq!(m.parts.len(), 1, "{:?}", m.warnings);
        assert_eq!(m.meshes[0].part, Some(0));
        assert_eq!(m.lights[0].part, Some(0));
    }

    #[test]
    fn a_node_never_shown_loses_its_meshes_and_lights() {
        let nodes = format!(r#"[{{"children":[1,3]}},{{"name":"gone","mesh":0,"children":[2]}},{{{LIGHT}}},{{"name":"kept","mesh":0}}]"#);
        let c = drives(1.3, vec![], vec![hide("gone", HideKind::Visibility, vec![(0.0, 1.3)])]);
        let m = clocked(&tri_glb(&nodes), &[], &c);
        assert!(m.parts.is_empty(), "{:?}", m.parts);
        assert_eq!(m.meshes.len(), 1);
        assert!(m.lights.is_empty());
    }

    #[test]
    fn a_drive_naming_nothing_in_the_file_is_skipped() {
        let c = drives(
            1.3,
            vec![anim("NoSuchClip", &[0.0, 1.0, 0.0])],
            vec![hide("ghost", HideKind::Emissive, WINDOWS.to_vec())],
        );
        let glb = tri_glb(r#"[{"name":"lens","mesh":0}]"#);
        let m = clocked(&glb, &[], &c);
        let plain = load_glb(&glb).unwrap();
        assert!(still(&m));
        assert_eq!(m.warnings, plain.warnings);
    }

    #[test]
    fn a_node_an_autoplay_clip_and_a_drive_turn_keeps_the_clip_and_warns() {
        let keys = vec![(0.0, turn_of(UP, 0.0)), (2.0, turn_of(UP, 120.0))];
        let glb = animated(
            &tri_glb(r#"[{"mesh":0}]"#),
            None,
            &[("Spin", vec![spin(0)]), ("Hop", vec![chan(0, "rotation", keys)])],
            None,
        );
        let c = drives(4.0, vec![anim("Hop", &[0.0, 0.5, 1.0, 0.5, 0.0])], vec![]);
        let m = clocked(&glb, &["Spin"], &c);
        assert_eq!(m.parts.len(), 1, "{:?}", m.warnings);
        assert_eq!(m.parts[0].turn.last().map(|k| k.1.round()), Some(360.0), "{:?}", m.parts[0]);
        assert_eq!(clock_not_written(&m), vec!["behaviour clock not written: two animations move one part the same way"]);
        assert_eq!(not_written(&m), 0);
    }

    #[test]
    fn a_part_that_moves_under_a_clocked_glow_leaves_the_drives_out() {
        let c = drives(
            4.0,
            vec![anim("Hop", &[0.0, 0.5, 1.0, 0.5, 0.0])],
            vec![hide("lens", HideKind::Emissive, WINDOWS.to_vec())],
        );
        // Node 0 is the glowing lens, node 1 below it hops.
        let hop = chan(1, "translation", vec![(0.0, vec![0.0; 3]), (2.0, vec![1.0, 0.0, 0.0])]);
        let glb = animated(&tri_glb(r#"[{"name":"lens","children":[1]},{"mesh":0}]"#), None, &[("Hop", vec![hop])], None);
        let m = clocked(&glb, &[], &c);
        assert!(still(&m), "{:?}", m.parts);
        assert_eq!(clock_not_written(&m), vec!["behaviour clock not written: a part moves under a clocked glow"]);
    }

    #[test]
    fn the_same_file_loaded_plainly_has_no_parts() {
        let m = load_glb(&spinning_triangle()).unwrap();
        assert!(still(&m));
        assert_eq!(not_written(&m), 0);
    }

    #[test]
    fn an_animation_the_xml_does_not_name_is_ignored() {
        let m = load_glb_playing(&spinning_triangle(), &["Other".to_string()]).unwrap();
        assert!(still(&m));
        assert_eq!(not_written(&m), 0);
    }

    #[test]
    fn a_pivot_under_a_scaled_turned_parent() {
        // The parent's turn takes the child's local +X to model -Z, times 2.
        let nodes = r#"[{"translation":[10,0,0],"rotation":[0,0.70710678,0,0.70710678],"scale":[2,2,2],"children":[1]},
            {"mesh":0,"translation":[1,0,0]}]"#;
        let m = playing(&animated(&tri_glb(nodes), None, &[("Spin", vec![spin(1)])], None));
        assert_eq!(m.parts.len(), 1, "{:?}", m.warnings);
        assert!(close(m.parts[0].pivot, [10.0, 0.0, -2.0]), "{:?}", m.parts[0]);
        let axis = m.parts[0].axis;
        assert!(close(axis, [0.0, 1.0, 0.0]), "{axis:?}");
        assert_eq!(m.meshes[0].part, Some(0));
    }

    #[test]
    fn keys_are_counted_from_the_rest_pose() {
        let keys = (1..5).map(|k| (k as f32 / 4.0, turn_of([0.0, 1.0, 0.0], 90.0 * k as f32))).collect();
        let m = playing(&animated(&tri_glb(r#"[{"mesh":0}]"#), None, &[("Spin", vec![chan(0, "rotation", keys)])], None));
        assert_eq!(m.parts.len(), 1, "{:?}", m.warnings);
        let turn = &m.parts[0].turn;
        assert_eq!(turn.len(), 2, "{turn:?}");
        assert!((turn[0].0 - 0.0).abs() < 1e-5 && (turn[0].1 - 90.0).abs() < 1e-3, "{turn:?}");
        assert!((turn[1].0 - 1.0).abs() < 1e-5 && (turn[1].1 - 450.0).abs() < 1e-3, "{turn:?}");
        assert!((m.parts[0].loop_s - 1.0).abs() < 1e-5);
    }

    /// Dubai's wig-wag lens: held for a second at its rest place, then over
    /// one frame 2 cm on, for another second.
    fn lens_keys() -> Vec<(f32, Vec<f32>)> {
        (0..=60).map(|i| (i as f32 / 30.0, vec![0.0, 0.7, if i < 30 { 0.0895 } else { 0.0687 }])).collect()
    }

    #[test]
    fn a_sliding_node_keeps_its_jump() {
        let glb = tri_glb(r#"[{"mesh":0,"translation":[0,0.7,0.0895]}]"#);
        let m = playing(&animated(&glb, None, &[("Spin", vec![chan(0, "translation", lens_keys())])], None));
        assert_eq!(m.parts.len(), 1, "{:?}", m.warnings);
        let p = &m.parts[0];
        let t: Vec<f32> = p.slide.iter().map(|k| k.0).collect();
        assert_eq!(t.len(), 4, "{:?}", p.slide);
        assert!([0.0, 0.9667, 1.0, 2.0].iter().zip(&t).all(|(a, b)| (a - b).abs() < 1e-4), "{t:?}");
        assert!(close(p.slide[3].1, [0.0, 0.7, 0.0687]), "{:?}", p.slide);
        assert!(p.turn.is_empty());
        assert!(close(p.pivot, [0.0, 0.7, 0.0895]), "{:?}", p.pivot);
        assert!((p.loop_s - 2.0).abs() < 1e-5);
    }

    #[test]
    fn a_light_on_a_moving_node_gets_its_part() {
        let glb = nodes_glb(
            r#"[{"translation":[0.2149,0.7,0],"extensions":{"ASOBO_macro_light":{"cone_angle":360,"intensity":100}}}]"#,
        );
        let keys = (0..=60).map(|i| (i as f32 / 30.0, vec![if i < 30 { 0.2149 } else { -0.2147 }, 0.7, 0.0])).collect();
        let m = playing(&animated(&glb, None, &[("Spin", vec![chan(0, "translation", keys)])], None));
        assert_eq!(m.parts.len(), 1, "{:?}", m.warnings);
        assert_eq!(m.lights[0].part, Some(0));
        assert!(m.meshes.is_empty());
    }

    #[test]
    fn a_moving_node_below_a_moving_node_names_its_parent() {
        let nodes = r#"[{"children":[1]},{"mesh":0,"translation":[0,0.7,0.0895]}]"#;
        let anims = [("Spin", vec![spin(0), chan(1, "translation", lens_keys())])];
        let m = playing(&animated(&tri_glb(nodes), None, &anims, None));
        assert_eq!(m.parts.len(), 2, "{:?}", m.warnings);
        assert_eq!((m.parts[0].parent, m.parts[1].parent), (None, Some(0)));
        assert_eq!(m.meshes[0].part, Some(1));
    }

    #[test]
    fn a_mesh_below_a_moving_empty_node_moves_with_it() {
        let nodes = r#"[{"translation":[0,3,0],"children":[1]},{"mesh":0,"translation":[1,0,0]}]"#;
        let m = playing(&animated(&tri_glb(nodes), None, &[("Spin", vec![spin(0)])], None));
        assert_eq!(m.parts.len(), 1, "{:?}", m.warnings);
        assert_eq!(m.meshes[0].part, Some(0));
        assert!(close(m.parts[0].pivot, [0.0, 3.0, 0.0]));
    }

    #[test]
    fn constant_channels_are_ignored() {
        let nodes = r#"[{"mesh":0,"translation":[1,2,3]}]"#;
        let ones = (0..5).map(|k| (k as f32, vec![1.0, 1.0, 1.0])).collect();
        let rest = (0..5).map(|k| (k as f32, vec![1.0, 2.0, 3.0])).collect();
        let anims = [("Spin", vec![spin(0), chan(0, "scale", ones), chan(0, "translation", rest)])];
        let m = playing(&animated(&tri_glb(nodes), None, &anims, None));
        assert_eq!(m.parts.len(), 1, "{:?}", m.warnings);
        assert!(m.parts[0].slide.is_empty());
        assert_eq!(not_written(&m), 0);
    }

    /// Loads `glb` playing "Spin", checks it comes out as `load_glb` gives
    /// it with one warning more, and returns that warning.
    fn left_still(glb: &[u8]) -> String {
        let (m, plain) = (playing(glb), load_glb(glb).unwrap());
        assert!(still(&m), "{:?}", m.parts);
        assert_eq!(not_written(&m), 1, "{:?}", m.warnings);
        assert_eq!(m.warnings[..m.warnings.len() - 1], plain.warnings[..]);
        assert_eq!(m.meshes.len(), plain.meshes.len());
        for (a, b) in m.meshes.iter().zip(&plain.meshes) {
            assert_eq!((&a.vertices, &a.indices, a.material), (&b.vertices, &b.indices, b.material));
        }
        assert_eq!(m.lights, plain.lights);
        m.warnings.last().unwrap().clone()
    }

    #[test]
    fn a_changing_scale_leaves_the_model_still() {
        let grow = (0..2).map(|k| (k as f32, vec![1.0 + k as f32; 3])).collect();
        let glb = animated(&tri_glb(r#"[{"mesh":0}]"#), None, &[("Spin", vec![spin(0), chan(0, "scale", grow)])], None);
        left_still(&glb);
    }

    #[test]
    fn two_axes_leave_the_model_still() {
        let keys = vec![
            (0.0, vec![0.0, 0.0, 0.0, 1.0]),
            (1.0, turn_of([1.0, 0.0, 0.0], 90.0)),
            (2.0, turn_of([0.0, 1.0, 0.0], 90.0)),
        ];
        let glb = animated(&tri_glb(r#"[{"mesh":0}]"#), None, &[("Spin", vec![chan(0, "rotation", keys)])], None);
        left_still(&glb);
    }

    #[test]
    fn a_long_table_leaves_the_model_still() {
        let keys = (0..40).map(|k| (k as f32, vec![(k % 2) as f32, 0.0, 0.0])).collect();
        let glb = animated(&tri_glb(r#"[{"mesh":0}]"#), None, &[("Spin", vec![chan(0, "translation", keys)])], None);
        left_still(&glb);
    }

    #[test]
    fn skin_joints_are_ignored() {
        let nodes = r#"[{"mesh":0,"children":[1]},{"translation":[0,1,0]}]"#;
        let glb = animated(&tri_glb(nodes), None, &[("Spin", vec![spin(1)])], Some(r#"[{"joints":[1]}]"#));
        let m = playing(&glb);
        assert!(still(&m));
        assert_eq!(not_written(&m), 0);
    }

    #[test]
    fn a_part_whose_ancestor_is_squashed_leaves_the_model_still() {
        let nodes = r#"[{"scale":[1,2,1],"children":[1]},{"mesh":0,"translation":[1,0,0]}]"#;
        left_still(&animated(&tri_glb(nodes), None, &[("Spin", vec![spin(1)])], None));
    }

    #[test]
    fn a_stepped_channel_leaves_the_model_still() {
        let glb = animated_with(&tri_glb(r#"[{"mesh":0}]"#), None, &[("Spin", vec![spin(0)])], None, "STEP");
        left_still(&glb);
    }

    #[test]
    fn a_part_two_animations_turn_leaves_the_model_still() {
        let anims = [("Spin", vec![spin(0)]), ("Spin2", vec![spin(0)])];
        let glb = animated(&tri_glb(r#"[{"mesh":0}]"#), None, &anims, None);
        let m = load_glb_playing(&glb, &["Spin".to_string(), "Spin2".to_string()]).unwrap();
        assert!(still(&m));
        assert_eq!(not_written(&m), 1, "{:?}", m.warnings);
    }

    #[test]
    fn parts_looping_over_other_lengths_leave_the_model_still() {
        let nodes = r#"[{"children":[1]},{"mesh":0}]"#;
        let short = chan(1, "translation", vec![(0.0, vec![0.0; 3]), (1.0, vec![1.0, 0.0, 0.0]), (2.0, vec![0.0; 3])]);
        let anims = [("Spin", vec![spin(0)]), ("Slide", vec![short])];
        let glb = animated(&tri_glb(nodes), None, &anims, None);
        let m = load_glb_playing(&glb, &["Spin".to_string(), "Slide".to_string()]).unwrap();
        assert!(still(&m), "{:?}", m.parts);
        assert_eq!(not_written(&m), 1, "{:?}", m.warnings);
    }

    /// Node 0 turns once round in 4 s in "Spin" and slides out and back over
    /// `slide_s` seconds in "Slide".
    fn turn_and_slide(slide_s: f32) -> Vec<u8> {
        let h = slide_s / 2.0;
        let slide = chan(0, "translation", vec![(0.0, vec![0.0; 3]), (h, vec![1.0, 0.0, 0.0]), (slide_s, vec![0.0; 3])]);
        let anims = [("Spin", vec![spin(0)]), ("Slide", vec![slide])];
        animated(&tri_glb(r#"[{"mesh":0}]"#), None, &anims, None)
    }

    fn both(glb: &[u8]) -> Model {
        load_glb_playing(glb, &["Spin".to_string(), "Slide".to_string()]).unwrap()
    }

    #[test]
    fn a_part_two_animations_of_other_lengths_move_leaves_the_model_still() {
        // MSFS plays the 2 s slide twice in each 4 s turn; one 4 s loop
        // would slide once and stand for 2 s.
        let m = both(&turn_and_slide(2.0));
        assert!(still(&m), "{:?}", m.parts);
        assert_eq!(m.warnings.last().map(String::as_str), Some("self-playing animation not written: its animations loop over different lengths"));
    }

    #[test]
    fn two_animations_of_one_span_move_one_part() {
        let m = both(&turn_and_slide(4.0));
        assert_eq!(m.parts.len(), 1, "{:?}", m.warnings);
        assert!(!m.parts[0].turn.is_empty() && !m.parts[0].slide.is_empty(), "{:?}", m.parts[0]);
        assert_eq!(not_written(&m), 0);
    }

    #[test]
    fn a_loop_under_a_millisecond_leaves_the_model_still() {
        let keys = vec![(0.0, vec![0.0; 3]), (0.00005, vec![1.0, 0.0, 0.0])];
        left_still(&animated(&tri_glb(r#"[{"mesh":0}]"#), None, &[("Spin", vec![chan(0, "translation", keys)])], None));
    }

    #[test]
    fn a_table_of_28_keys_is_written_and_29_is_not() {
        // A zigzag of 1 m steps keeps every key when thinned.
        let zigzag = |n: usize| {
            let keys = (0..n).map(|k| (k as f32, vec![(k % 2) as f32, 0.0, 0.0])).collect();
            animated(&tri_glb(r#"[{"mesh":0}]"#), None, &[("Spin", vec![chan(0, "translation", keys)])], None)
        };
        let m = playing(&zigzag(28));
        assert_eq!(m.parts.len(), 1, "{:?}", m.warnings);
        assert_eq!(m.parts[0].slide.len(), anim::MAX_KEYS);
        left_still(&zigzag(29));
    }

    #[test]
    fn animation_names_are_matched_in_any_letter_case() {
        let m = load_glb_playing(&spinning_triangle(), &["SPIN".to_string()]).unwrap();
        assert_eq!(m.parts.len(), 1);
    }

    #[test]
    fn pieces_cut_by_the_clean_up_keep_their_part() {
        // OBBI's portal frame twins, which the back-to-back pass splits off
        // onto a one-sided copy of their material, on a turning node.
        let quads: Vec<Quad> = OBBI_TWINS.iter().copied().map(from_xplane).collect();
        let glb = animated(&quads_glb(TWO_SIDED, &[(0, quads)]), None, &[("Spin", vec![spin(0)])], None);
        let m = playing(&glb);
        assert_eq!(m.parts.len(), 1, "{:?}", m.warnings);
        assert!(m.meshes.len() > 1, "the pass split the mesh: {}", m.meshes.len());
        assert!(m.meshes.iter().all(|x| x.part == Some(0)));
    }

    /// A turning base with an arm on it and a hand below the arm, a plinth
    /// beside them, and a mesh skinned to the arm and the hand.
    fn rig_test_glb() -> Vec<u8> {
        let nodes = r#"[{"name":"Root","children":[1,4,5]},
            {"name":"Base","mesh":0,"translation":[0,5,0],"children":[2]},
            {"name":"Arm","mesh":0,"translation":[2,0,0],"children":[3]},
            {"name":"Hand","mesh":0,"translation":[2,0,0]},
            {"name":"Plinth","mesh":0,"translation":[-3,0,0]},
            {"name":"Skin","mesh":0,"skin":0,"translation":[0,0,3]}]"#;
        animated(&tri_glb(nodes), None, &[], Some(r#"[{"joints":[2,3]}]"#))
    }

    /// The base turning on `base`, the arm sliding on the base.
    fn test_rig(turn_deg: f32, shift: [f32; 3], base: &str) -> Rig {
        let part = |node: &str, parent: Option<usize>, dataref: &'static str, axis: [f32; 3], keys: &[(f32, f32)], slides: bool| {
            RigPart { node: node.into(), parent, dataref, axis, keys: keys.to_vec(), slides }
        };
        Rig {
            turn_deg,
            shift,
            parts: vec![
                part(base, None, "test/turn", [0.0, 1.0, 0.0], &[(-60.0, 60.0), (60.0, -60.0)], false),
                part("Arm", Some(0), "test/slide", [0.0, 0.0, 1.0], &[(0.0, 0.0), (10.0, 5.0)], true),
            ],
            fixed_bridge: false,
        }
    }

    #[test]
    fn a_rig_puts_each_mesh_on_the_part_above_it() {
        let glb = rig_test_glb();
        let m = load_glb_rigged(&glb, &test_rig(0.0, [0.0; 3], "Base")).unwrap();
        assert_eq!(m.parts.len(), 2, "{:?}", m.warnings);
        let part = |name: &str| m.meshes.iter().find(|x| x.name == name).unwrap().part;
        assert_eq!(
            [part("Base"), part("Arm"), part("Hand"), part("Plinth")],
            [Some(0), Some(1), Some(1), None],
            "the hand rides on the arm"
        );
        assert!(m.meshes.iter().all(|x| x.name != "Skin"), "a rigged model writes no skinned mesh");
        assert!(m.warnings.iter().any(|w| w == "1 skinned mesh(es) left out: their place cannot be read"), "{:?}", m.warnings);
        let (base, arm) = (&m.parts[0], &m.parts[1]);
        assert_eq!((base.parent, base.dataref, base.pivot), (None, Some("test/turn"), [0.0, 5.0, 0.0]));
        assert_eq!(base.turn, vec![(-60.0, 60.0), (60.0, -60.0)]);
        assert!(base.slide.is_empty());
        assert_eq!((arm.parent, arm.dataref, arm.pivot), (Some(0), Some("test/slide"), [2.0, 5.0, 0.0]));
        assert_eq!(arm.slide, vec![(0.0, [2.0, 5.0, 0.0]), (10.0, [2.0, 5.0, 5.0])]);
        assert!(arm.turn.is_empty());
        let plain = load_glb(&glb).unwrap();
        assert!(plain.meshes.iter().any(|x| x.name == "Skin"), "without a rig the skin is drawn as before");
        let rigid: Vec<&Mesh> = plain.meshes.iter().filter(|x| x.name != "Skin").collect();
        assert_eq!(m.meshes.len(), rigid.len());
        for (a, b) in m.meshes.iter().zip(rigid) {
            assert_eq!(a.vertices, b.vertices, "no turn and no shift: the rest pose as loaded plainly");
        }
    }

    #[test]
    fn a_rig_turns_and_shifts_the_whole_model_first() {
        let m = load_glb_rigged(&rig_test_glb(), &test_rig(90.0, [1.0, 0.0, 0.0], "Base")).unwrap();
        // 90 degrees about +Y takes +X to -Z: the base's corner (1, 0, 0),
        // at (1, 5, 0) in the model, comes to (0, 5, -1), then 1 m along +X.
        let base = m.meshes.iter().find(|x| x.name == "Base").unwrap();
        assert!(close(base.vertices[1].pos, [1.0, 5.0, -1.0]), "{:?}", base.vertices);
        assert!(close(m.parts[0].pivot, [1.0, 5.0, 0.0]), "{:?}", m.parts[0]);
        assert!(close(m.parts[1].pivot, [1.0, 5.0, -2.0]), "{:?}", m.parts[1]);
    }

    #[test]
    fn a_rig_whose_node_is_missing_leaves_the_model_still() {
        let m = load_glb_rigged(&rig_test_glb(), &test_rig(0.0, [0.0; 3], "Nowhere")).unwrap();
        assert!(still(&m), "{:?}", m.parts);
        let rig_warnings = m.warnings.iter().filter(|w| w.starts_with("jetway rig not written")).count();
        assert_eq!(rig_warnings, 1, "{:?}", m.warnings);
        assert_eq!(not_written(&m), 0);
    }

    #[test]
    fn two_parts_on_one_node_nest_and_its_meshes_ride_on_the_inner() {
        // Wellington's pitch bone is its rotunda: base and pitch share a pivot.
        let mut rig = test_rig(0.0, [0.0; 3], "Base");
        rig.parts[1].node = "Base".into();
        let m = load_glb_rigged(&rig_test_glb(), &rig).unwrap();
        assert_eq!(m.parts.len(), 2, "{:?}", m.warnings);
        assert_eq!(m.parts[1].pivot, m.parts[0].pivot);
        assert_eq!(m.parts[1].parent, Some(0));
        let part = |name: &str| m.meshes.iter().find(|x| x.name == name).unwrap().part;
        assert_eq!([part("Base"), part("Arm"), part("Plinth")], [Some(1), Some(1), None]);
    }

    /// A column-major translation matrix, as glTF stores inverse bind matrices.
    fn translation(t: [f32; 3]) -> [f32; 16] {
        [1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, t[0], t[1], t[2], 1.0]
    }

    /// A GLB of the triangle (0,0,0), (1,0,0), (0,0,-1), skinned by skin 0
    /// (joints `skin_joints`, inverse bind matrices `ibms`) under `nodes`,
    /// with per-vertex `joints` (u8, or u16 when `wide`) and `weights` (f32,
    /// or normalised u8 when `bytes`).
    fn skinned_glb(nodes: &str, skin_joints: &[usize], ibms: &[[f32; 16]], joints: [[u16; 4]; 3], wide: bool, weights: [[f32; 4]; 3], bytes: bool) -> Vec<u8> {
        let mut bin = Vec::new();
        let mut views: Vec<String> = Vec::new();
        let mut view = |bin: &mut Vec<u8>, data: Vec<u8>| {
            while bin.len() % 4 != 0 {
                bin.push(0);
            }
            views.push(format!(r#"{{"buffer":0,"byteOffset":{},"byteLength":{}}}"#, bin.len(), data.len()));
            bin.extend(data);
            views.len() - 1
        };
        let f32s = |v: &[f32]| v.iter().flat_map(|x| x.to_le_bytes()).collect::<Vec<u8>>();
        let pos = view(&mut bin, f32s(&[0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, -1.0]));
        let idx = view(&mut bin, [0u16, 1, 2].iter().flat_map(|i| i.to_le_bytes()).collect());
        let jnt = view(
            &mut bin,
            joints.iter().flatten().flat_map(|&j| if wide { j.to_le_bytes().to_vec() } else { vec![j as u8] }).collect(),
        );
        let wgt = view(
            &mut bin,
            if bytes {
                weights.iter().flatten().map(|&w| (w * 255.0).round() as u8).collect()
            } else {
                f32s(&weights.concat())
            },
        );
        let ibm = view(&mut bin, f32s(&ibms.concat()));
        let json = format!(
            r#"{{"asset":{{"version":"2.0"}},"scene":0,"scenes":[{{"nodes":[0]}}],"nodes":{nodes},
            "meshes":[{{"primitives":[{{"attributes":{{"POSITION":0,"JOINTS_0":2,"WEIGHTS_0":3}},"indices":1}}]}}],
            "skins":[{{"joints":{skin_joints:?},"skeleton":{skeleton},"inverseBindMatrices":4}}],
            "buffers":[{{"byteLength":{bl}}}],"bufferViews":[{views}],
            "accessors":[
              {{"bufferView":{pos},"componentType":5126,"count":3,"type":"VEC3"}},
              {{"bufferView":{idx},"componentType":5123,"count":3,"type":"SCALAR"}},
              {{"bufferView":{jnt},"componentType":{jt},"count":3,"type":"VEC4"}},
              {{"bufferView":{wgt},"componentType":{wt},"normalized":{bytes},"count":3,"type":"VEC4"}},
              {{"bufferView":{ibm},"componentType":5126,"count":{n},"type":"MAT4"}}]}}"#,
            bl = bin.len(),
            views = views.join(","),
            jt = if wide { 5123 } else { 5121 },
            wt = if bytes { 5121 } else { 5126 },
            n = ibms.len(),
            skeleton = skin_joints[0],
        );
        pack_glb(json, bin)
    }

    /// The one skinned primitive's (glTF shift, skeleton-frame shift).
    fn shift(glb: &[u8]) -> (f32, Option<f32>) {
        let s = skin_shifts(glb).unwrap();
        assert_eq!(s.len(), 1, "{s:?}");
        assert_eq!((s[0].0.as_str(), s[0].1), ("Skin", 3));
        (s[0].2, s[0].3)
    }

    /// A joint at (5, 0, 0) and a skinned node 9 m away, which glTF ignores.
    const ONE_JOINT: &str = r#"[{"name":"Root","children":[1,2]},
        {"name":"Joint","translation":[5,0,0]},
        {"name":"Skin","mesh":0,"skin":0,"translation":[0,0,9]}]"#;
    const ALL_ON_FIRST: [[f32; 4]; 3] = [[1.0, 0.0, 0.0, 0.0]; 3];

    #[test]
    fn a_skin_at_its_bind_pose_lies_where_it_was_authored() {
        // glTF draws the corners as stored, 9 m from the node's placement;
        // so does the frame of the skeleton root's parent (the model root).
        let glb = skinned_glb(ONE_JOINT, &[1], &[translation([-5.0, 0.0, 0.0])], [[0; 4]; 3], false, ALL_ON_FIRST, false);
        let (gltf, frame) = shift(&glb);
        assert!((gltf - 9.0).abs() < 1e-4 && frame.is_some_and(|f| (f - 9.0).abs() < 1e-4), "{gltf} {frame:?}");
    }

    #[test]
    fn a_joint_moved_from_its_bind_pose_moves_the_skin() {
        // Bound with the joint at (3, 0, 0); it stands at (5, 0, 0): the
        // corners land 2 m along +X of where they were stored.
        let glb = skinned_glb(ONE_JOINT, &[1], &[translation([-3.0, 0.0, 0.0])], [[0; 4]; 3], false, ALL_ON_FIRST, false);
        let (gltf, _) = shift(&glb);
        assert!((gltf - 85.0f32.sqrt()).abs() < 1e-4, "(2, 0, -9) from the node's: {gltf}");
    }

    #[test]
    fn a_vertex_blended_between_two_joints_lands_halfway() {
        // Both bound at the origin; the second now stands 4 m along +X. The
        // first corner hangs on both, half each (u16 joints, u8 weights), and
        // moves 2 m; the third, on the second alone, 4 m.
        let nodes = r#"[{"name":"Root","children":[1,2,3]},
            {"name":"Still"},
            {"name":"Moved","translation":[4,0,0]},
            {"name":"Skin","mesh":0,"skin":0}]"#;
        let joints = [[0, 1, 0, 0], [0, 0, 0, 0], [1, 0, 0, 0]];
        let weights = [[0.5, 0.5, 0.0, 0.0], [1.0, 0.0, 0.0, 0.0], [1.0, 0.0, 0.0, 0.0]];
        let ibm = translation([0.0; 3]);
        let glb = skinned_glb(nodes, &[1, 2], &[ibm, ibm], joints, true, weights, true);
        let (gltf, _) = shift(&glb);
        assert!((gltf - 4.0).abs() < 1e-4, "{gltf}");
        let half = skinned_glb(nodes, &[1, 2], &[ibm, ibm], [[0, 1, 0, 0]; 3], true, [[0.5, 0.5, 0.0, 0.0]; 3], true);
        assert!((shift(&half).0 - 2.0).abs() < 1e-4);
    }

    #[test]
    fn a_skin_with_a_joint_outside_the_scene_is_not_measured() {
        let glb = skinned_glb(ONE_JOINT, &[7], &[translation([0.0; 3])], [[0; 4]; 3], false, ALL_ON_FIRST, false);
        assert!(skin_shifts(&glb).unwrap().is_empty());
    }

    #[test]
    fn the_loader_still_places_a_skinned_mesh_at_its_node() {
        let glb = skinned_glb(ONE_JOINT, &[1], &[translation([-5.0, 0.0, 0.0])], [[0; 4]; 3], false, ALL_ON_FIRST, false);
        let m = load_glb(&glb).unwrap();
        let skin = m.meshes.iter().find(|x| x.name == "Skin").unwrap();
        assert!(close(skin.vertices[0].pos, [0.0, 0.0, 9.0]), "{:?}", skin.vertices);
    }

    /// `test_rig`'s base at (0, 5, 0) with its arm 2 m along +X, and a mesh
    /// 9 m along +Z skinned to them, its skin's skeleton the base.
    const RIGGED_SKIN: &str = r#"[{"name":"Root","children":[1,3]},
        {"name":"Base","translation":[0,5,0],"children":[2]},
        {"name":"Arm","translation":[2,0,0]},
        {"name":"Skin","mesh":0,"skin":0,"translation":[0,0,9]}]"#;

    #[test]
    fn a_marked_skin_lies_in_its_skeletons_frame_on_the_part_holding_most_of_it() {
        // The base's inverse bind matrix carries the skinned node's own place
        // relative to the base, the mark of iniBuilds' export: the corners
        // lie as stored in the frame of the base's parent (the root), not
        // 9 m out. Two corners hang on the arm and one on the base: the arm
        // holds two thirds.
        let ibms = [translation([0.0, -5.0, 9.0]), translation([0.0; 3])];
        let glb = skinned_glb(RIGGED_SKIN, &[1, 2], &ibms, [[1, 0, 0, 0], [1, 0, 0, 0], [0; 4]], false, ALL_ON_FIRST, false);
        let m = load_glb_rigged(&glb, &test_rig(0.0, [0.0; 3], "Base")).unwrap();
        let skin = m.meshes.iter().find(|x| x.name == "Skin").expect("placed, not left out");
        let pos: Vec<[f32; 3]> = skin.vertices.iter().map(|v| v.pos).collect();
        assert!(close(pos[0], [0.0; 3]) && close(pos[1], [1.0, 0.0, 0.0]) && close(pos[2], [0.0, 0.0, -1.0]), "{pos:?}");
        assert_eq!(skin.part, Some(1), "two of three corners hang on the arm");
        assert!(m.warnings.iter().any(|w| w == "1 skinned mesh(es) placed in their skeleton's frame, rigid at rest"), "{:?}", m.warnings);
        // All on the base: it rides on the base.
        let glb = skinned_glb(RIGGED_SKIN, &[1, 2], &ibms, [[0; 4]; 3], false, ALL_ON_FIRST, false);
        let m = load_glb_rigged(&glb, &test_rig(0.0, [0.0; 3], "Base")).unwrap();
        assert_eq!(m.meshes.iter().find(|x| x.name == "Skin").map(|x| x.part), Some(Some(0)));
    }

    #[test]
    fn a_skin_weight_on_a_joint_past_the_skins_list_rides_on_the_skinned_nodes_part() {
        // The skin lists two joints (the base and the arm) and the skinned
        // node hangs on the base, which carries a part; the vertices name
        // joint 2, past the list: that weight is on no joint, so it stays
        // on the node's own part instead of on none (which left the whole
        // primitive static when it held half the weight).
        let nodes = r#"[{"name":"Root","children":[1]},
            {"name":"Base","translation":[0,5,0],"children":[2,3]},
            {"name":"Arm","translation":[2,0,0]},
            {"name":"Skin","mesh":0,"skin":0,"translation":[0,-5,9]}]"#;
        let ibms = [translation([0.0, -5.0, 9.0]), translation([0.0; 3])];
        let rig = test_rig(0.0, [0.0; 3], "Base");
        let skin_part_of = |joints: [[u16; 4]; 3], weights: [[f32; 4]; 3]| {
            let glb = skinned_glb(nodes, &[1, 2], &ibms, joints, false, weights, false);
            let m = load_glb_rigged(&glb, &rig).unwrap();
            m.meshes.iter().find(|x| x.name == "Skin").expect("placed, not left out").part
        };
        assert_eq!(skin_part_of([[2, 0, 0, 0]; 3], ALL_ON_FIRST), Some(0), "all past the list: on the node's part");
        // 60% past the list and 40% on the arm: the node's part holds the half.
        assert_eq!(skin_part_of([[2, 1, 0, 0]; 3], [[0.6, 0.4, 0.0, 0.0]; 3]), Some(0));
        // 30% past the list and 70% on the arm: the arm, as before.
        assert_eq!(skin_part_of([[2, 1, 0, 0]; 3], [[0.3, 0.7, 0.0, 0.0]; 3]), Some(1));
    }

    #[test]
    fn a_skin_without_the_mark_is_left_out_of_a_rigged_model() {
        // Standard inverse bind matrices (each joint's own inverse) carry no
        // node's place: the frame rule is not known to hold.
        let ibms = [translation([0.0, -5.0, 0.0]), translation([-2.0, -5.0, 0.0])];
        let glb = skinned_glb(RIGGED_SKIN, &[1, 2], &ibms, [[0; 4]; 3], false, ALL_ON_FIRST, false);
        let m = load_glb_rigged(&glb, &test_rig(0.0, [0.0; 3], "Base")).unwrap();
        assert!(m.meshes.iter().all(|x| x.name != "Skin"));
        assert!(m.warnings.iter().any(|w| w == "1 skinned mesh(es) left out: their place cannot be read"), "{:?}", m.warnings);
    }

    /// `glb` with its skin's `skeleton` set to the JSON value `skeleton`, or
    /// without one for `None`.
    fn with_skeleton(glb: &[u8], skeleton: Option<&str>) -> Vec<u8> {
        let json_len = u32::from_le_bytes(glb[12..16].try_into().unwrap()) as usize;
        let mut json: Value = serde_json::from_slice(&glb[20..20 + json_len]).unwrap();
        let skin = json["skins"][0].as_object_mut().unwrap();
        match skeleton {
            Some(v) => skin.insert("skeleton".into(), serde_json::from_str(v).unwrap()),
            None => skin.remove("skeleton"),
        };
        pack_glb(json.to_string(), glb[20 + json_len + 8..].to_vec())
    }

    /// `test_rig`'s base at (0, 5, 0) with its arm, and on the base an
    /// armature offset by minus the base's place, as Zvartnots' jetway is
    /// exported: two root bones, at (0, 5, 0) and (1, 5, 0) in the model, and
    /// a mesh skinned to them at the armature's origin. Each bone's inverse
    /// bind matrix is its own inverse, which carries the mark: the first
    /// bone's joint matrix is the identity, the skinned node's own place.
    const ARMATURE_SKIN: &str = r#"[{"name":"Root","children":[1]},
        {"name":"Base","translation":[0,5,0],"children":[2,6]},
        {"name":"Armature","translation":[0,-5,0],"children":[3,4,5]},
        {"name":"Skin","mesh":0,"skin":0},
        {"name":"BoneA","translation":[0,5,0]},
        {"name":"BoneB","translation":[1,5,0]},
        {"name":"Arm","translation":[2,0,0]}]"#;

    /// The skinned corners of `ARMATURE_SKIN`, all on the first bone, with
    /// the skin's `skeleton` as `skeleton`, loaded with `test_rig`.
    fn armature_skin(skeleton: Option<&str>) -> Model {
        let ibms = [translation([0.0, -5.0, 0.0]), translation([-1.0, -5.0, 0.0])];
        let glb = skinned_glb(ARMATURE_SKIN, &[4, 5], &ibms, [[0; 4]; 3], false, ALL_ON_FIRST, false);
        load_glb_rigged(&with_skeleton(&glb, skeleton), &test_rig(0.0, [0.0; 3], "Base")).unwrap()
    }

    /// The skinned mesh of `m` is placed in the base's frame, 5 m up, on the base.
    fn in_the_bases_frame(m: &Model) {
        let skin = m.meshes.iter().find(|x| x.name == "Skin").expect("placed, not left out");
        let pos: Vec<[f32; 3]> = skin.vertices.iter().map(|v| v.pos).collect();
        assert!(close(pos[0], [0.0, 5.0, 0.0]) && close(pos[1], [1.0, 5.0, 0.0]) && close(pos[2], [0.0, 5.0, -1.0]), "{pos:?}");
        assert_eq!(skin.part, Some(0));
        assert!(m.warnings.iter().any(|w| w == "1 skinned mesh(es) placed in their skeleton's frame, rigid at rest"), "{:?}", m.warnings);
    }

    #[test]
    fn a_skin_naming_no_skeleton_lies_in_the_frame_of_its_joints_common_ancestors_parent() {
        // The bones' closest common ancestor is the armature; its parent, the
        // base, gives the frame. Neither the root bone's parent (the
        // armature, at the model's origin) nor the joint matrices (the
        // identity) would lift the corners off the ground.
        in_the_bases_frame(&armature_skin(None));
    }

    #[test]
    fn a_skin_whose_skeleton_is_no_node_index_is_placed_as_one_naming_none() {
        for skeleton in ["-1", "99", "null"] {
            in_the_bases_frame(&armature_skin(Some(skeleton)));
        }
    }

    #[test]
    fn a_skin_naming_its_skeleton_keeps_the_frame_of_that_nodes_parent() {
        // The first bone named: the frame is its parent, the armature, at the
        // model's origin, not the base above the joints' common ancestor.
        let m = armature_skin(Some("4"));
        let skin = m.meshes.iter().find(|x| x.name == "Skin").expect("placed, not left out");
        let pos: Vec<[f32; 3]> = skin.vertices.iter().map(|v| v.pos).collect();
        assert!(close(pos[0], [0.0; 3]) && close(pos[1], [1.0, 0.0, 0.0]) && close(pos[2], [0.0, 0.0, -1.0]), "{pos:?}");
        // A named node that is no joint gives no mark: left out, as before.
        let m = armature_skin(Some("2"));
        assert!(m.meshes.iter().all(|x| x.name != "Skin"));
        assert!(m.warnings.iter().any(|w| w == "1 skinned mesh(es) left out: their place cannot be read"), "{:?}", m.warnings);
    }

    #[test]
    fn a_skin_rides_on_the_deepest_part_holding_half_its_weight() {
        // Heathrow's wire: 44% on the first section, 41% on the pitch part
        // (the section's parent), 15% on the base: the pitch part holds 85%.
        let rig = Rig {
            turn_deg: 0.0,
            shift: [0.0; 3],
            parts: (0..3usize)
                .map(|k| RigPart {
                    node: format!("P{k}"),
                    parent: k.checked_sub(1),
                    dataref: "test/x",
                    axis: [0.0, 1.0, 0.0],
                    keys: vec![],
                    slides: false,
                })
                .collect(),
            fixed_bridge: false,
        };
        let w = |pairs: &[(Option<usize>, f64)]| pairs.iter().copied().collect::<HashMap<_, _>>();
        assert_eq!(skin_part(&w(&[(Some(2), 1296.0), (Some(1), 1234.0), (Some(0), 437.0)]), &rig), Some(1));
        assert_eq!(skin_part(&w(&[(Some(2), 86.0), (Some(1), 22.0)]), &rig), Some(2));
        assert_eq!(skin_part(&w(&[(None, 3.0), (Some(2), 1.0)]), &rig), None, "mostly on no part");
    }

    /// The turn of `deg` degrees about the unit axis `axis` (right-handed),
    /// as rows.
    fn axis_turn(axis: [f64; 3], deg: f64) -> Rotation {
        let (s, c) = deg.to_radians().sin_cos();
        let [x, y, z] = axis;
        let t = 1.0 - c;
        [
            [c + x * x * t, x * y * t - z * s, x * z * t + y * s],
            [y * x * t + z * s, c + y * y * t, y * z * t - x * s],
            [z * x * t - y * s, z * y * t + x * s, c + z * z * t],
        ]
    }

    fn times(r: &Rotation, p: [f32; 3]) -> [f32; 3] {
        let p = p.map(f64::from);
        r.map(|row| (row[0] * p[0] + row[1] * p[1] + row[2] * p[2]) as f32)
    }

    fn near(a: [f32; 3], b: [f32; 3]) -> bool {
        (0..3).all(|k| (a[k] - b[k]).abs() < 1e-5)
    }

    /// A model of one triangle, one light and one moving part that both
    /// turns and slides.
    fn posed_model() -> Model {
        let vertex = |pos: [f32; 3], normal: [f32; 3]| Vertex { pos, normal, uv: [0.25, 0.75] };
        Model {
            meshes: vec![Mesh {
                vertices: vec![
                    vertex([1.0, 2.0, 3.0], [0.0, 0.0, 1.0]),
                    vertex([-4.0, 0.5, 2.0], [0.6, 0.8, 0.0]),
                    vertex([0.0, 7.0, -1.0], [0.0, 1.0, 0.0]),
                ],
                indices: vec![0, 1, 2],
                part: Some(0),
                ..Default::default()
            }],
            lights: vec![LightPoint {
                pos: [0.5, 9.0, -2.0],
                dir: [0.0, -0.6, 0.8],
                color: [1.0; 3],
                intensity: 100.0,
                cone_deg: 90.0,
                spill: true,
                flashing: false,
                blink: None,
                turn: Some(Turn { rpm: 12.0, phase_s: 0.0 }),
                flare: None,
                candela: false,
                part: Some(0),
            }],
            parts: vec![MovingPart {
                parent: None,
                pivot: [1.0, 3.0, 0.5],
                axis: [0.0, 0.0, 1.0],
                turn: vec![(0.0, 0.0), (2.0, 90.0)],
                slide: vec![(0.0, [1.0, 3.0, 0.5]), (2.0, [1.0, 4.0, 0.5])],
                loop_s: 2.0,
                dataref: None,
                hidden: Vec::new(),
            }],
            ..Default::default()
        }
    }

    #[test]
    fn rotating_a_model_turns_its_points_directions_lights_and_parts_alike() {
        let r = axis_turn([0.48, 0.6, 0.64], 37.0);
        let before = posed_model();
        let mut after = before.clone();
        after.rotate(&r);
        for (a, b) in after.meshes[0].vertices.iter().zip(&before.meshes[0].vertices) {
            assert!(near(a.pos, times(&r, b.pos)), "{a:?} {b:?}");
            assert!(near(a.normal, times(&r, b.normal)), "{a:?} {b:?}");
            assert_eq!(a.uv, b.uv);
        }
        assert_eq!(after.meshes[0].indices, before.meshes[0].indices, "a turn keeps the winding");
        let (l, l0) = (&after.lights[0], &before.lights[0]);
        assert!(near(l.pos, times(&r, l0.pos)) && near(l.dir, times(&r, l0.dir)), "{l:?}");
        // A turning light keeps its rhythm: the writer turns it about the vertical.
        assert_eq!((l.turn, l.intensity, l.cone_deg), (l0.turn, l0.intensity, l0.cone_deg));
        let (p, p0) = (&after.parts[0], &before.parts[0]);
        assert!(near(p.pivot, times(&r, p0.pivot)) && near(p.axis, times(&r, p0.axis)), "{p:?}");
        for (k, k0) in p.slide.iter().zip(&p0.slide) {
            assert!(k.0 == k0.0 && near(k.1, times(&r, k0.1)), "{k:?}");
        }
        assert_eq!((&p.turn, p.loop_s), (&p0.turn, p0.loop_s), "the keys are degrees about the axis turned with it");
    }

    /// Where the moving part (index 0, no parent) carries the rest point `p`
    /// `t` seconds in (keys interpolated linearly): `c(t) + Q(t) (p - pivot)`.
    fn moved(part: &MovingPart, p: [f32; 3], t: f32) -> [f32; 3] {
        let at = |keys: &[(f32, f32)]| {
            let i = keys.iter().rposition(|k| k.0 <= t).unwrap_or(0);
            let (a, b) = (keys[i], keys[(i + 1).min(keys.len() - 1)]);
            if b.0 > a.0 { a.1 + (b.1 - a.1) * (t - a.0) / (b.0 - a.0) } else { a.1 }
        };
        let deg = at(&part.turn) as f64;
        let c = [0, 1, 2].map(|k| at(&part.slide.iter().map(|s| (s.0, s.1[k])).collect::<Vec<_>>()));
        let q = axis_turn(part.axis.map(f64::from), deg);
        let d = times(&q, [0, 1, 2].map(|k| p[k] - part.pivot[k]));
        [0, 1, 2].map(|k| c[k] + d[k])
    }

    #[test]
    fn a_rotated_model_s_moving_part_moves_as_the_rotated_whole() {
        // At every moment a point of the part, moved and then turned with the
        // model, is where the turned model's part moves it.
        let r = axis_turn([0.0, 0.6, 0.8], -63.0);
        let before = posed_model();
        let mut after = before.clone();
        after.rotate(&r);
        for t in [0.0, 0.5, 1.3, 2.0] {
            for (v, v0) in after.meshes[0].vertices.iter().zip(&before.meshes[0].vertices) {
                let (a, b) = (moved(&after.parts[0], v.pos, t), times(&r, moved(&before.parts[0], v0.pos, t)));
                assert!(near(a, b), "at {t} s: {a:?} {b:?}");
            }
        }
    }

    #[test]
    fn vertex_colour_tints_remain_linear_until_material_export() {
        let tint = tint_of([0.5, 0.0, 1.0]).unwrap();
        assert_eq!(tint[0], (0.5_f32 * TINT_STEPS).round() as u8);
        assert_eq!(tint[1], 0);
        assert_eq!(tint[2], 31);
    }

}
