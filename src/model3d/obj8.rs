//! Writing X-Plane OBJ8 files.
//!
//! OBJ8 allows one base texture per object, while an Asobo model usually has
//! several materials with a texture each. A model is therefore split into one
//! object per base texture; all of them are placed at the same point.
//!
//! Axes are turned 180 degrees about the vertical. In MSFS model files a model
//! faces +Z with +X on its left (glTF convention), so for a placement heading of
//! zero +Z points north and +X west. X-Plane object space has +X east and +Z
//! south, so X and Z are both negated. This is a rotation, not a mirror, so
//! triangle winding is unchanged. (O'Hare's Terminal 3 confirms it: its model
//! lies at +X and -Z of a container placed with heading 180, and the terminal
//! is east and north of that point.) Texture rows also need care: glTF
//! puts V = 0 at the top of the image and X-Plane puts T = 0 at the bottom, so
//! T = 1 - V. The texture converter writes every image top row first, DDS and
//! PNG alike, as MSFS stores it and X-Plane 12 draws it, so the same rule holds
//! for every texture format.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use super::flood::{self, GLARE_MIN_CD, HEAD_GLOW_CD};
use super::glb::{turn_period_s, AlphaMode, Blink, FxMap, LightPoint, Material, Mesh, Model, MovingPart, Turn};
use crate::texture::rooms::RoomLayout;
use crate::texture::GLASS_LIT_CELLS;

/// How to write one object.
#[derive(Debug, Clone, Default)]
pub struct ObjOptions {
    /// Path of the base texture relative to the object file.
    pub texture: Option<String>,
    /// Uniform scale baked into the vertices (DSF placements cannot scale).
    pub scale: f32,
    /// Height in metres added to every vertex, for objects MSFS places above
    /// the ground: its quarter metres (the DSF row adds the rest, see
    /// `objects::height_split`).
    pub offset_y: f32,
    /// Night texture: X-Plane shows it after dark, like MSFS's day/night
    /// emissive materials.
    pub texture_lit: Option<String>,
    /// Write the model's lights into this object (only one object per model).
    pub lights: bool,
    /// Normal map in X-Plane's NORMAL_METALNESS layout.
    pub texture_normal: Option<String>,
    /// Map every vertex to the room texture of glowing glass (see
    /// [`glass_uv`]) instead of its own UVs, for untextured glass.
    pub glass_uv: bool,
    /// GLOBAL_luminance: how bright the night texture is, in nits.
    pub luminance: Option<u32>,
    /// Draw blended glass opaque, with the opaque spans: glass at a glass
    /// opacity of 100% (see [`glass_alpha`]) needs no blending.
    pub opaque_glass: bool,
    /// The candela of each of the model's lights, `None` for a light not
    /// written (see [`flood::light_levels`]). Measured from the first part's
    /// model when not given, or when not one per light; a caller writing
    /// several objects of one model measures once and passes them here.
    pub light_levels: Option<Vec<Option<f32>>>,
    /// The glows of the lamp heads among this object's meshes (see
    /// [`head_glows`]), written in every level of detail after the lights.
    pub head_glows: Vec<HeadGlow>,
    /// Laminar's inset lights at the foot of this object's glow cards (see
    /// [`card_lights`]), written in every level of detail after the head
    /// glows.
    pub card_lights: Vec<CardLight>,
    /// Write the meshes as draped geometry (a projected mesh): every
    /// triangle between ATTR_draped and ATTR_no_draped, at this layer, with
    /// blending as a global property, no attribute state, no turned-over
    /// copies, no lights, no LOD lines (X-Plane drapes the triangles onto the
    /// ground and ignores attribute state and the object LOD system for
    /// them). The writer also leaves out the night, luminance and normal-map
    /// lines and the glass texture remap, whatever the other options say.
    /// Only the first level of detail is written. The meshes must be all
    /// opaque or all non-opaque (`draped_groups` in objects.rs splits them),
    /// as the one blend state is set by any opaque material.
    pub draped: Option<DrapedLayer>,
}

/// The layer group of a draped object (`ATTR_layer_group_draped`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct DrapedLayer {
    pub group: &'static str,
    /// -5 to +5, written as a plain integer (`runways 2`).
    pub offset: i8,
}

/// Rooms seen through glowing glass: 3 m wide, one 4 m floor high.
const ROOM: [f32; 2] = [3.0, 4.0];

/// Texture coordinates of a vertex of untextured glowing glass, from its
/// position and normal in object space: the room texture tiles in world
/// scale, with S along the pane's horizontal and T up from the ground (the
/// texture repeats every [`GLASS_LIT_CELLS`] rooms: 384 m across, 512 m up).
/// The horizontal is the
/// object axis the normal turns least from, not the exact one across the
/// normal: along curved glass with smooth normals the exact one turns from
/// vertex to vertex and squeezes the rooms to nothing, where an axis only
/// stretches them (by at most 1.41 at 45 degrees). Roof glass is mapped
/// from above.
fn glass_uv(pos: [f32; 3], normal: [f32; 3]) -> [f32; 2] {
    let [x, y, z] = pos;
    let [nx, ny, nz] = normal.map(f32::abs);
    let (s, t) = if ny > nx.max(nz) {
        (x, z)
    } else if nx > nz {
        (z, y)
    } else {
        (x, y)
    };
    let cells = GLASS_LIT_CELLS as f32;
    [s / (ROOM[0] * cells) + 0.0, t / (ROOM[1] * cells) + 0.0]
}

/// The textures one object carries: base, night and, when normal maps are
/// converted, the normal map with its metal/roughness companion.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TextureKey {
    pub base: Option<String>,
    pub lit: Option<String>,
    /// The material's emissiveFactor drawn onto `lit` (see
    /// [`emissive_factor_bytes`]): `None` when it leaves the texture as it
    /// is. Materials on one night texture with different factors need a
    /// copy of it each.
    pub lit_factor: Option<[u8; 3]>,
    pub normal: Option<String>,
    pub metal_rough: Option<String>,
    /// The material's metallicFactor and roughnessFactor as 8-bit scales of
    /// `metal_rough`'s channels (255 is 1); zero without that texture.
    pub metal_rough_scale: [u8; 2],
    /// The material's normalTexture.scale as an 8-bit value (255 is 1), the
    /// strength of `normal`; 255 without a normal map.
    pub normal_scale: u8,
    /// The material is drawn opaque (`drawn_alpha`) but its base texture has see-through texels,
    /// so the object needs a copy of it made opaque.
    pub opaque: bool,
    /// The material is blended glass (see [`glass_alpha`]) on a base
    /// texture, so the object needs a copy whose alpha pattern is scaled to
    /// the selected glass opacity.
    pub glass: bool,
    /// The material's solid colour (see [`material_colour`]) when it has no
    /// base texture. Textured images are kept byte-for-byte in their original
    /// colour; glTF baseColorFactor RGB is not baked into texture pixels.
    pub tint: Option<[u8; 4]>,
    /// Alpha-only multiplier for a textured non-glass BLEND/MASK material.
    /// Its RGB factor is intentionally ignored; this only scales source alpha.
    pub alpha_factor: Option<u8>,
    /// The night colour of a material that glows by its emissiveFactor
    /// alone, with no emissiveTexture (see [`emissive_colour`]).
    pub lit_colour: Option<[u8; 4]>,
    /// Building glass given the night glow of lit rooms behind it (see
    /// [`glows_as_glass`]).
    pub glass_glow: bool,
    /// A night texture made from the day texture: the material is on a
    /// building (with night lights on) and has a base texture but no night
    /// glow of its own, is not a decal and does not get the glass glow (see
    /// [`split_by_texture_glowing`]).
    pub night: bool,
    /// The rooms of an MSFS parallax window on a base texture (see
    /// [`draws_rooms`]), drawn into a copy of it behind its panes.
    pub rooms: Option<RoomsKey>,
}

/// Every field empty, except the normal scale at full strength (255), as
/// [`TextureKey::normal_scale`] is without a normal map, so a key made with
/// only a normal map names the unscaled file.
impl Default for TextureKey {
    fn default() -> Self {
        TextureKey {
            base: None,
            lit: None,
            lit_factor: None,
            normal: None,
            metal_rough: None,
            metal_rough_scale: [0, 0],
            normal_scale: 255,
            opaque: false,
            glass: false,
            tint: None,
            alpha_factor: None,
            lit_colour: None,
            glass_glow: false,
            night: false,
            rooms: None,
        }
    }
}

/// The rooms an MSFS parallax window shows behind its panes
/// (`texture::rooms`): its behind-window texture, and how that texture's
/// rooms lie over the window texture.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RoomsKey {
    pub behind: String,
    pub layout: RoomLayout,
    /// Gamma-encoded base-colour factor applied only to the window texels
    /// when composing the day rooms image. The room-atlas pixels remain
    /// untouched; this is a parallax-composite operation, not a general
    /// textured-image recolouring pass.
    pub window_factor: Option<[u8; 3]>,
}

/// The glass opacity, in percent, when the user chooses none.
pub const DEFAULT_GLASS_OPACITY: u8 = 50;

/// The alpha blended MSFS glass is drawn at, for a glass opacity in percent
/// (1 to 100, the user's choice for every scenery): 50% is 128, 100% is 255.
/// MSFS glass gets its look from reflections (the SDK sets a windshield's
/// base colour alpha to about 0.01 and its reflection mask to 1), which
/// X-Plane does not draw, so at its own alpha it all but vanishes; at the
/// chosen opacity it reads as glass that much see-through. At 100% it is
/// solid and drawn opaque (see [`ObjOptions::opaque_glass`]). Glass under
/// MASK is cut out at its alpha cutoff, so it is left as it is.
pub fn glass_alpha(opacity: u8) -> u8 {
    ((u32::from(opacity.min(100)) * 255 + 50) / 100) as u8
}

/// Whether a material is blended MSFS glass, drawn at [`glass_alpha`].
fn blended_glass(m: &Material) -> bool {
    m.glass && m.alpha == AlphaMode::Blend
}

/// Whether a material is an MSFS parallax window on a base texture, drawn
/// as its rooms composited behind the window texture's panes, opaque (see
/// `texture::rooms::compose`). EDDF has 193 parallax materials, Heathrow 65.
fn draws_rooms(m: &Material) -> bool {
    m.parallax.is_some() && m.base_color.is_some()
}

/// A material's baseColorFactor as 8-bit RGBA: colour encoded with a 2.2
/// gamma, as 8-bit textures store it (0.2275 is 130), and alpha as it is,
/// or 255 for OPAQUE materials, which ignore it, and the alpha of the glass
/// opacity (in percent, see [`glass_alpha`]) for blended glass.
pub fn material_colour(m: &Material, glass_opacity: u8) -> [u8; 4] {
    let byte = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    let [r, g, b, a] = m.base_color_factor;
    let encode = |c: f32| byte(c.clamp(0.0, 1.0).powf(1.0 / 2.2));
    let alpha = if blended_glass(m) {
        glass_alpha(glass_opacity)
    } else if m.alpha == AlphaMode::Opaque {
        255
    } else {
        byte(a)
    };
    [encode(r), encode(g), encode(b), alpha]
}

/// A material's emissiveFactor as the 8-bit colour its emissive texture is
/// multiplied by (glTF: emissive = texture x factor, in linear light), with
/// the 2.2 gamma of [`material_colour`], so the product of the 8-bit values
/// stands for the product in linear light. `None` when the factor leaves the
/// texture as it is (every channel within 1/255 of 1, `texture::night_factor_is_identity`),
/// or when it carries no colour. A channel above 1 is an emission scale (the
/// SDK calls 1 "obviously not very bright", lamps are written at 10 to 100)
/// and counts as 1 (the code clamps a channel above 1 to 1: the 8-bit key and
/// name cannot carry more, and the dim caps a bright texture anyway): the
/// factor then brightens nothing, and the texture is
/// dimmed to X-Plane's level by `texture::night_lit_png` where it lights
/// most of its surface.
pub fn emissive_factor_bytes(m: &Material) -> Option<[u8; 3]> {
    if m.emissive_factor.iter().all(|&c| c <= 0.0) {
        return None;
    }
    let encode = |c: f32| (c.clamp(0.0, 1.0).powf(1.0 / 2.2) * 255.0).round() as u8;
    let bytes = m.emissive_factor.map(encode);
    (!crate::texture::night_factor_is_identity(bytes)).then_some(bytes)
}

/// The least metallicFactor and the largest roughnessFactor of a smooth
/// metal (see [`smooth_metal`]): the Freezone's "Windows" are 0.6 and 0.2.
const SMOOTH_METAL_METALLIC: f32 = 0.5;
const SMOOTH_METAL_ROUGHNESS: f32 = 0.3;

/// The share of its 8-bit colour a smooth metal keeps on a building's
/// upright faces (see [`darkened`]): white becomes 595959 (89), inside the
/// range of Laminar's own building glass (26 to 123 of 255).
const DARK_METAL_SHARE: f32 = 0.35;

/// How upright a material's faces must be, as the area-weighted mean |n.y|
/// of its triangles' face normals (0 = all vertical, the measure
/// [`horizontal_materials`] takes for roofs), for a smooth metal on it to
/// be written dark. Walls and window bands are under 0.2; metal roofs and
/// claddings over walls and roof together are not, and keep their colour.
pub const UPRIGHT_SHARE: f64 = 0.2;

/// Whether a material is untextured smooth metal: no base colour texture,
/// OPAQUE or MASK, metallicFactor at least 0.5 and roughnessFactor at most
/// 0.3. MSFS draws such a material mostly as a reflection of the sky (the
/// Dubai Freezone's window bands, "Windows": white, 0.6 / 0.2, 26,503 m²,
/// come out dark teal there); X-Plane draws no reflection without a gloss
/// the user rejected, so it would show the plain colour: white. Over the 27
/// measured packs, on buildings' upright faces, 31 such materials in 23
/// models (121 placements, 36,397 m²) are written at [`DARK_METAL_SHARE`];
/// the Freezone is 26,800 m² of that.
pub fn smooth_metal(m: &Material) -> bool {
    m.base_color.is_none()
        && m.alpha != AlphaMode::Blend
        && m.metallic_factor >= SMOOTH_METAL_METALLIC
        && m.roughness_factor <= SMOOTH_METAL_ROUGHNESS
}

/// A colour at [`DARK_METAL_SHARE`] of its 8-bit value, hue and alpha kept
/// (in 8-bit, not linear: 35% of linear white would be 9e9e9e, above
/// Laminar's range).
pub fn darkened([r, g, b, a]: [u8; 4]) -> [u8; 4] {
    let dark = |v: u8| (v as f32 * DARK_METAL_SHARE).round() as u8;
    [dark(r), dark(g), dark(b), a]
}

/// The night colour of a material that glows by its emissiveFactor but has
/// no emissiveTexture, which MSFS draws glowing all over: the factor scaled
/// to at most 1 and gamma-encoded as [`material_colour`] does. In MSFS the
/// factor is the colour times an emissive scale, and the SDK calls a value
/// of 1 "obviously not very bright": lamps and signs are written at 10 to
/// 100 (OMAA's lamp material "emis white" is 61.9, 91.5, 100, untextured,
/// with the day-night switch). So a textured material without the switch
/// glows only from 1 up: of the 483 factor-only glowing materials in the 27
/// measured packs, those that plainly must not glow (iniBuilds' buses,
/// trailers and tugs, Sochi's helicopters, Heathrow's clutter, Gatwick's
/// road decals) are all textured, unswitched and below 1, where X-Plane
/// would light them grey all over (Dubai's buses at 0.392 came out 65%
/// grey); the real lamps and signs below 1 are untextured or carry the
/// switch.
/// X-Plane 12 adds a night texture's alpha to the day texture's, so over a
/// blended or masked surface its alpha is 0, adding no coverage at night;
/// for an opaque one it is 255, as in Laminar's night textures (it changes
/// nothing there).
pub fn emissive_colour(m: &Material) -> Option<[u8; 4]> {
    if m.emissive.is_some() || m.emissive_strength <= 0.0 {
        return None;
    }
    if m.base_color.is_some() && !m.day_night_switch && m.emissive_strength < 1.0 {
        return None;
    }
    let scale = m.emissive_strength.max(1.0);
    let encode = |c: f32| ((c / scale).clamp(0.0, 1.0).powf(1.0 / 2.2) * 255.0).round() as u8;
    let [r, g, b] = m.emissive_factor;
    let alpha = if m.alpha == AlphaMode::Opaque { 255 } else { 0 };
    Some([encode(r), encode(g), encode(b), alpha])
}

/// The largest factor below which a textured, unswitched glow over a whole
/// model is taken for a stray emissive (see [`weak_glows_all_over`]).
const WEAK_GLOW: f32 = 2.0;

/// The share of a model's triangles a material must cover to glow "all
/// over" (see [`weak_glows_all_over`]).
const ALL_OVER_SHARE: f64 = 0.99;

/// The materials of `model` that [`emissive_colour`] would light but that
/// glow all over a vehicle or prop by a stray emissive: textured, without
/// the day-night switch, a largest factor below [`WEAK_GLOW`], and at least
/// [`ALL_OVER_SHARE`] of the model's triangles. Lamps are a part of a model
/// or untextured. Of the 21 textured, unswitched factor-only glows over a
/// whole model in the 27 measured packs, two are at 1 to 2: Dubai's small
/// pushback tug (1.176, 300/255, 4 placements), which drew white all over,
/// and Abu Dhabi's KDTW_DME_Shed_Square (1, not placed). The rest are below
/// 1 (vehicles, sheds, ground markings) or well above 2: Dubai's fuel truck
/// (95.7, not placed) and Orbx's red point light (6, 1 placement), a real
/// lamp that keeps its glow.
fn weak_glows_all_over(model: &Model) -> std::collections::BTreeSet<usize> {
    let mut tris = vec![0usize; model.materials.len()];
    let mut total = 0usize;
    for mesh in &model.meshes {
        let n = mesh.indices.len() / 3;
        total += n;
        if let Some(t) = tris.get_mut(mesh.material) {
            *t += n;
        }
    }
    (0..model.materials.len())
        .filter(|&i| {
            let m = &model.materials[i];
            m.base_color.is_some()
                && !m.day_night_switch
                && m.emissive_strength < WEAK_GLOW
                && total > 0
                && tris[i] as f64 >= ALL_OVER_SHARE * total as f64
        })
        .collect()
}

/// Glass that is not a building's, by what its material or texture name
/// holds. "Plane" is left out: Blender names plane meshes "Plane.042", and
/// materials after them, far more often than aircraft ("aircraft" and
/// "airplane" cover those). So is "windshield": terminal glass is often
/// named "wind shield" (OMAA's Terminal 3, Terminal1 and tower, UDYZ's
/// "windshield no doble"), and vehicles are too small to be buildings.
const NOT_BUILDING_GLASS: [&str; 7] = ["jetway", "water", "vehicle", "truck", "aircraft", "airplane", "aeroplane"];

/// The same for short words, which count only as words of their own
/// ("Car_Glass", "CarGlass" and "bus window", not "cargo" or "business").
const NOT_BUILDING_GLASS_WORDS: [&str; 4] = ["car", "bus", "tug", "gse"];

/// The words of a name, lower case: split at anything not a letter or
/// digit, between letters and digits, and before a capital after a small
/// letter.
fn words(name: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut prev: Option<char> = None;
    for c in name.chars() {
        if !c.is_alphanumeric() {
            prev = None;
            continue;
        }
        let join = prev
            .is_some_and(|p| p.is_alphabetic() == c.is_alphabetic() && !(p.is_lowercase() && c.is_uppercase()));
        match out.last_mut().filter(|_| join) {
            Some(w) => w.extend(c.to_lowercase()),
            None => out.push(c.to_lowercase().collect()),
        }
        prev = Some(c);
    }
    out
}

/// Whether a material's name or base texture name says it is not a
/// building's glass (see [`NOT_BUILDING_GLASS`] and [`NOT_BUILDING_GLASS_WORDS`]).
fn not_building_glass(m: &Material) -> bool {
    [Some(m.name.as_str()), m.base_color.as_deref()].into_iter().flatten().any(|n| {
        let lower = n.to_lowercase();
        NOT_BUILDING_GLASS.iter().any(|w| lower.contains(w))
            || words(n).iter().any(|w| NOT_BUILDING_GLASS_WORDS.contains(&w.as_str()))
    })
}

/// Whether glass on a building (a model 15 m or larger) glows at night as
/// lit rooms behind it: blended glass (see [`glass_alpha`]) with no glow of
/// its own, unless its material or base texture name says it is on a
/// jetway, a vehicle or an aircraft, or is water (see
/// [`NOT_BUILDING_GLASS`]). MSFS lights terminals from inside; X-Plane
/// draws glass dark at night. The glow is meant for glass at 100% opacity
/// (the command line allows it at no other), which shows no rooms behind it.
pub fn glows_as_glass(m: &Material) -> bool {
    blended_glass(m) && m.emissive_strength <= 0.0 && !not_building_glass(m)
}

/// The texels of a texture a set of meshes use: a [`UvCover::GRID`] square bit
/// grid over UV space, one `u64` a row (bit `c` of row `r` is the cell at
/// column `c`, row `r` counted from the top of the image, glTF's V = 0). The
/// night dim of a texture is judged over these cells, not the whole image
/// (see `objects::Planner::night_verdict`).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct UvCover {
    rows: [u64; UvCover::GRID],
}

impl UvCover {
    pub const GRID: usize = crate::texture::COVER_GRID;

    pub fn rows(&self) -> &[u64; UvCover::GRID] {
        &self.rows
    }

    fn mark(&mut self, col: i64, row: i64) {
        let g = Self::GRID as i64;
        self.rows[row.rem_euclid(g) as usize] |= 1u64 << col.rem_euclid(g);
    }

    fn is_marked(&self, col: i64, row: i64) -> bool {
        let g = Self::GRID as i64;
        self.rows[row.rem_euclid(g) as usize] >> col.rem_euclid(g) & 1 == 1
    }

    fn is_full(&self) -> bool {
        self.rows.iter().all(|&r| r == u64::MAX)
    }
}

/// Whether the triangle `t` (in cell units) overlaps the open cell square
/// `[x, x + 1] x [y, y + 1]`: one that only touches it along an edge does
/// not, so a sprite ending on a cell boundary leaves the next cell unused.
fn triangle_overlaps_cell(t: &[[f64; 2]; 3], x: f64, y: f64) -> bool {
    const EPS: f64 = 1e-4;
    let corners = [[x, y], [x + 1.0, y], [x, y + 1.0], [x + 1.0, y + 1.0]];
    // The square's own axes.
    for axis in 0..2 {
        let (lo, hi) = t.iter().fold((f64::MAX, f64::MIN), |(lo, hi), p| (lo.min(p[axis]), hi.max(p[axis])));
        let c = if axis == 0 { x } else { y };
        if hi <= c + EPS || lo >= c + 1.0 - EPS {
            return false;
        }
    }
    // The triangle's edge normals.
    for i in 0..3 {
        let (a, b) = (t[i], t[(i + 1) % 3]);
        let n = [-(b[1] - a[1]), b[0] - a[0]];
        let len = (n[0] * n[0] + n[1] * n[1]).sqrt();
        if len == 0.0 {
            continue;
        }
        let proj = |p: &[f64; 2]| (p[0] * n[0] + p[1] * n[1]) / len;
        let (tlo, thi) = t.iter().map(proj).fold((f64::MAX, f64::MIN), |(l, h), v| (l.min(v), h.max(v)));
        let (clo, chi) = corners.iter().map(proj).fold((f64::MAX, f64::MIN), |(l, h), v| (l.min(v), h.max(v)));
        if chi <= tlo + EPS || clo >= thi - EPS {
            return false;
        }
    }
    true
}

/// The cells of UV space the triangles of these meshes (the mesh indices into
/// each model) cover, each UV mapped as the writer maps it (the material's
/// tiling and offset are already in the vertices; a UV outside 0..1 wraps,
/// as the sim repeats a texture). A triangle with no area marks the cells of
/// its corners; one spanning the whole grid on an axis marks every cell of
/// its range on that axis.
pub fn uv_cover(parts: &[(&Model, &[usize])]) -> UvCover {
    let g = UvCover::GRID as f64;
    let mut cover = UvCover { rows: [0; UvCover::GRID] };
    for &(model, meshes) in parts {
        for &mesh in meshes {
            let Some(mesh) = model.meshes.get(mesh) else { continue };
            for tri in mesh.indices.chunks_exact(3) {
                let corners: Option<Vec<[f64; 2]>> = tri
                    .iter()
                    .map(|&i| mesh.vertices.get(i as usize).map(|v| [v.uv[0] as f64 * g, v.uv[1] as f64 * g]))
                    .collect();
                let Some(c) = corners else { continue };
                if c.iter().any(|p| !p[0].is_finite() || !p[1].is_finite()) {
                    continue;
                }
                let t = [c[0], c[1], c[2]];
                let area = ((t[1][0] - t[0][0]) * (t[2][1] - t[0][1]) - (t[2][0] - t[0][0]) * (t[1][1] - t[0][1])).abs();
                if area < 1e-9 {
                    for p in &t {
                        cover.mark(p[0].floor() as i64, p[1].floor() as i64);
                    }
                    continue;
                }
                let lo = |a: usize| t.iter().map(|p| p[a]).fold(f64::MAX, f64::min);
                let hi = |a: usize| t.iter().map(|p| p[a]).fold(f64::MIN, f64::max);
                let (x0, x1) = (lo(0).floor() as i64, (hi(0).ceil() as i64 - 1).max(lo(0).floor() as i64));
                let (y0, y1) = (lo(1).floor() as i64, (hi(1).ceil() as i64 - 1).max(lo(1).floor() as i64));
                let whole = |a, b| b - a + 1 >= UvCover::GRID as i64;
                let (all_x, all_y) = (whole(x0, x1), whole(y0, y1));
                let (x1, y1) = (if all_x { x0 + UvCover::GRID as i64 - 1 } else { x1 }, if all_y { y0 + UvCover::GRID as i64 - 1 } else { y1 });
                for y in y0..=y1 {
                    for x in x0..=x1 {
                        if cover.is_marked(x, y) {
                            continue;
                        }
                        if all_x || all_y || triangle_overlaps_cell(&t, x as f64, y as f64) {
                            cover.mark(x, y);
                        }
                    }
                }
                if cover.is_full() {
                    return cover;
                }
            }
        }
    }
    cover
}

/// Group a model's meshes by the textures they need, in a stable order. An
/// object can carry one of each, so glowing materials (and, with `normals`,
/// materials with their own normal map or metal/roughness texture) get
/// their own group. So do materials drawn opaque (`drawn_alpha`) on a base texture that
/// `see_through` says has see-through texels, since BLEND and MASK materials
/// on it need the alpha kept, blended glass on a base texture (see
/// [`TextureKey::glass`]), and materials of different colours (see
/// [`TextureKey::tint`]). Glass is keyed at [`DEFAULT_GLASS_OPACITY`].
pub fn split_by_texture(
    model: &Model,
    normals: bool,
    see_through: impl Fn(&str) -> bool,
) -> Vec<(TextureKey, Vec<usize>)> {
    split_by_texture_glowing(model, normals, false, DEFAULT_GLASS_OPACITY, see_through, false, false)
}

/// [`split_by_texture`] for a model that, when `glass_glow`, gives its glass
/// the night glow of lit rooms (see [`glows_as_glass`]) and an object of its
/// own for it, with blended glass at `glass_opacity` percent (see
/// [`glass_alpha`]). `night_lights` says the model is a building whose
/// textured materials without a night texture of their own get one made
/// from their day texture (the caller passes `false` for a model too small
/// to be a building or with the option off). `building` says the model is
/// 15 m or larger (see `objects::BUILDING_RADIUS`), whose untextured smooth
/// metal on upright faces is written dark (see [`smooth_metal`]).
pub fn split_by_texture_glowing(
    model: &Model,
    normals: bool,
    glass_glow: bool,
    glass_opacity: u8,
    see_through: impl Fn(&str) -> bool,
    night_lights: bool,
    building: bool,
) -> Vec<(TextureKey, Vec<usize>)> {
    let mut groups: BTreeMap<TextureKey, Vec<usize>> = BTreeMap::new();
    let flatness = if night_lights || building { face_flatness(model) } else { Default::default() };
    let flat = if night_lights { horizontal_materials(&flatness) } else { Default::default() };
    // Smooth metal on a building's upright faces is written dark (see `smooth_metal`).
    let dark: std::collections::BTreeSet<usize> = if building {
        upright_materials(&flatness)
            .into_iter()
            .filter(|&i| model.materials.get(i).is_some_and(smooth_metal))
            .collect()
    } else {
        Default::default()
    };
    let stray = weak_glows_all_over(model);
    for (i, mesh) in model.meshes.iter().enumerate() {
        if mesh.indices.is_empty() {
            continue;
        }
        let m = model.materials.get(mesh.material);
        let normal = m.filter(|_| normals).and_then(|m| m.normal.clone());
        let base = m.and_then(|m| m.base_color.clone());
        let metal_rough = m.filter(|_| normals).and_then(|m| m.metal_rough.clone());
        let byte = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
        let metal_rough_scale = match m.filter(|_| metal_rough.is_some()) {
            Some(m) => [byte(m.metallic_factor), byte(m.roughness_factor)],
            None => [0, 0],
        };
        let normal_scale = m.filter(|_| normal.is_some()).map_or(255, |m| byte(m.normal_scale));
        let glass = base.is_some() && m.is_some_and(blended_glass);
        let lit = m.filter(|m| m.emissive_strength > 0.0).and_then(|m| m.emissive.clone());
        let lit_factor = m.filter(|_| lit.is_some()).and_then(emissive_factor_bytes);
        let lit_colour = m.and_then(emissive_colour).filter(|_| !stray.contains(&mesh.material));
        let glass_glow = glass_glow && m.is_some_and(glows_as_glass);
        // A textured part with no night glow of its own gets one made from
        // its day texture; decals light nothing, and neither do roofs and
        // floors (see `horizontal_materials`).
        let night = night_lights
            && base.is_some()
            && lit.is_none()
            && lit_colour.is_none()
            && !glass_glow
            && !m.is_some_and(|m| m.decal)
            && !flat.contains(&mesh.material);
        let key = TextureKey {
            opaque: m.is_some_and(|m| drawn_alpha(m, false) == AlphaMode::Opaque)
                && base.as_deref().is_some_and(&see_through),
            // Only untextured materials become generated colour textures.
            // A textured base image is never recoloured by baseColorFactor.
            // Preserve only a separate alpha factor for ordinary BLEND/MASK
            // materials: it scales the source alpha without changing RGB.
            tint: if base.is_none() {
                m.map(|m| material_colour(m, glass_opacity))
                    .map(|c| if dark.contains(&mesh.material) { darkened(c) } else { c })
                    .map(|[r, g, b, a]| [r, g, b, if glass { 255 } else { a }])
            } else {
                None
            },
            alpha_factor: (base.is_some() && !m.is_some_and(|m| m.glass))
                .then(|| m.filter(|m| m.alpha != AlphaMode::Opaque).map(|m| byte(m.base_color_factor[3])))
                .flatten()
                .filter(|&alpha| alpha < 255),
            glass,
            base,
            lit,
            lit_factor,
            lit_colour,
            glass_glow,
            night,
            // A parallax window's rooms, laid out as its material says.
            rooms: m.filter(|material| draws_rooms(material)).and_then(|material| {
                material.parallax.as_ref().map(|p| {
                    let c = material_colour(material, glass_opacity);
                    let window_factor = [c[0], c[1], c[2]];
                    RoomsKey {
                        behind: p.behind.clone(),
                        layout: RoomLayout::new(p.room_size, p.rooms),
                        window_factor: (window_factor != [255; 3]).then_some(window_factor),
                    }
                })
            }),
            // Without a normal map of its own a metal/roughness texture
            // still needs one (a flat one) to carry it into X-Plane.
            metal_rough,
            metal_rough_scale,
            normal_scale,
            normal,
        };
        groups.entry(key).or_default().push(i);
    }
    groups.into_iter().collect()
}

/// How horizontal a material's faces must be, as the area-weighted mean of
/// |n.y| of its triangles' face normals (1 = all flat), for it to be a roof
/// or a floor, which gets no night texture made from its day texture: lit
/// from its grain it showed as glowing speckle seen from above, and real
/// buildings light their windows, not their roofs. On Riyadh 42 of 294
/// night-textured objects are at least this flat.
pub const NIGHT_ROOF_SHARE: f64 = 0.8;

/// The area-weighted mean of |n.y| over each material's triangles (1 = all
/// horizontal, 0 = all vertical), for materials with any area. The face
/// normal is the cross product of the triangle's edges, whose length is
/// twice its area, so the weighted sum of |n.y| is half the sum of the cross
/// products' |y|. Model space has Y up.
fn face_flatness(model: &Model) -> BTreeMap<usize, f64> {
    // Per material: (sum of |cross.y|, sum of |cross|), both twice the area.
    let mut sums: BTreeMap<usize, (f64, f64)> = BTreeMap::new();
    for mesh in &model.meshes {
        let at = |i: u32| mesh.vertices.get(i as usize).map(|v| v.pos.map(f64::from));
        for t in mesh.indices.chunks_exact(3) {
            let (Some(a), Some(b), Some(c)) = (at(t[0]), at(t[1]), at(t[2])) else { continue };
            let (e1, e2) = ([b[0] - a[0], b[1] - a[1], b[2] - a[2]], [c[0] - a[0], c[1] - a[1], c[2] - a[2]]);
            let n = [e1[1] * e2[2] - e1[2] * e2[1], e1[2] * e2[0] - e1[0] * e2[2], e1[0] * e2[1] - e1[1] * e2[0]];
            let s = sums.entry(mesh.material).or_default();
            s.0 += n[1].abs();
            s.1 += (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
        }
    }
    sums.into_iter().filter(|(_, (_, all))| *all > 0.0).map(|(m, (y, all))| (m, y / all)).collect()
}

/// The materials whose `flatness` (see [`face_flatness`]) is at least
/// [`NIGHT_ROOF_SHARE`]: their faces are mostly horizontal.
fn horizontal_materials(flatness: &BTreeMap<usize, f64>) -> std::collections::BTreeSet<usize> {
    flatness.iter().filter(|(_, f)| **f >= NIGHT_ROOF_SHARE).map(|(m, _)| *m).collect()
}

/// The materials whose `flatness` (see [`face_flatness`]) is at most
/// [`UPRIGHT_SHARE`]: their faces are upright.
fn upright_materials(flatness: &BTreeMap<usize, f64>) -> std::collections::BTreeSet<usize> {
    flatness.iter().filter(|(_, f)| **f <= UPRIGHT_SHARE).map(|(m, _)| *m).collect()
}

/// One level of detail: some meshes of a model, drawn when the viewer is
/// between `near` and `far` metres away.
#[derive(Debug, Clone)]
pub struct LodPart<'a> {
    pub model: &'a Model,
    pub meshes: Vec<usize>,
    pub near: f32,
    /// Infinite means no distance limit.
    pub far: f32,
}

/// Render the given meshes of a model as one OBJ8 file.
pub fn write_obj8(model: &Model, meshes: &[usize], opts: &ObjOptions) -> String {
    write_obj8_lods(
        &[LodPart {
            model,
            meshes: meshes.to_vec(),
            near: 0.0,
            far: f32::INFINITY,
        }],
        opts,
    )
}

/// The legs in metres of the stand-in floor: the one triangle a first level of
/// detail with none of its own draws while a later level has some. X-Plane
/// drew such a later level up close too, over the near models of the model's
/// other objects; Laminar's OBJ8 page says nothing of an empty level, and an
/// object whose first level draws is drawn by its ranges. Two millimetres are
/// 20 steps of the VT rows' four decimals, so the printed triangle keeps its
/// area; it lies at the bottom centre of the later levels' box, facing down,
/// where X-Plane culls its back from any view from above.
const FLOOR_SIDE: f32 = 0.002;

/// Render levels of detail as one OBJ8 file. X-Plane draws only the part whose
/// range holds the viewer's distance, and nothing beyond the last part. The
/// lights (the first part's model's) are repeated in every part so they show
/// whichever part is drawn. A first part with no triangles while a later one
/// has some draws the stand-in floor (see [`FLOOR_SIDE`]).
pub fn write_obj8_lods(parts: &[LodPart], opts: &ObjOptions) -> String {
    let mut bytes = Vec::new();
    write_obj8_lods_to(&mut bytes, parts, opts).expect("writing to memory cannot fail");
    String::from_utf8(bytes).expect("an OBJ8 file is text")
}

/// The file's copies of a mesh's vertices: one, or two for a two-sided mesh
/// drawn culled, as they are and turned over (see [`drawn_both_ways`]); each
/// `true` is a turned copy.
fn copies_of(part: &LodPart, mesh: &Mesh, opts: &ObjOptions) -> &'static [bool] {
    let both_ways = opts.draped.is_none() && part.model.materials.get(mesh.material).is_some_and(drawn_both_ways);
    if both_ways {
        &[false, true]
    } else {
        &[false]
    }
}

/// One vertex as written: position, normal and texture coordinates.
fn vertex_row(v: &super::glb::Vertex, turned: bool, scale: f32, opts: &ObjOptions) -> ([f32; 3], [f32; 3], [f32; 2]) {
    // Adding 0.0 turns -0.0 into 0.0 so output stays tidy.
    let pos = [-v.pos[0] * scale + 0.0, v.pos[1] * scale + opts.offset_y, -v.pos[2] * scale + 0.0];
    let normal = [-v.normal[0] + 0.0, v.normal[1], -v.normal[2] + 0.0];
    let st = if opts.glass_uv && opts.draped.is_none() {
        glass_uv(pos, normal)
    } else {
        [v.uv[0], 1.0 - v.uv[1]]
    };
    let normal = if turned { normal.map(|n| -n + 0.0) } else { normal };
    (pos, normal, st)
}

/// A number as the file prints it, as an integer: the units of its last
/// printed decimal (`per_unit` is 10^decimals). The product of an `f32` and a
/// power of ten up to 10^5 fits an `f64` exactly, and Rust prints a number
/// rounded half to even, so two numbers print alike exactly when these
/// integers are equal, and -0.0000 and 0.0000 are one.
fn printed_int(x: f32, per_unit: f64) -> i64 {
    let v = f64::from(x) * per_unit;
    if v.is_nan() {
        i64::MIN + 1
    } else {
        v.round_ties_even() as i64
    }
}

/// A vertex row as printed: position and normal at 4 decimals, texture
/// coordinates at 5, each as [`printed_int`]. Equal keys are equal rows.
fn row_key(v: &super::glb::Vertex, turned: bool, scale: f32, opts: &ObjOptions) -> [i64; 8] {
    let (p, n, st) = vertex_row(v, turned, scale, opts);
    [
        printed_int(p[0], 1e4),
        printed_int(p[1], 1e4),
        printed_int(p[2], 1e4),
        printed_int(n[0], 1e4),
        printed_int(n[1], 1e4),
        printed_int(n[2], 1e4),
        printed_int(st[0], 1e5),
        printed_int(st[1], 1e5),
    ]
}

/// The rows a mesh is written as: those of its vertices that print alike are
/// one row (see [`row_key`]). Both copies of a two-sided mesh read the one
/// weld: the turned copy's rows differ from the first's by the sign of the
/// normal, which keeps rows apart or together just the same.
struct Weld {
    /// For each vertex, its row.
    map: Vec<u32>,
    /// For each row, the first vertex that prints as it.
    rows: Vec<u32>,
}

impl Weld {
    fn of(mesh: &Mesh, scale: f32, opts: &ObjOptions) -> Weld {
        let n = mesh.vertices.len();
        // A draped object is written as it always was.
        if opts.draped.is_some() {
            return Weld { map: (0..n as u32).collect(), rows: (0..n as u32).collect() };
        }
        // An open-addressing table of rows, 2/3 full at most. The rows' keys
        // are made again on a probe instead of kept: a mesh can hold tens of
        // millions of vertices.
        let mut slots = vec![u32::MAX; (n + n / 2 + 1).next_power_of_two().max(16)];
        let mask = slots.len() - 1;
        let (mut map, mut rows) = (Vec::with_capacity(n), Vec::new());
        for (vi, v) in mesh.vertices.iter().enumerate() {
            let key = row_key(v, false, scale, opts);
            let mut h = key.iter().fold(0u64, |h, &k| (h.rotate_left(5) ^ k as u64).wrapping_mul(0x517c_c1b7_2722_0a95));
            h ^= h >> 32;
            h = h.wrapping_mul(0xff51_afd7_ed55_8ccd);
            h ^= h >> 29;
            let mut at = h as usize & mask;
            loop {
                match slots[at] {
                    u32::MAX => {
                        slots[at] = rows.len() as u32;
                        map.push(rows.len() as u32);
                        rows.push(vi as u32);
                        break;
                    }
                    row if row_key(&mesh.vertices[rows[row as usize] as usize], false, scale, opts) == key => {
                        map.push(row);
                        break;
                    }
                    _ => at = (at + 1) & mask,
                }
            }
        }
        Weld { map, rows }
    }

    /// For each triangle of a mesh, whether it is written: a triangle with a
    /// corner that is no vertex is not (it can be no row), nor, but for a
    /// draped object's, one whose corners print to two equal positions: it
    /// has no area at the file's precision and draws nothing. Three corners
    /// in a line, all apart, are kept.
    fn kept_triangles(&self, mesh: &Mesh, scale: f32, opts: &ObjOptions) -> Vec<bool> {
        let position = |i: u32| vertex_row(&mesh.vertices[i as usize], false, scale, opts).0.map(|x| printed_int(x, 1e4));
        mesh.indices
            .chunks_exact(3)
            .map(|t| {
                let [Some(&a), Some(&b), Some(&c)] = [0, 1, 2].map(|k| self.map.get(t[k] as usize)) else { return false };
                if opts.draped.is_some() {
                    return true;
                }
                if a == b || b == c || a == c {
                    return false;
                }
                let [p, q, r] = [t[0], t[1], t[2]].map(position);
                p != q && q != r && p != r
            })
            .collect()
    }
}

/// [`write_obj8_lods`] into any writer, in the order the file holds it. The
/// vertex rows, the bulk of a large file, are written as they are made (the
/// vertices are visited twice: first for the counts and the stand-in floor's
/// box, then for the rows), and the index rows as they are counted off, so
/// the file's text is never held whole: a writer that buffers (a
/// `BufWriter`) holds it by its capacity. Only the lines of the header and
/// of the commands are built as strings.
pub fn write_obj8_lods_to(w: &mut dyn std::io::Write, parts: &[LodPart], opts: &ObjOptions) -> std::io::Result<()> {
    // A draped object has one level: X-Plane has no level of detail for
    // draped geometry and would drape every level on top of the others.
    let parts = if opts.draped.is_some() { &parts[..parts.len().min(1)] } else { parts };
    let scale = if opts.scale.is_finite() && opts.scale > 0.0 {
        opts.scale
    } else {
        1.0
    };
    let ranged = parts.iter().any(|p| p.far.is_finite());
    let mut indices: Vec<u32> = Vec::new();
    // Per part, (first index, count, material, moving part) per mesh, for the
    // command section.
    // The last field: the span's triangles lie flat on the ground plane (see
    // [`ground_triangles`]).
    type Span = (usize, usize, usize, Option<usize>, bool);
    let mut part_spans: Vec<Vec<Span>> = Vec::new();
    // The box (lowest and highest corner) of the vertices written for the
    // levels after the first, and the texture coordinates of the first of
    // them, for the stand-in floor (see `FLOOR_SIDE`).
    let mut later: Option<([f32; 3], [f32; 3], [f32; 2])> = None;
    let mut base = 0u32;
    // Per mesh written, in order, the vertices that are its rows (see
    // [`Weld`]): the rows are written from them after the index rows are made.
    let mut welds: Vec<Vec<u32>> = Vec::new();
    for (level, part) in parts.iter().enumerate() {
        let mut spans = Vec::new();
        for &mi in &part.meshes {
            let Some(mesh) = part.model.meshes.get(mi) else { continue };
            if mesh.indices.is_empty() {
                continue;
            }
            let copies = copies_of(part, mesh, opts);
            let both_ways = copies.len() > 1;
            for &turned in copies {
                for v in mesh.vertices.iter().filter(|_| level > 0) {
                    let (pos, _, st) = vertex_row(v, turned, scale, opts);
                    let (lo, hi, _) = later.get_or_insert((pos, pos, st));
                    for ((l, h), p) in lo.iter_mut().zip(hi.iter_mut()).zip(pos) {
                        *l = l.min(p);
                        *h = h.max(p);
                    }
                }
            }
            // Rows that print alike are one row, and a triangle whose corners
            // print to two equal positions is not written (see [`Weld`]). Both
            // copies of a two-sided mesh and both runs below read the one
            // weld and the one mask.
            let weld = Weld::of(mesh, scale, opts);
            let keep = weld.kept_triangles(mesh, scale, opts);
            let first = indices.len();
            // A mesh holding both floor triangles on the ground plane and others
            // is written in two runs, the others first and the floor after, so
            // that the floor alone gets the polygon offset (see `ground_triangles`).
            // Only the index order moves: the vertices are written as they are.
            // Triangles with no area go with the others. Both copies of a
            // two-sided mesh share the two runs, so the offset flips once. The
            // runs are told from the triangles that are written.
            let kinds = ground_triangles(mesh, scale, opts.offset_y);
            let tris = || {
                mesh.indices.chunks_exact(3).zip(&kinds).zip(&keep).filter(|(_, &kept)| kept).map(|((t, &kind), _)| (t, kind))
            };
            let (some_ground, some_other) = (tris().any(|(_, k)| k == Some(true)), tris().any(|(_, k)| k == Some(false)));
            let back = base + weld.rows.len() as u32;
            let (front_row, turned_row) = (|i: u32| weld.map[i as usize] + base, |i: u32| weld.map[i as usize] + back);
            if some_ground && some_other {
                for run_ground in [false, true] {
                    let first = indices.len();
                    let in_run = |kind: Option<bool>| (kind == Some(true)) == run_ground;
                    for (t, _) in tris().filter(|&(_, kind)| in_run(kind)) {
                        indices.extend(t.iter().map(|&i| front_row(i)));
                    }
                    if both_ways {
                        for (t, _) in tris().filter(|&(_, kind)| in_run(kind)) {
                            indices.extend([t[0], t[2], t[1]].map(turned_row));
                        }
                    }
                    if indices.len() > first {
                        spans.push((first, indices.len() - first, mesh.material, moving(part.model, mesh.part), run_ground));
                    }
                }
            } else {
                for (t, _) in tris() {
                    indices.extend(t.iter().map(|&i| front_row(i)));
                }
                if both_ways {
                    for (t, _) in tris() {
                        indices.extend([t[0], t[2], t[1]].map(turned_row));
                    }
                }
                // A mesh of nothing but triangles with no area has no span: a
                // `TRIS n 0` is not one X-Plane is known to read, and a first
                // level of such meshes alone gets the stand-in floor below.
                if indices.len() > first {
                    spans.push((first, indices.len() - first, mesh.material, moving(part.model, mesh.part), some_ground));
                }
            }
            base += (weld.rows.len() * copies.len()) as u32;
            welds.push(weld.rows);
        }
        // X-Plane draws commands in file order, so blended spans go last (in a
        // stable sort) to blend over this object's opaque surfaces behind them.
        // Only the TRIS commands move; the index table keeps mesh order. Within
        // each half the spans of moving parts follow the fixed ones, part by
        // part, so that each part's spans share one chain of groups.
        spans.sort_by_key(|&(_, _, mat, moving, _)| (blended(part.model, mat, opts.opaque_glass), moving));
        part_spans.push(spans);
    }
    // A first level with no triangles ahead of a later one that has some (a
    // texture only the far level uses) gets the stand-in floor: X-Plane drew
    // such a later level up close, over the near models of the model's other
    // objects (EGLL's control posts: white far-level boxes flush with their
    // roofs). Its vertices and index go after every level's, so the later
    // levels' rows are unchanged.
    let mut floor_vt = String::new();
    let floor = match (ranged, part_spans.first(), later) {
        (true, Some(first), Some((lo, hi, st))) if first.is_empty() && opts.draped.is_none() => {
            let [x, y, z] = [(lo[0] + hi[0]) / 2.0 + 0.0, lo[1], (lo[2] + hi[2]) / 2.0 + 0.0];
            // Corners clockwise seen from below, the side X-Plane draws.
            for [x, y, z] in [[x, y, z], [x, y, z + FLOOR_SIDE], [x + FLOOR_SIDE, y, z]] {
                let _ = writeln!(floor_vt, "VT {x:.4} {y:.4} {z:.4} 0.0000 -1.0000 0.0000 {:.5} {:.5}", st[0], st[1]);
            }
            let first = indices.len();
            indices.extend([base, base + 1, base + 2]);
            base += 3;
            Some(first)
        }
        _ => None,
    };
    // Every span of every level (the stand-in floor is none of them): whether
    // it is drawn blended, and whether it is blended glass drawn so.
    let span_kinds: Vec<(bool, bool)> = parts
        .iter()
        .zip(&part_spans)
        .flat_map(|(part, spans)| spans.iter().map(move |&(_, _, mat, _, _)| (part.model, mat)))
        .map(|(model, mat)| {
            let drawn_blended = blended(model, mat, opts.opaque_glass);
            (drawn_blended, drawn_blended && model.materials.get(mat).is_some_and(blended_glass))
        })
        .collect();

    // The lines before the vertex rows, then (after the index rows) the
    // commands: the only text built whole. The rows between go straight to
    // the writer.
    let mut out = String::new();
    out.push_str("I\n800\nOBJ\n\n");
    if let Some(tex) = &opts.texture {
        let _ = writeln!(out, "TEXTURE {tex}");
    }
    // A draped object takes the base texture only: draped triangles have no
    // night, luminance or normal-map state.
    if let Some(lit) = opts.texture_lit.as_ref().filter(|_| opts.draped.is_none()) {
        let _ = writeln!(out, "TEXTURE_LIT {lit}");
    }
    if let Some(nits) = opts.luminance.filter(|_| opts.draped.is_none()) {
        let _ = writeln!(out, "GLOBAL_luminance {nits}");
    }
    if let Some(normal) = opts.texture_normal.as_ref().filter(|_| opts.draped.is_none()) {
        let _ = writeln!(out, "TEXTURE_NORMAL {normal}");
        out.push_str("NORMAL_METALNESS\n");
    }
    if opts.draped.is_none() && span_kinds.iter().any(|&(drawn_blended, _)| drawn_blended) {
        // A model's objects all sit at one point, and X-Plane may draw objects
        // of one layer group in any order. Putting glass one group later draws
        // it after every opaque object, so walls behind it show through. The
        // spec lists this as a global property, which goes before the data
        // (ahead of POINT_COUNTS, as Laminar's landmarks write it), so the
        // first ATTR_LOD stays the first command; once covers every LOD.
        // An object that is all blended glass, every span of every level,
        // goes into the group `blended`, the last one drawn: X-Plane lights
        // the scenery seen through translucent scenery glass with the light
        // that falls on the glass, and Laminar writes its tower cab glass in
        // this group to keep the scenery behind it dark at night. Laminar's
        // `blended` objects are glass only, and X-Plane draws the opaque and
        // masked parts of an object in that group without the scene's light
        // (ESSA's custom jetways, truss and panes in one object, drew black
        // by day). So any other span, opaque, masked or a blended one that is
        // not glass (a fence, foliage, a decal), keeps the object in
        // `objects 1`.
        let group = if span_kinds.iter().all(|&(_, glass)| glass) { "blended" } else { "objects 1" };
        let _ = writeln!(out, "ATTR_layer_group {group}");
    }
    if let Some(d) = opts.draped {
        let _ = writeln!(out, "ATTR_layer_group_draped {} {}", d.group, d.offset);
        // Draped triangles ignore per-span state: blending is a global. An
        // object with an opaque material is written as cut-out at 0.00
        // (GLOBAL_no_blend for the object, NO_BLEND for the draped shader, as
        // Laminar's draped objects carry both); a blended or masked one has
        // neither line. A masked ground decal is drawn blended because MSFS
        // draws it soft, its texture alpha as coverage: a 0.5 cut-out made
        // Arlanda's oil stain a hard black shape where MSFS 2024 shows a
        // half-transparent smudge (the user's look at Gate 9, 2026-10-23).
        // The objects pass keeps a draped object all-opaque or all-not
        // (`draped_groups` in objects.rs), so "any" is "all" here.
        let opaque: Vec<bool> = parts
            .iter()
            .flat_map(|p| {
                p.meshes
                    .iter()
                    .filter_map(move |&mi| p.model.meshes.get(mi))
                    .filter(|m| !m.indices.is_empty())
                    .filter_map(move |m| p.model.materials.get(m.material))
            })
            .map(|m| drawn_alpha(m, opts.opaque_glass) == AlphaMode::Opaque)
            .collect();
        debug_assert!(
            opaque.iter().all(|&o| o) || opaque.iter().all(|&o| !o),
            "a draped object mixes opaque and non-opaque materials; draped_groups must split them"
        );
        if opaque.iter().any(|&o| o) {
            let _ = writeln!(out, "GLOBAL_no_blend 0.00");
            let _ = writeln!(out, "NO_BLEND 0.00");
        }
    }
    let _ = writeln!(out, "POINT_COUNTS {} 0 0 {}\n", base, indices.len());
    w.write_all(out.as_bytes())?;
    out.clear();
    // The vertex rows, in the order the first pass counted them.
    let mut welds = welds.into_iter();
    for part in parts {
        for mesh in part.meshes.iter().filter_map(|&mi| part.model.meshes.get(mi)).filter(|m| !m.indices.is_empty()) {
            let rows = welds.next().unwrap_or_default();
            for &turned in copies_of(part, mesh, opts) {
                for &vi in &rows {
                    let (pos, normal, st) = vertex_row(&mesh.vertices[vi as usize], turned, scale, opts);
                    writeln!(
                        w,
                        "VT {:.4} {:.4} {:.4} {:.4} {:.4} {:.4} {:.5} {:.5}",
                        pos[0], pos[1], pos[2], normal[0], normal[1], normal[2], st[0], st[1]
                    )?;
                }
            }
        }
    }
    w.write_all(floor_vt.as_bytes())?;
    w.write_all(b"\n")?;
    let mut chunks = indices.chunks_exact(10);
    for c in chunks.by_ref() {
        writeln!(w, "IDX10 {} {} {} {} {} {} {} {} {} {}", c[0], c[1], c[2], c[3], c[4], c[5], c[6], c[7], c[8], c[9])?;
    }
    for i in chunks.remainder() {
        writeln!(w, "IDX {i}")?;
    }
    w.write_all(b"\n")?;

    // The lights' candela, measured once for every part: measuring casts a
    // ray through the model's triangles per light.
    let measured;
    let levels: &[Option<f32>] = match (&opts.light_levels, parts.first()) {
        (Some(given), Some(first)) if given.len() == first.model.lights.len() => given,
        (_, Some(first)) if opts.lights => {
            measured = flood::light_levels(first.model, scale, opts.offset_y);
            &measured
        }
        _ => &[],
    };
    for (level, (part, spans)) in parts.iter().zip(&part_spans).enumerate() {
        // Every level gets its range, an empty one too; a first level with no
        // triangles of its own draws the stand-in floor (see `floor`), so the
        // object is an ordinary one whose later levels X-Plane draws only in
        // their ranges.
        if ranged && opts.draped.is_none() {
            let far = if part.far.is_finite() { part.far } else { 100_000.0 };
            let _ = writeln!(out, "ATTR_LOD {:.0} {:.0}", part.near, far);
        }
        if let Some(first) = floor.filter(|_| level == 0) {
            let _ = writeln!(out, "ATTR_cull\nATTR_no_blend 0.00\nATTR_poly_os 0\nTRIS {first} 3");
        }
        // Emit state changes only when they differ from the previous span;
        // each level of detail starts afresh. X-Plane's state is not scoped by
        // animation groups, so it is tracked on across them.
        let (mut cull, mut blend, mut offset): (Option<bool>, Option<String>, Option<u8>) = (None, None, None);
        // The moving part whose chain of groups is open, with whether in the
        // blended half, and how many groups are open.
        let (mut chain, mut depth): (Option<(usize, bool)>, usize) = (None, 0);
        // A draped level is one run of bare TRIS commands between ATTR_draped
        // and ATTR_no_draped: no state of its own, no moving parts.
        let draped = opts.draped.is_some() && !spans.is_empty();
        if draped {
            out.push_str("ATTR_draped\n");
        }
        for &(first, count, mat, moving, ground) in spans {
            if opts.draped.is_some() {
                let _ = writeln!(out, "TRIS {first} {count}");
                continue;
            }
            let want = moving.map(|p| (p, blended(part.model, mat, opts.opaque_glass)));
            if want != chain {
                close_groups(&mut out, depth);
                depth = moving.map_or(0, |p| open_chain(&mut out, part.model, p, scale, opts.offset_y));
                chain = want;
            }
            let m = part.model.materials.get(mat).cloned().unwrap_or_default();
            let want_cull = !m.double_sided || drawn_both_ways(&m);
            if cull != Some(want_cull) {
                out.push_str(if want_cull { "ATTR_cull\n" } else { "ATTR_no_cull\n" });
                cull = Some(want_cull);
            }
            let want_blend = match drawn_alpha(&m, opts.opaque_glass) {
                AlphaMode::Blend => "ATTR_blend".to_string(),
                AlphaMode::Mask => format!("ATTR_no_blend {:.2}", m.alpha_cutoff.clamp(0.0, 1.0)),
                // glTF OPAQUE ignores alpha. MSFS opaque albedo textures often hold
                // unrelated data in alpha, and a 0.5 cutoff would punch holes in walls.
                // X-Plane still alpha-tests (0.00 may read as its default 0.5), so
                // such a texture is written made opaque (see `TextureKey::opaque`),
                // as is the glass copy of glass drawn opaque (alpha 255 at 100%).
                AlphaMode::Opaque => "ATTR_no_blend 0.00".to_string(),
            };
            if blend.as_deref() != Some(want_blend.as_str()) {
                let _ = writeln!(out, "{want_blend}");
                blend = Some(want_blend);
            }
            // Decals sit a hair above other geometry; polygon offset stops
            // z-fighting. So does a floor at the ground plane, which would
            // otherwise fight X-Plane's terrain (a hall floor written at
            // y = 0 flickered with the sand under it). The offset is in depth
            // units and moves no geometry.
            let want_offset = if m.decal {
                2
            } else if ground {
                1
            } else {
                0
            };
            if offset != Some(want_offset) {
                let _ = writeln!(out, "ATTR_poly_os {want_offset}");
                offset = Some(want_offset);
            }
            let _ = writeln!(out, "TRIS {first} {count}");
        }
        close_groups(&mut out, depth);
        if draped {
            out.push_str("ATTR_no_draped\n");
        }
        if opts.lights && opts.draped.is_none() {
            if let Some(first) = parts.first() {
                write_lights(&mut out, first.model, scale, opts.offset_y, levels);
            }
        }
        if opts.draped.is_none() {
            for g in &opts.head_glows {
                head_glow_row(&mut out, g);
            }
            for l in &opts.card_lights {
                card_light_rows(&mut out, l);
            }
        }
    }
    w.write_all(out.as_bytes())
}

/// The tolerance in metres of a floor's written heights from the ground plane.
const GROUND_TOLERANCE: f32 = 0.02;

/// For each triangle of a mesh, as written (scaled, lifted by `offset_y`,
/// turned to X-Plane's axes): `Some(true)` if it lies on the ground plane (all
/// three heights within [`GROUND_TOLERANCE`] of 0) and faces up (the front
/// face's normal has a vertical part of at least 0.9), `Some(false)` if not,
/// `None` if it has no area (it draws nothing). Floors on the ground stand on
/// X-Plane's terrain with no depth to tell them apart, so they are written
/// with a polygon offset.
fn ground_triangles(mesh: &Mesh, scale: f32, offset_y: f32) -> Vec<Option<bool>> {
    let at = |i: u32| {
        let v = mesh.vertices.get(i as usize)?;
        Some([-v.pos[0] * scale, v.pos[1] * scale + offset_y, -v.pos[2] * scale])
    };
    mesh.indices
        .chunks_exact(3)
        .map(|t| {
            let (Some(a), Some(b), Some(c)) = (at(t[0]), at(t[1]), at(t[2])) else { return Some(false) };
            let (e1, e2) = ([b[0] - a[0], b[1] - a[1], b[2] - a[2]], [c[0] - a[0], c[1] - a[1], c[2] - a[2]]);
            let n = [e1[1] * e2[2] - e1[2] * e2[1], e1[2] * e2[0] - e1[0] * e2[2], e1[0] * e2[1] - e1[1] * e2[0]];
            let len = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
            if len.is_nan() || len <= 1e-12 {
                return None;
            }
            let flat = [a, b, c].iter().all(|p| p[1].abs() <= GROUND_TOLERANCE);
            // X-Plane draws the clockwise side of a triangle as its front (see
            // the stand-in floor), so the cross product points to the back.
            Some(flat && -n[1] / len >= 0.9)
        })
        .collect()
}

/// How a material is drawn: by its alpha mode, except that blended glass is
/// drawn opaque with `opaque_glass` (see [`ObjOptions::opaque_glass`]), and
/// a parallax window always, with or without its rooms texture (see
/// [`draws_rooms`]): MSFS takes its window texture's alpha as how much the
/// window covers the rooms, not as a cut-out. EDDF's office windows masked
/// at 0.5 over a window texture of alpha 0.30 (71 materials) came out as
/// holes, and so did Banana Island's Marriott, Pearl and Abraj Bay towers,
/// whose parallax materials name no rooms texture, over glass textures
/// whose alpha sits under the cutoff everywhere (0.15, or 0.44 to 0.498).
fn drawn_alpha(m: &Material, opaque_glass: bool) -> AlphaMode {
    if m.parallax_window || (opaque_glass && blended_glass(m)) {
        AlphaMode::Opaque
    } else {
        m.alpha
    }
}

/// Whether a two-sided material's faces are written twice, as they are and
/// turned over with their normals turned round, and drawn culled: opaque and
/// masked ones that are not decals. X-Plane lights the back of an unculled
/// face by its front's normal, where MSFS lights it as a front.
fn drawn_both_ways(m: &Material) -> bool {
    m.double_sided && m.alpha != AlphaMode::Blend && !m.decal
}

/// Whether a material is drawn with ATTR_blend.
fn blended(model: &Model, material: usize, opaque_glass: bool) -> bool {
    model.materials.get(material).is_some_and(|m| drawn_alpha(m, opaque_glass) == AlphaMode::Blend)
}

/// Whether a mesh of a DRAPED object is drawn blended, by its material: a
/// blended or a masked one (a masked ground decal is drawn soft, alpha as
/// coverage, as MSFS 2024 does; see the draped header of `write_obj8`).
/// A draped object takes one global blend state, so the mesh pass of the
/// converter writes the blended meshes and the opaque ones of one texture as
/// separate objects. Non-draped objects keep a mask as `ATTR_no_blend`.
pub fn mesh_drawn_blended(model: &Model, mesh: usize, opaque_glass: bool) -> bool {
    model
        .meshes
        .get(mesh)
        .and_then(|m| model.materials.get(m.material))
        .is_some_and(|m| drawn_alpha(m, opaque_glass) != AlphaMode::Opaque)
}

/// The dataref every self-running animation is keyed on: seconds since the
/// sim started. Laminar's radars turn and its police cars flash on it.
const CLOCK: &str = "sim/time/total_running_time_sec";

/// The moving part (index into `model.parts`) a mesh or light with `part`
/// moves with; `None` when it stands still or names no part of the model.
fn moving(model: &Model, part: Option<usize>) -> Option<usize> {
    part.filter(|&p| p < model.parts.len())
}

/// Open the groups of moving part `p` of `model`: its moving ancestors'
/// outermost, then its own. Returns how many groups were opened.
fn open_chain(out: &mut String, model: &Model, p: usize, scale: f32, offset_y: f32) -> usize {
    let mut chain = vec![p];
    while let Some(up) = model.parts[chain[chain.len() - 1]].parent {
        // A parent always comes before its child; anything else is no parent.
        if up >= chain[chain.len() - 1] {
            break;
        }
        chain.push(up);
    }
    for &q in chain.iter().rev() {
        open_group(out, &model.parts[q], scale, offset_y);
    }
    chain.len()
}

fn close_groups(out: &mut String, depth: usize) {
    for _ in 0..depth {
        out.push_str("ANIM_end\n");
    }
}

/// Open one moving part's group, after Laminar's forms: a turn about the
/// part's pivot moved there and back (`windsock.obj`, `radar_ASR_1.obj`), its
/// first move keyed when the pivot slides too (`BulkCarrier_190B_StaticOnly.obj`
/// keys its crane's pivot the same way); a part that only slides is keyed by
/// its offset from rest. Positions map as the vertices do (see
/// [`write_obj8_lods`]), axes and offsets by the same turn without the
/// height offset, and angles are unchanged, so a part at rest draws where its
/// vertices are.
fn open_group(out: &mut String, part: &MovingPart, s: f32, offset_y: f32) {
    // Values that would print as -0.0000 (or -0.00000 at five decimals) are
    // written as 0: the stop bars' offsets and the pave flashers' axes came
    // out that way.
    let (z4, z5) = (|v: f32| if v.abs() < 5e-5 { 0.0 } else { v }, |v: f32| if v.abs() < 5e-6 { 0.0 } else { v });
    let at = |p: [f32; 3]| [-p[0] * s + 0.0, p[1] * s + offset_y, -p[2] * s + 0.0].map(z4);
    let pivot = at(part.pivot);
    let (turns, slides) = (!part.turn.is_empty(), !part.slide.is_empty());
    // A part the sim drives follows its own dataref and never loops (Laminar's
    // jetways, `jetway_1g_3t_11-23.obj:9414-9517`); one MSFS plays by itself
    // runs on the clock, looping.
    let driver = part.dataref.unwrap_or(CLOCK);
    out.push_str("ANIM_begin\n");
    if slides {
        let _ = writeln!(out, "ANIM_trans_begin {driver}");
        for &(t, c) in &part.slide {
            let [x, y, z] = if turns {
                at(c)
            } else {
                let d = [c[0] - part.pivot[0], c[1] - part.pivot[1], c[2] - part.pivot[2]];
                [-d[0] * s, d[1] * s, -d[2] * s].map(z4)
            };
            let _ = writeln!(out, "ANIM_trans_key {:.4} {x:.4} {y:.4} {z:.4}", z4(t));
        }
        end_table(out, part, "ANIM_trans_end");
    } else if turns {
        let [x, y, z] = pivot;
        let _ = writeln!(out, "ANIM_trans {x:.4} {y:.4} {z:.4} {x:.4} {y:.4} {z:.4} 0 0 no_ref");
    }
    if turns {
        let [ax, ay, az] = [-part.axis[0], part.axis[1], -part.axis[2]].map(z5);
        let _ = writeln!(out, "ANIM_rotate_begin {ax:.5} {ay:.5} {az:.5} {driver}");
        for &(t, deg) in &part.turn {
            let _ = writeln!(out, "ANIM_rotate_key {:.4} {:.4}", z4(t), z4(deg));
        }
        end_table(out, part, "ANIM_rotate_end");
        let [x, y, z] = pivot.map(|c| z4(-c));
        let _ = writeln!(out, "ANIM_trans {x:.4} {y:.4} {z:.4} {x:.4} {y:.4} {z:.4} 0 0 no_ref");
    }
    // The clocked windows in which the part is hidden (the behaviour clock):
    // one hide and its loop per window, at the loop's four decimals so a hide
    // and a hop on one period never drift apart. A sim-driven part has none.
    if part.dataref.is_none() {
        for &(a, b) in &part.hidden {
            let _ = writeln!(out, "ANIM_hide {:.4} {:.4} {CLOCK}", z4(a), z4(b));
            let _ = writeln!(out, "ANIM_keyframe_loop {:.4}", part.loop_s);
        }
    }
}

/// Close a key table of `part` with `end`, after its loop line when it runs
/// on the clock.
fn end_table(out: &mut String, part: &MovingPart, end: &str) {
    if part.dataref.is_none() {
        let _ = writeln!(out, "ANIM_keyframe_loop {:.4}", part.loop_s);
    }
    let _ = writeln!(out, "{end}");
}

/// Write a model's lights at their candela `levels` (one per light; a light
/// whose level is `None` is not written). The lights that stand still come
/// first, written as they always were; then the lights of each moving part,
/// part by part, inside its chain of groups (a part with no row written gets
/// no chain), at their rest places.
fn write_lights(out: &mut String, model: &Model, scale: f32, offset_y: f32, levels: &[Option<f32>]) {
    write_light_set(out, model, None, scale, offset_y, levels);
    for p in 0..model.parts.len() {
        let mut rows = String::new();
        write_light_set(&mut rows, model, Some(p), scale, offset_y, levels);
        if !rows.is_empty() {
            let depth = open_chain(out, model, p, scale, offset_y);
            out.push_str(&rows);
            close_groups(out, depth);
        }
    }
}

/// Write the lights of `model` that move with `part` (see [`moving`]).
/// Steady lights come first, as they always were; then the blinking ones,
/// one block per rhythm; then each turning one in a block of its own.
fn write_light_set(
    out: &mut String,
    model: &Model,
    part: Option<usize>,
    scale: f32,
    offset_y: f32,
    levels: &[Option<f32>],
) {
    let mut blinking: Vec<((u32, u32, u32), String)> = Vec::new();
    let mut turning = String::new();
    for (l, &level) in model.lights.iter().zip(levels) {
        if moving(model, l.part) != part {
            continue;
        }
        let Some(level) = level else { continue };
        // Same axis turn as the vertices; the height offset lifts lights too.
        let pos = [
            -l.pos[0] * scale + 0.0,
            l.pos[1] * scale + offset_y,
            -l.pos[2] * scale + 0.0,
        ];
        let rhythm = l.blink.and_then(rhythm_ms);
        // A turn whose period cannot be written is no turn.
        let turn = l.turn.and_then(|t| Some((t, turn_period_s(t.rpm)?)));
        match (turn, rhythm) {
            (Some((turn, period)), _) => {
                // The block moves to the light and turns there, so the
                // light's own rows sit at the block's origin.
                let mut rows = String::new();
                light_rows(&mut rows, l, level, [0.0; 3]);
                if rows.is_empty() {
                    continue;
                }
                turn_begin(&mut turning, turn, period, pos);
                if let Some(r) = rhythm {
                    hides(&mut turning, r);
                }
                turning.push_str(&rows);
                turning.push_str("ANIM_end\n");
            }
            (None, Some(r)) => {
                let at = match blinking.iter().position(|(k, _)| *k == r) {
                    Some(i) => i,
                    None => {
                        blinking.push((r, String::new()));
                        blinking.len() - 1
                    }
                };
                light_rows(&mut blinking[at].1, l, level, pos);
            }
            (None, None) => light_rows(out, l, level, pos),
        }
    }
    for (r, rows) in &blinking {
        if rows.is_empty() {
            continue;
        }
        out.push_str("ANIM_begin\n");
        hides(out, *r);
        out.push_str(rows);
        out.push_str("ANIM_end\n");
    }
    out.push_str(&turning);
}

/// Whether a light draws a glare, the glow seen at the lamp: when its source
/// asks for a flare, and, when the source does not say, only for a light
/// that is there to be seen rather than to light a surface (a glare-only
/// light, a beacon or strobe, a red marker). MSFS draws no point for a light
/// whose source has no flare field (the field exists only in exporters from
/// spring 2025 on; older sources never wrote it), only the lit surface, so
/// a light hung in the open air to wash a wall or a ceiling gets no dot
/// floating beside it.
///
/// A red marker that no flare field asks for is seen as a point only when
/// it is meant to be: not when its beam runs level and wide (a sign's
/// splash light, a bus's tail lamp, see [`flood::is_level_wide_beam`]),
/// which MSFS shows as light on the nearby surface and no dot. Omni red
/// markers, narrow signal lamps and markers aimed up or down (obstruction
/// lights on masts) keep their dot.
fn has_glare(l: &LightPoint) -> bool {
    l.flare.unwrap_or(
        !l.spill || l.flashing || (flood::is_red_marker(l.color) && !flood::is_level_wide_beam(l)),
    )
}

/// One light's rows, placed at `pos` (X-Plane axes).
fn light_rows(out: &mut String, l: &LightPoint, level: f32, [x, y, z]: [f32; 3]) {
    // X-Plane's WIDTH is the cosine of half the cone (Laminar's 120 degree
    // ramp floods use 0.5). A full cone is written the way Laminar's omni
    // lights are: no direction and a WIDTH of 1.
    let omni = l.cone_deg >= 360.0;
    let (dx, dy, dz) = if omni {
        (0.0, 0.0, 0.0)
    } else {
        (-l.dir[0] + 0.0, l.dir[1] + 0.0, -l.dir[2] + 0.0)
    };
    let half_cone = ((l.cone_deg.clamp(0.0, 360.0) as f64) / 2.0).to_radians();
    let width = if omni { 1.0 } else { half_cone.cos().max(0.0) };
    let [r, g, b] = l.color;
    if l.spill && !l.flashing {
        let _ = writeln!(
            out,
            "LIGHT_PARAM spot_params_sp_pm {x:.3} {y:.3} {z:.3} {r:.3} {g:.3} {b:.3} 1 {:.0}cd {dx:.4} {dy:.4} {dz:.4} {width:.4}",
            level.max(1.0)
        );
    }
    // The glare is the glow seen at the lamp: a sixth of the light, and
    // never so faint that a small lamp shows no point at all (see
    // `has_glare`).
    if has_glare(l) {
        let _ = writeln!(
            out,
            "LIGHT_PARAM spot_params_bb_pm {x:.3} {y:.3} {z:.3} {r:.3} {g:.3} {b:.3} {:.0}cd {dx:.4} {dy:.4} {dz:.4} {width:.4}",
            (level / 6.0).max(GLARE_MIN_CD)
        );
    }
}

/// The glow of a lamp head (see [`head_glows`]): where it stands, in X-Plane
/// object axes, and its colour.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HeadGlow {
    pub pos: [f32; 3],
    pub colour: [f32; 3],
}

/// The area of a lamp head, in m2: from the pole rule's smallest lamp
/// (`poles::LAMP_AREA`) to just over its largest mast lamp (4.9 m2).
const HEAD_AREA: std::ops::RangeInclusive<f32> = 0.05..=5.0;
/// The longest side of a lamp head's box, in metres.
const HEAD_SIDE: f32 = 2.0;
/// Two faces point different ways when the |cos| between their normals is
/// under this.
const HEAD_FACES_COS: f32 = 0.7;
/// The least height of a lamp head's centroid over the plane its model
/// stands on (see `flood::above_stand`), in metres: lower are ground
/// markers and vehicles' lamps.
const HEAD_HEIGHT: f32 = 2.0;
/// A light of the model that draws a glare this near a lamp head's centroid,
/// in metres, glows there already (Skardu's pole lamp has its light node
/// 1.71 m from its glowing head).
const HEAD_NEAR_LIGHT: f32 = 2.0;
/// A lamp head stands alone: no other glowing group of its object this near,
/// in metres between their boxes (lettering, panels, rows of small lamps).
const HEAD_APART: f32 = 1.0;
/// Glowing triangles join when they share a vertex: positions are compared
/// rounded to this many steps a metre (1 mm).
const HEAD_JOIN_STEPS: f32 = 1000.0;

/// One group of an object's glowing triangles (see [`head_glows`]), as
/// drawn.
struct Glowing {
    area: f32,
    /// Area-weighted; the middle of the box when the group has no area.
    centroid: [f32; 3],
    lo: [f32; 3],
    hi: [f32; 3],
    /// Some triangle faces another way than its largest one (see
    /// [`HEAD_FACES_COS`]).
    two_ways: bool,
    moving: bool,
    colour: [f32; 3],
}

/// The lamp heads among `meshes` of `model`, drawn at `scale` and lifted
/// `offset_y` metres, each with its glow. The meshes are an object's whose
/// material glows by its emissive factor alone (see
/// [`TextureKey::lit_colour`]), so every triangle glows. MSFS draws such a
/// lamp head glowing; X-Plane draws its night texture, a flat white box,
/// and a lamp whose light draws a glare gets it from the light (see
/// [`has_glare`]). El Calafate's terminal has 27 roof floodlight heads with
/// no light node: slabs 0.50 by 0.34 by 0.03 m, 12 triangles each, 11.9 m
/// up.
///
/// Triangles that share a vertex (see [`HEAD_JOIN_STEPS`]) form a group,
/// measured as drawn: scaled, in object axes. A group is a lamp head when
/// its area is in [`HEAD_AREA`], no side of its box is longer than
/// [`HEAD_SIDE`], some triangle faces another way than its largest one (a
/// flat pane or sign does not), its centroid is [`HEAD_HEIGHT`] or more over
/// the plane its model stands on, none of it moves, no lit light of the model
/// that draws a glare (see [`has_glare`]; a light with no intensity writes
/// nothing) is within [`HEAD_NEAR_LIGHT`] of its centroid, and no other group,
/// a lamp head or not, is within [`HEAD_APART`] of its box. Its glow stands at
/// its area-weighted centroid, in its material's emissive colour (the factor
/// scaled to at most 1, as [`emissive_colour`] scales it, unencoded).
pub fn head_glows(model: &Model, meshes: &[usize], scale: f32, offset_y: f32) -> Vec<HeadGlow> {
    let scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    // Same axis turn as the vertices (see `write_obj8_lods`).
    let at = |p: [f32; 3]| [-p[0] * scale + 0.0, p[1] * scale + offset_y, -p[2] * scale + 0.0];
    let mut tris: Vec<([[f32; 3]; 3], usize)> = Vec::new();
    for &mi in meshes {
        let Some(mesh) = model.meshes.get(mi) else { continue };
        let corner = |i: u32| mesh.vertices.get(i as usize).map(|v| at(v.pos));
        for t in mesh.indices.chunks_exact(3) {
            if let (Some(a), Some(b), Some(c)) = (corner(t[0]), corner(t[1]), corner(t[2])) {
                tris.push(([a, b, c], mi));
            }
        }
    }
    let groups: Vec<Glowing> = joined(&tris).iter().map(|members| glowing(model, &tris, members)).collect();
    let lights: Vec<[f32; 3]> = model
        .lights
        .iter()
        .filter(|l| l.intensity.is_finite() && l.intensity > 0.0 && has_glare(l))
        .map(|l| at(l.pos))
        .collect();
    let dist = |a: [f32; 3], b: [f32; 3]| (0..3).map(|k| (a[k] - b[k]).powi(2)).sum::<f32>().sqrt();
    // The gap between two groups' boxes.
    let gap = |a: &Glowing, b: &Glowing| {
        (0..3).map(|k| (a.lo[k] - b.hi[k]).max(b.lo[k] - a.hi[k]).max(0.0).powi(2)).sum::<f32>().sqrt()
    };
    groups
        .iter()
        .enumerate()
        .filter(|&(i, g)| {
            let side = (0..3).map(|k| g.hi[k] - g.lo[k]).fold(0.0f32, f32::max);
            HEAD_AREA.contains(&g.area)
                && side <= HEAD_SIDE
                && g.two_ways
                && flood::above_stand(g.centroid[1] - offset_y, offset_y) >= HEAD_HEIGHT
                && !g.moving
                && !lights.iter().any(|&l| dist(l, g.centroid) <= HEAD_NEAR_LIGHT)
                && !groups.iter().enumerate().any(|(j, o)| j != i && gap(g, o) <= HEAD_APART)
        })
        .map(|(_, g)| HeadGlow {
            pos: g.centroid,
            colour: g.colour,
        })
        .collect()
}

/// The groups of triangles joined by shared vertices (see
/// [`HEAD_JOIN_STEPS`]), each as indices into `tris`, in the order of their
/// first triangle.
fn joined(tris: &[([[f32; 3]; 3], usize)]) -> Vec<Vec<usize>> {
    fn root(parent: &mut [usize], mut x: usize) -> usize {
        while parent[x] != x {
            parent[x] = parent[parent[x]];
            x = parent[x];
        }
        x
    }
    let mut parent: Vec<usize> = (0..tris.len()).collect();
    let mut first: FxMap<[i64; 3], usize> = FxMap::default();
    for (i, (corners, _)) in tris.iter().enumerate() {
        for v in corners {
            let key = v.map(|c| (c * HEAD_JOIN_STEPS).round() as i64);
            let other = *first.entry(key).or_insert(i);
            let (a, b) = (root(&mut parent, i), root(&mut parent, other));
            if a != b {
                parent[a] = b;
            }
        }
    }
    let mut group_of: FxMap<usize, usize> = FxMap::default();
    let mut groups: Vec<Vec<usize>> = Vec::new();
    for i in 0..tris.len() {
        let r = root(&mut parent, i);
        let g = *group_of.entry(r).or_insert_with(|| {
            groups.push(Vec::new());
            groups.len() - 1
        });
        groups[g].push(i);
    }
    groups
}

/// Measure one group of `tris` (see [`Glowing`]).
fn glowing(model: &Model, tris: &[([[f32; 3]; 3], usize)], members: &[usize]) -> Glowing {
    let (mut area, mut sum, mut lo, mut hi) = (0.0f32, [0.0f32; 3], [f32::MAX; 3], [f32::MIN; 3]);
    // Each triangle's unit normal and area.
    let mut faces: Vec<([f32; 3], f32)> = Vec::with_capacity(members.len());
    let mut moves = false;
    for &t in members {
        let (p, mi) = &tris[t];
        moves |= moving(model, model.meshes[*mi].part).is_some();
        let (u, w) = ([0, 1, 2].map(|k| p[1][k] - p[0][k]), [0, 1, 2].map(|k| p[2][k] - p[0][k]));
        let n = [u[1] * w[2] - u[2] * w[1], u[2] * w[0] - u[0] * w[2], u[0] * w[1] - u[1] * w[0]];
        let len = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
        let a = 0.5 * len;
        area += a;
        for k in 0..3 {
            sum[k] += (p[0][k] + p[1][k] + p[2][k]) / 3.0 * a;
            for q in p {
                lo[k] = lo[k].min(q[k]);
                hi[k] = hi[k].max(q[k]);
            }
        }
        if len > 1e-9 {
            faces.push((n.map(|c| c / len), a));
        }
    }
    let largest = faces.iter().max_by(|a, b| a.1.total_cmp(&b.1)).map(|f| f.0);
    let two_ways = largest.is_some_and(|l| {
        faces.iter().any(|(n, _)| (n[0] * l[0] + n[1] * l[1] + n[2] * l[2]).abs() < HEAD_FACES_COS)
    });
    let centroid = if area > 0.0 {
        sum.map(|v| v / area)
    } else {
        [0, 1, 2].map(|k| (lo[k] + hi[k]) / 2.0)
    };
    let colour = members
        .first()
        .and_then(|&t| model.materials.get(model.meshes[tris[t].1].material))
        .map_or([1.0; 3], |m| {
            let scale = m.emissive_strength.max(1.0);
            m.emissive_factor.map(|c| (c / scale).clamp(0.0, 1.0))
        });
    Glowing {
        area,
        centroid,
        lo,
        hi,
        two_ways,
        moving: moves,
        colour,
    }
}

/// A lamp head's glow row: the omni glare row of a light (see
/// [`light_rows`]) at [`HEAD_GLOW_CD`].
fn head_glow_row(out: &mut String, g: &HeadGlow) {
    let ([x, y, z], [r, gr, b]) = (g.pos, g.colour);
    let _ = writeln!(
        out,
        "LIGHT_PARAM spot_params_bb_pm {x:.3} {y:.3} {z:.3} {r:.3} {gr:.3} {b:.3} {HEAD_GLOW_CD:.0}cd 0.0000 0.0000 0.0000 1.0000"
    );
}

/// The colour class of a glow card that gets one of Laminar's inset lights.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InsetKind {
    Red,
    Amber,
    Green,
}

impl InsetKind {
    /// The named light and its ground sprite (`lights.txt`): the low-power
    /// inset edge lights, which carry a spill of 5 cd (red) or 12 cd (amber)
    /// and a `_halo` ground sprite of the same name, in the HIRL inset
    /// edges block (red 633-636, amber 628-631, sprites 797-802); the edge
    /// lights have no green, so green takes the inset threshold light of the
    /// same block (692-693, sprite 697).
    fn names(self) -> (&'static str, &'static str) {
        match self {
            InsetKind::Red => ("inset_edge_r", "inset_edge_r_halo"),
            InsetKind::Amber => ("inset_edge_y", "inset_edge_y_halo"),
            InsetKind::Green => ("inset_thresh_g", "inset_thresh_g_halo"),
        }
    }
}

/// The class of a glow colour (its channels in any common scale): red when
/// green and blue are each at most 35% of red; amber or yellow when red is
/// within 70% of the largest, green at least 35% and blue at most 40% of it
/// (a warm white, blue at 60%, is none); green when green is largest and red
/// at most half of it and blue at most 70%. Any other colour, white and
/// blue among them, is none.
pub fn inset_kind([r, g, b]: [f32; 3]) -> Option<InsetKind> {
    let max = r.max(g).max(b);
    if !(max.is_finite() && max > 0.0) {
        return None;
    }
    let (r, g, b) = (r / max, g / max, b / max);
    if r >= 1.0 && g <= 0.35 && b <= 0.35 {
        Some(InsetKind::Red)
    } else if r >= 0.7 && g >= 0.35 && b <= 0.4 {
        Some(InsetKind::Amber)
    } else if g >= 1.0 && r <= 0.5 && b <= 0.7 {
        Some(InsetKind::Green)
    } else {
        None
    }
}

/// Laminar's inset light at the foot of a glow card (see [`card_lights`]):
/// the block's origin in X-Plane object axes, and the turn about +Y that
/// takes the named lights' axis, +Z in `lights.txt`, onto the card's face.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CardLight {
    pub pos: [f32; 3],
    pub heading_deg: f32,
    pub kind: InsetKind,
}

/// How far in front of its card the light stands, in metres.
const CARD_LIGHT_FRONT: f32 = 0.01;
/// The least share of a card's facing that is horizontal for the light to
/// turn onto it: a card laid flat faces no way a turn about +Y can follow.
const CARD_FACE_MIN: f32 = 0.5;
/// How high Laminar's inset lights stand over their ground sprite, in metres
/// (`inset_centerline_twy_GG.obj`: 0.0149, `inset_hold_short_Y.obj`: 0.0201).
const INSET_LIGHT_RISE: f32 = 0.0146;

/// The inset lights of the glow cards among `meshes` of `model`, drawn at
/// `scale` and lifted `offset_y` metres, one per group of glowing triangles
/// joined by shared vertices (see [`HEAD_JOIN_STEPS`]), none for a model
/// with a light node of its own. The meshes are the glowing ones (a caller's
/// choice). A group's light stands at its area-weighted centroid taken down
/// to the ground (the object's y = 0, or the group's lowest vertex when the
/// model sits higher), [`CARD_LIGHT_FRONT`] in front of the card along the
/// horizontal part of its face (the side X-Plane draws, the clockwise one),
/// and its colour class is `kind_of` its largest triangle's material; a
/// group that is none, that moves, or that faces up or down is left out.
pub fn card_lights(
    model: &Model,
    meshes: &[usize],
    scale: f32,
    offset_y: f32,
    kind_of: impl Fn(&Material) -> Option<InsetKind>,
) -> Vec<CardLight> {
    if !model.lights.is_empty() {
        return Vec::new();
    }
    let scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    // Same axis turn as the vertices (see `write_obj8_lods`).
    let at = |p: [f32; 3]| [-p[0] * scale + 0.0, p[1] * scale + offset_y, -p[2] * scale + 0.0];
    let mut tris: Vec<([[f32; 3]; 3], usize)> = Vec::new();
    for &mi in meshes {
        let Some(mesh) = model.meshes.get(mi) else { continue };
        let corner = |i: u32| mesh.vertices.get(i as usize).map(|v| at(v.pos));
        for t in mesh.indices.chunks_exact(3) {
            if let (Some(a), Some(b), Some(c)) = (corner(t[0]), corner(t[1]), corner(t[2])) {
                tris.push(([a, b, c], mi));
            }
        }
    }
    let mut out = Vec::new();
    for members in joined(&tris) {
        let (mut area, mut sum, mut low, mut face) = (0.0f32, [0.0f32; 3], f32::MAX, [0.0f32; 3]);
        let (mut biggest, mut moves) = (0.0f32, false);
        let mut material = None;
        for &t in &members {
            let (p, mi) = &tris[t];
            let mesh = &model.meshes[*mi];
            moves |= moving(model, mesh.part).is_some();
            let (u, w) = ([0, 1, 2].map(|k| p[1][k] - p[0][k]), [0, 1, 2].map(|k| p[2][k] - p[0][k]));
            // The cross product points to the back (see `ground_triangles`).
            let n = [u[1] * w[2] - u[2] * w[1], u[2] * w[0] - u[0] * w[2], u[0] * w[1] - u[1] * w[0]];
            let a = 0.5 * (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
            area += a;
            for k in 0..3 {
                sum[k] += (p[0][k] + p[1][k] + p[2][k]) / 3.0 * a;
                face[k] -= 0.5 * n[k];
            }
            for q in p {
                low = low.min(q[1]);
            }
            if a > biggest {
                biggest = a;
                material = model.materials.get(mesh.material);
            }
        }
        let (horizontal, whole) = ((face[0] * face[0] + face[2] * face[2]).sqrt(), face.iter().map(|c| c * c).sum::<f32>().sqrt());
        let Some(kind) = material.and_then(&kind_of) else { continue };
        let faces_sideways = horizontal.is_finite() && horizontal > 1e-9 && horizontal >= CARD_FACE_MIN * whole;
        if moves || !(area.is_finite() && area > 1e-9 && faces_sideways) {
            continue;
        }
        let (nx, nz) = (face[0] / horizontal, face[2] / horizontal);
        let ground = low.max(0.0);
        out.push(CardLight {
            pos: [sum[0] / area + nx * CARD_LIGHT_FRONT, ground, sum[2] / area + nz * CARD_LIGHT_FRONT],
            heading_deg: nx.atan2(nz).to_degrees(),
            kind,
        });
    }
    out
}

/// One inset light's block: moved to the card's foot and turned about +Y
/// onto its face (a fixed move and turn, the form Laminar's
/// `slow\rway_guard.obj` writes its fixed tilt in), the light and its ground
/// sprite at the block's origin.
fn card_light_rows(out: &mut String, l: &CardLight) {
    let z = |v: f32| if v.abs() < 5e-5 { 0.0 } else { v };
    let [x, y, zz] = l.pos.map(z);
    let deg = z(l.heading_deg);
    let (light, halo) = l.kind.names();
    let _ = writeln!(
        out,
        "ANIM_begin\nANIM_trans {x:.4} {y:.4} {zz:.4} {x:.4} {y:.4} {zz:.4} 0 0 no_ref\n\
         ANIM_rotate 0 1 0 {deg:.4} {deg:.4} 0 0 no_ref\n\
         LIGHT_NAMED {light} 0.0000 {INSET_LIGHT_RISE:.4} 0.0000\nLIGHT_NAMED {halo} 0.0000 0.0000 0.0000\nANIM_end"
    );
}

/// The longest cycle written, in milliseconds (24.8 days): an offset and an
/// on-time, each under the cycle, then add up within `u32`.
const MAX_CYCLE_MS: u32 = 1 << 31;

/// A rhythm in whole milliseconds (cycle, lit, offset), the precision it is
/// written at; `None` when at that precision the light is never dark, or its
/// cycle is longer than [`MAX_CYCLE_MS`] or not a number (written steady).
fn rhythm_ms(b: Blink) -> Option<(u32, u32, u32)> {
    // `as` saturates: NaN gives 0, and infinity u32::MAX.
    let ms = |s: f32| (s * 1000.0).round().max(0.0) as u32;
    let (cycle, on) = (ms(b.cycle_s), ms(b.on_s));
    (cycle > 0 && cycle <= MAX_CYCLE_MS && on > 0 && on < cycle).then(|| (cycle, on, ms(b.phase_s) % cycle))
}

/// Hide what follows in the block outside the lit part of the cycle: the
/// form of Laminar's flashing lights (`cars_EU/dynamic/police_1.obj`) and,
/// with two hides in one block, of its flags (`Sail_1500_01_Flag.obj`).
fn hides(out: &mut String, (cycle, on, start): (u32, u32, u32)) {
    let sec = |ms: u32| ms as f32 / 1000.0;
    let mut hide = |from: u32, to: u32| {
        let _ = writeln!(
            out,
            "ANIM_hide {:.3} {:.3} {CLOCK}\nANIM_keyframe_loop {:.3}",
            sec(from),
            sec(to),
            sec(cycle)
        );
    };
    let end = start + on;
    if end > cycle {
        hide(end - cycle, start);
    } else {
        if start > 0 {
            hide(0, start);
        }
        if end < cycle {
            hide(end, cycle);
        }
    }
}

/// Open a block that turns about the vertical through `pos`, once round in
/// `period` seconds (see [`turn_period_s`]): the keys of Laminar's radar (`radar_4m_1.obj`) after
/// the fixed move of its guard light (`rway_guard.obj`). MSFS's SDK names
/// neither the axis nor the direction; the vertical gives a beacon's sweep
/// for any beam.
fn turn_begin(out: &mut String, turn: Turn, period: f32, [x, y, z]: [f32; 3]) {
    let sweep = if turn.rpm > 0.0 { 360.0 } else { -360.0 };
    // The part of a turn the offset is; none when that is not a number (an
    // offset that is not, or one that overflows the count of turns).
    let part = (turn.phase_s / period).fract();
    let start = if part.is_finite() { -sweep * part + 0.0 } else { 0.0 };
    let _ = writeln!(
        out,
        "ANIM_begin\nANIM_trans {x:.3} {y:.3} {z:.3} {x:.3} {y:.3} {z:.3} 0 0 no_ref\n\
         ANIM_rotate_begin 0 1 0 {CLOCK}\nANIM_rotate_key 0.000 {start:.3}\n\
         ANIM_rotate_key {period:.3} {:.3}\nANIM_keyframe_loop {period:.3}\nANIM_rotate_end",
        start + sweep
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model3d::glb::{Blink, LightPoint, Material, Mesh, MovingPart, Turn, Vertex};

    fn model(n_tris: usize, material: Material) -> Model {
        let mut vertices = Vec::new();
        let mut indices = Vec::new();
        for t in 0..n_tris {
            let base = vertices.len() as u32;
            for k in 0..3 {
                vertices.push(Vertex {
                    pos: [t as f32, k as f32, 0.0],
                    normal: [0.0, 0.0, 1.0],
                    uv: [0.0, 0.25],
                });
            }
            indices.extend([base, base + 1, base + 2]);
        }
        Model {
            meshes: vec![Mesh {
                name: "m".into(),
                material: 0,
                vertices,
                indices,
                part: None,
            }],
            materials: vec![material],
            warnings: vec![],
            lights: vec![],
            parts: vec![],
        }
    }

    /// A model of one mesh: a quad over the UV rectangle `[u0, v0, u1, v1]`.
    fn uv_quad(r: [f32; 4]) -> Model {
        let mut m = model(0, Material::default());
        let uvs = [[r[0], r[1]], [r[2], r[1]], [r[2], r[3]], [r[0], r[3]]];
        m.meshes[0].vertices = uvs.iter().map(|&uv| Vertex { pos: [0.0; 3], normal: [0.0, 1.0, 0.0], uv }).collect();
        m.meshes[0].indices = vec![0, 1, 2, 0, 2, 3];
        m
    }

    fn cells(c: &UvCover) -> usize {
        c.rows().iter().map(|r| r.count_ones() as usize).sum()
    }

    #[test]
    fn the_uv_cover_holds_the_cells_the_triangles_use() {
        // The top two thirds of the image (V 0 is the top): 42 rows of 64,
        // the boundary row only touched, not used.
        let m = uv_quad([0.0, 0.0, 1.0, 42.0 / 64.0]);
        let c = uv_cover(&[(&m, &[0])]);
        assert_eq!(cells(&c), 42 * 64, "{c:?}");
        assert!(c.rows()[..42].iter().all(|&r| r == u64::MAX) && c.rows()[42..].iter().all(|&r| r == 0));
        // A quarter in the corner.
        let c = uv_cover(&[(&uv_quad([0.5, 0.5, 1.0, 1.0]), &[0])]);
        assert_eq!(cells(&c), 32 * 32);
        assert!(c.rows()[32..].iter().all(|&r| r == !0u64 << 32) && c.rows()[..32].iter().all(|&r| r == 0));
        // No mesh, no cells.
        assert_eq!(cells(&uv_cover(&[(&m, &[])])), 0);
    }

    #[test]
    fn the_uv_cover_wraps_and_a_tiled_material_covers_the_whole_image() {
        // MSFS tiling 2 is in the vertices: UVs run 0..2 and repeat.
        let tiled = uv_quad([0.0, 0.0, 2.0, 2.0]);
        assert!(uv_cover(&[(&tiled, &[0])]).is_full());
        // A quad over U 0.9..1.1 uses the last 7 columns and the first 7.
        let c = uv_cover(&[(&uv_quad([0.9, 0.25, 1.1, 0.5]), &[0])]);
        let want = (0b111_1111u64) | (0b111_1111u64 << 57);
        assert!(c.rows()[16..32].iter().all(|&r| r == want), "{:x?}", c.rows());
        assert_eq!(cells(&c), 16 * 14);
        // Negative UVs wrap too.
        let c = uv_cover(&[(&uv_quad([-0.5, 0.0, -0.25, 0.25]), &[0])]);
        assert_eq!(cells(&c), 16 * 16);
        assert!(c.rows()[..16].iter().all(|&r| r == 0xFFFF << 32));
    }

    #[test]
    fn the_uv_cover_is_the_union_of_its_parts_in_any_order() {
        let (top, bottom) = (uv_quad([0.0, 0.0, 1.0, 0.25]), uv_quad([0.0, 0.75, 1.0, 1.0]));
        let a = uv_cover(&[(&top, &[0]), (&bottom, &[0])]);
        let b = uv_cover(&[(&bottom, &[0]), (&top, &[0])]);
        assert_eq!(a, b);
        assert_eq!(cells(&a), 32 * 64);
        // A triangle with no area marks the cells of its corners.
        let mut dot = uv_quad([0.5, 0.5, 0.5, 0.5]);
        dot.meshes[0].indices = vec![0, 1, 2];
        assert_eq!(cells(&uv_cover(&[(&dot, &[0])])), 1);
    }

    #[test]
    fn models_are_turned_to_xplane_axes_and_lifted() {
        // Two triangles: the second sits at x = 1 in model space.
        let m = model(
            2,
            Material {
                base_color: Some("a.dds".into()),
                ..Default::default()
            },
        );
        let s = write_obj8(
            &m,
            &[0],
            &ObjOptions {
                texture: None,
                scale: 1.0,
                offset_y: 5.0,
                texture_lit: None,
                lights: false,
                texture_normal: None,
                ..Default::default()
            },
        );
        // Model +X becomes object -X, and the height offset lifts every vertex.
        assert!(s.contains("VT -1.0000 6.0000 0.0000 0.0000 0.0000 -1.0000"), "{s}");
        assert!(!s.contains("VT -0.0000"), "no negative zeros: {s}");
    }

    #[test]
    fn writes_night_texture_and_lights() {
        let mut m = model(
            1,
            Material {
                base_color: Some("a.dds".into()),
                ..Default::default()
            },
        );
        m.lights.push(LightPoint {
            pos: [1.0, 10.0, 2.0],
            dir: [0.0, -1.0, 1.0],
            color: [1.0, 1.0, 1.0],
            intensity: 7500.0,
            cone_deg: 120.0,
            spill: true,
            flashing: false,
            blink: None,
            turn: None,
            flare: Some(true),
            candela: false,
            part: None,
        });
        let s = write_obj8(
            &m,
            &[0],
            &ObjOptions {
                texture: Some("t/a.dds".into()),
                scale: 1.0,
                offset_y: 0.0,
                texture_lit: Some("t/a_lit.dds".into()),
                lights: true,
                texture_normal: Some("t/a_nm.png".into()),
                ..Default::default()
            },
        );
        assert!(
            s.contains("TEXTURE t/a.dds\nTEXTURE_LIT t/a_lit.dds\nTEXTURE_NORMAL t/a_nm.png\nNORMAL_METALNESS\nPOINT_COUNTS"),
            "{s}"
        );
        // The axis is 45 degrees from straight down, inside half the 120
        // degree cone, so the brightest point is under the lamp, 10 m down
        // (the model's one triangle has no area): 100 * 10^2 = 10,000 cd,
        // above the scenery's 7,500.
        assert!(
            s.contains("LIGHT_PARAM spot_params_sp_pm -1.000 10.000 -2.000 1.000 1.000 1.000 1 10000cd 0.0000 -1.0000 -1.0000 0.5000"),
            "{s}"
        );
        assert!(s.contains("LIGHT_PARAM spot_params_bb_pm -1.000 10.000 -2.000"), "{s}");
    }

    #[test]
    fn lights_with_a_full_cone_shine_every_way() {
        // SAWC's antenna obstruction light: red, 90 cd, a 360 degree cone.
        let mut m = model(1, Material::default());
        m.lights.push(LightPoint {
            pos: [0.0, 37.95, 0.0],
            dir: [0.0, -1.0, 0.0],
            color: [1.0, 0.0, 0.0058],
            intensity: 90.0,
            cone_deg: 360.0,
            spill: true,
            flashing: false,
            blink: None,
            turn: None,
            flare: None,
            candela: false,
            part: None,
        });
        let s = write_obj8(
            &m,
            &[0],
            &ObjOptions {
                lights: true,
                ..Default::default()
            },
        );
        // Laminar's omnidirectional lights have no direction and a WIDTH of 1.
        // A red marker lights no surface, and with no flood in the model it
        // keeps its 90 cd (as a flood it would be 100 * 37.95^2 = 144,020 cd);
        // its sixth, 15 cd, is under the smallest glare.
        assert!(
            s.contains("LIGHT_PARAM spot_params_sp_pm 0.000 37.950 0.000 1.000 0.000 0.006 1 90cd 0.0000 0.0000 0.0000 1.0000\n"),
            "{s}"
        );
        assert!(
            s.contains("LIGHT_PARAM spot_params_bb_pm 0.000 37.950 0.000 1.000 0.000 0.006 500cd 0.0000 0.0000 0.0000 1.0000\n"),
            "{s}"
        );
    }

    #[test]
    fn a_level_wide_light_is_written_at_its_ground_floor_with_its_own_beam() {
        // A runway guard light: amber, 45 degree cone, level, 0.435 m up, no
        // unit. Its floor is 200 cd; direction and width are as before.
        let mut m = model(1, Material::default());
        m.lights.push(LightPoint {
            pos: [0.0, 0.435, 0.0],
            dir: [1.0, 0.0, 0.0],
            color: [1.0, 0.4256, 0.0],
            intensity: 3.0,
            cone_deg: 45.0,
            spill: true,
            flashing: false,
            blink: None,
            turn: None,
            flare: None,
            candela: false,
            part: None,
        });
        let s = write_obj8(
            &m,
            &[0],
            &ObjOptions {
                lights: true,
                ..Default::default()
            },
        );
        assert!(
            s.contains("LIGHT_PARAM spot_params_sp_pm 0.000 0.435 0.000 1.000 0.426 0.000 1 200cd -1.0000 0.0000 0.0000 0.9239\n"),
            "{s}"
        );
    }

    #[test]
    fn macro_spot_lights_point_along_their_node() {
        // SAWC's calaf_farol1 lamp: a 45 degree spot on a node turned 110
        // degrees about X, so its +Z beam points down and towards model -Z.
        // The lamp post stands for the model's mesh: one triangle.
        let glb = crate::model3d::glb::tests::nodes_glb(
            r#"[{"name":"Spot","rotation":[0.8192631602287292,0.0,0.0,0.5734177827835083],"translation":[0.0,7.286890506744385,-1.327635407447815],
             "extensions":{"ASOBO_macro_light":{"color":[1,1,1],"cone_angle":45.00000125223908,"day_night_cycle":false,
             "flash_duration":0,"flash_frequency":0,"flash_phase":0,"has_simmetry":false,"intensity":10,"rotation_speed":0}}}]"#,
        );
        let s = with_a_mesh(crate::model3d::load_glb(&glb).unwrap().lights);
        // In X-Plane axes the beam points down and south; WIDTH is cos 22.5.
        // The axis is 20 degrees from straight down, inside half the cone, so
        // the brightest point is under the lamp, 7.287 m down:
        // 100 * 7.287^2 = 5,310 cd, and, with no flare field, no glare.
        assert!(
            s.contains("LIGHT_PARAM spot_params_sp_pm 0.000 7.287 1.328 1.000 1.000 1.000 1 5310cd 0.0000 -0.9396 0.3424 0.9239\n"),
            "{s}"
        );
        assert!(!s.contains("spot_params_bb_pm"), "no flare field: {s}");
    }

    #[test]
    fn flashing_macro_lights_blink_as_glare_only() {
        // A flashing red omni light, 40 a minute, lit 0.5 s of every 1.5 s.
        // X-Plane can flash a spill light too (Laminar's police car hides one
        // on the clock), but a flashing light has always been written as its
        // glare alone, and that look is kept.
        let glb = crate::model3d::glb::tests::nodes_glb(
            r#"[{"name":"Point","translation":[0,38,0],
             "extensions":{"ASOBO_macro_light":{"color":[1,0,0],"cone_angle":360,"day_night_cycle":false,
             "flash_duration":0.5,"flash_frequency":40,"flash_phase":0,"has_simmetry":false,"intensity":90,"rotation_speed":0}}}]"#,
        );
        let model = crate::model3d::load_glb(&glb).unwrap();
        let s = write_obj8(
            &model,
            &[],
            &ObjOptions {
                lights: true,
                ..Default::default()
            },
        );
        // It lights no surface and keeps its 90 cd, whose sixth is under the
        // smallest glare.
        assert!(
            s.contains(
                "ANIM_begin\nANIM_hide 0.500 1.500 sim/time/total_running_time_sec\nANIM_keyframe_loop 1.500\n\
                 LIGHT_PARAM spot_params_bb_pm 0.000 38.000 0.000 1.000 0.000 0.000 500cd 0.0000 0.0000 0.0000 1.0000\nANIM_end\n"
            ),
            "{s}"
        );
        assert!(!s.contains("spot_params_sp_pm"), "no ground spill: {s}");
    }

    /// A white 120 degree spot `y` metres up, pointing down.
    fn spot_down(y: f32, intensity: f32) -> LightPoint {
        LightPoint {
            pos: [0.0, y, 0.0],
            dir: [0.0, -1.0, 0.0],
            color: [1.0, 1.0, 1.0],
            intensity,
            cone_deg: 120.0,
            spill: true,
            flashing: false,
            blink: None,
            turn: None,
            flare: None,
            candela: false,
            part: None,
        }
    }

    /// The object of a lights-only model with its lights on.
    fn lights_only(lights: Vec<LightPoint>, opts: ObjOptions) -> String {
        let m = Model {
            lights,
            ..Default::default()
        };
        write_obj8(&m, &[], &ObjOptions { lights: true, ..opts })
    }

    /// The object carrying the lights of a model with a mesh (one triangle
    /// with no area, which blocks no beam).
    fn with_a_mesh(lights: Vec<LightPoint>) -> String {
        let m = Model {
            lights,
            ..model(1, Material::default())
        };
        write_obj8(&m, &[], &ObjOptions { lights: true, ..Default::default() })
    }

    #[test]
    fn floods_are_written_at_their_raised_level() {
        // A flood on its mast, asking for its flare: 100 lux on the ground
        // 20 m down is 100 * 20^2 cd; the glare is a sixth of that.
        let s = with_a_mesh(vec![LightPoint {
            flare: Some(true),
            ..spot_down(20.0, 100.0)
        }]);
        assert!(
            s.contains("LIGHT_PARAM spot_params_sp_pm 0.000 20.000 0.000 1.000 1.000 1.000 1 40000cd 0.0000 -1.0000 0.0000 0.5000\n"),
            "{s}"
        );
        assert!(
            s.contains("LIGHT_PARAM spot_params_bb_pm 0.000 20.000 0.000 1.000 1.000 1.000 6667cd 0.0000 -1.0000 0.0000 0.5000\n"),
            "{s}"
        );
    }

    #[test]
    fn small_lights_get_a_visible_glare() {
        let flare = LightPoint {
            spill: false,
            ..spot_down(20.0, 4.0)
        };
        let s = lights_only(vec![flare], ObjOptions::default());
        assert!(
            s.contains("LIGHT_PARAM spot_params_bb_pm 0.000 20.000 0.000 1.000 1.000 1.000 500cd 0.0000 -1.0000 0.0000 0.5000\n"),
            "{s}"
        );
        assert!(!s.contains("spot_params_sp_pm"), "no ground spill: {s}");
    }

    #[test]
    fn street_lights_without_a_flare_write_no_glare() {
        // UDYZ's Light_Top light, 60 m up: its source says "flare_enabled":
        // false, so MSFS draws no lamp there, only lit ground. Its model is
        // given a mesh here, so the source's flag alone drops the glare.
        let glb = crate::model3d::glb::tests::nodes_glb(
            r#"[{"name":"Fill","translation":[0,60,0],"rotation":[-0.70710678,0,0,-0.70710678],
             "extensions":{"ASOBO_street_light":{"color":[0.88,0.88,0.88],"cone_angle":180,"flare_enabled":false,"flare_only":false,"intensity":70000}}}]"#,
        );
        let s = with_a_mesh(crate::model3d::load_glb(&glb).unwrap().lights);
        // Too high to be a flood, it keeps its 70,000 cd.
        assert!(
            s.contains("LIGHT_PARAM spot_params_sp_pm 0.000 60.000 0.000 0.880 0.880 0.880 1 70000cd "),
            "still lights the ground: {s}"
        );
        assert!(!s.contains("spot_params_bb_pm"), "no glare: {s}");
    }

    #[test]
    fn a_lights_only_ground_light_without_a_flare_flag_writes_no_glare() {
        // Mombasa's HKMO_lights_yellow: a macro light (which has no flare
        // field) 21 m up in a model with no mesh, placed in open air to light
        // the apron. With no flare field, it lights the ground only.
        let glb = crate::model3d::glb::tests::nodes_glb(
            r#"[{"name":"FlightSimLight001","translation":[0,21,0],"rotation":[0.70710678,0,0,0.70710678],
             "extensions":{"ASOBO_macro_light":{"color":[1.0,0.445,0.0],"cone_angle":180.0,"day_night_cycle":true,"flash_frequency":0,"intensity":120.0}}}]"#,
        );
        let s = lights_only(crate::model3d::load_glb(&glb).unwrap().lights, ObjOptions::default());
        // 100 lux on the ground 21 m down: 100 * 21^2.
        assert!(
            s.contains("LIGHT_PARAM spot_params_sp_pm 0.000 21.000 0.000 1.000 0.445 0.000 1 44100cd "),
            "still lights the ground: {s}"
        );
        assert!(!s.contains("spot_params_bb_pm"), "no glare: {s}");
    }

    /// A ground light at the model's origin pointing down, with no flare
    /// field (30 cd, a 149 degree cone), over a level quad 300 m across `y`
    /// metres up in model space.
    fn light_over_a_quad(y: f32) -> Model {
        let corners = [
            [-150.0, y, -150.0],
            [150.0, y, -150.0],
            [150.0, y, 150.0],
            [-150.0, y, 150.0],
        ];
        Model {
            meshes: vec![Mesh {
                name: "anchor".into(),
                material: 0,
                vertices: corners
                    .iter()
                    .map(|&pos| Vertex {
                        pos,
                        normal: [0.0, 1.0, 0.0],
                        uv: [0.0, 0.0],
                    })
                    .collect(),
                indices: vec![0, 1, 2, 0, 2, 3],
                part: None,
            }],
            materials: vec![Material::default()],
            warnings: vec![],
            lights: vec![LightPoint {
                cone_deg: 149.0,
                ..spot_down(0.0, 30.0)
            }],
            parts: vec![],
        }
    }

    #[test]
    fn a_ground_light_over_an_underground_anchor_writes_no_glare() {
        // Wellington's floodlightwhitewideanchor: its one mesh is a flat
        // sheet 114 m under the light, so nothing of the model is drawn above
        // the ground it stands on. Placed 10 m up, it lights the ground only:
        // its light has no flare field, which is why it draws no glare.
        let m = light_over_a_quad(-114.058);
        let s = write_obj8(
            &m,
            &[0],
            &ObjOptions {
                lights: true,
                offset_y: 10.0,
                ..Default::default()
            },
        );
        // 100 lux on the ground 10 m down: 100 * 10^2.
        assert!(
            s.contains("LIGHT_PARAM spot_params_sp_pm 0.000 10.000 0.000 1.000 1.000 1.000 1 10000cd 0.0000 -1.0000 0.0000 0.2672\n"),
            "still lights the ground: {s}"
        );
        assert!(!s.contains("spot_params_bb_pm"), "no glare: {s}");
    }

    #[test]
    fn a_light_without_a_flare_field_writes_spill_only_whatever_its_body() {
        // Doha's tower lights: macro lights (no flare field) hung in the open
        // air beside the shaft to wash it. MSFS draws no point for a light
        // whose source does not ask for a flare, only the lit surface, so
        // neither does the object, whether the model has a body (a quad at
        // its ground) or none.
        for (y, offset_y) in [(0.0, 10.0), (-1.0, 2.0), (-114.058, 10.0)] {
            let s = write_obj8(
                &light_over_a_quad(y),
                &[0],
                &ObjOptions {
                    lights: true,
                    offset_y,
                    ..Default::default()
                },
            );
            assert!(s.contains("LIGHT_PARAM spot_params_sp_pm "), "quad at {y}, lifted {offset_y}: {s}");
            assert!(!s.contains("spot_params_bb_pm"), "quad at {y}, lifted {offset_y}: {s}");
        }
        let s = with_a_mesh(vec![spot_down(20.0, 100.0)]);
        assert!(
            s.contains("LIGHT_PARAM spot_params_sp_pm 0.000 20.000 0.000 1.000 1.000 1.000 1 40000cd 0.0000 -1.0000 0.0000 0.5000\n"),
            "{s}"
        );
        assert!(!s.contains("spot_params_bb_pm"), "{s}");
    }

    #[test]
    fn flashing_red_and_flare_only_lights_keep_their_glare_in_a_bodied_model() {
        // A beacon, an obstruction light and a glare-only light, none with a
        // flare field, in a model with a mesh: each is there to be seen.
        let red = LightPoint {
            color: [1.0, 0.0, 0.0],
            cone_deg: 360.0,
            ..spot_down(30.0, 90.0)
        };
        let flashing = LightPoint {
            flashing: true,
            ..spot_down(20.0, 100.0)
        };
        let flare_only = LightPoint {
            spill: false,
            ..spot_down(10.0, 4.0)
        };
        let s = with_a_mesh(vec![red, flashing, flare_only]);
        assert!(s.contains("LIGHT_PARAM spot_params_bb_pm 0.000 30.000 0.000 1.000 0.000 0.000 500cd "), "red: {s}");
        assert!(s.contains("LIGHT_PARAM spot_params_bb_pm 0.000 20.000 0.000 1.000 1.000 1.000 500cd "), "flashing: {s}");
        assert!(s.contains("LIGHT_PARAM spot_params_bb_pm 0.000 10.000 0.000 1.000 1.000 1.000 500cd "), "flare only: {s}");
        assert_eq!(s.matches("spot_params_bb_pm").count(), 3, "{s}");
    }

    /// A red light with no flare field (a sign's splash light): the beam
    /// runs along +X (level), 180 degrees wide.
    fn red_level(cone_deg: f32, dir: [f32; 3]) -> LightPoint {
        LightPoint {
            color: [1.0, 0.1255, 0.1255],
            cone_deg,
            dir,
            ..spot_down(3.5, 3.0)
        }
    }

    #[test]
    fn a_red_light_aimed_level_with_a_wide_cone_writes_no_glare() {
        // MSFS shows no point for a red light with no flare field whose beam
        // runs level and wide (a sign's splash light); the lit surface stays.
        let s = with_a_mesh(vec![red_level(180.0, [1.0, 0.0, 0.0])]);
        assert!(!s.contains("spot_params_bb_pm"), "{s}");
        assert!(s.contains("spot_params_sp_pm"), "the spill stays: {s}");
    }

    #[test]
    fn a_red_omni_light_keeps_its_glare() {
        let s = with_a_mesh(vec![red_level(360.0, [1.0, 0.0, 0.0])]);
        assert_eq!(s.matches("spot_params_bb_pm").count(), 1, "{s}");
    }

    #[test]
    fn a_red_narrow_beam_aimed_level_keeps_its_glare() {
        // Under 40 degrees: a signal lamp, there to be seen.
        let s = with_a_mesh(vec![red_level(20.0, [1.0, 0.0, 0.0])]);
        assert_eq!(s.matches("spot_params_bb_pm").count(), 1, "{s}");
    }

    #[test]
    fn a_red_wide_beam_aimed_45_degrees_down_keeps_its_glare() {
        let h = std::f32::consts::FRAC_1_SQRT_2;
        let s = with_a_mesh(vec![red_level(180.0, [h, -h, 0.0])]);
        assert_eq!(s.matches("spot_params_bb_pm").count(), 1, "{s}");
    }

    #[test]
    fn a_red_level_wide_light_that_asks_for_a_flare_keeps_its_glare() {
        let asked = LightPoint {
            flare: Some(true),
            ..red_level(180.0, [1.0, 0.0, 0.0])
        };
        let s = with_a_mesh(vec![asked]);
        assert_eq!(s.matches("spot_params_bb_pm").count(), 1, "{s}");
    }

    #[test]
    fn a_light_whose_source_asks_for_a_flare_keeps_its_glare_in_a_bodied_model() {
        // "flare_enabled": true (or flare_only) in a model with a mesh: the
        // source's word stands, a sixth of 100 * 20^2.
        let asked = LightPoint {
            flare: Some(true),
            ..spot_down(20.0, 100.0)
        };
        let s = with_a_mesh(vec![asked]);
        assert!(
            s.contains("LIGHT_PARAM spot_params_bb_pm 0.000 20.000 0.000 1.000 1.000 1.000 6667cd 0.0000 -1.0000 0.0000 0.5000\n"),
            "{s}"
        );
    }

    #[test]
    fn a_lights_only_models_markers_and_flashing_lights_keep_their_glare() {
        // Lights seen as points keep their glare with no mesh around them: a
        // red marker and a flashing light (a glare-only one too, see
        // `small_lights_get_a_visible_glare`).
        let red = LightPoint {
            color: [1.0, 0.0, 0.0],
            cone_deg: 360.0,
            ..spot_down(30.0, 90.0)
        };
        let flashing = LightPoint {
            flashing: true,
            ..spot_down(20.0, 100.0)
        };
        let s = lights_only(vec![red, flashing], ObjOptions::default());
        // Neither lights a surface, so each keeps its intensity, whose sixth
        // is under the smallest glare.
        assert!(
            s.contains("LIGHT_PARAM spot_params_bb_pm 0.000 30.000 0.000 1.000 0.000 0.000 500cd 0.0000 0.0000 0.0000 1.0000\n"),
            "red marker: {s}"
        );
        assert!(
            s.contains("LIGHT_PARAM spot_params_bb_pm 0.000 20.000 0.000 1.000 1.000 1.000 500cd 0.0000 -1.0000 0.0000 0.5000\n"),
            "flashing: {s}"
        );
    }

    /// `spot_down` flashing with the given rhythm.
    fn blinker(y: f32, cycle_s: f32, on_s: f32, phase_s: f32) -> LightPoint {
        LightPoint {
            flashing: true,
            blink: Some(Blink { cycle_s, on_s, phase_s }),
            ..spot_down(y, 100.0)
        }
    }

    const CLOCK_HIDE: &str = "sim/time/total_running_time_sec\nANIM_keyframe_loop";

    #[test]
    fn a_blinking_light_is_hidden_outside_its_flash() {
        // Lit from 0.3 s to 0.55 s of every 1.2 s: hidden before and after.
        let s = lights_only(vec![blinker(20.0, 1.2, 0.25, 0.3)], ObjOptions::default());
        assert!(
            s.contains(&format!(
                "ANIM_begin\nANIM_hide 0.000 0.300 {CLOCK_HIDE} 1.200\nANIM_hide 0.550 1.200 {CLOCK_HIDE} 1.200\n\
                 LIGHT_PARAM spot_params_bb_pm 0.000 20.000 0.000 1.000 1.000 1.000 500cd 0.0000 -1.0000 0.0000 0.5000\nANIM_end\n"
            )),
            "{s}"
        );
        assert!(!s.contains("spot_params_sp_pm"), "a flashing light lights no ground: {s}");
    }

    #[test]
    fn a_flash_at_the_start_of_its_cycle_needs_one_hide() {
        let s = lights_only(vec![blinker(20.0, 1.2, 0.25, 0.0)], ObjOptions::default());
        assert!(s.contains(&format!("ANIM_begin\nANIM_hide 0.250 1.200 {CLOCK_HIDE} 1.200\nLIGHT_PARAM")), "{s}");
        assert_eq!(s.matches("ANIM_hide").count(), 1, "{s}");
    }

    #[test]
    fn a_flash_that_runs_over_the_end_of_its_cycle_wraps() {
        // Lit from 1.1 s to 1.35 s of a 1.2 s cycle: dark from 0.15 s to 1.1 s.
        let s = lights_only(vec![blinker(20.0, 1.2, 0.25, 1.1)], ObjOptions::default());
        assert!(s.contains(&format!("ANIM_begin\nANIM_hide 0.150 1.100 {CLOCK_HIDE} 1.200\nLIGHT_PARAM")), "{s}");
        assert_eq!(s.matches("ANIM_hide").count(), 1, "{s}");
    }

    #[test]
    fn lights_with_one_rhythm_share_a_block_and_steady_lights_come_first() {
        let steady = LightPoint {
            color: [1.0, 0.0, 0.0],
            cone_deg: 360.0,
            ..spot_down(30.0, 90.0)
        };
        let s = lights_only(
            vec![blinker(20.0, 1.2, 0.25, 0.0), steady, blinker(25.0, 1.2, 0.25, 0.0), blinker(40.0, 0.6, 0.1, 0.024)],
            ObjOptions::default(),
        );
        assert_eq!(s.matches("ANIM_begin").count(), 2, "two rhythms: {s}");
        assert_eq!(s.matches("ANIM_end").count(), 2, "{s}");
        let first = s.find("ANIM_begin").unwrap();
        assert!(s.find(" 30.000 ").unwrap() < first, "the steady light is written before any block: {s}");
        let block = &s[first..s.find("ANIM_end").unwrap()];
        assert!(block.contains(" 20.000 ") && block.contains(" 25.000 ") && !block.contains(" 40.000 "), "{s}");
    }

    #[test]
    fn steady_lights_are_written_as_before() {
        // No rhythm, no turn: not one animation line, also for a flashing
        // light lit its whole cycle.
        let lit_all_the_time = LightPoint {
            flashing: true,
            ..spot_down(20.0, 100.0)
        };
        let s = with_a_mesh(vec![spot_down(10.0, 100.0), lit_all_the_time]);
        assert!(!s.contains("ANIM_"), "{s}");
        // The flood beside it is raised to 100 * 10^2 cd, and the flashing
        // light keeps its share of that source: 10,000 cd, a sixth as glare.
        assert!(
            s.contains("LIGHT_PARAM spot_params_bb_pm 0.000 20.000 0.000 1.000 1.000 1.000 1667cd 0.0000 -1.0000 0.0000 0.5000\n"),
            "{s}"
        );
    }

    #[test]
    fn a_turning_light_turns_about_the_vertical_through_it() {
        // 15 turns a minute: once round in 4 s.
        let beam = LightPoint {
            cone_deg: 30.0,
            turn: Some(Turn { rpm: 15.0, phase_s: 0.0 }),
            ..spot_down(20.0, 100.0)
        };
        let s = lights_only(vec![beam.clone()], ObjOptions::default());
        assert!(
            s.contains(
                "ANIM_begin\nANIM_trans 0.000 20.000 0.000 0.000 20.000 0.000 0 0 no_ref\n\
                 ANIM_rotate_begin 0 1 0 sim/time/total_running_time_sec\nANIM_rotate_key 0.000 0.000\n\
                 ANIM_rotate_key 4.000 360.000\nANIM_keyframe_loop 4.000\nANIM_rotate_end\nLIGHT_PARAM spot_params_"
            ),
            "{s}"
        );
        // Its rows sit at the block's origin, and nowhere else.
        let rows: Vec<&str> = s.lines().filter(|l| l.starts_with("LIGHT_PARAM")).collect();
        assert!(!rows.is_empty() && rows.iter().all(|l| l.contains("_pm 0.000 0.000 0.000 ")), "{s}");
        assert!(s.find("ANIM_begin").unwrap() < s.find("LIGHT_PARAM").unwrap() && s.trim_end().ends_with("ANIM_end"), "{s}");

        // The other way round, and a quarter turn late.
        let back = LightPoint {
            turn: Some(Turn { rpm: -15.0, phase_s: 1.0 }),
            ..beam
        };
        let s = lights_only(vec![back], ObjOptions::default());
        assert!(s.contains("ANIM_rotate_key 0.000 90.000\nANIM_rotate_key 4.000 -270.000\n"), "{s}");
    }

    #[test]
    fn a_light_that_turns_and_blinks_does_both_in_one_block() {
        let l = LightPoint {
            cone_deg: 30.0,
            turn: Some(Turn { rpm: 15.0, phase_s: 0.0 }),
            ..blinker(20.0, 1.2, 0.25, 0.0)
        };
        let s = lights_only(vec![l], ObjOptions::default());
        assert_eq!(s.matches("ANIM_begin").count(), 1, "{s}");
        assert!(s.contains(&format!("ANIM_rotate_end\nANIM_hide 0.250 1.200 {CLOCK_HIDE} 1.200\nLIGHT_PARAM")), "{s}");
    }

    #[test]
    fn blink_blocks_repeat_whole_in_every_level_of_detail() {
        let mut near = model(2, Material::default());
        near.lights.push(blinker(10.0, 1.2, 0.25, 0.0));
        let far = model(1, Material::default());
        let s = write_obj8_lods(
            &[
                LodPart {
                    model: &near,
                    meshes: vec![0],
                    near: 0.0,
                    far: 40.0,
                },
                LodPart {
                    model: &far,
                    meshes: vec![0],
                    near: 40.0,
                    far: 400.0,
                },
            ],
            &ObjOptions {
                lights: true,
                ..Default::default()
            },
        );
        assert_eq!(s.matches("ANIM_begin").count(), 2, "{s}");
        // Each block opens and closes inside its own level.
        let far_at = s.find("ATTR_LOD 40 400\n").expect("far range");
        let ends: Vec<usize> = s.match_indices("ANIM_end").map(|(i, _)| i).collect();
        let begins: Vec<usize> = s.match_indices("ANIM_begin").map(|(i, _)| i).collect();
        assert!(begins[0] < ends[0] && ends[0] < far_at && far_at < begins[1] && begins[1] < ends[1], "{s}");
    }

    #[test]
    fn steady_lights_keep_their_order_around_a_blinking_one() {
        // A flood, a blinker, a red marker: the two steady lights' rows come
        // first, together and in their order, as written without the blinker.
        let flood = spot_down(10.0, 100.0);
        let red = LightPoint {
            color: [1.0, 0.0, 0.0],
            cone_deg: 360.0,
            ..spot_down(30.0, 90.0)
        };
        let alone = lights_only(vec![flood.clone(), red.clone()], ObjOptions::default());
        let steady = &alone[alone.find("LIGHT_PARAM").unwrap()..];
        assert_eq!(steady.lines().count(), 3, "{alone}");
        let s = lights_only(vec![flood, blinker(20.0, 1.2, 0.25, 0.0), red], ObjOptions::default());
        let at = s.find(steady).unwrap_or_else(|| panic!("steady rows not as without the blinker: {s}"));
        assert!(at + steady.len() <= s.find("ANIM_begin").unwrap(), "{s}");
    }

    #[test]
    fn rhythms_at_the_edges_of_their_precision() {
        let r = |cycle_s: f32, on_s: f32, phase_s: f32| rhythm_ms(Blink { cycle_s, on_s, phase_s });
        // An offset that rounds up to the cycle is the cycle's start.
        assert_eq!(r(1.2, 0.25, 1.1996), Some((1200, 250, 0)));
        // Lit for what rounds to the whole cycle, or to nothing: steady.
        assert_eq!(r(1.2, 1.1996, 0.0), None);
        assert_eq!(r(1.2, 0.0004, 0.0), None);
        // A cycle under a millisecond: steady.
        assert_eq!(r(0.0004, 0.0002, 0.0), None);
        // A cycle over 2^31 ms (24.8 days), or not a number: steady.
        assert_eq!(r(5e6, 1e6, 4e6), None);
        assert_eq!(r(f32::INFINITY, 0.1, 0.0), None);
        assert_eq!(r(f32::NAN, 0.1, 0.0), None);
        assert_eq!(r(1.2, f32::NAN, 0.0), None);
        assert_eq!(r(1.2, 0.25, f32::NAN), Some((1200, 250, 0)));
        // The longest cycle written, lit from its last millisecond for all
        // but one: the window wraps, and offset plus on-time does not overflow.
        let max = 1u32 << 31;
        let mut s = String::new();
        hides(&mut s, (max, max - 1, max - 1));
        assert!(s.matches("ANIM_hide").count() == 1 && !s.contains("inf") && !s.contains("NaN"), "{s}");

        // Lit up to the cycle's end: one hide, from 0 to the offset.
        let s = lights_only(vec![blinker(20.0, 1.2, 0.25, 0.95)], ObjOptions::default());
        assert!(s.contains(&format!("ANIM_begin\nANIM_hide 0.000 0.950 {CLOCK_HIDE} 1.200\nLIGHT_PARAM")), "{s}");
        assert_eq!(s.matches("ANIM_hide").count(), 1, "{s}");
    }

    #[test]
    fn absurd_rhythms_and_turns_write_no_inf_or_nan() {
        let clean = |s: &str| !s.contains("inf") && !s.contains("NaN");
        // A flash every 58 days is written steady.
        let s = lights_only(vec![blinker(20.0, 5e6, 1e6, 4e6)], ObjOptions::default());
        assert!(!s.contains("ANIM_") && s.contains("spot_params_bb_pm 0.000 20.000 ") && clean(&s), "{s}");
        let turning = |rpm: f32, phase_s: f32| {
            let l = LightPoint {
                cone_deg: 30.0,
                turn: Some(Turn { rpm, phase_s }),
                ..spot_down(20.0, 100.0)
            };
            lights_only(vec![l], ObjOptions::default())
        };
        // No speed, one beyond f32 range, or one turn taking forever or
        // under a millisecond: written as a still light.
        for rpm in [0.0, f32::NAN, f32::INFINITY, 1e-40, 1e6] {
            let s = turning(rpm, 0.0);
            assert!(!s.contains("ANIM_") && s.contains("_pm 0.000 20.000 0.000 ") && clean(&s), "rpm {rpm}: {s}");
        }
        // An offset that is not a number, or overflows the count of turns:
        // no offset.
        for (rpm, phase) in [(15.0, f32::INFINITY), (15.0, f32::NAN), (60000.0, 3e38)] {
            let s = turning(rpm, phase);
            assert!(s.contains("ANIM_rotate_key 0.000 0.000\n") && clean(&s), "rpm {rpm}, phase {phase}: {s}");
        }
    }

    #[test]
    fn a_light_whose_source_asks_for_a_flare_keeps_its_glare() {
        // OMDB's approach lights: "flare_enabled": true in models with no
        // mesh. The source's word stands; the glare is a sixth of 100 * 20^2.
        let asked = LightPoint {
            flare: Some(true),
            ..spot_down(20.0, 100.0)
        };
        let s = lights_only(vec![asked], ObjOptions::default());
        assert!(
            s.contains("LIGHT_PARAM spot_params_bb_pm 0.000 20.000 0.000 1.000 1.000 1.000 6667cd 0.0000 -1.0000 0.0000 0.5000\n"),
            "{s}"
        );
    }

    #[test]
    fn dead_lights_write_nothing() {
        let s = lights_only(vec![spot_down(20.0, 0.0)], ObjOptions::default());
        assert!(!s.contains("LIGHT_PARAM"), "{s}");
    }

    #[test]
    fn given_levels_are_written_as_they_are() {
        let opts = ObjOptions {
            light_levels: Some(vec![Some(1234.0)]),
            ..Default::default()
        };
        let s = lights_only(vec![spot_down(20.0, 100.0)], opts);
        assert!(s.contains("LIGHT_PARAM spot_params_sp_pm 0.000 20.000 0.000 1.000 1.000 1.000 1 1234cd "), "{s}");
    }

    #[test]
    fn levels_of_the_wrong_length_are_measured_again() {
        // No level for the one light: it is measured, 100 * 20^2.
        let opts = ObjOptions {
            light_levels: Some(vec![]),
            ..Default::default()
        };
        let s = lights_only(vec![spot_down(20.0, 100.0)], opts);
        assert!(s.contains("LIGHT_PARAM spot_params_sp_pm 0.000 20.000 0.000 1.000 1.000 1.000 1 40000cd "), "{s}");
    }

    /// A closed box from `lo` to `hi` (8 corners, 12 triangles) of material 0.
    fn box_mesh(lo: [f32; 3], hi: [f32; 3]) -> Mesh {
        let vertices = (0..8)
            .map(|i| Vertex {
                pos: [0, 1, 2].map(|k| if i >> k & 1 == 0 { lo[k] } else { hi[k] }),
                normal: [0.0, 1.0, 0.0],
                uv: [0.0, 0.0],
            })
            .collect();
        Mesh {
            name: "head".into(),
            material: 0,
            vertices,
            indices: vec![
                0, 1, 3, 0, 3, 2, 4, 6, 7, 4, 7, 5, 0, 4, 5, 0, 5, 1, 2, 3, 7, 2, 7, 6, 0, 2, 6, 0, 6, 4, 1, 5, 7, 1, 7, 3,
            ],
            part: None,
        }
    }

    /// A model of glowing boxes (`lo`, `hi`) on one material that glows
    /// white by its factor alone and has a base texture, as El Calafate's
    /// terminal roof lamps do.
    fn lamp_heads(boxes: &[([f32; 3], [f32; 3])]) -> Model {
        Model {
            meshes: boxes.iter().map(|&(lo, hi)| box_mesh(lo, hi)).collect(),
            materials: vec![Material {
                base_color: Some("foco.dds".into()),
                emissive_strength: 1.0,
                emissive_factor: [1.0; 3],
                ..Default::default()
            }],
            ..Default::default()
        }
    }

    /// The glows of every mesh of `m`, drawn at scale 1 on the ground.
    fn glows_of(m: &Model) -> Vec<HeadGlow> {
        head_glows(m, &(0..m.meshes.len()).collect::<Vec<_>>(), 1.0, 0.0)
    }

    /// A box 0.5 by 0.3 by 0.2 m whose bottom is `y` metres up.
    fn head_at(y: f32) -> ([f32; 3], [f32; 3]) {
        ([1.0, y, 2.0], [1.5, y + 0.3, 2.2])
    }

    #[test]
    fn a_small_glowing_lamp_head_gets_one_glow_at_its_centroid() {
        // Orange by its factor (4, 2, 1): the colour is the factor over its
        // largest part. Its centroid (1.25, 10.15, 2.1) turns to X-Plane's
        // axes as the vertices do.
        let mut m = lamp_heads(&[head_at(10.0)]);
        m.materials[0].emissive_factor = [4.0, 2.0, 1.0];
        m.materials[0].emissive_strength = 4.0;
        let glows = glows_of(&m);
        assert_eq!(glows.len(), 1, "{glows:?}");
        let s = write_obj8(&m, &[0], &ObjOptions { head_glows: glows, ..Default::default() });
        assert_eq!(
            s.lines().filter(|l| l.starts_with("LIGHT")).collect::<Vec<_>>(),
            ["LIGHT_PARAM spot_params_bb_pm -1.250 10.150 -2.100 1.000 0.500 0.250 500cd 0.0000 0.0000 0.0000 1.0000"]
        );
        // Scaled and lifted as the vertices are: (-2.5, 20.3 - 0.5, -4.2).
        let g = head_glows(&m, &[0], 2.0, -0.5);
        assert_eq!(g.len(), 1);
        let near = |a: [f32; 3], b: [f32; 3]| (0..3).all(|k| (a[k] - b[k]).abs() < 1e-4);
        assert!(near(g[0].pos, [-2.5, 19.8, -4.2]), "{g:?}");
        // A thin slab, as El Calafate's heads are (0.50 by 0.34 by 0.03 m),
        // faces two ways along its edges.
        assert_eq!(glows_of(&lamp_heads(&[([0.0, 11.0, 0.0], [0.5, 11.03, 0.34])])).len(), 1);
    }

    #[test]
    fn a_dim_factor_keeps_its_colour() {
        // An untextured lamp at 0.5 glows half white, as its night texture.
        let mut m = lamp_heads(&[head_at(10.0)]);
        m.materials[0].base_color = None;
        m.materials[0].emissive_factor = [0.5, 0.5, 0.25];
        m.materials[0].emissive_strength = 0.5;
        assert_eq!(glows_of(&m)[0].colour, [0.5, 0.5, 0.25]);
    }

    #[test]
    fn a_flat_glowing_pane_gets_no_glow() {
        // A square 0.5 m on a side, 10 m up, drawn both ways: one direction.
        let corners = [[0.0, 10.0, 0.0], [0.5, 10.0, 0.0], [0.5, 10.5, 0.0], [0.0, 10.5, 0.0]];
        let mut m = lamp_heads(&[]);
        m.meshes.push(Mesh {
            name: "pane".into(),
            material: 0,
            vertices: corners.iter().map(|&pos| Vertex { pos, ..Default::default() }).collect(),
            indices: vec![0, 1, 2, 0, 2, 3, 0, 2, 1, 0, 3, 2],
            part: None,
        });
        assert!(glows_of(&m).is_empty());
    }

    #[test]
    fn a_glowing_box_near_a_light_with_a_glare_gets_no_glow() {
        // A light that draws its glare takes the glow's place 1.5 m from the
        // centroid, not 2.5 m away. A light that draws none (no flare field,
        // or the source says no) leaves the head its glow, however near:
        // Heathrow's lamp heads sit beside lights without the field.
        let glows = |dx: f32, flare: Option<bool>| {
            let mut m = lamp_heads(&[head_at(10.0)]);
            m.lights.push(LightPoint {
                pos: [1.25 + dx, 10.15, 2.1],
                flare,
                ..spot_down(0.0, 100.0)
            });
            glows_of(&m).len()
        };
        assert_eq!(glows(1.5, Some(true)), 0);
        assert_eq!(glows(2.5, Some(true)), 1);
        assert_eq!(glows(1.5, None), 1, "no flare field: no glare at the light");
        assert_eq!(glows(0.0, None), 1);
        assert_eq!(glows(1.5, Some(false)), 1, "the source says no flare");
        // A beacon, a red marker and a glare-only light, none with the field,
        // draw their glare.
        let beside = |light: LightPoint| {
            let mut m = lamp_heads(&[head_at(10.0)]);
            m.lights.push(LightPoint {
                pos: [1.25, 10.15, 2.1],
                flare: None,
                ..light
            });
            glows_of(&m).len()
        };
        let flashing = LightPoint {
            flashing: true,
            ..spot_down(0.0, 100.0)
        };
        assert_eq!(beside(flashing), 0, "flashing");
        let red = LightPoint {
            color: [1.0, 0.0, 0.0],
            cone_deg: 360.0,
            ..spot_down(0.0, 100.0)
        };
        assert_eq!(beside(red), 0, "red marker");
        let glare_only = LightPoint {
            spill: false,
            ..spot_down(0.0, 100.0)
        };
        assert_eq!(beside(glare_only), 0, "glare only");
        // A light with no intensity writes nothing, so it takes no glow's
        // place, whatever its flags say.
        for intensity in [0.0, f32::NAN] {
            let mut m = lamp_heads(&[head_at(10.0)]);
            m.lights.push(LightPoint {
                pos: [2.75, 10.15, 2.1],
                intensity,
                flare: Some(true),
                ..spot_down(0.0, 100.0)
            });
            assert_eq!(glows_of(&m).len(), 1, "a dead light draws nothing: {intensity}");
        }
    }

    #[test]
    fn a_glowing_box_on_a_moving_part_gets_no_glow() {
        let mut m = lamp_heads(&[head_at(10.0)]);
        m.parts.push(MovingPart {
            parent: None,
            pivot: [1.25, 10.0, 2.1],
            axis: [0.0, 1.0, 0.0],
            turn: vec![(0.0, 0.0), (2.0, 180.0)],
            slide: vec![],
            loop_s: 4.0,
            dataref: None,
            hidden: Vec::new(),
        });
        m.meshes[0].part = Some(0);
        assert!(glows_of(&m).is_empty());
    }

    #[test]
    fn a_glowing_box_low_down_gets_no_glow() {
        // Its centroid 1.15 m up: a marker or a vehicle's lamp.
        assert!(glows_of(&lamp_heads(&[head_at(1.0)])).is_empty());
        // 2.15 m up in the model, sunk a quarter metre: 1.9 m up as drawn.
        let m = lamp_heads(&[head_at(2.0)]);
        assert_eq!(head_glows(&m, &[0], 1.0, 0.0).len(), 1);
        assert!(head_glows(&m, &[0], 1.0, -0.25).is_empty());
        // A model placed 10 m up stands on its own origin plane (a roof)
        // when the head is 1 m or more above it, and hangs in the air when
        // it is lower.
        assert!(head_glows(&lamp_heads(&[head_at(1.5)]), &[0], 1.0, 10.0).is_empty());
        assert_eq!(head_glows(&lamp_heads(&[head_at(0.2)]), &[0], 1.0, 10.0).len(), 1);
    }

    #[test]
    fn glowing_blocks_too_large_or_too_small_get_no_glow() {
        for (lo, hi) in [
            // 20.5 m2 and 4 m long, a lit block.
            ([0.0, 10.0, 0.0], [4.0, 11.25, 1.0]),
            // 13.5 m2 within 1.5 m a side: the area bound alone.
            ([0.0, 10.0, 0.0], [1.5, 11.5, 1.5]),
            // 1 m2 but 2.5 m long, a light strip.
            ([0.0, 10.0, 0.0], [2.5, 10.1, 0.1]),
            // 0.04 m2, a bulb.
            ([0.0, 10.0, 0.0], [0.08, 10.08, 0.08]),
        ] {
            assert!(glows_of(&lamp_heads(&[(lo, hi)])).is_empty(), "{lo:?} {hi:?}");
        }
    }

    #[test]
    fn glowing_boxes_close_together_get_no_glow() {
        // Lettering and panels: two boxes 0.5 m apart, and a box 0.5 m from
        // a large glowing block that is no lamp itself.
        let apart = |gap: f32| lamp_heads(&[head_at(10.0), ([1.5 + gap, 10.0, 2.0], [2.0 + gap, 10.3, 2.2])]);
        assert!(glows_of(&apart(0.5)).is_empty());
        assert_eq!(glows_of(&apart(5.0)).len(), 2);
        let by_a_block = lamp_heads(&[head_at(10.0), ([2.0, 10.0, 2.0], [6.0, 11.25, 3.0])]);
        assert!(glows_of(&by_a_block).is_empty());
    }

    #[test]
    fn head_glows_repeat_in_every_level_of_detail_and_none_by_default() {
        let m = lamp_heads(&[head_at(10.0)]);
        let parts = [
            LodPart {
                model: &m,
                meshes: vec![0],
                near: 0.0,
                far: 40.0,
            },
            LodPart {
                model: &m,
                meshes: vec![0],
                near: 40.0,
                far: 400.0,
            },
        ];
        let s = write_obj8_lods(&parts, &ObjOptions { head_glows: glows_of(&m), ..Default::default() });
        let row = "LIGHT_PARAM spot_params_bb_pm -1.250 10.150 -2.100 1.000 1.000 1.000 500cd 0.0000 0.0000 0.0000 1.0000\n";
        let (near_at, far_at) = (s.find("ATTR_LOD 0 40\n").unwrap(), s.find("ATTR_LOD 40 400\n").unwrap());
        let rows: Vec<usize> = s.match_indices(row).map(|(i, _)| i).collect();
        assert_eq!(rows.len(), 2, "{s}");
        assert!(near_at < rows[0] && rows[0] < far_at && far_at < rows[1], "{s}");
        assert!(!write_obj8_lods(&parts, &ObjOptions::default()).contains("LIGHT"), "the caller asks for them");
    }

    /// A model of one glowing card 1 m wide and 1 m high, standing on the
    /// ground at 3 cm from its origin and facing the way X-Plane draws it
    /// toward `front_deg` about +Y (0 is +Z, 90 is +X), as the loaded model
    /// holds it (the vertices turned from X-Plane's axes as the writer
    /// turns them back), glowing by `factor`.
    fn glow_card(front_deg: f32, factor: [f32; 3]) -> Model {
        let (s, c) = front_deg.to_radians().sin_cos();
        // Written-axes corners of a card facing +Z; two triangles run
        // clockwise seen from the front.
        let (a, b, cc, d) = ([-0.5, -0.5, 0.03], [-0.5, 0.5, 0.03], [0.5, -0.5, 0.03], [0.5, 0.5, 0.03]);
        let to_model = |p: [f32; 3]| [-(p[0] * c + p[2] * s), p[1], p[0] * s - p[2] * c];
        let strength = factor.iter().cloned().fold(0.0, f32::max);
        triangles(
            &[[a, b, cc].map(to_model), [b, d, cc].map(to_model)],
            Material { emissive_strength: strength, emissive_factor: factor, ..Default::default() },
        )
    }

    fn card_kind(m: &Material) -> Option<InsetKind> {
        inset_kind(m.emissive_factor)
    }

    #[test]
    fn a_glowing_card_gets_one_inset_light_at_its_foot_turned_to_its_face() {
        let m = glow_card(0.0, [50.0, 4.0, 3.0]);
        let lights = card_lights(&m, &[0], 1.0, 0.0, card_kind);
        assert_eq!(lights.len(), 1, "{lights:?}");
        assert_eq!(lights[0].kind, InsetKind::Red);
        assert!(lights[0].heading_deg.abs() < 0.01, "{lights:?}");
        // The centroid on the ground, 1 cm in front of the card (z 0.03).
        let want = [0.0, 0.0, 0.04];
        assert!((0..3).all(|k| (lights[0].pos[k] - want[k]).abs() < 1e-4), "{lights:?}");
        // Facing +X: the beam turned a quarter turn about +Y.
        let east = card_lights(&glow_card(90.0, [50.0, 4.0, 3.0]), &[0], 1.0, 0.0, card_kind);
        assert_eq!(east.len(), 1, "{east:?}");
        assert!((east[0].heading_deg - 90.0).abs() < 0.01, "{east:?}");
        let want = [0.04, 0.0, 0.0];
        assert!((0..3).all(|k| (east[0].pos[k] - want[k]).abs() < 1e-4), "{east:?}");
        // The ground is where the model sits: lifted by its height offset the card's lowest
        // vertex (0.5 m under the origin plus 2 m) is the foot.
        let up = card_lights(&m, &[0], 1.0, 2.0, card_kind);
        assert!((up[0].pos[1] - 1.5).abs() < 1e-4, "{up:?}");
    }

    #[test]
    fn the_inset_lights_are_written_in_every_level_inside_a_turned_block() {
        let m = glow_card(0.0, [50.0, 4.0, 3.0]);
        let lights = card_lights(&m, &[0], 1.0, 0.0, card_kind);
        let part = |near, far| LodPart { model: &m, meshes: vec![0], near, far };
        let s = write_obj8_lods(&[part(0.0, 40.0), part(40.0, 400.0)], &ObjOptions { card_lights: lights, ..Default::default() });
        let block = "ANIM_begin\nANIM_trans 0.0000 0.0000 0.0400 0.0000 0.0000 0.0400 0 0 no_ref\n\
                     ANIM_rotate 0 1 0 0.0000 0.0000 0 0 no_ref\n\
                     LIGHT_NAMED inset_edge_r 0.0000 0.0146 0.0000\n\
                     LIGHT_NAMED inset_edge_r_halo 0.0000 0.0000 0.0000\nANIM_end\n";
        let (near_at, far_at) = (s.find("ATTR_LOD 0 40\n").unwrap(), s.find("ATTR_LOD 40 400\n").unwrap());
        let at: Vec<usize> = s.match_indices(block).map(|(i, _)| i).collect();
        assert_eq!(at.len(), 2, "{s}");
        assert!(near_at < at[0] && at[0] < far_at && far_at < at[1], "{s}");
        // After the level's triangles, beside them.
        assert!(s.find("TRIS 0 6").unwrap() < at[0], "{s}");
        let east = card_lights(&glow_card(90.0, [50.0, 4.0, 3.0]), &[0], 1.0, 0.0, card_kind);
        let s = write_obj8(&m, &[0], &ObjOptions { card_lights: east, ..Default::default() });
        assert!(s.contains("ANIM_trans 0.0400 0.0000 0.0000 0.0400 0.0000 0.0000 0 0 no_ref\nANIM_rotate 0 1 0 90.0000 90.0000 0 0 no_ref\n"), "{s}");
        // Nothing asked, nothing written: the object is what it was.
        let plain = write_obj8(&m, &[0], &ObjOptions::default());
        assert_eq!(plain, write_obj8(&m, &[0], &ObjOptions { card_lights: Vec::new(), ..Default::default() }));
        assert!(!plain.contains("LIGHT_NAMED") && !plain.contains("ANIM_"), "{plain}");
    }

    #[test]
    fn amber_and_green_cards_get_their_pair_and_other_colours_none() {
        let named = |factor: [f32; 3]| {
            let m = glow_card(0.0, factor);
            let lights = card_lights(&m, &[0], 1.0, 0.0, card_kind);
            write_obj8(&m, &[0], &ObjOptions { card_lights: lights, ..Default::default() })
                .lines()
                .filter(|l| l.starts_with("LIGHT_NAMED"))
                .map(|l| l.split(' ').nth(1).unwrap().to_string())
                .collect::<Vec<_>>()
        };
        assert_eq!(named([60.0, 40.0, 0.0]), ["inset_edge_y", "inset_edge_y_halo"], "amber");
        assert_eq!(named([60.0, 60.0, 0.0]), ["inset_edge_y", "inset_edge_y_halo"], "yellow");
        assert_eq!(named([0.0, 50.0, 12.0]), ["inset_thresh_g", "inset_thresh_g_halo"], "green");
        assert!(named([50.0, 50.0, 50.0]).is_empty(), "white");
        assert!(named([50.0, 40.0, 30.0]).is_empty(), "warm white");
        assert!(named([0.0, 0.0, 50.0]).is_empty(), "blue");
        // A model with a light node of its own, or a card laid flat, gets none.
        let mut own = glow_card(0.0, [50.0, 4.0, 3.0]);
        own.lights.push(spot_down(2.0, 100.0));
        assert!(card_lights(&own, &[0], 1.0, 0.0, card_kind).is_empty());
        let flat = triangles(
            &[[[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 0.0, 1.0]]],
            Material { emissive_strength: 50.0, emissive_factor: [50.0, 4.0, 3.0], ..Default::default() },
        );
        assert!(card_lights(&flat, &[0], 1.0, 0.0, card_kind).is_empty());
        assert!(card_lights(&glow_card(0.0, [50.0, 4.0, 3.0]), &[], 1.0, 0.0, card_kind).is_empty());
    }

    #[test]
    fn glowing_materials_get_their_own_object() {
        let mut m = model(
            1,
            Material {
                base_color: Some("a.dds".into()),
                ..Default::default()
            },
        );
        m.materials.push(Material {
            base_color: Some("a.dds".into()),
            emissive: Some("a.dds".into()),
            emissive_strength: 150.0,
            ..Default::default()
        });
        let mut second = m.meshes[0].clone();
        second.material = 1;
        m.meshes.push(second);
        let groups = split_by_texture(&m, false, |_| false);
        assert_eq!(groups.len(), 2, "same base texture, different night texture");
        assert!(groups.iter().any(|g| g.0.lit.as_deref() == Some("a.dds") && g.1 == vec![1]));
        assert!(groups.iter().any(|g| g.0.lit.is_none() && g.1 == vec![0]));
    }

    #[test]
    fn levels_of_detail_become_distance_ranges() {
        let mut near = model(2, Material::default());
        near.lights.push(LightPoint {
            pos: [0.0, 10.0, 0.0],
            dir: [0.0, -1.0, 0.0],
            color: [1.0, 1.0, 1.0],
            intensity: 600.0,
            cone_deg: 120.0,
            spill: true,
            flashing: false,
            blink: None,
            turn: None,
            flare: Some(true),
            candela: false,
            part: None,
        });
        let far = model(1, Material::default());
        let s = write_obj8_lods(
            &[
                LodPart {
                    model: &near,
                    meshes: vec![0],
                    near: 0.0,
                    far: 40.0,
                },
                LodPart {
                    model: &far,
                    meshes: vec![0],
                    near: 40.0,
                    far: 400.0,
                },
            ],
            &ObjOptions {
                lights: true,
                ..Default::default()
            },
        );
        assert!(s.contains("POINT_COUNTS 9 0 0 9"), "{s}");
        let near_at = s.find("ATTR_LOD 0 40\n").expect("near range");
        let far_at = s.find("ATTR_LOD 40 400\n").expect("far range");
        let near_tris = s.find("TRIS 0 6\n").expect("near triangles");
        let far_tris = s.find("TRIS 6 3\n").expect("far triangles");
        assert!(near_at < near_tris && near_tris < far_at && far_at < far_tris, "{s}");
        assert_eq!(s.matches("spot_params_bb_pm").count(), 2, "lights repeat per level");
        assert!(!write_obj8(&near, &[0], &ObjOptions::default()).contains("ATTR_LOD"));
    }

    #[test]
    fn writes_the_obj8_structure() {
        let m = model(
            1,
            Material {
                base_color: Some("a.dds".into()),
                ..Default::default()
            },
        );
        let s = write_obj8(
            &m,
            &[0],
            &ObjOptions {
                texture: Some("textures/a.dds".into()),
                scale: 2.0,
                offset_y: 0.0,
                texture_lit: None,
                lights: false,
                texture_normal: None,
                ..Default::default()
            },
        );
        assert!(s.starts_with("I\n800\nOBJ\n\nTEXTURE textures/a.dds\nPOINT_COUNTS 3 0 0 3\n"));
        assert!(s.contains("VT 0.0000 2.0000 0.0000"), "scale is baked in:\n{s}");
        assert!(s.contains(" 0.00000 0.75000\n"), "V is flipped to T");
        assert!(s.contains("ATTR_cull\nATTR_no_blend 0.00\nATTR_poly_os 0\nTRIS 0 3\n"));
    }

    #[test]
    fn indices_come_in_tens_then_singles() {
        let m = model(9, Material::default()); // 27 indices
        let s = write_obj8(&m, &[0], &ObjOptions::default());
        assert_eq!(s.lines().filter(|l| l.starts_with("IDX10 ")).count(), 2);
        assert_eq!(s.lines().filter(|l| l.starts_with("IDX ")).count(), 7);
    }

    #[test]
    fn material_state_maps_to_attributes() {
        let m = model(
            1,
            Material {
                double_sided: true,
                alpha: AlphaMode::Mask,
                alpha_cutoff: 0.3,
                decal: true,
                ..Default::default()
            },
        );
        let s = write_obj8(&m, &[0], &ObjOptions::default());
        assert!(s.contains("ATTR_no_cull\nATTR_no_blend 0.30\nATTR_poly_os 2\n"), "{s}");
    }

    #[test]
    fn meshes_split_by_texture() {
        let mut m = model(1, Material::default());
        m.materials = vec![
            Material {
                base_color: Some("b.dds".into()),
                ..Default::default()
            },
            Material {
                base_color: Some("a.dds".into()),
                ..Default::default()
            },
        ];
        let mut second = m.meshes[0].clone();
        second.material = 1;
        m.meshes.push(second);
        let groups = split_by_texture(&m, false, |_| false);
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].0.base.as_deref(), Some("a.dds"));
        assert_eq!(groups[0].1, vec![1]);
        // With normal maps on, a different normal map splits the same base texture.
        m.materials[1].normal = Some("n.dds".into());
        m.materials[0].base_color = Some("a.dds".into());
        let groups = split_by_texture(&m, true, |_| false);
        assert_eq!(groups.len(), 2);
        assert!(groups.iter().any(|g| g.0.normal.as_deref() == Some("n.dds")));
        assert_eq!(
            split_by_texture(&m, false, |_| false).len(),
            1,
            "without normal maps they share an object"
        );
    }

    #[test]
    fn metal_without_a_normal_map_keeps_its_metal_roughness_texture() {
        // Dubai's DM_UTS_Metal_Plates_03: no base texture, no normal map,
        // only a COMP texture. Its metalness needs a normal map to carry it,
        // under the same rule as normal maps (only with `normals`).
        let m = model(
            1,
            Material {
                metal_rough: Some("comp.dds".into()),
                ..Default::default()
            },
        );
        let groups = split_by_texture(&m, true, |_| false);
        assert_eq!(groups[0].0.normal, None);
        assert_eq!(groups[0].0.metal_rough.as_deref(), Some("comp.dds"), "{groups:?}");
        assert_eq!(split_by_texture(&m, false, |_| false)[0].0.metal_rough, None);
    }

    #[test]
    fn metal_roughness_factors_are_part_of_the_key() {
        // One COMP texture under two metallicFactors needs two normal maps.
        let comp = |metallic_factor: f32, roughness_factor: f32| Material {
            metal_rough: Some("comp.dds".into()),
            metallic_factor,
            roughness_factor,
            ..Default::default()
        };
        let mut m = model(1, comp(1.0, 1.0));
        add_mesh(&mut m, 1, comp(0.5, 0.25));
        add_mesh(&mut m, 1, Material::default());
        let groups = split_by_texture(&m, true, |_| false);
        let scale_of = |mesh: usize| groups.iter().find(|g| g.1 == vec![mesh]).map(|g| g.0.metal_rough_scale);
        assert_eq!(scale_of(0), Some([255, 255]), "{groups:?}");
        assert_eq!(scale_of(1), Some([128, 64]), "{groups:?}");
        assert_eq!(scale_of(2), Some([0, 0]), "no texture, nothing to scale");
    }

    #[test]
    fn opaque_materials_on_see_through_textures_get_their_own_object() {
        // One texture under OPAQUE, BLEND and MASK materials. OPAQUE ignores
        // the texture's alpha, so where it has see-through texels that object
        // gets an opaque copy; BLEND and MASK keep the alpha.
        let mut m = model(
            1,
            Material {
                base_color: Some("a.dds".into()),
                ..Default::default()
            },
        );
        for alpha in [AlphaMode::Blend, AlphaMode::Mask] {
            m.materials.push(Material {
                base_color: Some("a.dds".into()),
                alpha,
                ..Default::default()
            });
            let mut mesh = m.meshes[0].clone();
            mesh.material = m.materials.len() - 1;
            m.meshes.push(mesh);
        }
        let groups = split_by_texture(&m, false, |t| t == "a.dds");
        assert_eq!(groups.len(), 2, "{groups:?}");
        assert!(groups.iter().any(|g| g.0.opaque && g.1 == vec![0]), "{groups:?}");
        assert!(groups.iter().any(|g| !g.0.opaque && g.1 == vec![1, 2]), "{groups:?}");
        let groups = split_by_texture(&m, false, |_| false);
        assert_eq!(groups.len(), 1, "a texture without see-through texels is shared as before");
        assert!(!groups[0].0.opaque);
    }

    #[test]
    fn untextured_materials_are_keyed_by_their_colour() {
        // Orbx's Dubai containers are coloured by baseColorFactor alone. The
        // linear factor becomes 8-bit colour with a 2.2 gamma (0.2275 is 130,
        // as the 9/17 build wrote it); OPAQUE materials ignore its alpha, and
        // white still needs a texture to be drawn.
        let factor = |f: [f32; 4], alpha: AlphaMode| Material {
            base_color_factor: f,
            alpha,
            ..Default::default()
        };
        let mut m = model(1, factor([0.2275, 0.2275, 0.2275, 1.0], AlphaMode::Opaque));
        add_mesh(&mut m, 1, factor([0.154, 0.791, 0.585, 0.3], AlphaMode::Opaque));
        add_mesh(&mut m, 1, factor([0.0875, 0.0925, 0.1, 0.2], AlphaMode::Blend));
        add_mesh(&mut m, 1, Material::default());
        let groups = split_by_texture(&m, false, |_| false);
        let tint_of = |mesh: usize| groups.iter().find(|g| g.1 == vec![mesh]).and_then(|g| g.0.tint);
        assert_eq!(tint_of(0), Some([130, 130, 130, 255]), "{groups:?}");
        assert_eq!(tint_of(1), Some([0x6d, 0xe5, 0xc8, 255]), "Metal_Plates_05.1");
        assert_eq!(tint_of(2), Some([84, 86, 90, 51]), "blended materials keep their alpha");
        assert_eq!(tint_of(3), Some([255; 4]));
        assert!(groups.iter().all(|g| g.0.base.is_none()));
    }

    #[test]
    fn textured_material_colour_factors_do_not_split_texture_groups() {
        // Different glTF RGB factors must not trigger per-material image
        // recolouring or duplicate texture groups. The source atlas remains
        // byte-for-byte unchanged; only untextured materials use colour keys.
        let on_uts = |f: [f32; 4]| Material {
            base_color: Some("uts.dds".into()),
            base_color_factor: f,
            ..Default::default()
        };
        let sandstone = [0.75, 0.55, 0.33, 1.0];
        let mut m = model(1, on_uts(sandstone));
        add_mesh(&mut m, 1, on_uts([0.18, 0.12, 0.1, 1.0]));
        add_mesh(&mut m, 1, on_uts([1.0; 4]));
        add_mesh(&mut m, 1, on_uts(sandstone));
        let groups = split_by_texture(&m, false, |_| false);
        assert_eq!(groups.len(), 1, "textured material colour factors do not split texture groups: {groups:?}");
        assert_eq!(groups[0].1, vec![0, 1, 2, 3]);
        assert_eq!(groups[0].0.tint, None, "textured images retain their source RGB");
    }

    /// A material on `a.dds` glowing by its emissiveFactor alone.
    fn glowing_by_factor(factor: [f32; 3], alpha: AlphaMode) -> Material {
        Material {
            base_color: Some("a.dds".into()),
            emissive_factor: factor,
            emissive_strength: factor.iter().fold(0.0f32, |a, &x| a.max(x)),
            alpha,
            ..Default::default()
        }
    }

    #[test]
    fn materials_glowing_by_their_factor_alone_are_keyed_by_its_colour() {
        // OMAA's "emis org" (100, 55.835, 0) and "blue" (0.026, 0.261,
        // 1.025) have no emissiveTexture. The factor is scaled to at most 1
        // and gamma-encoded like a material's colour; a night texture drawn
        // over a blended or masked surface gets alpha 0, since X-Plane 12
        // adds a night texture's alpha to the day texture's.
        let mut m = model(1, glowing_by_factor([100.0, 55.835, 0.0], AlphaMode::Opaque));
        add_mesh(&mut m, 1, glowing_by_factor([0.026, 0.261, 1.025], AlphaMode::Opaque));
        add_mesh(&mut m, 1, glowing_by_factor([100.0, 55.835, 0.0], AlphaMode::Opaque));
        add_mesh(&mut m, 1, glowing_by_factor([100.0, 55.835, 0.0], AlphaMode::Blend));
        add_mesh(&mut m, 1, Material { base_color: Some("a.dds".into()), ..Default::default() });
        let mut own = glowing_by_factor([1.0; 3], AlphaMode::Opaque);
        own.emissive = Some("a_lit.dds".into());
        add_mesh(&mut m, 1, own);
        let groups = split_by_texture(&m, false, |_| false);
        let key_of = |meshes: Vec<usize>| groups.iter().find(|g| g.1 == meshes).map(|g| g.0.clone());
        let enc = |c: f32| (c.powf(1.0 / 2.2) * 255.0).round() as u8;
        let orange = key_of(vec![0, 2]).unwrap_or_else(|| panic!("{groups:?}"));
        assert_eq!(orange.lit_colour, Some([255, enc(0.55835), 0, 255]));
        assert_eq!((orange.base.as_deref(), orange.lit.as_deref()), (Some("a.dds"), None));
        let blue = key_of(vec![1]).unwrap();
        assert_eq!(blue.lit_colour, Some([enc(0.026 / 1.025), enc(0.261 / 1.025), 255, 255]));
        assert_eq!(key_of(vec![3]).unwrap().lit_colour, Some([255, enc(0.55835), 0, 0]), "blended");
        assert_eq!(key_of(vec![4]).unwrap().lit_colour, None, "no glow");
        let own = key_of(vec![5]).unwrap();
        assert_eq!((own.lit.as_deref(), own.lit_colour), (Some("a_lit.dds"), None), "its own texture");
        assert_eq!(groups.len(), 5, "{groups:?}");
    }

    #[test]
    fn the_emissive_factor_of_a_textured_glow_is_part_of_its_texture_key() {
        // Damascus sets factors of 0.035 to 0.35 on whole-facade night
        // textures, Beirut 1.0: materials on one night texture with
        // different factors need a copy each; a factor of 1, or above (an
        // emission scale), is the texture itself.
        let lit_with = |factor: [f32; 3]| Material {
            emissive: Some("a_lit.dds".into()),
            emissive_factor: factor,
            emissive_strength: factor.iter().fold(0.0f32, |a, &x| a.max(x)),
            base_color: Some("a.dds".into()),
            ..Default::default()
        };
        let mut m = model(1, lit_with([1.0; 3]));
        add_mesh(&mut m, 1, lit_with([0.1; 3]));
        add_mesh(&mut m, 1, lit_with([0.1; 3]));
        add_mesh(&mut m, 1, lit_with([0.5, 0.25, 1.0]));
        add_mesh(&mut m, 1, lit_with([10.0; 3]));
        let groups = split_by_texture(&m, false, |_| false);
        let factor_of = |mesh: usize| groups.iter().find(|g| g.1.contains(&mesh)).unwrap().0.lit_factor;
        assert_eq!(factor_of(0), None, "1.0");
        assert_eq!(factor_of(4), None, "above 1");
        assert_eq!(factor_of(1), Some([90, 90, 90]), "0.1 in the 2.2 gamma");
        assert_eq!(factor_of(2), factor_of(1));
        assert_eq!(factor_of(3), Some([186, 136, 255]), "per channel");
        assert_eq!(groups.len(), 3, "{groups:?}");
        assert!(groups.iter().any(|g| g.1 == vec![0, 4]));
        // No emissive texture: no factor on the key (the colour is the glow).
        let plain = Material { emissive: None, ..lit_with([0.1; 3]) };
        let groups = split_by_texture(&model(1, plain), false, |_| false);
        assert_eq!(groups[0].0.lit_factor, None);
    }

    #[test]
    fn textured_materials_below_1_without_the_switch_do_not_glow_all_over() {
        // Dubai's airport bus: a base texture, emissiveFactor 0.392 and no
        // day-night switch. MSFS draws a factor near 1 dim; X-Plane would
        // light the whole bus grey.
        let bus = glowing_by_factor([0.392; 3], AlphaMode::Opaque);
        assert_eq!(emissive_colour(&bus), None, "textured, 0.39, no switch");
        let switched = Material { day_night_switch: true, ..bus.clone() };
        assert!(emissive_colour(&switched).is_some(), "textured, 0.39, with the switch");
        let untextured = Material { base_color: None, ..bus.clone() };
        assert!(emissive_colour(&untextured).is_some(), "untextured, 0.39");
        let at_1 = glowing_by_factor([1.0, 0.5, 0.0], AlphaMode::Opaque);
        assert!(emissive_colour(&at_1).is_some(), "textured, 1.0, no switch");
    }

    #[test]
    fn a_weak_textured_glow_over_the_whole_model_is_no_lamp() {
        // Dubai's small pushback tug: one textured, unswitched material at
        // 1.176 (300/255) over the whole model. Orbx's red point light, at 6,
        // is a lamp and keeps its glow.
        let lit = |m: &Model| split_by_texture(m, false, |_| false).iter().map(|g| g.0.lit_colour).collect::<Vec<_>>();
        let tug = model(4, glowing_by_factor([1.2; 3], AlphaMode::Opaque));
        assert_eq!(lit(&tug), vec![None], "textured, 1.2, the whole model");
        let lamp = model(4, glowing_by_factor([6.0, 0.0, 0.0], AlphaMode::Opaque));
        assert!(lit(&lamp)[0].is_some(), "textured, 6, the whole model");
        let mut half = model(4, glowing_by_factor([1.2; 3], AlphaMode::Opaque));
        add_mesh(&mut half, 4, Material { base_color: Some("b.dds".into()), ..Default::default() });
        assert_eq!(lit(&half).iter().filter(|c| c.is_some()).count(), 1, "textured, 1.2, half the model");
        let untextured = model(4, Material { base_color: None, ..glowing_by_factor([1.2; 3], AlphaMode::Opaque) });
        assert!(lit(&untextured)[0].is_some(), "untextured, 1.2, the whole model");
        let switched = model(4, Material { day_night_switch: true, ..glowing_by_factor([1.2; 3], AlphaMode::Opaque) });
        assert!(lit(&switched)[0].is_some(), "textured, 1.2, with the switch");
    }

    /// Blended glass named `name`, untextured.
    fn glass_named(name: &str) -> Material {
        Material {
            name: name.into(),
            glass: true,
            alpha: AlphaMode::Blend,
            base_color_factor: [0.1, 0.12, 0.13, 0.02],
            ..Default::default()
        }
    }

    #[test]
    fn building_glass_without_a_glow_of_its_own_glows_as_lit_rooms() {
        let glows = |m: Material, building: bool| {
            let groups = split_by_texture_glowing(&model(1, m), false, building, 100, |_| false, false, false);
            groups[0].0.glass_glow
        };
        assert!(glows(glass_named("outer glass"), true));
        assert!(!glows(glass_named("outer glass"), false), "not on small models");
        assert!(!glows(Material::default(), true), "not glass");
        let masked = Material { alpha: AlphaMode::Mask, ..glass_named("glass") };
        assert!(!glows(masked, true), "not blended");
        let own = Material { emissive: Some("g_lit.dds".into()), emissive_strength: 1.0, ..glass_named("glass") };
        assert!(!glows(own, true), "has a night texture");
        let red = Material { emissive_factor: [1.0, 0.0, 0.002], emissive_strength: 1.0, ..glass_named("Glass") };
        assert!(!glows(red, true), "glows by its factor");
        let not_buildings = [
            "Jetway", "jetway glass", "water", "Car_Glass", "CarGlass", "bus window", "TRUCK glass",
            "vehicle glass", "tug", "GSE_glass", "aircraft window", "airplane glass",
        ];
        for name in not_buildings {
            assert!(!glows(glass_named(name), true), "{name}");
        }
        // Short words count only as words of their own; "Plane.042" is how
        // Blender names a plane mesh, not an aircraft. Terminal glass is often
        // named for a windshield (OMAA's Terminal 3, Terminal1 and tower,
        // UDYZ's "windshield no doble"); vehicles are too small to glow.
        for name in [
            "cargo terminal glass",
            "business lounge glass",
            "Plane.042",
            "tower glass.001",
            "wind shield ",
            "windshield no doble",
            "Wind Shield",
        ] {
            assert!(glows(glass_named(name), true), "{name}");
        }
        let on_jetway_texture = Material {
            base_color: Some("INI_OMAA_JETWAY_GLASS_ALBD.PNG.DDS".into()),
            ..glass_named("Material #213")
        };
        assert!(!glows(on_jetway_texture, true), "the texture names a jetway");
        assert!(!split_by_texture(&model(1, glass_named("glass")), false, |_| false)[0].0.glass_glow, "off by default");
    }

    #[test]
    fn glowing_glass_gets_its_own_object() {
        // Glass (glowing only at 100%) and a blended panel of the same colour
        // and alpha share a solid texture by day but not a night texture.
        let wall = Material { base_color_factor: [0.1, 0.12, 0.13, 1.0], alpha: AlphaMode::Blend, ..Default::default() };
        let mut m = model(1, wall);
        add_mesh(&mut m, 1, glass_named("glass"));
        let groups = split_by_texture_glowing(&m, false, true, 100, |_| false, false, false);
        assert_eq!(groups.len(), 2, "{groups:?}");
        assert_eq!(groups[0].0.tint, groups[1].0.tint);
    }

    /// Each VT line's position and texture coordinates.
    fn vts(s: &str) -> Vec<([f32; 3], [f32; 2])> {
        s.lines()
            .filter_map(|l| l.strip_prefix("VT "))
            .map(|l| {
                let v: Vec<f32> = l.split(' ').map(|x| x.parse().unwrap()).collect();
                ([v[0], v[1], v[2]], [v[6], v[7]])
            })
            .collect()
    }

    #[test]
    fn glowing_glass_is_mapped_in_rooms_of_three_by_four_metres() {
        // Two panes: one facing +Z (model space), one facing +X. The room
        // texture repeats every GLASS_LIT_CELLS rooms of 3 m by 4 m, along
        // the pane's horizontal and up from the ground.
        let mut m = model(1, glass_named("glass"));
        let pane = |normal: [f32; 3], pos: [[f32; 3]; 3]| Mesh {
            name: "pane".into(),
            material: 0,
            vertices: pos.iter().map(|&pos| Vertex { pos, normal, uv: [0.0, 0.0] }).collect(),
            indices: vec![0, 1, 2],
            part: None,
        };
        m.meshes = vec![
            pane([0.0, 0.0, 1.0], [[0.0, 0.0, 5.0], [6.0, 0.0, 5.0], [6.0, 8.0, 5.0]]),
            pane([1.0, 0.0, 0.0], [[5.0, 0.0, 0.0], [5.0, 0.0, 3.0], [5.0, 4.0, 3.0]]),
        ];
        let s = write_obj8(
            &m,
            &[0, 1],
            &ObjOptions {
                texture: Some("textures/solid_595e61ff.png".into()),
                texture_lit: Some("textures/msfs2xp_glass_lit.png".into()),
                glass_uv: true,
                luminance: Some(120),
                scale: 1.0,
                offset_y: 2.0,
                ..Default::default()
            },
        );
        assert!(s.contains("
TEXTURE_LIT textures/msfs2xp_glass_lit.png
GLOBAL_luminance 120
"), "{s}");
        let (width, height) = (3.0 * GLASS_LIT_CELLS as f32, 4.0 * GLASS_LIT_CELLS as f32);
        let vt = vts(&s);
        assert_eq!(vt.len(), 6);
        for (i, (pos, uv)) in vt.iter().enumerate() {
            // Object space: the first pane runs along X, the second along Z.
            let along = if i < 3 { pos[0] } else { pos[2] };
            assert!((uv[0] - along / width).abs() < 1e-4, "{i}: {pos:?} {uv:?}");
            assert!((uv[1] - pos[1] / height).abs() < 1e-4, "{i}: {pos:?} {uv:?}");
        }
        assert!(vt.iter().any(|v| v.1 != [0.0, 0.0]) && (vt[2].1[1] - 10.0 / height).abs() < 1e-4, "{vt:?}");
    }

    #[test]
    fn other_objects_keep_their_uvs_and_luminance() {
        let s = write_obj8(&model(1, glass_named("glass")), &[0], &ObjOptions { scale: 1.0, ..Default::default() });
        assert!(vts(&s).iter().all(|v| v.1 == [0.0, 0.75]), "{s}");
        assert!(!s.contains("GLOBAL_luminance"), "{s}");
    }

    /// Add a mesh of `n_tris` triangles drawn with a new material.
    fn add_mesh(m: &mut Model, n_tris: usize, material: Material) {
        let mut mesh = model(n_tris, Material::default()).meshes.remove(0);
        mesh.material = m.materials.len();
        m.materials.push(material);
        m.meshes.push(mesh);
    }

    fn alpha(alpha: AlphaMode) -> Material {
        Material {
            alpha,
            ..Default::default()
        }
    }

    /// Each TRIS command with the blend state it is drawn with, in file order.
    fn tris_with_blend(s: &str) -> Vec<(String, String)> {
        let mut blend = String::new();
        let mut out = Vec::new();
        for l in s.lines() {
            if l.starts_with("ATTR_blend") || l.starts_with("ATTR_no_blend") {
                blend = l.to_string();
            } else if l.starts_with("ATTR_LOD") {
                blend.clear();
            } else if l.starts_with("TRIS ") {
                out.push((l.to_string(), blend.clone()));
            }
        }
        out
    }

    #[test]
    fn blended_objects_get_a_layer_group_in_the_header() {
        // A blended pane (not glass) with levels of detail. The layer group is
        // a global property: it goes with the attributes before the data,
        // once, so the first ATTR_LOD stays the first command.
        let glass = model(1, alpha(AlphaMode::Blend));
        let s = write_obj8_lods(
            &[
                LodPart {
                    model: &glass,
                    meshes: vec![0],
                    near: 0.0,
                    far: 40.0,
                },
                LodPart {
                    model: &glass,
                    meshes: vec![0],
                    near: 40.0,
                    far: 400.0,
                },
            ],
            &ObjOptions {
                texture: Some("t/glass.dds".into()),
                ..Default::default()
            },
        );
        assert!(
            s.starts_with("I\n800\nOBJ\n\nTEXTURE t/glass.dds\nATTR_layer_group objects 1\nPOINT_COUNTS"),
            "{s}"
        );
        assert_eq!(s.matches("ATTR_layer_group").count(), 1, "{s}");
        let commands = s.lines().skip_while(|l| !l.starts_with("IDX")).find(|l| l.starts_with("ATTR_"));
        assert_eq!(commands, Some("ATTR_LOD 0 40"), "{s}");
    }

    #[test]
    fn draped_objects_put_every_triangle_in_a_draped_span_at_their_layer() {
        let mut model = two_quads_model(); // two meshes of one quad each, on materials 0 and 1
        model.materials[0].alpha = AlphaMode::Mask;
        model.materials[0].alpha_cutoff = 0.4;
        model.materials[0].double_sided = true;
        model.materials[1].alpha = AlphaMode::Blend;
        let draped = |group, offset| ObjOptions {
            scale: 1.0,
            lights: true,
            draped: Some(DrapedLayer { group, offset }),
            ..Default::default()
        };
        let masked = write_obj8(&model, &[0], &draped("runways", 2));
        assert!(masked.contains("\nATTR_layer_group_draped runways 2\n"), "{masked}");
        // A masked ground decal is drawn blended: neither line.
        assert!(!masked.contains("GLOBAL_no_blend") && !masked.contains("NO_BLEND"), "{masked}");
        assert!(masked.contains("\nATTR_draped\nTRIS 0 6\nATTR_no_draped\n"), "{masked}");
        for banned in ["ATTR_cull", "ATTR_no_cull", "ATTR_no_blend", "ATTR_blend", "ATTR_poly_os", "ATTR_LOD", "LIGHT_", "SPECULAR"] {
            assert!(!masked.contains(banned), "{banned} in {masked}");
        }
        assert!(!masked.contains("\nATTR_layer_group "), "no plain layer group: {masked}");
        assert_eq!(masked.matches("\nVT ").count(), 4, "no turned-over copy of a double-sided mesh");
        let blended = write_obj8(&model, &[1], &draped("markings", -3));
        assert!(blended.contains("\nATTR_layer_group_draped markings -3\n"), "{blended}");
        assert!(!blended.contains("GLOBAL_no_blend") && !blended.contains("NO_BLEND"), "{blended}");
        assert!(!blended.contains("LIGHT_") && !blended.contains("\nATTR_layer_group "), "{blended}");
        // An opaque material has the cutoff 0.00 on both lines.
        let mut solid = two_quads_model();
        solid.materials[0].alpha = AlphaMode::Opaque;
        let opaque = write_obj8(&solid, &[0], &draped("runways", 3));
        assert!(opaque.contains("\nGLOBAL_no_blend 0.00\nNO_BLEND 0.00\n"), "{opaque}");
        assert!(opaque.contains("\nATTR_layer_group_draped runways 3\n"), "{opaque}");
    }

    #[test]
    fn a_draped_part_with_a_finite_far_has_no_lod_line() {
        let model = two_quads_model();
        let part = |near, far| LodPart { model: &model, meshes: vec![0], near, far };
        let opts = ObjOptions { scale: 1.0, draped: Some(DrapedLayer { group: "runways", offset: 2 }), ..Default::default() };
        let s = write_obj8_lods(&[part(0.0, 300.0)], &opts);
        assert!(!s.contains("ATTR_LOD"), "{s}");
        assert!(s.contains("\nATTR_draped\nTRIS 0 6\nATTR_no_draped\n"), "{s}");
        // Not draped, the same parts keep their range.
        let plain = write_obj8_lods(&[part(0.0, 300.0)], &ObjOptions { scale: 1.0, ..Default::default() });
        assert!(plain.contains("ATTR_LOD 0 300"), "{plain}");
    }

    #[test]
    fn a_draped_object_ignores_night_normal_and_glass_remap_options() {
        let model = two_quads_model();
        let opts = |draped| ObjOptions {
            scale: 1.0,
            texture: Some("t/base.dds".into()),
            texture_lit: Some("t/lit.dds".into()),
            texture_normal: Some("t/normal.dds".into()),
            luminance: Some(120),
            glass_uv: true,
            draped,
            ..Default::default()
        };
        let s = write_obj8(&model, &[0], &opts(Some(DrapedLayer { group: "runways", offset: 2 })));
        assert!(s.contains("\nTEXTURE t/base.dds\n"), "{s}");
        for banned in ["TEXTURE_LIT", "GLOBAL_luminance", "TEXTURE_NORMAL", "NORMAL_METALNESS", "SPECULAR"] {
            assert!(!s.contains(banned), "{banned} in {s}");
        }
        // The VT rows keep the model's own texture coordinates (t flipped): the
        // quad's [0.125, 0.25] .. [0.375, 0.5].
        let (rows, _) = drawn(&s);
        let uvs: Vec<[f32; 2]> = rows.iter().map(|r| r.2).collect();
        assert_eq!(uvs, vec![[0.125, 0.75], [0.375, 0.75], [0.375, 0.5], [0.125, 0.5]], "{s}");
        // The same options without draped write all of them.
        let plain = write_obj8(&model, &[0], &opts(None));
        for wanted in ["TEXTURE_LIT t/lit.dds", "GLOBAL_luminance 120", "TEXTURE_NORMAL t/normal.dds", "NORMAL_METALNESS"] {
            assert!(plain.contains(wanted), "{wanted} in {plain}");
        }
    }

    #[test]
    fn a_draped_object_writes_no_lights_head_glows_or_animation() {
        let mut model = two_quads_model();
        model.meshes[0].part = Some(0);
        model.parts = vec![spinner()];
        model.lights.push(LightPoint {
            pos: [1.0, 10.0, 2.0],
            dir: [0.0, -1.0, 1.0],
            color: [1.0, 1.0, 1.0],
            intensity: 7500.0,
            cone_deg: 120.0,
            spill: true,
            flashing: false,
            blink: None,
            turn: None,
            flare: Some(true),
            candela: false,
            part: None,
        });
        let glow = HeadGlow { pos: [1.0, 5.0, 2.0], colour: [1.0, 1.0, 1.0] };
        let opts = |draped| ObjOptions {
            scale: 1.0,
            lights: true,
            head_glows: vec![glow],
            draped,
            ..Default::default()
        };
        // The control: not draped, all three are written.
        let plain = write_obj8(&model, &[0, 1], &opts(None));
        for wanted in ["LIGHT_", "spot_params_bb_pm", "ANIM_begin"] {
            assert!(plain.contains(wanted), "{wanted} in {plain}");
        }
        let s = write_obj8(&model, &[0, 1], &opts(Some(DrapedLayer { group: "runways", offset: 2 })));
        for banned in ["LIGHT_", "spot_params_bb_pm", "ANIM_"] {
            assert!(!s.contains(banned), "{banned} in {s}");
        }
        // The moving part's triangles are drawn in the same run, bare.
        assert!(s.contains("
ATTR_draped
") && s.contains("
TRIS 0 6
") && s.contains("
TRIS 6 6
"), "{s}");
        assert!(s.ends_with("ATTR_no_draped
"), "{s}");
    }

    #[test]
    fn a_draped_object_writes_only_its_first_level() {
        let model = two_quads_model();
        let part = |near, far| LodPart { model: &model, meshes: vec![0], near, far };
        let opts = ObjOptions { scale: 1.0, draped: Some(DrapedLayer { group: "runways", offset: 2 }), ..Default::default() };
        let s = write_obj8_lods(&[part(0.0, 300.0), part(300.0, 3000.0)], &opts);
        assert_eq!(s.matches("ATTR_draped
").count(), 1, "{s}");
        assert_eq!(s.matches("ATTR_no_draped
").count(), 1, "{s}");
        assert_eq!(s.matches("
VT ").count(), 4, "{s}");
    }

    #[test]
    fn a_non_draped_mask_material_keeps_its_cutoff() {
        let mut model = two_quads_model();
        model.materials[0].alpha = AlphaMode::Mask;
        model.materials[0].alpha_cutoff = 0.5;
        let s = write_obj8(&model, &[0], &ObjOptions { scale: 1.0, ..Default::default() });
        assert!(s.contains("\nATTR_no_blend 0.50\n"), "{s}");
    }

    #[test]
    fn a_mask_mesh_is_drawn_blended_for_a_drape_and_an_opaque_one_is_not() {
        let mut model = two_quads_model();
        model.materials[0].alpha = AlphaMode::Opaque;
        model.materials[1].alpha = AlphaMode::Mask;
        assert!(!mesh_drawn_blended(&model, 0, false));
        assert!(mesh_drawn_blended(&model, 1, false));
    }

    #[test]
    fn a_mesh_is_drawn_blended_by_its_material() {
        let mut model = two_quads_model();
        model.materials[1].alpha = AlphaMode::Blend;
        model.materials[0].alpha = AlphaMode::Opaque;
        assert!(!mesh_drawn_blended(&model, 0, false));
        assert!(mesh_drawn_blended(&model, 1, false));
        assert!(!mesh_drawn_blended(&model, 7, false), "no such mesh");
    }

    #[test]
    fn a_parallax_window_is_drawn_opaque_with_or_without_its_rooms() {
        let window = Material {
            base_color: Some("GLASS.PNG".into()),
            alpha: AlphaMode::Mask,
            parallax_window: true,
            ..Default::default()
        };
        assert_eq!(drawn_alpha(&window, false), AlphaMode::Opaque);
        let blended = Material { alpha: AlphaMode::Blend, ..window.clone() };
        assert_eq!(drawn_alpha(&blended, false), AlphaMode::Opaque);
        let plain = Material { parallax_window: false, ..window };
        assert_eq!(drawn_alpha(&plain, false), AlphaMode::Mask);
    }

    #[test]
    fn mixed_objects_draw_opaque_spans_before_blended_ones() {
        // Glass, wall, glass, cut-out fence: the wall and fence must be in the
        // depth buffer before the glass is blended over them.
        let mut m = model(1, alpha(AlphaMode::Blend));
        add_mesh(&mut m, 2, alpha(AlphaMode::Opaque));
        add_mesh(&mut m, 3, alpha(AlphaMode::Blend));
        add_mesh(&mut m, 4, alpha(AlphaMode::Mask));
        let s = write_obj8(&m, &[0, 1, 2, 3], &ObjOptions::default());
        assert!(s.contains("\nATTR_layer_group objects 1\nPOINT_COUNTS"), "{s}");
        let blend = "ATTR_blend";
        let mask = "ATTR_no_blend 0.50";
        let opaque = "ATTR_no_blend 0.00";
        // Same spans with the same state, opaque first, mesh order kept within each.
        let want: Vec<(String, String)> = [
            ("TRIS 3 6", opaque),
            ("TRIS 18 12", mask),
            ("TRIS 0 3", blend),
            ("TRIS 9 9", blend),
        ]
        .iter()
        .map(|(t, b)| (t.to_string(), b.to_string()))
        .collect();
        assert_eq!(tris_with_blend(&s), want, "{s}");
        // The index table is untouched: spans still sit in mesh order.
        assert!(s.contains("IDX10 0 1 2 3 4 5 6 7 8 9\n"), "{s}");
    }

    #[test]
    fn glass_opacity_maps_to_alpha() {
        assert_eq!(DEFAULT_GLASS_OPACITY, 50);
        assert_eq!(glass_alpha(50), 128);
        assert_eq!(glass_alpha(95), 242, "95% of 255, as glass was drawn before");
        assert_eq!(glass_alpha(100), 255);
        assert_eq!(glass_alpha(10), 26);
        assert_eq!(glass_alpha(1), 3);
    }

    #[test]
    fn blended_glass_is_drawn_at_its_glass_opacity() {
        // MSFS glass under BLEND (a factor alpha of 0.02, as OMAA's glass has)
        // goes out blended at the glass alpha (50% by default), after the
        // opaque spans and in the layer group `blended`; glass under MASK
        // keeps its cutoff and alpha, and other blended materials are blended
        // at their own alpha.
        let glass = |alpha| Material {
            base_color: Some("pane.dds".into()),
            glass: true,
            base_color_factor: [0.1, 0.12, 0.13, 0.02],
            alpha,
            ..Default::default()
        };
        let mut m = model(1, glass(AlphaMode::Blend));
        add_mesh(&mut m, 1, glass(AlphaMode::Mask));
        add_mesh(&mut m, 1, Material { base_color: Some("pane.dds".into()), base_color_factor: [1.0, 1.0, 1.0, 0.5], ..alpha(AlphaMode::Blend) });
        assert_eq!(material_colour(&m.materials[0], 50), [90, 97, 101, 128]);
        assert_eq!(material_colour(&m.materials[0], 95), [90, 97, 101, 242]);
        assert_eq!(material_colour(&m.materials[0], 100), [90, 97, 101, 255]);
        assert_eq!(material_colour(&m.materials[1], 100)[3], 5, "masked glass keeps its alpha");
        let groups = split_by_texture(&m, false, |_| true);
        let tint_of = |mesh: usize| groups.iter().find(|g| g.1 == vec![mesh]).and_then(|g| g.0.tint);
        assert_eq!(tint_of(0), None, "textured glass RGB is not tinted");
        assert_eq!(tint_of(1), None, "textured masked glass RGB is not tinted");
        assert_eq!(tint_of(2), None, "textured blended RGB is not tinted");
        let glass_only = write_obj8(&m, &[0], &ObjOptions::default());
        assert!(glass_only.contains("\nATTR_layer_group blended\nPOINT_COUNTS"), "{glass_only}");
        assert!(glass_only.contains("\nATTR_blend\n") && !glass_only.contains("ATTR_no_blend"), "{glass_only}");
        let s = write_obj8(&m, &[0, 1, 2], &ObjOptions::default());
        let want: Vec<(String, String)> = [
            ("TRIS 3 3", "ATTR_no_blend 0.50"),
            ("TRIS 0 3", "ATTR_blend"),
            ("TRIS 6 3", "ATTR_blend"),
        ]
        .iter()
        .map(|(t, b)| (t.to_string(), b.to_string()))
        .collect();
        assert_eq!(tris_with_blend(&s), want, "{s}");
        // Textured glass gets a glass copy of its texture whether or not it
        // has see-through texels, never an opaque one; the glass copy changes
        // alpha only and preserves the source RGB.
        for see_through in [true, false] {
            let mut t = model(1, Material { base_color: Some("pane.dds".into()), ..glass(AlphaMode::Blend) });
            t.materials[0].base_color_factor = [1.0, 1.0, 1.0, 0.02];
            add_mesh(&mut t, 1, Material { base_color: Some("pane.dds".into()), ..glass(AlphaMode::Mask) });
            let groups = split_by_texture(&t, false, |_| see_through);
            let key_of = |mesh: usize| groups.iter().find(|g| g.1 == vec![mesh]).map(|g| g.0.clone()).unwrap();
            let blended = key_of(0);
            assert!(blended.glass && !blended.opaque && blended.tint.is_none(), "{groups:?}");
            let masked = key_of(1);
            assert!(!masked.glass && !masked.opaque, "{groups:?}");
        }
    }

    #[test]
    fn smooth_metal_needs_all_four_conditions() {
        // The Freezone's "Windows": no texture, OPAQUE, metallic 0.6,
        // roughness 0.2. Each condition alone is not enough.
        let windows = Material { metallic_factor: 0.6, roughness_factor: 0.2, ..Default::default() };
        assert!(smooth_metal(&windows));
        assert!(smooth_metal(&Material { alpha: AlphaMode::Mask, ..windows.clone() }), "MASK counts");
        assert!(!smooth_metal(&Material { base_color: Some("a.dds".into()), ..windows.clone() }), "textured");
        assert!(!smooth_metal(&Material { alpha: AlphaMode::Blend, ..windows.clone() }), "blended");
        assert!(!smooth_metal(&Material { metallic_factor: 0.4, ..windows.clone() }), "not metal enough");
        assert!(!smooth_metal(&Material { roughness_factor: 0.6, ..windows.clone() }), "too rough");
        assert!(!smooth_metal(&Material::default()), "glTF defaults: metallic 1, roughness 1");
    }

    #[test]
    fn darkening_keeps_hue_and_alpha() {
        // 35% in 8-bit: white is 595959 (89), inside Laminar's building glass
        // range (26 to 123); OMAA's "glass mercury" bad4ff is 414a59.
        assert_eq!(darkened([255, 255, 255, 255]), [89, 89, 89, 255]);
        assert_eq!(darkened([0xba, 0xd4, 0xff, 200]), [0x41, 0x4a, 0x59, 200]);
        assert_eq!(darkened([0, 0, 0, 255]), [0, 0, 0, 255]);
    }

    #[test]
    fn smooth_metal_on_a_buildings_upright_faces_is_written_dark() {
        // A wall and a roof of white smooth metal, and a wall of white
        // textured metal, on a building: only the untextured wall darkens;
        // off a building nothing does.
        let windows = Material { metallic_factor: 0.6, roughness_factor: 0.2, ..Default::default() };
        let mesh = |material: usize, corners: [[f32; 3]; 4]| Mesh {
            name: "m".into(),
            material,
            vertices: corners.iter().map(|&pos| Vertex { pos, normal: [0.0, 1.0, 0.0], uv: [0.0, 0.0] }).collect(),
            indices: vec![0, 1, 2, 0, 2, 3],
            part: None,
        };
        let wall = [[0.0, 0.0, 0.0], [10.0, 0.0, 0.0], [10.0, 10.0, 0.0], [0.0, 10.0, 0.0]];
        let roof = [[0.0, 10.0, 0.0], [10.0, 10.0, 0.0], [10.0, 10.0, 10.0], [0.0, 10.0, 10.0]];
        let m = Model {
            meshes: vec![mesh(0, wall), mesh(1, roof), mesh(2, wall)],
            materials: vec![windows.clone(), windows.clone(), Material { base_color: Some("a.dds".into()), ..windows }],
            warnings: vec![],
            lights: vec![],
            parts: vec![],
        };
        let tints = |building: bool| {
            let groups = split_by_texture_glowing(&m, false, false, 100, |_| false, false, building);
            (0..3).map(|mesh| groups.iter().find(|g| g.1.contains(&mesh)).and_then(|g| g.0.tint)).collect::<Vec<_>>()
        };
        assert_eq!(tints(true), vec![Some([89, 89, 89, 255]), Some([255, 255, 255, 255]), None]);
        assert_eq!(tints(false), vec![Some([255; 4]), Some([255; 4]), None]);
        assert_eq!(split_by_texture(&m, false, |_| false)[0].0.tint, Some([255; 4]), "no building flag, no darkening");
    }

    #[test]
    fn glass_at_full_opacity_is_drawn_opaque() {
        // At 100% blended glass is solid: alpha 255, drawn with the opaque
        // spans, so an object of glass alone needs no blending and no later
        // layer group. Masked glass and other blended materials are as ever.
        let glass = |alpha| Material {
            base_color: Some("pane.dds".into()),
            glass: true,
            base_color_factor: [0.1, 0.12, 0.13, 0.02],
            alpha,
            ..Default::default()
        };
        let mut m = model(1, glass(AlphaMode::Blend));
        add_mesh(&mut m, 1, glass(AlphaMode::Mask));
        add_mesh(&mut m, 1, Material { base_color: Some("pane.dds".into()), base_color_factor: [1.0, 1.0, 1.0, 0.5], ..alpha(AlphaMode::Blend) });
        add_mesh(&mut m, 1, alpha(AlphaMode::Opaque));
        let groups = split_by_texture_glowing(&m, false, false, 100, |_| true, false, false);
        let tint_of = |mesh: usize| groups.iter().find(|g| g.1 == vec![mesh]).and_then(|g| g.0.tint);
        assert_eq!(tint_of(0), None, "textured glass has no RGB tint");
        assert_eq!(tint_of(1), None, "textured masked glass has no RGB tint");
        let full = ObjOptions { opaque_glass: true, ..Default::default() };
        let glass_only = write_obj8(&m, &[0], &full);
        assert!(!glass_only.contains("ATTR_layer_group"), "{glass_only}");
        assert!(!glass_only.contains("ATTR_blend"), "{glass_only}");
        assert_eq!(tris_with_blend(&glass_only), vec![("TRIS 0 3".to_string(), "ATTR_no_blend 0.00".to_string())]);
        // Below 100% the same glass is blended in the layer group `blended`.
        let half = write_obj8(&m, &[0], &ObjOptions::default());
        assert!(half.contains("\nATTR_layer_group blended\nPOINT_COUNTS") && half.contains("\nATTR_blend\n"), "{half}");
        // Glass, masked glass, a blended panel and a wall: the glass joins
        // the opaque spans, in mesh order, ahead of the masked and blended ones.
        let s = write_obj8(&m, &[0, 1, 2, 3], &full);
        let want: Vec<(String, String)> = [
            ("TRIS 0 3", "ATTR_no_blend 0.00"),
            ("TRIS 3 3", "ATTR_no_blend 0.50"),
            ("TRIS 9 3", "ATTR_no_blend 0.00"),
            ("TRIS 6 3", "ATTR_blend"),
        ]
        .iter()
        .map(|(t, b)| (t.to_string(), b.to_string()))
        .collect();
        assert_eq!(tris_with_blend(&s), want, "{s}");
        assert!(s.contains("\nATTR_layer_group objects 1\n"), "the blended panel still needs it: {s}");
    }

    #[test]
    fn see_through_glass_objects_go_into_the_blended_layer_group() {
        // X-Plane lights the scenery seen through translucent scenery glass
        // with the light on the glass; Laminar writes its tower cab glass in
        // the layer group `blended`, the last one drawn. Only an object that
        // is all blended glass goes there: Laminar's `blended` objects are
        // glass only, and an object with opaque or masked parts in that group
        // draws them unlit (ESSA's custom jetways, one object of truss and
        // panes, drew black by day). Any span that is not blended glass, in
        // any level, keeps the object in `objects 1`.
        let glass = |alpha| Material {
            base_color: Some("pane.dds".into()),
            glass: true,
            base_color_factor: [0.1, 0.12, 0.13, 0.02],
            alpha,
            ..Default::default()
        };
        // Glass, a wall, masked glass and a blended panel that is not glass.
        let mut m = model(1, glass(AlphaMode::Blend));
        add_mesh(&mut m, 1, alpha(AlphaMode::Opaque));
        add_mesh(&mut m, 1, glass(AlphaMode::Mask));
        add_mesh(&mut m, 1, Material { base_color: Some("pane.dds".into()), base_color_factor: [1.0, 1.0, 1.0, 0.5], ..alpha(AlphaMode::Blend) });
        let layers = |levels: &[&[usize]], opts: &ObjOptions| {
            let parts: Vec<LodPart> = levels
                .iter()
                .enumerate()
                .map(|(i, meshes)| LodPart {
                    model: &m,
                    meshes: meshes.to_vec(),
                    near: i as f32 * 100.0,
                    far: if levels.len() > 1 { (i as f32 + 1.0) * 100.0 } else { f32::INFINITY },
                })
                .collect();
            let s = write_obj8_lods(&parts, opts);
            let header = s.split("POINT_COUNTS").next().unwrap_or_default().to_string();
            let layers: Vec<String> = s.lines().filter(|l| l.contains("ATTR_layer_group")).map(String::from).collect();
            (header, layers, s)
        };
        let blended = vec!["ATTR_layer_group blended".to_string()];
        let objects = vec!["ATTR_layer_group objects 1".to_string()];
        let half = ObjOptions::default();
        let full = ObjOptions { opaque_glass: true, ..Default::default() };
        // (a) Glass alone, in one level or in two: once, in the header.
        for levels in [&[&[0][..]][..], &[&[0][..], &[0][..]][..]] {
            let (header, l, s) = layers(levels, &half);
            assert!(header.ends_with("\nATTR_layer_group blended\n"), "{s}");
            assert_eq!(l, blended, "{s}");
        }
        // (a2) Glass with a wall or masked glass, in one level or in either
        // of two: `objects 1`.
        for levels in [
            &[&[0, 1][..]][..],
            &[&[0, 2][..]][..],
            &[&[0, 1, 2][..], &[0, 1][..]][..],
            &[&[0][..], &[1][..]][..],
            &[&[2][..], &[0][..]][..],
        ] {
            let (header, l, s) = layers(levels, &half);
            assert!(header.ends_with("\nATTR_layer_group objects 1\n"), "{s}");
            assert_eq!(l, objects, "{s}");
        }
        // (b) A blended panel that is not glass, alone or with a wall.
        for levels in [&[&[3][..]][..], &[&[1, 3][..]][..]] {
            let (header, l, s) = layers(levels, &half);
            assert!(header.ends_with("\nATTR_layer_group objects 1\n"), "{s}");
            assert_eq!(l, objects, "{s}");
        }
        // (c) Glass and a blended panel that is not glass, in one level or
        // in two.
        for levels in [&[&[0, 3][..]][..], &[&[0, 1][..], &[1, 3][..]][..], &[&[3][..], &[0][..]][..]] {
            let (header, l, s) = layers(levels, &half);
            assert!(header.ends_with("\nATTR_layer_group objects 1\n"), "{s}");
            assert_eq!(l, objects, "{s}");
        }
        // (d) At full glass opacity glass is drawn opaque: no layer group of
        // its own, and the blended panel's `objects 1` with it.
        let (_, l, s) = layers(&[&[0, 1, 2]], &full);
        assert!(l.is_empty(), "{s}");
        let (_, l, s) = layers(&[&[0, 3]], &full);
        assert_eq!(l, objects, "{s}");
    }

    #[test]
    fn objects_without_blending_have_no_layer_group() {
        let mut m = model(1, alpha(AlphaMode::Opaque));
        add_mesh(&mut m, 1, alpha(AlphaMode::Mask));
        let s = write_obj8(&m, &[0, 1], &ObjOptions::default());
        assert!(!s.contains("ATTR_layer_group"), "{s}");
        assert_eq!(
            tris_with_blend(&s),
            vec![
                ("TRIS 0 3".to_string(), "ATTR_no_blend 0.00".to_string()),
                ("TRIS 3 3".to_string(), "ATTR_no_blend 0.50".to_string()),
            ]
        );
    }

    #[test]
    fn a_real_glb_round_trips_to_obj8() {
        // A two-sided masked triangle: written culled, as it is and turned over.
        let glb = crate::model3d::glb::tests::asobo_triangle("");
        let model = crate::model3d::load_glb(&glb).unwrap();
        let groups = split_by_texture(&model, false, |_| false);
        let s = write_obj8(&model, &groups[0].1, &ObjOptions::default());
        assert!(s.contains("POINT_COUNTS 6 0 0 6"), "{s}");
        assert!(s.contains("ATTR_cull") && !s.contains("ATTR_no_cull"), "{s}");
    }

    /// A quad on `material`: two triangles sharing a diagonal, each corner
    /// with texture coordinates of its own, under a normal with no zero part.
    fn quad(material: Material) -> Model {
        let normal = [0.48, 0.6, 0.64];
        let corners = [[0.0, 0.0, 0.0], [2.0, 0.0, 0.0], [2.0, 1.0, 1.0], [0.0, 1.0, 1.0]];
        let uvs = [[0.125, 0.25], [0.375, 0.25], [0.375, 0.5], [0.125, 0.5]];
        let mut m = model(0, material);
        m.meshes[0].vertices = corners.iter().zip(uvs).map(|(&pos, uv)| Vertex { pos, normal, uv }).collect();
        m.meshes[0].indices = vec![0, 1, 2, 0, 2, 3];
        m
    }

    /// Two meshes of one quad each (see [`quad`]), on materials 0 and 1.
    fn two_quads_model() -> Model {
        let mut m = quad(Material::default());
        let mut second = m.meshes[0].clone();
        second.material = 1;
        m.meshes.push(second);
        m.materials.push(Material::default());
        m
    }

    /// One VT row: position, normal and texture coordinates.
    type Row = ([f32; 3], [f32; 3], [f32; 2]);

    /// An object's VT rows, and the triangles its TRIS commands draw, each
    /// with whether it is drawn culled.
    fn drawn(s: &str) -> (Vec<Row>, Vec<([usize; 3], bool)>) {
        let (mut vt, mut idx, mut tris, mut cull) = (Vec::new(), Vec::new(), Vec::new(), true);
        for line in s.lines() {
            let w: Vec<&str> = line.split_whitespace().collect();
            match w.first().copied() {
                Some("VT") => {
                    let v: Vec<f32> = w[1..].iter().map(|x| x.parse().unwrap()).collect();
                    vt.push(([v[0], v[1], v[2]], [v[3], v[4], v[5]], [v[6], v[7]]));
                }
                Some("IDX10" | "IDX") => idx.extend(w[1..].iter().map(|i| i.parse::<usize>().unwrap())),
                Some("ATTR_cull") => cull = true,
                Some("ATTR_no_cull") => cull = false,
                Some("TRIS") => {
                    let [first, count] = [w[1], w[2]].map(|n| n.parse::<usize>().unwrap());
                    tris.extend(idx[first..first + count].chunks_exact(3).map(|t| ([t[0], t[1], t[2]], cull)));
                }
                _ => {}
            }
        }
        (vt, tris)
    }

    /// A two-sided quad under this alpha mode is written culled, as it is and
    /// then turned over: each triangle (a, b, c) again as (a', c', b'), new
    /// rows at the same places and texture coordinates with the normal turned
    /// round.
    fn assert_written_both_ways(alpha: AlphaMode) {
        let m = quad(Material { double_sided: true, alpha, ..Default::default() });
        let s = write_obj8(&m, &[0], &ObjOptions::default());
        let (vt, tris) = drawn(&s);
        assert!(!s.contains("ATTR_no_cull"), "{s}");
        assert_eq!(tris.len(), 4, "{s}");
        assert!(tris.iter().all(|&(_, culled)| culled), "{s}");
        assert_eq!(vt.len(), 8, "{s}");
        assert!(s.contains("POINT_COUNTS 8 0 0 12\n"), "{s}");
        for k in 0..2 {
            let ([a, b, c], [a2, c2, b2]) = (tris[k].0, tris[k + 2].0);
            for (front, back) in [(a, a2), (b, b2), (c, c2)] {
                assert!(tris[..2].iter().all(|t| !t.0.contains(&back)), "row {back} is new: {s}");
                let ((p, n, st), (p2, n2, st2)) = (vt[front], vt[back]);
                assert_eq!((p, st), (p2, st2), "{s}");
                assert_eq!(n.map(|x| -x), n2, "{s}");
            }
        }
    }

    #[test]
    fn two_sided_opaque_faces_are_written_both_ways() {
        // X-Plane lights the back of an unculled face by its front's normal,
        // so OBBI's two-sided box lids and roof gutters show their backs dark
        // where MSFS lights them as fronts.
        assert_written_both_ways(AlphaMode::Opaque);
    }

    #[test]
    fn two_sided_masked_faces_are_written_both_ways() {
        assert_written_both_ways(AlphaMode::Mask);
    }

    #[test]
    fn two_sided_blended_faces_are_written_once_unculled() {
        let blended = Material { double_sided: true, alpha: AlphaMode::Blend, ..Default::default() };
        for m in [blended.clone(), Material { glass: true, ..blended }] {
            let s = write_obj8(&quad(m), &[0], &ObjOptions::default());
            let (vt, tris) = drawn(&s);
            assert!(s.contains("POINT_COUNTS 4 0 0 6\n") && vt.len() == 4, "{s}");
            assert_eq!(tris, vec![([0, 1, 2], false), ([0, 2, 3], false)], "{s}");
            assert!(!s.contains("ATTR_cull"), "{s}");
        }
    }

    #[test]
    fn two_sided_decals_are_written_once_unculled() {
        for alpha in [AlphaMode::Opaque, AlphaMode::Mask] {
            let m = quad(Material { double_sided: true, decal: true, alpha, ..Default::default() });
            let s = write_obj8(&m, &[0], &ObjOptions::default());
            let (vt, tris) = drawn(&s);
            assert!(s.contains("POINT_COUNTS 4 0 0 6\n") && vt.len() == 4, "{s}");
            assert_eq!(tris, vec![([0, 1, 2], false), ([0, 2, 3], false)], "{s}");
            assert!(s.contains("\nATTR_poly_os 2\n") && !s.contains("ATTR_cull"), "{s}");
        }
    }

    #[test]
    fn roofs_and_floors_get_no_night_texture_made() {
        // A wall of two upright triangles and a roof of two flat ones, each
        // on its own textured material: with night lights on, only the wall
        // gets a night texture made from its day texture.
        let textured = |name: &str| Material { base_color: Some(name.into()), ..Default::default() };
        let mesh = |material: usize, corners: [[f32; 3]; 4]| Mesh {
            name: "m".into(),
            material,
            vertices: corners.iter().map(|&pos| Vertex { pos, normal: [0.0, 1.0, 0.0], uv: [0.0, 0.0] }).collect(),
            indices: vec![0, 1, 2, 0, 2, 3],
            part: None,
        };
        let m = Model {
            meshes: vec![
                mesh(0, [[0.0, 0.0, 0.0], [10.0, 0.0, 0.0], [10.0, 10.0, 0.0], [0.0, 10.0, 0.0]]),
                mesh(1, [[0.0, 10.0, 0.0], [10.0, 10.0, 0.0], [10.0, 10.0, 10.0], [0.0, 10.0, 10.0]]),
            ],
            materials: vec![textured("wall.dds"), textured("roof.dds")],
            warnings: vec![],
            lights: vec![],
            parts: vec![],
        };
        let groups = split_by_texture_glowing(&m, false, true, 100, |_| false, true, false);
        let night: Vec<(&str, bool)> = groups.iter().map(|(k, _)| (k.base.as_deref().unwrap(), k.night)).collect();
        assert_eq!(night, vec![("roof.dds", false), ("wall.dds", true)]);
    }

    /// A part turning once round +Y in 4 s about (1, 2, 3).
    fn spinner() -> MovingPart {
        MovingPart {
            parent: None,
            pivot: [1.0, 2.0, 3.0],
            axis: [0.0, 1.0, 0.0],
            turn: vec![(0.0, 0.0), (4.0, 360.0)],
            slide: vec![],
            loop_s: 4.0,
            dataref: None,
            hidden: Vec::new(),
        }
    }

    /// Dubai's wig-wag lens: held a second, then 2 cm on over one frame.
    fn lens() -> MovingPart {
        MovingPart {
            parent: None,
            pivot: [0.0, 0.7, 0.0895],
            axis: [0.0, 1.0, 0.0],
            turn: vec![],
            slide: vec![
                (0.0, [0.0, 0.7, 0.0895]),
                (0.9667, [0.0, 0.7, 0.0895]),
                (1.0, [0.0, 0.7, 0.0687]),
                (2.0, [0.0, 0.7, 0.0687]),
            ],
            loop_s: 2.0,
            dataref: None,
            hidden: Vec::new(),
        }
    }

    /// A model of one triangle on `parts[0]`.
    fn on_a_part(part: MovingPart) -> Model {
        let mut m = model(1, Material::default());
        m.meshes[0].part = Some(0);
        m.parts = vec![part];
        m
    }

    fn scaled(scale: f32, offset_y: f32) -> ObjOptions {
        ObjOptions { scale, offset_y, ..Default::default() }
    }

    #[test]
    fn a_turning_part_is_wrapped_in_its_group() {
        let s = write_obj8(&on_a_part(spinner()), &[0], &scaled(2.0, 0.5));
        let block = "ANIM_begin\n\
            ANIM_trans -2.0000 4.5000 -6.0000 -2.0000 4.5000 -6.0000 0 0 no_ref\n\
            ANIM_rotate_begin 0.00000 1.00000 0.00000 sim/time/total_running_time_sec\n\
            ANIM_rotate_key 0.0000 0.0000\n\
            ANIM_rotate_key 4.0000 360.0000\n\
            ANIM_keyframe_loop 4.0000\n\
            ANIM_rotate_end\n\
            ANIM_trans 2.0000 -4.5000 6.0000 2.0000 -4.5000 6.0000 0 0 no_ref\n";
        // The span's state lines come inside the group, before its TRIS.
        let want = format!("\n{block}ATTR_cull\nATTR_no_blend 0.00\nATTR_poly_os 0\nTRIS 0 3\nANIM_end\n");
        assert!(s.ends_with(&want), "{s}");
        // The vertices are written as they always were, at the rest pose.
        let still = write_obj8(&model(1, Material::default()), &[0], &scaled(2.0, 0.5));
        assert_eq!(s.replace(block, "").replace("ANIM_end\n", ""), still);
    }

    #[test]
    fn a_sideways_axis_is_turned_with_the_model() {
        let s = write_obj8(&on_a_part(MovingPart { axis: [0.0, 0.0, -1.0], ..spinner() }), &[0], &scaled(1.0, 0.0));
        assert!(s.contains("\nANIM_rotate_begin 0.00000 0.00000 1.00000 sim/time/total_running_time_sec\n"), "{s}");
        // Values a hair either side of zero are written as zero, as the
        // Wellington pave flashers' axes and the stop bars' offsets came out.
        let hair = MovingPart {
            pivot: [1e-6, 2.0, -1e-6],
            axis: [1e-7, -1e-7, -1.0],
            turn: vec![(0.0, -1e-6), (4.0, 360.0)],
            slide: vec![(0.0, [1e-6, 2.0, -1e-6]), (4.0, [-1e-6, 2.0 + 1e-6, 3e-6])],
            ..spinner()
        };
        for part in [hair.clone(), MovingPart { turn: vec![], ..hair }] {
            let s = write_obj8(&on_a_part(part), &[0], &scaled(1.0, 0.0));
            let zeros: Vec<&str> =
                s.lines().filter(|l| l.starts_with("ANIM_") && l.split(' ').any(|t| t == "-0.0000" || t == "-0.00000")).collect();
            assert!(zeros.is_empty(), "{zeros:?}\n{s}");
            assert!(s.contains("ANIM_"), "{s}");
        }
    }

    #[test]
    fn a_sliding_part_writes_offsets_from_rest() {
        let s = write_obj8(&on_a_part(lens()), &[0], &scaled(1.0, 0.0));
        assert!(
            s.contains(
                "\nANIM_begin\nANIM_trans_begin sim/time/total_running_time_sec\n\
                 ANIM_trans_key 0.0000 0.0000 0.0000 0.0000\n\
                 ANIM_trans_key 0.9667 0.0000 0.0000 0.0000\n\
                 ANIM_trans_key 1.0000 0.0000 0.0000 0.0208\n\
                 ANIM_trans_key 2.0000 0.0000 0.0000 0.0208\n\
                 ANIM_keyframe_loop 2.0000\nANIM_trans_end\nATTR_cull\n"
            ),
            "{s}"
        );
        assert!(!s.contains("ANIM_trans "), "no fixed move: {s}");
        assert!(!s.contains("ANIM_rotate_begin"), "{s}");
    }

    #[test]
    fn a_part_that_turns_and_slides_keys_its_pivot() {
        let both = MovingPart { slide: vec![(0.0, [1.0, 2.0, 3.0]), (4.0, [1.0, 3.0, 3.0])], ..spinner() };
        let s = write_obj8(&on_a_part(both), &[0], &scaled(2.0, 0.5));
        assert!(
            s.contains(
                "\nANIM_begin\nANIM_trans_begin sim/time/total_running_time_sec\n\
                 ANIM_trans_key 0.0000 -2.0000 4.5000 -6.0000\n\
                 ANIM_trans_key 4.0000 -2.0000 6.5000 -6.0000\n\
                 ANIM_keyframe_loop 4.0000\nANIM_trans_end\n\
                 ANIM_rotate_begin 0.00000 1.00000 0.00000 sim/time/total_running_time_sec\n\
                 ANIM_rotate_key 0.0000 0.0000\nANIM_rotate_key 4.0000 360.0000\n\
                 ANIM_keyframe_loop 4.0000\nANIM_rotate_end\n\
                 ANIM_trans 2.0000 -4.5000 6.0000 2.0000 -4.5000 6.0000 0 0 no_ref\nATTR_cull\n"
            ),
            "{s}"
        );
    }

    #[test]
    fn a_child_group_sits_inside_its_parents() {
        let mut m = on_a_part(spinner());
        m.parts.push(MovingPart { parent: Some(0), ..lens() });
        m.meshes[0].part = Some(1);
        let s = write_obj8(&m, &[0], &scaled(1.0, 0.0));
        let tris = s.find("TRIS 0 3").unwrap();
        let begins: Vec<usize> = s.match_indices("ANIM_begin\n").map(|(i, _)| i).collect();
        assert_eq!(begins.len(), 2, "{s}");
        assert!(begins[1] < tris, "{s}");
        assert!(s[begins[0]..begins[1]].contains("ANIM_rotate_begin"), "the parent's lines first: {s}");
        assert!(s[begins[1]..tris].contains("ANIM_trans_begin"), "{s}");
        assert!(s.ends_with("TRIS 0 3\nANIM_end\nANIM_end\n"), "{s}");
    }

    #[test]
    fn fixed_spans_come_before_moving_ones() {
        let mut m = model(1, Material::default());
        add_mesh(&mut m, 2, Material::default());
        add_mesh(&mut m, 3, Material::default());
        m.meshes[1].part = Some(0);
        m.parts = vec![spinner()];
        let s = write_obj8(&m, &[0, 1, 2], &ObjOptions::default());
        let group = s.find("ANIM_begin").unwrap();
        assert!(s.find("TRIS 0 3\n").unwrap() < group && s.find("TRIS 9 9\n").unwrap() < group, "{s}");
        assert!(s.find("TRIS 3 6\n").unwrap() > group, "{s}");
    }

    #[test]
    fn a_hide_part_writes_its_windows_in_order() {
        let mut part = spinner();
        part.turn = vec![];
        part.loop_s = 1.3;
        part.hidden = vec![(0.0, 0.033), (0.617, 1.3)];
        let s = write_obj8(&on_a_part(part), &[0], &ObjOptions::default());
        let seq = [
            "ANIM_begin\n",
            "ANIM_hide 0.0000 0.0330 sim/time/total_running_time_sec\n",
            "ANIM_keyframe_loop 1.3000\n",
            "ANIM_hide 0.6170 1.3000 sim/time/total_running_time_sec\n",
            "ANIM_keyframe_loop 1.3000\n",
            "ATTR_",
            "TRIS ",
            "ANIM_end\n",
        ];
        let mut at = 0;
        for p in seq {
            at += s[at..].find(p).unwrap_or_else(|| panic!("{p}: {s}"));
        }
        assert!(!s.contains("-0.0000"), "{s}");
    }

    #[test]
    fn two_hide_parts_open_and_close_their_chains() {
        let (mut a, mut b) = (spinner(), spinner());
        a.turn = vec![];
        b.turn = vec![];
        a.loop_s = 1.3;
        b.loop_s = 1.3;
        a.hidden = vec![(0.0, 0.5), (0.9, 1.3)];
        b.hidden = vec![(0.5, 0.9)];
        let mut m = model(1, Material::default());
        add_mesh(&mut m, 2, Material::default());
        add_mesh(&mut m, 3, Material::default());
        m.meshes[0].part = Some(0);
        m.meshes[1].part = Some(1);
        m.meshes[2].part = Some(0);
        m.parts = vec![a, b];
        let s = write_obj8(&m, &[0, 1, 2], &ObjOptions::default());
        let begins = s.matches("ANIM_begin\n").count();
        assert!(begins >= 2, "{s}");
        assert_eq!(begins, s.matches("ANIM_end\n").count(), "{s}");
        assert!(s.contains("ANIM_hide 0.5000 0.9000 "), "{s}");
        assert!(s.contains("ANIM_hide 0.9000 1.3000 "), "{s}");
    }

    #[test]
    fn a_sliding_part_that_also_hides_writes_the_slide_then_the_windows() {
        let mut part = lens();
        part.hidden = vec![(0.0, 0.5)];
        let s = write_obj8(&on_a_part(part), &[0], &ObjOptions::default());
        let slide = s.find("ANIM_trans_end").unwrap();
        let hide = s.find("ANIM_hide 0.0000 0.5000 ").unwrap();
        assert!(slide < hide && hide < s.find("TRIS ").unwrap(), "{s}");
    }

    #[test]
    fn a_sim_driven_part_writes_no_windows() {
        let mut part = lens();
        part.dataref = Some("sim/x");
        part.hidden = vec![(0.0, 0.5)];
        let s = write_obj8(&on_a_part(part), &[0], &ObjOptions::default());
        assert!(!s.contains("ANIM_hide"), "{s}");
    }

    #[test]
    fn a_lamp_head_on_a_hide_part_gets_no_steady_glow() {
        let mut m = lamp_heads(&[head_at(10.0)]);
        m.parts.push(MovingPart {
            parent: None,
            pivot: [1.25, 10.0, 2.1],
            axis: [0.0, 1.0, 0.0],
            turn: vec![],
            slide: vec![],
            loop_s: 1.3,
            dataref: None,
            hidden: vec![(0.0, 0.5)],
        });
        m.meshes[0].part = Some(0);
        assert!(glows_of(&m).is_empty());
    }

    #[test]
    fn a_part_with_glass_and_solid_spans_is_written_twice() {
        // Part 0 holds an opaque and a blended mesh; a fixed blended mesh too.
        let mut m = model(1, Material::default());
        add_mesh(&mut m, 2, alpha(AlphaMode::Blend));
        add_mesh(&mut m, 3, alpha(AlphaMode::Blend));
        m.meshes[0].part = Some(0);
        m.meshes[1].part = Some(0);
        m.parts = vec![spinner()];
        let s = write_obj8(&m, &[0, 1, 2], &ObjOptions::default());
        let at = |p: &str| s.find(p).unwrap_or_else(|| panic!("{p}: {s}"));
        let groups: Vec<usize> = s.match_indices("ANIM_begin\n").map(|(i, _)| i).collect();
        assert_eq!(groups.len(), 2, "{s}");
        // Opaque part span, then the fixed glass, then the part's glass.
        assert!(groups[0] < at("TRIS 0 3\n") && at("TRIS 0 3\n") < at("TRIS 9 9\n"), "{s}");
        assert!(at("TRIS 9 9\n") < groups[1] && groups[1] < at("TRIS 3 6\n"), "{s}");
        let opening = |g: usize| {
            let end = s[g..].find("ANIM_trans 1.0000").unwrap();
            s[g..g + end].to_string()
        };
        assert_eq!(opening(groups[0]), opening(groups[1]), "identical tables");
        assert_eq!(s.matches("ANIM_end\n").count(), 2, "{s}");
    }

    #[test]
    fn state_lines_carry_across_a_group() {
        let mut m = model(1, Material::default());
        add_mesh(&mut m, 2, Material::default());
        m.meshes[1].part = Some(0);
        m.parts = vec![spinner()];
        let s = write_obj8(&m, &[0, 1], &ObjOptions::default());
        assert_eq!(s.matches("ATTR_cull\n").count(), 1, "{s}");
        assert_eq!(s.matches("ATTR_no_blend 0.00\n").count(), 1, "{s}");
        assert_eq!(s.matches("ATTR_poly_os 0\n").count(), 1, "{s}");
    }

    #[test]
    fn a_lamp_on_a_moving_part_is_inside_its_chain() {
        let mut m = on_a_part(lens());
        let lamp = LightPoint { part: Some(0), ..spot_down(10.0, 100.0) };
        let fixed = LightPoint { color: [1.0, 0.0, 0.0], ..spot_down(20.0, 100.0) };
        m.lights = vec![lamp, fixed];
        let s = write_obj8(&m, &[], &ObjOptions { lights: true, ..Default::default() });
        let (fixed_row, lamp_row) = (s.find(" 20.000 ").unwrap(), s.find(" 10.000 ").unwrap());
        let group = s.find("ANIM_begin\nANIM_trans_begin").unwrap();
        assert!(fixed_row < group && group < lamp_row, "{s}");
        assert!(s.ends_with("0.5000\nANIM_end\n"), "{s}");
        // The lamp is written at its rest place, as it was.
        assert!(s.contains("LIGHT_PARAM spot_params_sp_pm 0.000 10.000 0.000 "), "{s}");
        assert_eq!(s.matches("ANIM_begin").count(), 1, "{s}");
    }

    #[test]
    fn a_blinking_lamp_on_a_moving_part_keeps_its_hides() {
        let mut m = on_a_part(lens());
        m.lights = vec![LightPoint { part: Some(0), ..blinker(10.0, 1.2, 0.25, 0.3) }];
        let s = write_obj8(&m, &[], &ObjOptions { lights: true, ..Default::default() });
        let chain = s.find("ANIM_begin\nANIM_trans_begin").unwrap();
        let inner = s[chain + 1..].find("ANIM_begin\nANIM_hide").unwrap() + chain + 1;
        assert!(chain < inner, "{s}");
        assert!(s.ends_with("0.5000\nANIM_end\nANIM_end\n"), "the blink block, then the chain closes: {s}");
    }

    #[test]
    fn groups_are_repeated_in_each_level_of_detail() {
        let m = on_a_part(spinner());
        let lod = |near: f32, far: f32| LodPart { model: &m, meshes: vec![0], near, far };
        let s = write_obj8_lods(&[lod(0.0, 40.0), lod(40.0, 400.0)], &ObjOptions::default());
        let far_at = s.find("ATTR_LOD 40 400\n").unwrap();
        let begins: Vec<usize> = s.match_indices("ANIM_begin").map(|(i, _)| i).collect();
        let ends: Vec<usize> = s.match_indices("ANIM_end").map(|(i, _)| i).collect();
        assert_eq!((begins.len(), ends.len()), (2, 2), "{s}");
        assert!(begins[0] < ends[0] && ends[0] < far_at && far_at < begins[1] && begins[1] < ends[1], "{s}");
        // Each level starts its state afresh, inside the group as before it.
        assert_eq!(s.matches("ATTR_cull\n").count(), 2, "{s}");
    }

    #[test]
    fn a_light_on_a_part_with_no_written_row_writes_no_chain() {
        let mut m = on_a_part(lens());
        m.lights = vec![LightPoint { part: Some(0), ..spot_down(10.0, 100.0) }];
        let s = write_obj8(&m, &[], &ObjOptions { lights: true, light_levels: Some(vec![None]), ..Default::default() });
        assert!(!s.contains("ANIM_"), "{s}");
    }

    #[test]
    fn a_part_the_sim_drives_names_its_dataref_and_never_loops() {
        let cab = MovingPart {
            turn: vec![(-90.0, 90.0), (0.0, 0.0)],
            loop_s: 0.0,
            dataref: Some("sim/graphics/animation/jetways/jw_cabin_rotation"),
            ..spinner()
        };
        let s = write_obj8(&on_a_part(cab), &[0], &scaled(1.0, 0.0));
        let block = "ANIM_begin\n\
            ANIM_trans -1.0000 2.0000 -3.0000 -1.0000 2.0000 -3.0000 0 0 no_ref\n\
            ANIM_rotate_begin 0.00000 1.00000 0.00000 sim/graphics/animation/jetways/jw_cabin_rotation\n\
            ANIM_rotate_key -90.0000 90.0000\n\
            ANIM_rotate_key 0.0000 0.0000\n\
            ANIM_rotate_end\n\
            ANIM_trans 1.0000 -2.0000 3.0000 1.0000 -2.0000 3.0000 0 0 no_ref\n";
        let want = format!("\n{block}ATTR_cull\nATTR_no_blend 0.00\nATTR_poly_os 0\nTRIS 0 3\nANIM_end\n");
        assert!(s.ends_with(&want), "{s}");
        assert!(!s.contains("ANIM_keyframe_loop"), "{s}");
        assert!(!s.contains("sim/time/total_running_time_sec"), "{s}");
    }

    #[test]
    fn a_sliding_part_the_sim_drives_keys_its_offsets_by_value() {
        // A tunnel section: 1 m in at 14.5 m of extension, 8 m out at 32.5 m,
        // sliding along the model's +Z, which is the object's -Z.
        let section = MovingPart {
            parent: None,
            pivot: [0.0, 5.0, 4.0],
            axis: [0.0, 0.0, 1.0],
            turn: vec![],
            slide: vec![(14.5, [0.0, 5.0, 3.0]), (32.5, [0.0, 5.0, 12.0])],
            loop_s: 0.0,
            dataref: Some("sim/graphics/animation/jetways/jw_tunnel_extension"),
            hidden: Vec::new(),
        };
        let s = write_obj8(&on_a_part(section), &[0], &scaled(1.0, 0.0));
        assert!(
            s.contains(
                "\nANIM_begin\nANIM_trans_begin sim/graphics/animation/jetways/jw_tunnel_extension\n\
                 ANIM_trans_key 14.5000 0.0000 0.0000 1.0000\n\
                 ANIM_trans_key 32.5000 0.0000 0.0000 -8.0000\n\
                 ANIM_trans_end\nATTR_cull\n"
            ),
            "{s}"
        );
        assert!(!s.contains("ANIM_keyframe_loop"), "{s}");
    }

    #[test]
    fn a_finest_level_up_close_and_the_kept_level_beyond_are_two_ranged_parts() {
        // A building kept over its budget (see `objects::LodChoice::finest`):
        // its first level to 2,079 m, the kept level to any distance.
        let (finest, kept) = (model(2, Material::default()), model(1, Material::default()));
        let lod = |model, meshes: Vec<usize>, near, far| LodPart { model, meshes, near, far };
        let s = write_obj8_lods(
            &[lod(&finest, vec![0], 0.0, 2079.0), lod(&kept, vec![0], 2079.0, f32::INFINITY)],
            &ObjOptions::default(),
        );
        let (near_at, far_at) = (s.find("ATTR_LOD 0 2079
").unwrap(), s.find("ATTR_LOD 2079 100000
").unwrap());
        assert!(near_at < far_at && !s.contains("inf"), "{s}");
        assert!(s[near_at..far_at].contains("TRIS 0 6
") && s[far_at..].contains("TRIS 6 3
"), "{s}");
        // A texture only the finest level has: the kept part is empty, and
        // still prints its range.
        let s = write_obj8_lods(
            &[lod(&finest, vec![0], 0.0, 2079.0), lod(&kept, vec![], 2079.0, f32::INFINITY)],
            &ObjOptions::default(),
        );
        assert!(s.contains("ATTR_LOD 0 2079
") && s.ends_with("ATTR_LOD 2079 100000
"), "{s}");
    }

    /// The kinds of object the stand-in floor leaves alone: one level; a
    /// first level with triangles, with and without a later one that has
    /// some; and lights only, in two levels.
    fn kinds_left_alone() -> [String; 4] {
        let (near, far) = (model(2, Material::default()), model(1, Material::default()));
        let lod = |model, meshes: Vec<usize>, near, far| LodPart { model, meshes, near, far };
        let lamp = Model { lights: vec![spot_down(10.0, 100.0)], ..Default::default() };
        [
            write_obj8(&near, &[0], &ObjOptions::default()),
            write_obj8_lods(&[lod(&near, vec![0], 0.0, 40.0), lod(&far, vec![0], 40.0, 400.0)], &ObjOptions::default()),
            write_obj8_lods(&[lod(&near, vec![0], 0.0, 40.0), lod(&far, vec![], 40.0, 400.0)], &ObjOptions::default()),
            write_obj8_lods(
                &[lod(&lamp, vec![], 0.0, 40.0), lod(&lamp, vec![], 40.0, 400.0)],
                &ObjOptions { lights: true, ..Default::default() },
            ),
        ]
    }

    #[test]
    fn objects_with_a_drawn_or_no_first_level_are_written_as_before() {
        // Byte for byte as the writer had them before the stand-in floor.
        let vt = |xs: &[(i32, i32)]| {
            xs.iter().map(|(x, y)| format!("VT {x}.0000 {y}.0000 0.0000 0.0000 0.0000 -1.0000 0.00000 0.75000\n")).collect::<String>()
        };
        let six = vt(&[(0, 0), (0, 1), (0, 2), (-1, 0), (-1, 1), (-1, 2)]);
        let idx = |n: u32| (0..n).map(|i| format!("IDX {i}\n")).collect::<String>();
        let tris = |first: usize, count: usize| format!("ATTR_cull\nATTR_no_blend 0.00\nATTR_poly_os 0\nTRIS {first} {count}\n");
        let lamp = "LIGHT_PARAM spot_params_sp_pm 0.000 10.000 0.000 1.000 1.000 1.000 1 10000cd 0.0000 -1.0000 0.0000 0.5000\n";
        let want = [
            format!("I\n800\nOBJ\n\nPOINT_COUNTS 6 0 0 6\n\n{six}\n{}\n{}", idx(6), tris(0, 6)),
            format!(
                "I\n800\nOBJ\n\nPOINT_COUNTS 9 0 0 9\n\n{six}{}\n{}\nATTR_LOD 0 40\n{}ATTR_LOD 40 400\n{}",
                vt(&[(0, 0), (0, 1), (0, 2)]),
                idx(9),
                tris(0, 6),
                tris(6, 3)
            ),
            format!("I\n800\nOBJ\n\nPOINT_COUNTS 6 0 0 6\n\n{six}\n{}\nATTR_LOD 0 40\n{}ATTR_LOD 40 400\n", idx(6), tris(0, 6)),
            format!("I\n800\nOBJ\n\nPOINT_COUNTS 0 0 0 0\n\n\n\nATTR_LOD 0 40\n{lamp}ATTR_LOD 40 400\n{lamp}"),
        ];
        for (got, want) in kinds_left_alone().iter().zip(&want) {
            assert_eq!(got, want);
        }
    }

    #[test]
    fn a_first_level_with_no_triangles_gets_one_facing_down() {
        // A texture only the far level uses (EGLL's control post boxes): its
        // object's first level was empty, and X-Plane drew the far boxes up
        // close, over the near models of the other objects.
        let near = model(1, Material::default());
        let far = model(2, Material { base_color: Some("a.dds".into()), ..Default::default() });
        let s = write_obj8_lods(
            &[
                LodPart { model: &near, meshes: vec![], near: 0.0, far: 40.0 },
                LodPart { model: &far, meshes: vec![0], near: 40.0, far: 400.0 },
            ],
            &scaled(1.0, 0.5),
        );
        // Three vertices and three indices more, after the far level's.
        assert!(s.contains("\nPOINT_COUNTS 9 0 0 9\n"), "{s}");
        assert!(s.contains("\nIDX 5\nIDX 6\nIDX 7\nIDX 8\n\n"), "{s}");
        // The ranges and the far level as they were; the first level draws
        // the one triangle.
        let (near_at, far_at) = (s.find("ATTR_LOD 0 40\n").unwrap(), s.find("ATTR_LOD 40 400\n").unwrap());
        assert_eq!(&s[near_at..far_at], "ATTR_LOD 0 40\nATTR_cull\nATTR_no_blend 0.00\nATTR_poly_os 0\nTRIS 6 3\n", "{s}");
        assert_eq!(&s[far_at..], "ATTR_LOD 40 400\nATTR_cull\nATTR_no_blend 0.00\nATTR_poly_os 0\nTRIS 0 6\n", "{s}");
        let vt = |s: &str| -> Vec<Vec<f64>> {
            s.lines()
                .filter_map(|l| l.strip_prefix("VT "))
                .map(|l| l.split(' ').map(|x| x.parse().unwrap()).collect())
                .collect()
        };
        let (all, alone) = (vt(&s), vt(&write_obj8(&far, &[0], &scaled(1.0, 0.5))));
        assert_eq!((all.len(), &all[..6]), (9, &alone[..]), "the far vertices as they were: {s}");
        // As printed: a triangle with area, whose corners run clockwise seen
        // from below (their counter-clockwise side is up), the side X-Plane
        // draws, at the bottom centre of the far level's box (x -1..0,
        // y 0.5..2.5, z 0), with its normal down and the texture's
        // coordinates of the far level's first vertex.
        let [a, b, c] = [&all[6], &all[7], &all[8]];
        let (e1, e2) = ([b[0] - a[0], b[1] - a[1], b[2] - a[2]], [c[0] - a[0], c[1] - a[1], c[2] - a[2]]);
        let n = [e1[1] * e2[2] - e1[2] * e2[1], e1[2] * e2[0] - e1[0] * e2[2], e1[0] * e2[1] - e1[1] * e2[0]];
        assert!(n[1] > 1e-6 && n[0].abs() < 1e-12 && n[2].abs() < 1e-12, "area and facing: {n:?} in {s}");
        for v in [a, b, c] {
            assert!((v[0] + 0.5).abs() < 0.005 && v[1] == 0.5 && v[2].abs() < 0.005, "{v:?} in {s}");
            assert_eq!(&v[3..], &[0.0, -1.0, 0.0, 0.0, 0.75], "{s}");
        }
    }

    /// A model of one mesh of the given triangles (each three corners in model
    /// space), under `material`.
    fn triangles(tris: &[[[f32; 3]; 3]], material: Material) -> Model {
        let mut m = model(0, material);
        for (t, tri) in tris.iter().enumerate() {
            let base = (t * 3) as u32;
            m.meshes[0].vertices.extend(tri.iter().map(|&pos| Vertex { pos, normal: [0.0, 1.0, 0.0], uv: [0.0, 0.25] }));
            m.meshes[0].indices.extend([base, base + 1, base + 2]);
        }
        m
    }

    /// A one-quad floor (two triangles) at height `y`, facing up, or down. X-Plane
    /// draws the clockwise side of a triangle seen from above as facing up.
    fn floor_at(y: f32, up: bool, material: Material) -> Model {
        let (a, b, c, d) = ([0.0, y, 0.0], [0.0, y, 4.0], [4.0, y, 4.0], [4.0, y, 0.0]);
        if up {
            triangles(&[[a, c, b], [a, d, c]], material)
        } else {
            triangles(&[[a, b, c], [a, c, d]], material)
        }
    }

    fn poly_os(s: &str) -> Vec<&str> {
        s.lines().filter(|l| l.starts_with("ATTR_poly_os")).collect()
    }

    #[test]
    fn a_floor_at_the_ground_gets_a_polygon_offset() {
        let s = write_obj8(&floor_at(0.0, true, Material::default()), &[0], &ObjOptions::default());
        assert!(s.contains("ATTR_cull\nATTR_no_blend 0.00\nATTR_poly_os 1\nTRIS 0 6\n"), "{s}");
    }

    #[test]
    fn a_floor_above_the_ground_gets_none() {
        let s = write_obj8(&floor_at(0.5, true, Material::default()), &[0], &ObjOptions::default());
        assert_eq!(poly_os(&s), ["ATTR_poly_os 0"], "{s}");
    }

    #[test]
    fn a_wall_standing_on_the_ground_gets_none() {
        let wall = [[0.0, 0.0, 0.0], [4.0, 0.0, 0.0], [4.0, 3.0, 0.0]];
        let s = write_obj8(&triangles(&[wall], Material::default()), &[0], &ObjOptions::default());
        assert_eq!(poly_os(&s), ["ATTR_poly_os 0"], "{s}");
    }

    #[test]
    fn a_floor_and_a_wall_in_one_mesh_are_written_in_two_spans() {
        let mut m = floor_at(0.0, true, Material::default());
        let wall = triangles(&[[[0.0, 0.0, 0.0], [4.0, 0.0, 0.0], [4.0, 3.0, 0.0]]], Material::default());
        let base = m.meshes[0].vertices.len() as u32;
        m.meshes[0].vertices.extend(wall.meshes[0].vertices.clone());
        m.meshes[0].indices.extend([base, base + 1, base + 2]);
        let s = write_obj8(&m, &[0], &ObjOptions::default());
        // The wall first, with no offset; the floor after, with one.
        assert_eq!(poly_os(&s), ["ATTR_poly_os 0", "ATTR_poly_os 1"], "{s}");
        assert!(s.contains("ATTR_poly_os 0\nTRIS 0 3\nATTR_poly_os 1\nTRIS 3 6\n"), "{s}");
    }

    #[test]
    fn the_written_height_decides_the_floor() {
        // Lifted by the offset to exactly the ground plane.
        let s = write_obj8(&floor_at(-0.25, true, Material::default()), &[0], &scaled(1.0, 0.25));
        assert_eq!(poly_os(&s), ["ATTR_poly_os 1"], "{s}");
        // Scaled, zero stays zero.
        let s = write_obj8(&floor_at(0.0, true, Material::default()), &[0], &scaled(2.0, 0.0));
        assert_eq!(poly_os(&s), ["ATTR_poly_os 1"], "{s}");
        // Not on the ground once written.
        let s = write_obj8(&floor_at(-0.25, true, Material::default()), &[0], &ObjOptions::default());
        assert_eq!(poly_os(&s), ["ATTR_poly_os 0"], "{s}");
        // Within the tolerance of 2 cm.
        let s = write_obj8(&floor_at(0.015, true, Material::default()), &[0], &ObjOptions::default());
        assert_eq!(poly_os(&s), ["ATTR_poly_os 1"], "{s}");
    }

    #[test]
    fn a_floor_facing_down_gets_none() {
        let s = write_obj8(&floor_at(0.0, false, Material::default()), &[0], &ObjOptions::default());
        assert_eq!(poly_os(&s), ["ATTR_poly_os 0"], "{s}");
    }

    #[test]
    fn a_two_sided_floor_has_one_offset_for_both_copies() {
        // The turned copy faces down, but is decided from the mesh: the
        // offset is written once and both copies draw under it.
        let two_sided = Material { double_sided: true, ..Default::default() };
        let s = write_obj8(&floor_at(0.0, true, two_sided), &[0], &ObjOptions::default());
        // Four rows (the quad's corners, shared by its triangles) in each copy.
        assert!(s.contains("POINT_COUNTS 8 0 0 12\n"), "both copies: {s}");
        assert_eq!(poly_os(&s), ["ATTR_poly_os 1"], "{s}");
        assert!(s.contains("ATTR_poly_os 1\nTRIS 0 12\n"), "{s}");
        // With one triangle off the ground, both copies of it are in the
        // first span, and both copies of the other in the second.
        let mut m = floor_at(0.0, true, Material { double_sided: true, ..Default::default() });
        m.meshes[0].vertices[0].pos[1] = 1.0;
        let s = write_obj8(&m, &[0], &ObjOptions::default());
        assert_eq!(poly_os(&s), ["ATTR_poly_os 0", "ATTR_poly_os 1"], "{s}");
        assert_eq!(tris_lines(&s), ["TRIS 0 6", "TRIS 6 6"], "{s}");
    }

    #[test]
    fn a_decal_floor_keeps_its_own_offset() {
        let s = write_obj8(&floor_at(0.0, true, Material { decal: true, ..Default::default() }), &[0], &ObjOptions::default());
        assert_eq!(poly_os(&s), ["ATTR_poly_os 2"], "{s}");
    }

    #[test]
    fn a_mesh_with_no_triangles_or_no_area_is_no_floor() {
        let mut m = floor_at(0.0, true, Material::default());
        m.meshes[0].indices.clear();
        let s = write_obj8(&m, &[0], &ObjOptions::default());
        assert!(poly_os(&s).is_empty(), "{s}");
        // Three corners in a line, at the ground.
        let line = [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [2.0, 0.0, 0.0]];
        let s = write_obj8(&triangles(&[line], Material::default()), &[0], &ObjOptions::default());
        assert_eq!(poly_os(&s), ["ATTR_poly_os 0"], "{s}");
    }

    /// A floor quad at `floor_y` and a slab quad at `slab_y`, both facing up,
    /// the floor's triangles first, in one mesh.
    fn floor_and_slab(floor_y: f32, slab_y: f32, material: Material) -> Model {
        let quad = |y: f32| {
            let (a, b, c, d) = ([0.0, y, 0.0], [0.0, y, 4.0], [4.0, y, 4.0], [4.0, y, 0.0]);
            [[a, c, b], [a, d, c]]
        };
        let [f1, f2] = quad(floor_y);
        let [s1, s2] = quad(slab_y);
        triangles(&[f1, f2, s1, s2], material)
    }

    /// The index table of an object, in order.
    fn index_table(s: &str) -> Vec<u32> {
        s.lines()
            .filter_map(|l| l.strip_prefix("IDX10 ").or_else(|| l.strip_prefix("IDX ")))
            .flat_map(|l| l.split(' ').map(|x| x.parse::<u32>().unwrap()))
            .collect()
    }

    fn tris_lines(s: &str) -> Vec<&str> {
        s.lines().filter(|l| l.starts_with("TRIS ")).collect()
    }

    #[test]
    fn a_mesh_with_a_floor_and_a_slab_is_written_in_two_spans() {
        let split = write_obj8(&floor_and_slab(0.0, 4.86, Material::default()), &[0], &ObjOptions::default());
        // The slab first, under no offset, then the floor under offset 1.
        assert_eq!(tris_lines(&split), ["TRIS 0 6", "TRIS 6 6"], "{split}");
        assert!(split.contains("ATTR_poly_os 0\nTRIS 0 6\nATTR_poly_os 1\nTRIS 6 6\n"), "{split}");
        assert_eq!(poly_os(&split), ["ATTR_poly_os 0", "ATTR_poly_os 1"], "{split}");
        assert_eq!(index_table(&split), [4, 5, 6, 4, 7, 5, 0, 1, 2, 0, 3, 1], "{split}");
        // The same mesh with its floor lifted has no ground: one span, in
        // mesh order, and the vertices as the split one's, but for the height
        // of the lifted floor.
        let whole = write_obj8(&floor_and_slab(0.5, 4.86, Material::default()), &[0], &ObjOptions::default());
        assert_eq!(tris_lines(&whole), ["TRIS 0 12"], "{whole}");
        assert_eq!(poly_os(&whole), ["ATTR_poly_os 0"], "{whole}");
        assert_eq!(index_table(&whole), [0, 1, 2, 0, 3, 1, 4, 5, 6, 4, 7, 5], "{whole}");
        let (a, b) = (drawn(&split).0, drawn(&whole).0);
        assert_eq!(a.len(), 8);
        for (i, (x, y)) in a.iter().zip(&b).enumerate() {
            let lifted = if i < 4 { 0.5 } else { 0.0 };
            assert_eq!((x.0[0], x.0[2], x.1, x.2), (y.0[0], y.0[2], y.1, y.2), "row {i}");
            assert_eq!(x.0[1] + lifted, y.0[1], "row {i}");
        }
    }

    #[test]
    fn a_two_sided_mesh_with_a_floor_and_a_slab_splits_both_copies_alike() {
        let two_sided = Material { double_sided: true, ..Default::default() };
        let s = write_obj8(&floor_and_slab(0.0, 4.86, two_sided), &[0], &ObjOptions::default());
        assert!(s.contains("POINT_COUNTS 16 0 0 24\n"), "{s}");
        assert_eq!(tris_lines(&s), ["TRIS 0 12", "TRIS 12 12"], "{s}");
        assert_eq!(poly_os(&s), ["ATTR_poly_os 0", "ATTR_poly_os 1"], "{s}");
        // Run one: the slab's front copy then its turned copy (second half of
        // the rows, 8 on, two corners swapped); run two: the floor's.
        let want = [4, 5, 6, 4, 7, 5, 12, 14, 13, 12, 13, 15, 0, 1, 2, 0, 3, 1, 8, 10, 9, 8, 9, 11];
        assert_eq!(index_table(&s), want, "{s}");
    }

    #[test]
    fn a_mesh_with_no_ground_is_written_as_it_always_was() {
        let s = write_obj8(&floor_and_slab(0.5, 4.86, Material::default()), &[0], &ObjOptions::default());
        let row = |x: i32, y: &str, z: i32| format!("VT {x}.0000 {y} {z}.0000 0.0000 1.0000 0.0000 0.00000 0.75000\n");
        // A quad's four corners, once each: the triangles share two of them.
        let quad = |y: &str| [row(0, y, 0), row(-4, y, -4), row(0, y, -4), row(-4, y, 0)].concat();
        let want = format!(
            "I\n800\nOBJ\n\nPOINT_COUNTS 8 0 0 12\n\n{}{}\nIDX10 0 1 2 0 3 1 4 5 6 4\nIDX 7\nIDX 5\n\n\
             ATTR_cull\nATTR_no_blend 0.00\nATTR_poly_os 0\nTRIS 0 12\n",
            quad("0.5000"),
            quad("4.8600")
        );
        assert_eq!(s, want);
    }

    /// The triangles each TRIS command of an object draws, as the printed
    /// text of their three rows (`VT` lines), in file order. `skip` indices
    /// at the end of the index table (the stand-in floor's) are left out.
    fn printed_runs(s: &str, skip: usize) -> Vec<Vec<[String; 3]>> {
        let vt: Vec<&str> = s.lines().filter_map(|l| l.strip_prefix("VT ")).collect();
        let idx = index_table(s);
        let idx = &idx[..idx.len() - skip];
        s.lines()
            .filter_map(|l| l.strip_prefix("TRIS "))
            .filter_map(|l| {
                let [first, count] = l.split(' ').map(|n| n.parse::<usize>().unwrap()).collect::<Vec<_>>()[..] else { panic!("{l}") };
                // The stand-in floor's command reads past the table kept.
                (first + count <= idx.len()).then(|| {
                    idx[first..first + count]
                        .chunks_exact(3)
                        .map(|c| [c[0], c[1], c[2]].map(|i| canon_row(vt[i as usize])))
                        .collect()
                })
            })
            .collect()
    }

    /// A printed row with its zeros written alike: -0.0000 and 0.0000 are the
    /// same row to X-Plane.
    fn canon_row(row: &str) -> String {
        row.split(' ').map(|f| format!("{:.5}", f.parse::<f64>().unwrap() + 0.0)).collect::<Vec<_>>().join(" ")
    }

    /// The triangles of a model's mesh 0 as an unwelded writer prints them:
    /// each one as it is, then (two-sided) turned over on turned rows; a
    /// triangle whose corners print to two equal positions is not one.
    fn expected_triangles(m: &Model, opts: &ObjOptions, both_ways: bool) -> Vec<[String; 3]> {
        let mesh = &m.meshes[0];
        let row = |i: u32, turned: bool| {
            let (p, n, st) = vertex_row(&mesh.vertices[i as usize], turned, opts.scale, opts);
            canon_row(&format!("{:.4} {:.4} {:.4} {:.4} {:.4} {:.4} {:.5} {:.5}", p[0], p[1], p[2], n[0], n[1], n[2], st[0], st[1]))
        };
        let key = |i: u32| vertex_row(&mesh.vertices[i as usize], false, opts.scale, opts).0.map(|x| (f64::from(x) * 1e4).round() as i64);
        let mut out = Vec::new();
        for t in mesh.indices.chunks_exact(3) {
            if key(t[0]) == key(t[1]) || key(t[1]) == key(t[2]) || key(t[0]) == key(t[2]) {
                continue;
            }
            out.push([row(t[0], false), row(t[1], false), row(t[2], false)]);
            if both_ways {
                out.push([row(t[0], true), row(t[2], true), row(t[1], true)]);
            }
        }
        out
    }

    /// The fourth number of an object's POINT_COUNTS line: its index count.
    fn index_count(s: &str) -> usize {
        let line = s.lines().find(|l| l.starts_with("POINT_COUNTS ")).unwrap();
        line.split(' ').nth(4).unwrap().parse().unwrap()
    }

    #[test]
    fn a_triangle_with_two_coincident_corners_at_the_printed_precision_is_not_written() {
        let proper = [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]];
        // Two corners the same; two corners 0.00001 m apart, under the 4
        // decimals the rows print; three corners in a line, all apart.
        let same = [[2.0, 0.0, 0.0], [2.0, 0.0, 0.0], [3.0, 1.0, 0.0]];
        let near = [[4.0, 0.0, 0.0], [4.00001, 0.0, 0.0], [5.0, 1.0, 0.0]];
        let line = [[6.0, 0.0, 0.0], [7.0, 0.0, 0.0], [8.0, 0.0, 0.0]];
        let two_sided = Material { double_sided: true, ..Default::default() };
        for (material, copies) in [(Material::default(), 1), (two_sided, 2)] {
            let s = write_obj8(&triangles(&[proper, same, near, line], material), &[0], &ObjOptions::default());
            // The proper triangle and the line are kept, each in every copy.
            assert_eq!(index_count(&s), 2 * 3 * copies, "{s}");
            assert_eq!(tris_lines(&s), [format!("TRIS 0 {}", 2 * 3 * copies)], "{s}");
        }
        // A mesh of nothing else draws nothing at all: it has no span.
        let s = write_obj8(&triangles(&[same, near], Material::default()), &[0], &ObjOptions::default());
        assert_eq!(index_count(&s), 0, "{s}");
        assert!(tris_lines(&s).is_empty(), "{s}");
    }

    #[test]
    fn a_mesh_whose_triangles_all_draw_nothing_writes_no_span() {
        let proper = [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]];
        let same = [[2.0, 0.0, 0.0], [2.0, 0.0, 0.0], [3.0, 1.0, 0.0]];
        let near = [[4.0, 0.0, 0.0], [4.00001, 0.0, 0.0], [5.0, 1.0, 0.0]];
        let no_zero_count = |s: &str| !s.lines().any(|l| l.starts_with("TRIS ") && l.ends_with(" 0"));
        let two_sided = Material { double_sided: true, ..Default::default() };
        for material in [Material::default(), two_sided] {
            let s = write_obj8(&triangles(&[same, near], material), &[0], &ObjOptions::default());
            assert!(tris_lines(&s).is_empty() && no_zero_count(&s), "{s}");
        }
        // Next to a mesh that draws, only that one has a span.
        let mut m = triangles(&[proper], Material::default());
        let mut dead = triangles(&[same, near], Material::default()).meshes.remove(0);
        dead.name = "dead".into();
        m.meshes.push(dead);
        let s = write_obj8(&m, &[0, 1], &ObjOptions::default());
        assert_eq!(tris_lines(&s), ["TRIS 0 3"], "{s}");
        // A first level of such meshes only is an empty first level: the
        // stand-in floor, as for a level with no meshes at all.
        let dead = triangles(&[same, near], Material::default());
        let far = model(2, Material { base_color: Some("a.dds".into()), ..Default::default() });
        let levels = |first: Vec<usize>| {
            write_obj8_lods(
                &[
                    LodPart { model: &dead, meshes: first, near: 0.0, far: 40.0 },
                    LodPart { model: &far, meshes: vec![0], near: 40.0, far: 400.0 },
                ],
                &ObjOptions::default(),
            )
        };
        let (of_dead, of_none) = (levels(vec![0]), levels(vec![]));
        assert_eq!(tris_lines(&of_none), ["TRIS 6 3", "TRIS 0 6"], "{of_none}");
        assert_eq!(tris_lines(&of_dead), tris_lines(&of_none), "{of_dead}");
        assert!(no_zero_count(&of_dead), "{of_dead}");
        // A later level of such meshes only is an empty level: its range alone.
        let near_level = model(1, Material::default());
        let s = write_obj8_lods(
            &[
                LodPart { model: &near_level, meshes: vec![0], near: 0.0, far: 40.0 },
                LodPart { model: &dead, meshes: vec![0], near: 40.0, far: 400.0 },
            ],
            &ObjOptions::default(),
        );
        assert!(s.ends_with("ATTR_LOD 40 400
") && no_zero_count(&s), "{s}");
    }

    #[test]
    fn a_draped_object_keeps_its_repeated_rows_and_coincident_corners() {
        // A quad whose vertex 4 repeats vertex 0, and a third triangle with
        // two corners the same: an ordinary object drops both, a draped one
        // is written as it always was.
        let mut m = quad(Material::default());
        let first = m.meshes[0].vertices[0];
        m.meshes[0].vertices.push(first);
        m.meshes[0].indices = vec![0, 1, 2, 0, 2, 3, 0, 4, 1];
        let plain = write_obj8(&m, &[0], &ObjOptions { scale: 1.0, ..Default::default() });
        assert!(plain.contains("POINT_COUNTS 4 0 0 6
") && tris_lines(&plain) == ["TRIS 0 6"], "{plain}");
        let draped = ObjOptions { scale: 1.0, draped: Some(DrapedLayer { group: "runways", offset: 2 }), ..Default::default() };
        let s = write_obj8(&m, &[0], &draped);
        assert!(s.contains("POINT_COUNTS 5 0 0 9
") && tris_lines(&s) == ["TRIS 0 9"], "{s}");
        assert_eq!(s.matches("
VT ").count(), 5, "{s}");
    }

    #[test]
    fn the_two_runs_of_a_mesh_with_a_floor_and_a_slab_drop_their_coincident_corners_alike() {
        // Nearly degenerate triangles have an area, so they are told apart
        // as floor (flat on the ground, facing up) and other like any: a floor
        // and a slab, each a proper triangle and one whose corners coincide
        // once printed (4e-5 m apart).
        let floor = [[0.0, 0.0, 0.0], [4.0, 0.0, 4.0], [0.0, 0.0, 4.0]];
        let floor_bad = [[10.0, 0.0, 0.0], [10.00004, 0.0, 4.0], [10.0, 0.0, 4.0]];
        let slab = [[0.0, 4.86, 0.0], [4.0, 4.86, 4.0], [0.0, 4.86, 4.0]];
        let slab_bad = [[10.0, 4.86, 0.0], [10.00004, 4.86, 4.0], [10.0, 4.86, 4.0]];
        let two_sided = Material { double_sided: true, ..Default::default() };
        for (material, copies) in [(Material::default(), 1), (two_sided, 2)] {
            let m = triangles(&[floor, floor_bad, slab, slab_bad], material);
            let s = write_obj8(&m, &[0], &ObjOptions::default());
            // The slab's run first, the floor's after, one triangle in each.
            let one = 3 * copies;
            assert_eq!(tris_lines(&s), [format!("TRIS 0 {one}"), format!("TRIS {one} {one}")], "{s}");
            assert_eq!(poly_os(&s), ["ATTR_poly_os 0", "ATTR_poly_os 1"], "{s}");
            assert_eq!(index_count(&s), 2 * one, "{s}");
        }
        // A floor left with no triangle: one run, no offset.
        let s = write_obj8(&triangles(&[floor_bad, slab], Material::default()), &[0], &ObjOptions::default());
        assert_eq!(tris_lines(&s), ["TRIS 0 3"], "{s}");
        assert_eq!(poly_os(&s), ["ATTR_poly_os 0"], "{s}");
    }

    /// A two-sided mesh whose rows repeat: vertices 3 and 4 are 0 and 2
    /// again; 6 and 7 print as 0 and 1 but for the sign of a zero and a
    /// texture coordinate under the fifth decimal; 8 is vertex 1 with another
    /// texture coordinate. Five rows differ.
    fn repeating_rows() -> Model {
        let v = |pos: [f32; 3], uv: [f32; 2]| Vertex { pos, normal: [0.0, 1.0, 0.0], uv };
        let mut m = model(0, Material { double_sided: true, ..Default::default() });
        m.meshes[0].vertices = vec![
            v([0.0, 0.0, 0.0], [0.0, 0.25]),
            v([1.0, 0.0, 0.0], [0.5, 0.25]),
            v([1.0, 0.0, 1.0], [0.5, 0.5]),
            v([0.0, 0.0, 0.0], [0.0, 0.25]),
            v([1.0, 0.0, 1.0], [0.5, 0.5]),
            v([0.0, 0.0, 1.0], [0.0, 0.5]),
            v([0.00001, 0.0, 0.0], [0.0, 0.25]),
            v([1.0, 0.0, 0.0], [0.5, 0.250001]),
            v([1.0, 0.0, 0.0], [0.5, 0.2501]),
        ];
        m.meshes[0].indices = vec![0, 1, 2, 3, 4, 5, 6, 7, 2, 8, 5, 3];
        m
    }

    #[test]
    fn identical_vertex_rows_of_a_mesh_are_written_once_and_the_triangles_keep_their_corners() {
        let (m, opts) = (repeating_rows(), scaled(1.0, 0.0));
        let s = write_obj8(&m, &[0], &opts);
        // Five rows as they are, five turned over; four triangles, both ways.
        assert!(s.contains("POINT_COUNTS 10 0 0 24\n"), "{s}");
        let (vt, _) = drawn(&s);
        assert_eq!(vt.len(), 10, "{s}");
        let front = vt.iter().filter(|r| r.1 == [0.0, 1.0, 0.0]).count();
        let turned = vt.iter().filter(|r| r.1 == [0.0, -1.0, 0.0]).count();
        assert_eq!((front, turned), (5, 5), "the turned copy keeps its own rows: {s}");
        let mut got: Vec<[String; 3]> = printed_runs(&s, 0).concat();
        let mut want = expected_triangles(&m, &opts, true);
        assert_eq!(want.len(), 8);
        got.sort();
        want.sort();
        assert_eq!(got, want, "{s}");
    }

    #[test]
    fn welded_rows_keep_the_stand_in_floor_and_the_two_runs_working() {
        // The stand-in floor: its three rows and index go after the welded
        // rows (10 of the far level's), at 10, 11 and 12.
        let (far, opts) = (repeating_rows(), scaled(1.0, 0.0));
        let near = model(1, Material::default());
        let s = write_obj8_lods(
            &[
                LodPart { model: &near, meshes: vec![], near: 0.0, far: 40.0 },
                LodPart { model: &far, meshes: vec![0], near: 40.0, far: 400.0 },
            ],
            &opts,
        );
        assert!(s.contains("POINT_COUNTS 13 0 0 27\n"), "{s}");
        assert_eq!(drawn(&s).0.len(), 13, "{s}");
        assert_eq!(&index_table(&s)[24..], [10, 11, 12], "{s}");
        let mut got: Vec<[String; 3]> = printed_runs(&s, 3).concat();
        let mut want = expected_triangles(&far, &opts, true);
        got.sort();
        want.sort();
        assert_eq!(got, want, "{s}");
        // A floor and a slab, two-sided: rows shared by the neighbouring
        // triangles of a run, both runs reading the one table per copy.
        let two_sided = Material { double_sided: true, ..Default::default() };
        let m = floor_and_slab(0.0, 4.86, two_sided);
        let s = write_obj8(&m, &[0], &opts);
        // Four rows each for the floor and the slab, ahead of the turned copy.
        assert!(s.contains("POINT_COUNTS 16 0 0 24\n"), "{s}");
        assert_eq!(tris_lines(&s), ["TRIS 0 12", "TRIS 12 12"], "{s}");
        assert_eq!(poly_os(&s), ["ATTR_poly_os 0", "ATTR_poly_os 1"], "{s}");
        let runs = printed_runs(&s, 0);
        let heights = |run: &Vec<[String; 3]>| run.iter().flatten().map(|r| r.split(' ').nth(1).unwrap().to_string()).collect::<Vec<_>>();
        assert!(heights(&runs[0]).iter().all(|y| y == "4.86000"), "the slab first: {s}");
        assert!(heights(&runs[1]).iter().all(|y| y == "0.00000"), "the floor after: {s}");
        let mut got = runs.concat();
        let mut want = expected_triangles(&m, &opts, true);
        got.sort();
        want.sort();
        assert_eq!(got, want, "{s}");
    }

    #[test]
    fn two_numbers_have_the_same_printed_integer_exactly_when_the_file_prints_them_alike() {
        // Ties (k + 0.5 steps, exact in binary), neighbours of a step, zeros
        // of either sign, and a spread of ordinary values.
        let mut xs: Vec<f32> = vec![0.0, -0.0, 0.00001, -0.00001, 0.00005, -0.00005, 0.00015, 0.03125, -0.03125, 0.09375, 1.0e-5, 123.456];
        xs.extend((0..400).map(|k| k as f32 / 32.0 - 6.0));
        xs.extend((0..400).map(|k| (k as f32 * 0.37).sin() * 1000.0 + k as f32 * 1.0e-5));
        for decimals in [4usize, 5] {
            let per_unit = 10f64.powi(decimals as i32);
            for &a in &xs {
                for &b in &xs {
                    // The printed numbers are the same (-0.0000 is 0.0000).
                    let alike = format!("{a:.decimals$}").parse::<f64>().unwrap() == format!("{b:.decimals$}").parse::<f64>().unwrap();
                    assert_eq!(printed_int(a, per_unit) == printed_int(b, per_unit), alike, "{a} and {b} at {decimals} decimals");
                }
            }
        }
    }
}
