//! How bright converted lights are.
//!
//! MSFS 2020 light intensities have no documented unit and are tiny: an apron
//! mast spills 450 cd from 25 m, a fifth of a lux on the ground, where
//! Laminar's own apron floods use 60,000 cd a lamp. Written straight as
//! X-Plane candela, masts light nothing. So a light that shines on a surface
//! is raised to the candela that puts [`GROUND_LUX`] on the brightest point
//! of that surface. The model's other lights (uplights, level lights) follow
//! its strongest raised light: they are raised by the same factor, and never
//! above it, so a model's lights keep their relative strength. Red markers
//! keep their own intensity, and a light that is already brighter keeps its
//! value.
//!
//! MSFS 2024's street and advanced lights give their intensity in candela
//! (the SDK: "This sets the intensity of the light, in candela"), the unit
//! X-Plane reads, so they are written as given: no floor, and they neither
//! lead nor follow the model's other lights. Banana Island's tower facades
//! carry hundreds of 1,000 cd accent lights 10 to 200 m up; raised to 100
//! lux on the ground under them they came out at up to 199,002 cd and
//! washed the West Bay purple at night.
//!
//! The surface is measured, not guessed from names: a ray from the light into
//! the model's own geometry finds the floor under an indoor lamp, and
//! otherwise the light shines on what its object stands on. A lamp array
//! with no body of its own hangs over another model's floors, so its lamps
//! are measured to at most one storey (see [`STOREY`]), unless it shares its
//! spot with the model whose floors they are (see [`light_levels_with`]).

use super::glb::{AlphaMode, LightPoint, Model};

/// Light on the brightest point of the lit surface, in lux. Laminar's apron
/// masts give 73 to 149 there.
const GROUND_LUX: f32 = 100.0;
/// A light higher than this above its surface, in metres, is a marker, not a
/// flood. Laminar's tallest mast is 36 m.
const MAX_FLOOD_HEIGHT: f32 = 45.0;
/// The smallest height used in the formula, in metres.
const MIN_HEIGHT: f32 = 0.5;
/// The greatest height used in the formula, in metres, for the lights of a
/// model with no lamp body and more than one light that lights the ground
/// (see [`lights_ground`]): one storey. Such a model
/// is a lamp array placed on its own (Zvartnots' 1,342 terminal lamps), and
/// the floors under its lamps belong to another model, so the ground 17 to
/// 25 m below is the wrong surface: measured to it, the array was raised 9.7
/// times (its lamps 25 m up 31 times) and drew as a flood. 100 lux at 4 m is
/// 1,600 cd straight down; a lamp MSFS made brighter keeps its value.
const STOREY: f32 = 4.0;
/// The smallest cosine `c` used in the formula, so narrow shallow beams are
/// not raised without limit.
const MIN_AIM: f32 = 0.5;
/// A spot lights the ground when its axis points at least this many degrees
/// below horizontal.
pub(crate) const GROUND_AIM: f32 = 10.0;
/// The most candela this rule gives a light; one that is already brighter
/// keeps its value.
const MAX_CD: f32 = 200_000.0;
/// The smallest glare billboard, in candela: Laminar's obstruction lights
/// use 500.
pub const GLARE_MIN_CD: f32 = 500.0;
/// The glow of a lamp head that glows by its own material and has no light
/// (see `obj8::head_glows`), in candela: Laminar's `town_tiny_light_omni`,
/// the billboard a user gave El Calafate's terminal roof lamps by hand, is
/// 500.
pub const HEAD_GLOW_CD: f32 = 500.0;
/// A spill light of at least this many candela makes its object a flood.
pub const FLOOD_CD: f32 = 5_000.0;
/// The smallest far draw distance of a flood, in metres: Laminar's masts
/// draw to 1,500 to 2,500 m.
pub const FLOOD_DRAW: f32 = 2_000.0;
/// Ray hits nearer than this, in metres, are the lamp's own housing.
const NEAR_SKIP: f32 = 0.3;
/// A surface of a lamp array's companion straight above one of its lights
/// counts as a roof only beyond this gap, in metres: nearer, it is the lamp's
/// own housing or the frame of the mast head it hangs from.
const ROOF_GAP: f32 = 1.0;
/// A ray hit counts only when |normal . beam| is at least this, so a beam
/// grazing its own pole is not blocked.
const FACING: f32 = 0.5;
/// A light is a red marker when its green and blue are each under this share
/// of its red. Obstruction lights in the packs reach 0.24; sodium floods
/// start at 0.38.
const MARKER_RED: f32 = 0.3;

/// The candela to write for each of `model.lights`, in order, for the model
/// drawn at `scale` and lifted `offset_y` metres above the ground; `None` for
/// a light not to be written (intensity 0 or less, or not a number).
pub fn light_levels(model: &Model, scale: f32, offset_y: f32) -> Vec<Option<f32>> {
    light_levels_with(model, scale, offset_y, &[])
}

/// [`light_levels`] for a model placed at the same spot, heading and scale
/// as others, its `companions`: each model and its `offset_y`. A lamp array
/// without a body (see [`is_lamp_array`]) is then measured against them
/// instead of being held to one storey: each light lights the nearest of
/// its own meshes, the companions' and the ground along its beam. A light
/// under a surface of one of them straight above it (more than [`ROOF_GAP`]
/// and within [`MAX_FLOOD_HEIGHT`]) is indoors and keeps the storey, whatever
/// floor lies under it; with open sky above it lights its floor or the
/// ground, as a mast's lamp does. MK Studios' Dusseldorf places each apron
/// mast twice, as a model with geometry and a lights-only model at the same
/// spot: held to a storey, its floods were written at 1,600 cd, 1 to 5 lux
/// on the apron. Zvartnots' terminal is ten models at the origin of its lamp
/// array: measured against one of them, three lamps in four found neither
/// floor nor roof. A model with a body, or with no companions, is measured
/// as by [`light_levels`].
pub fn light_levels_with(
    model: &Model,
    scale: f32,
    offset_y: f32,
    companions: &[(&Model, f32)],
) -> Vec<Option<f32>> {
    // A lamp array without a body lights floors of another model: no more
    // than a storey under its lamps (see STOREY), unless that model is
    // known. A single ground light without a body is a helper the pole rule
    // places, and keeps the ground, and so does a flood with markers or
    // beacons beside it, which light no ground.
    let array = is_lamp_array(model, scale, offset_y);
    let units = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    let companions: Vec<Companion> = companions
        .iter()
        .filter(|_| array)
        .map(|&(model, companion_y)| Companion {
            model,
            // The light's height in the companion's model, in its units: both
            // models share their origin and scale, not their height offset.
            shift: (offset_y - companion_y) / units,
            blockers: None,
            roofs: None,
        })
        .collect();
    levels(model, scale, offset_y, array, companions)
}

/// Whether a model drawn at `scale` and lifted `offset_y` metres is a lamp
/// array without a body: more than one written light that lights the ground
/// (see [`lights_ground`]) and no lamp body (see [`has_lamp_body`]).
pub(crate) fn is_lamp_array(model: &Model, scale: f32, offset_y: f32) -> bool {
    let written = |l: &&LightPoint| l.intensity.is_finite() && l.intensity > 0.0;
    let ground = model.lights.iter().filter(written).filter(|l| lights_ground(l)).count();
    ground > 1 && !has_lamp_body(model, scale, offset_y)
}

/// A model a lamp array shares its spot with (see [`light_levels_with`]).
struct Companion<'a> {
    model: &'a Model,
    /// Added to a light's y, in model units, gives its y in the companion's
    /// model.
    shift: f32,
    /// Its blocking triangles, built when the first light needs them.
    blockers: Option<Blockers>,
    /// All its triangles, glass and blended ones too (see
    /// [`Blockers::covers`]), built when the first light is tested for a
    /// roof.
    roofs: Option<Blockers>,
}

/// [`light_levels`] for the lamps the pole lights pass gathers from one pole
/// (see `crate::poles`): each was a single helper light standing on that pole,
/// so each is measured to the ground as alone, never as a lamp array, however
/// many share the pole.
pub(crate) fn pole_light_levels(model: &Model, scale: f32, offset_y: f32) -> Vec<Option<f32>> {
    levels(model, scale, offset_y, false, Vec::new())
}

/// [`light_levels`] for lights whose true strength nobody knows: the stock
/// MSFS lights the converter writes from its own table (see
/// `crate::stock_lights`). Each light's intensity is a nominal value, and
/// `full` times it is its full strength. A light that lights a surface is
/// written at the candela that puts [`GROUND_LUX`] on it, or at its full
/// strength when that is less: never brighter than the rule's ground light
/// under it, nor stronger than its own full strength. One that lights none
/// (higher than [`MAX_FLOOD_HEIGHT`], or aimed too shallow) keeps its
/// nominal value. Each light is measured alone and follows no other.
pub(crate) fn unknown_light_levels(model: &Model, scale: f32, offset_y: f32, full: f32) -> Vec<Option<f32>> {
    let scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    let mut blockers: Option<Blockers> = None;
    model
        .lights
        .iter()
        .map(|l| {
            let written = l.intensity.is_finite() && l.intensity > 0.0;
            written.then(|| match floor(model, &mut blockers, &mut [], l, scale, offset_y, false) {
                Some(floor) => floor.min(l.intensity * full),
                None => l.intensity,
            })
        })
        .collect()
}

/// [`light_levels`], its lights held to one storey when `array`, or measured
/// against the `companions` when there are any (see [`light_levels_with`]).
fn levels(
    model: &Model,
    scale: f32,
    offset_y: f32,
    array: bool,
    mut companions: Vec<Companion>,
) -> Vec<Option<f32>> {
    let scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    // Built when the first ground light needs it: most lit models have a
    // handful of triangles, but some lit buildings have 500,000.
    let mut blockers: Option<Blockers> = None;
    // Per written light: its intensity and, when it lights a surface, the
    // candela that puts GROUND_LUX on it (its floor).
    let mut lights: Vec<Option<(f32, Option<f32>)>> = Vec::with_capacity(model.lights.len());
    // Per light: the floor of a level wide beam (see [`wide_floor`]).
    let mut wide: Vec<Option<f32>> = Vec::with_capacity(model.lights.len());
    for l in &model.lights {
        if !l.intensity.is_finite() || l.intensity <= 0.0 {
            lights.push(None);
            wide.push(None);
            continue;
        }
        // A light given in candela needs no floor: it is written as given
        // (see the module comment).
        let floor = if l.candela {
            None
        } else {
            floor(model, &mut blockers, &mut companions, l, scale, offset_y, array)
        };
        lights.push(Some((l.intensity, floor)));
        wide.push(if l.candela { None } else { wide_floor(l, scale, offset_y) });
    }
    // The source: the strongest light the rule raises (on a tie, the one
    // raised highest). Each ground light has its own floor, so a lamp MSFS
    // already made bright cannot hold the model's floods down.
    let source = lights
        .iter()
        .flatten()
        .filter_map(|&(i, floor)| Some((i, floor.filter(|&f| f > i)?)))
        .max_by(|a, b| a.0.total_cmp(&b.0).then(a.1.total_cmp(&b.1)));
    lights
        .into_iter()
        .zip(&model.lights)
        .zip(wide)
        .map(|((l, light), wide)| {
            l.map(|(i, floor)| {
                let level = match (floor, source) {
                    // A red marker is seen by its glare and keeps its own
                    // intensity: following a stadium's floods it would light
                    // the ground red. A light given in candela is written as
                    // given and follows no other.
                    _ if light.candela || is_red_marker(light.color) => i,
                    (Some(floor), _) => i.max(floor),
                    // A light without a surface keeps its share of the source
                    // and ends no higher: high lights in a terminal of small
                    // lamps would otherwise reach the ceiling.
                    (None, Some((source_i, source_floor))) => i.max((i * (source_floor / source_i)).min(source_floor)),
                    (None, None) => i,
                };
                // A level wide beam has the floor of its own lowest ray, red
                // or not (see [`wide_floor`]); it never goes below the level
                // above.
                wide.map_or(level, |w| level.max(w))
            })
        })
        .collect()
}

/// The candela that puts [`GROUND_LUX`] on the ground where the lowest ray of
/// a level wide beam (see [`is_level_wide_beam`]) meets it, for a steady spill
/// light given with no unit (the caller leaves candela lights out): the ray
/// half a cone below the axis, the light's height over what its object stands
/// on held between [`MIN_HEIGHT`] and [`MAX_FLOOD_HEIGHT`], the cosine held to
/// [`MIN_AIM`] as in [`floor`]. Only a light within a [`STOREY`] of its stand
/// gets one (the highest figure is 1,600 cd, under [`FLOOD_CD`]); a higher
/// light keeps its own number. MSFS draws these
/// (a sign's splash light, a runway guard light) as light on the nearby
/// ground and no dot, so the written spill has to reach it. `None` for any
/// other light.
fn wide_floor(l: &LightPoint, scale: f32, offset_y: f32) -> Option<f32> {
    if !l.spill || l.flashing || !is_level_wide_beam(l) {
        return None;
    }
    let len = dot(l.dir, l.dir).sqrt();
    let axis_down = (-l.dir[1] / len).clamp(-1.0, 1.0).asin();
    let lowest = (axis_down + l.cone_deg.to_radians() / 2.0).min(std::f32::consts::FRAC_PI_2);
    let c = lowest.sin().max(MIN_AIM);
    let h = above_stand(l.pos[1] * scale, offset_y).max(MIN_HEIGHT);
    if h > STOREY {
        return None;
    }
    Some(GROUND_LUX * h * h / (c * c * c))
}
/// The candela that puts [`GROUND_LUX`] on the surface light `l` of `model`
/// lights, for the model drawn at `scale` (a positive number) and lifted
/// `offset_y` metres, measured to at most a storey when `array`, or against
/// its `companions` (see [`companion_drop`]); `None` when it lights no surface
/// (see [`aim`] and [`surface_drop`]).
fn floor(
    model: &Model,
    blockers: &mut Option<Blockers>,
    companions: &mut [Companion],
    l: &LightPoint,
    scale: f32,
    offset_y: f32,
    array: bool,
) -> Option<f32> {
    aim(l).and_then(|(aim, c)| {
        let h = match companions {
            [_, ..] if array => companion_drop(model, blockers, companions, l, aim, scale, offset_y)?,
            _ => {
                let h = surface_drop(model, blockers, l, aim, scale, offset_y)?;
                if array {
                    h.min(STOREY)
                } else {
                    h
                }
            }
        };
        // Inverse square law, times the cosine the steepest ray meets the
        // surface at.
        Some((GROUND_LUX * h * h / (c * c * c)).min(MAX_CD))
    })
}

/// Whether a light lights the ground by this rule: it spills, does not flash,
/// is not a red marker, and shines every way or points at least
/// [`GROUND_AIM`] below level.
pub(crate) fn lights_ground(l: &LightPoint) -> bool {
    aim(l).is_some()
}

/// A beam narrower than this, in degrees, is a signal lamp, not a wash of
/// light (see [`is_level_wide_beam`]).
const WIDE_BEAM: f32 = 40.0;

/// Whether a light's beam runs level (within [`GROUND_AIM`] of horizontal,
/// up or down) and is wide: a cone of [`WIDE_BEAM`] degrees or more but not
/// all the way round. Such a light lights the surfaces beside it (a sign's
/// splash light) and MSFS draws no point at the lamp for it.
pub(crate) fn is_level_wide_beam(l: &LightPoint) -> bool {
    if !(l.cone_deg >= WIDE_BEAM && l.cone_deg < 360.0) {
        return false;
    }
    let len = dot(l.dir, l.dir).sqrt();
    if !len.is_finite() || len <= 1e-6 {
        return false;
    }
    (l.dir[1] / len).abs() <= GROUND_AIM.to_radians().sin()
}

/// A triangle vertex drawn this far under the ground, in metres, still counts
/// as at the ground. Ground-level quads are drawn at exactly 0 (Sheremetyevo's
/// terminal D lights); the highest lit model with no body above its ground
/// reaches -0.64 m (Warsaw's DD_DL helper light).
const BURIED: f32 = 0.01;

/// Whether a model drawn at `scale` and lifted `offset_y` metres has a lamp
/// body: a triangle with a vertex at or above the ground it stands on (within
/// [`BURIED`]). A model with no triangles has none, and so has one whose only
/// mesh lies under its ground: Wellington's helper floods carry a flat sheet
/// 28 to 114 m under their light, which nobody sees.
pub(crate) fn has_lamp_body(model: &Model, scale: f32, offset_y: f32) -> bool {
    let scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    model.meshes.iter().any(|m| {
        m.indices
            .chunks_exact(3)
            .flatten()
            .filter_map(|&i| m.vertices.get(i as usize))
            .any(|v| v.pos[1] * scale + offset_y >= -BURIED)
    })
}

/// Where a light that may light a surface aims (a unit vector in model space)
/// and the cosine `c` of the steepest ray in its cone; `None` for a
/// glare-only, red, level or upward light. A light shining every way is taken
/// to light the ground straight under it.
fn aim(l: &LightPoint) -> Option<([f32; 3], f32)> {
    if !l.spill || l.flashing || is_red_marker(l.color) {
        return None;
    }
    if l.cone_deg >= 360.0 {
        return Some(([0.0, -1.0, 0.0], 1.0));
    }
    let len = dot(l.dir, l.dir).sqrt();
    if !len.is_finite() || len <= 1e-6 {
        return None;
    }
    let dir = l.dir.map(|c| c / len);
    if dir[1] > -GROUND_AIM.to_radians().sin() {
        return None;
    }
    // The brightest lit point is under the steepest ray: straight under the
    // lamp when the cone holds the straight-down ray, else the cone's edge
    // nearest it. Measured on its axis, a wide beam aimed shallow is raised
    // until the ground under the mast is far too bright (320 lux a lamp
    // under Sharjah's poles).
    let from_down = (-dir[1]).clamp(-1.0, 1.0).acos();
    let half_cone = l.cone_deg.clamp(0.0, 360.0).to_radians() / 2.0;
    Some((dir, (from_down - half_cone).max(0.0).cos().max(MIN_AIM)))
}

/// Whether a light is red (see [`MARKER_RED`]). Red is the colour of
/// obstruction lights, which are there to be seen, not to light the ground: a
/// tower whose only light is a red lamp 38 m up would otherwise become a red
/// floodlight. A red marker lights no surface and keeps its intensity.
pub(crate) fn is_red_marker(color: [f32; 3]) -> bool {
    let [r, g, b] = color;
    r > 0.0 && g < MARKER_RED * r && b < MARKER_RED * r
}

/// The height in metres over the plane a model stands on of a point `y`
/// metres above the model's origin (scaled), for the model lifted
/// `offset_y` metres. A model placed above the ground with the point 1 m or
/// more above its origin stands on that plane (a pole on an upper floor);
/// otherwise the plane is the ground (a bare light hung in the air by its
/// placement).
pub(crate) fn above_stand(y: f32, offset_y: f32) -> f32 {
    if offset_y > 0.0 && y >= 1.0 {
        y
    } else {
        y + offset_y
    }
}

/// The height in metres of a light above the surface its beam lights, at
/// least [`MIN_HEIGHT`]; `None` above [`MAX_FLOOD_HEIGHT`]. The surface is the
/// nearer of the model's own geometry along the beam and what the object
/// stands on.
fn surface_drop(
    model: &Model,
    blockers: &mut Option<Blockers>,
    l: &LightPoint,
    aim: [f32; 3],
    scale: f32,
    offset_y: f32,
) -> Option<f32> {
    let stand = above_stand(l.pos[1] * scale, offset_y);
    let own = drop_onto(model, blockers, l.pos, aim, scale, stand);
    let h = own.map_or(stand, |own| own.min(stand)).max(MIN_HEIGHT);
    (h <= MAX_FLOOD_HEIGHT).then_some(h)
}

/// How far in metres the beam from `from` (model units) along the unit `aim`
/// drops to the first surface of `model` it meets, drawn at `scale`, for a
/// light `stand` metres over what its object stands on; `None` when it meets
/// none before that surface or the flood height.
fn drop_onto(
    model: &Model,
    blockers: &mut Option<Blockers>,
    from: [f32; 3],
    aim: [f32; 3],
    scale: f32,
    stand: f32,
) -> Option<f32> {
    // Metres of drop per model unit along the beam. Hits lower than the
    // stand-on surface or the flood height cannot be the lit surface, so the
    // ray stops there.
    let drop = -aim[1] * scale;
    let (near, far) = (NEAR_SKIP / scale, stand.min(MAX_FLOOD_HEIGHT) / drop);
    if far <= near || far.is_nan() || model.meshes.is_empty() {
        return None;
    }
    let blockers = blockers.get_or_insert_with(|| Blockers::new(model));
    blockers.first_hit(from, aim, near, far).map(|t| t * drop)
}

/// [`surface_drop`] for a light of a lamp array measured against its
/// `companions` (see [`light_levels_with`]): the nearest of the model's own
/// surface, the companions' and the ground along its beam. A light with a
/// surface of one of them straight above it, more than [`ROOF_GAP`] and
/// within [`MAX_FLOOD_HEIGHT`], is indoors: held to one storey (see
/// [`STOREY`]) whatever lies below it. A glass or blended surface lets the
/// beam through but is a roof all the same. Zvartnots' terminal lamps hang
/// 7 to 25 m over its floors, some under its glass atrium roof: measured to
/// the floors, 376 of its 1,342 lamps rose to 5,000 cd or more and the array
/// drew as a flood, the frame-rate cost the storey limit was made to stop.
fn companion_drop(
    model: &Model,
    blockers: &mut Option<Blockers>,
    companions: &mut [Companion],
    l: &LightPoint,
    aim: [f32; 3],
    scale: f32,
    offset_y: f32,
) -> Option<f32> {
    let stand = above_stand(l.pos[1] * scale, offset_y);
    let own = drop_onto(model, blockers, l.pos, aim, scale, stand);
    let from = |c: &Companion| [l.pos[0], l.pos[1] + c.shift, l.pos[2]];
    let theirs = companions
        .iter_mut()
        .filter_map(|c| {
            let at = from(c);
            drop_onto(c.model, &mut c.blockers, at, aim, scale, stand)
        })
        .reduce(f32::min);
    let h = [own, theirs].into_iter().flatten().fold(stand, f32::min).max(MIN_HEIGHT);
    if h > MAX_FLOOD_HEIGHT {
        return None;
    }
    if h <= STOREY {
        return Some(h);
    }
    let roofed = companions.iter_mut().any(|c| {
        if c.model.meshes.is_empty() {
            return false;
        }
        let (near, far) = (ROOF_GAP / scale, MAX_FLOOD_HEIGHT / scale);
        let (at, model) = (from(c), c.model);
        let roofs = c.roofs.get_or_insert_with(|| Blockers::covers(model));
        roofs.first_hit(at, [0.0, 1.0, 0.0], near, far).is_some()
    });
    Some(if roofed { STOREY } else { h })
}

/// Triangles a leaf box holds at most.
const LEAF: usize = 8;

/// Barycentric slack, so a beam onto the edge two triangles share hits one of
/// them.
const EDGE: f32 = 1e-5;

/// Box padding in model units, so rounding in the box test cannot lose a hit
/// on a box's face.
const PAD: f32 = 1e-3;

/// The triangles of a model that stop a beam (neither blended nor glass), in
/// a hierarchy of boxes, so a ray visits only the few boxes along it: lit
/// models reach 500,000 triangles with several hundred lights.
struct Blockers {
    tris: Vec<[[f32; 3]; 3]>,
    nodes: Vec<Node>,
}

/// A box of the hierarchy. A leaf holds `count` triangles from `first`; an
/// inner box (`count` 0) has its children at the next index and at `first`.
struct Node {
    lo: [f32; 3],
    hi: [f32; 3],
    first: u32,
    count: u32,
}

impl Blockers {
    fn new(model: &Model) -> Self {
        Self::of(model, false)
    }

    /// All the triangles of a model, glass and blended ones too: what covers
    /// a light from the sky, though a beam passes through some of them.
    fn covers(model: &Model) -> Self {
        Self::of(model, true)
    }

    /// The triangles of `model`, its glass and blended ones only when
    /// `see_through`.
    fn of(model: &Model, see_through: bool) -> Self {
        let mut tris = Vec::new();
        for mesh in &model.meshes {
            let clear = model
                .materials
                .get(mesh.material)
                .is_some_and(|m| m.glass || m.alpha == AlphaMode::Blend);
            if clear && !see_through {
                continue;
            }
            let at = |i: u32| mesh.vertices.get(i as usize).map(|v| v.pos);
            for t in mesh.indices.chunks_exact(3) {
                if let (Some(a), Some(b), Some(c)) = (at(t[0]), at(t[1]), at(t[2])) {
                    tris.push([a, b, c]);
                }
            }
        }
        let mut nodes = Vec::with_capacity(2 * tris.len() / LEAF + 1);
        if !tris.is_empty() {
            build(&mut tris, 0, &mut nodes);
        }
        Blockers { tris, nodes }
    }

    /// How far along the ray from `from` along the unit `aim` it first meets
    /// a triangle facing it (see [`FACING`]), in model units, counting only
    /// hits farther than `near` and no farther than `far`.
    fn first_hit(&self, from: [f32; 3], aim: [f32; 3], near: f32, far: f32) -> Option<f32> {
        // A zero component would make 0 * infinity in the box test.
        let inv = aim.map(|c| 1.0 / if c == 0.0 { 1e-30 } else { c });
        let mut best: Option<f32> = None;
        let mut stack = vec![0usize];
        while let Some(n) = stack.pop() {
            let Some(node) = self.nodes.get(n) else { continue };
            let reach = best.unwrap_or(far);
            if !crosses(node, from, inv, near, reach) {
                continue;
            }
            if node.count == 0 {
                stack.push(node.first as usize);
                stack.push(n + 1);
                continue;
            }
            let start = node.first as usize;
            for tri in &self.tris[start..start + node.count as usize] {
                if let Some(t) = hit(tri, from, aim).filter(|&t| t > near && t <= best.unwrap_or(far)) {
                    best = Some(t);
                }
            }
        }
        best
    }
}

/// Add the box of `tris` (which start at `first` in the whole list) and the
/// boxes under it, splitting at the median along the box's longest side.
fn build(tris: &mut [[[f32; 3]; 3]], first: usize, nodes: &mut Vec<Node>) {
    let (mut lo, mut hi) = ([f32::INFINITY; 3], [f32::NEG_INFINITY; 3]);
    for p in tris.iter().flatten() {
        for k in 0..3 {
            lo[k] = lo[k].min(p[k]);
            hi[k] = hi[k].max(p[k]);
        }
    }
    let at = nodes.len();
    nodes.push(Node {
        lo: lo.map(|c| c - PAD),
        hi: hi.map(|c| c + PAD),
        first: first as u32,
        count: tris.len() as u32,
    });
    if tris.len() <= LEAF {
        return;
    }
    let axis = (0..3).max_by(|&a, &b| (hi[a] - lo[a]).total_cmp(&(hi[b] - lo[b]))).unwrap_or(0);
    let mid = tris.len() / 2;
    let centre = |t: &[[f32; 3]; 3]| t[0][axis] + t[1][axis] + t[2][axis];
    tris.select_nth_unstable_by(mid, |a, b| centre(a).total_cmp(&centre(b)));
    let (left, right) = tris.split_at_mut(mid);
    build(left, first, nodes);
    nodes[at].first = nodes.len() as u32;
    nodes[at].count = 0;
    build(right, first + mid, nodes);
}

/// Whether the ray from `from` with inverse direction `inv` passes through a
/// box between `near` and `far` along it.
fn crosses(node: &Node, from: [f32; 3], inv: [f32; 3], near: f32, far: f32) -> bool {
    let (mut t0, mut t1) = (near, far);
    for k in 0..3 {
        let a = (node.lo[k] - from[k]) * inv[k];
        let b = (node.hi[k] - from[k]) * inv[k];
        t0 = t0.max(a.min(b));
        t1 = t1.min(a.max(b));
    }
    t0 <= t1
}

/// How far along the ray from `from` along the unit `aim` it meets a triangle
/// that faces it (|normal . aim| at least [`FACING`], from either side), by
/// Moller and Trumbore's test.
fn hit(tri: &[[f32; 3]; 3], from: [f32; 3], aim: [f32; 3]) -> Option<f32> {
    let [a, b, c] = *tri;
    let (e1, e2) = (sub(b, a), sub(c, a));
    let p = cross(aim, e2);
    // `det` is -(aim . (e1 x e2)), the facing test scaled by the normal's
    // length; zero for a triangle without area.
    let det = dot(e1, p);
    let n = cross(e1, e2);
    if det == 0.0 || det.abs() < FACING * dot(n, n).sqrt() {
        return None;
    }
    let inv = 1.0 / det;
    let s = sub(from, a);
    let u = dot(s, p) * inv;
    let q = cross(s, e1);
    let v = dot(aim, q) * inv;
    if !(u >= -EDGE && v >= -EDGE && u + v <= 1.0 + EDGE) {
        return None;
    }
    Some(dot(e2, q) * inv)
}

fn sub(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model3d::glb::{Material, Mesh, Vertex};

    fn spot(pos: [f32; 3], dir: [f32; 3], intensity: f32) -> LightPoint {
        LightPoint {
            pos,
            dir,
            color: [1.0; 3],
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

    /// A spot `y` metres up, pointing straight down.
    fn down(y: f32, intensity: f32) -> LightPoint {
        spot([0.0, y, 0.0], [0.0, -1.0, 0.0], intensity)
    }

    fn lit(lights: Vec<LightPoint>) -> Model {
        Model {
            lights,
            ..Default::default()
        }
    }

    /// Lights with a lamp body: a small quad on the ground 50 m aside, off
    /// every beam, so they are measured to the ground as a mast's are (a
    /// model of several lights without a body is a lamp array, held to a
    /// storey).
    fn mast(lights: Vec<LightPoint>) -> Model {
        let foot = [[50.0, 0.0, -0.5], [51.0, 0.0, -0.5], [51.0, 0.0, 0.5], [50.0, 0.0, 0.5]];
        quads(lights, vec![(foot, Material::default())])
    }

    /// A model of quads (corners in order round each), one mesh each.
    fn quads(lights: Vec<LightPoint>, quads: Vec<([[f32; 3]; 4], Material)>) -> Model {
        let mut m = lit(lights);
        for (corners, material) in quads {
            m.meshes.push(Mesh {
                material: m.materials.len(),
                vertices: corners
                    .iter()
                    .map(|&pos| Vertex {
                        pos,
                        ..Default::default()
                    })
                    .collect(),
                indices: vec![0, 1, 2, 0, 2, 3],
                ..Default::default()
            });
            m.materials.push(material);
        }
        m
    }

    /// A level square `half` metres each way from the origin, `y` metres up,
    /// its normal pointing down.
    fn level(y: f32, half: f32) -> [[f32; 3]; 4] {
        [[-half, y, -half], [half, y, -half], [half, y, half], [-half, y, half]]
    }

    /// [`level`] wound the other way, its normal pointing up.
    fn level_up(y: f32, half: f32) -> [[f32; 3]; 4] {
        [[-half, y, -half], [-half, y, half], [half, y, half], [half, y, -half]]
    }

    /// A spot `y` metres up with the given axis and full cone.
    fn aimed(y: f32, dir: [f32; 3], cone_deg: f32, intensity: f32) -> LightPoint {
        LightPoint {
            cone_deg,
            ..spot([0.0, y, 0.0], dir, intensity)
        }
    }

    /// A spot 20 m up pointing straight up.
    fn up(intensity: f32) -> LightPoint {
        spot([0.0, 20.0, 0.0], [0.0, 1.0, 0.0], intensity)
    }

    /// A light shining every way, `y` metres up.
    fn omni(y: f32, color: [f32; 3], intensity: f32) -> LightPoint {
        LightPoint {
            cone_deg: 360.0,
            color,
            ..down(y, intensity)
        }
    }

    /// An axis 72.5 degrees from straight down (17.5 below horizontal).
    const SHALLOW: [f32; 3] = [0.953939, -0.3, 0.0];

    #[track_caller]
    fn assert_levels(got: Vec<Option<f32>>, want: &[Option<f32>]) {
        let same = got.len() == want.len()
            && got.iter().zip(want).all(|(g, w)| match (g, w) {
                (Some(g), Some(w)) => (g - w).abs() <= w.abs() * 1e-4,
                (None, None) => true,
                _ => false,
            });
        assert!(same, "got {got:?}, want {want:?}");
    }

    #[test]
    fn a_mast_spot_is_raised_to_its_floor() {
        // 100 lux 20 m straight down: 100 * 20^2.
        assert_levels(light_levels(&lit(vec![down(20.0, 100.0)]), 1.0, 0.0), &[Some(40000.0)]);
    }

    #[test]
    fn a_wide_aimed_spot_is_measured_under_the_lamp() {
        // The axis is 36.9 degrees from straight down, and the 120 degree cone
        // holds the straight-down ray: the brightest point is under the lamp.
        let l = aimed(20.0, [0.6, -0.8, 0.0], 120.0, 100.0);
        assert_levels(light_levels(&lit(vec![l]), 1.0, 0.0), &[Some(40000.0)]);
    }

    #[test]
    fn a_narrow_aimed_spot_is_measured_along_its_steepest_ray() {
        // A 30 degree cone: its steepest ray is 36.9 - 15 = 21.9 degrees from
        // straight down (cos 0.928), so 100 * 20^2 / 0.928^3, about 50,047.
        let l = aimed(20.0, [0.6, -0.8, 0.0], 30.0, 100.0);
        let c = (0.8_f32.acos() - 15_f32.to_radians()).cos();
        assert_levels(light_levels(&lit(vec![l]), 1.0, 0.0), &[Some(40000.0 / c.powi(3))]);
    }

    #[test]
    fn a_light_of_unknown_strength_is_written_at_its_floor_up_to_its_full_strength() {
        // Nominal 4,500 cd, full strength ten times that, 45,000 cd: 100 lux
        // from 10 m is 10,000 cd and from 4 m 1,600 cd, while from 30 m the
        // floor (90,000 cd) is more than its full strength.
        let half = |intensity| lit(vec![aimed(0.0, [0.0, -1.0, 0.0], 180.0, intensity)]);
        assert_levels(unknown_light_levels(&half(4_500.0), 1.0, 10.0, 10.0), &[Some(10_000.0)]);
        assert_levels(unknown_light_levels(&half(4_500.0), 1.0, 4.0, 10.0), &[Some(1_600.0)]);
        assert_levels(unknown_light_levels(&half(4_500.0), 1.0, 30.0, 10.0), &[Some(45_000.0)]);
        // Full strength 4,800 cd: held to it from 10 m, not from 4 m.
        assert_levels(unknown_light_levels(&half(480.0), 1.0, 10.0, 10.0), &[Some(4_800.0)]);
        assert_levels(unknown_light_levels(&half(480.0), 1.0, 4.0, 10.0), &[Some(1_600.0)]);
        // Never more than the floor, however strong: the rule for known
        // lights keeps a brighter one.
        assert_levels(unknown_light_levels(&half(1_000_000.0), 1.0, 10.0, 10.0), &[Some(10_000.0)]);
        assert_levels(light_levels(&half(1_000_000.0), 1.0, 10.0), &[Some(1_000_000.0)]);
        // Tilted, the straight-down ray is still in the half sphere.
        let tilted = lit(vec![aimed(0.0, [0.6, -0.8, 0.0], 180.0, 4_500.0)]);
        assert_levels(unknown_light_levels(&tilted, 1.0, 10.0, 10.0), &[Some(10_000.0)]);
    }

    #[test]
    fn a_light_of_unknown_strength_over_no_surface_keeps_its_nominal_value() {
        let half = |dir, intensity| lit(vec![aimed(0.0, dir, 180.0, intensity)]);
        // Higher than a flood, aimed too shallow (5.7 degrees below level),
        // or up.
        assert_levels(unknown_light_levels(&half([0.0, -1.0, 0.0], 4_500.0), 1.0, 46.0, 10.0), &[Some(4_500.0)]);
        assert_levels(unknown_light_levels(&half([0.995, -0.1, 0.0], 4_500.0), 1.0, 10.0, 10.0), &[Some(4_500.0)]);
        assert_levels(unknown_light_levels(&half([0.0, 1.0, 0.0], 480.0), 1.0, 10.0, 10.0), &[Some(480.0)]);
        // A dead light is not written.
        assert_levels(unknown_light_levels(&half([0.0, -1.0, 0.0], 0.0), 1.0, 10.0, 10.0), &[None]);
    }

    #[test]
    fn a_light_above_its_floor_is_unchanged() {
        assert_levels(light_levels(&lit(vec![down(20.0, 50000.0)]), 1.0, 0.0), &[Some(50000.0)]);
    }

    #[test]
    fn dead_lights_are_dropped() {
        let m = lit([0.0, -23.0, f32::INFINITY, f32::NAN].map(|i| down(20.0, i)).to_vec());
        assert_levels(light_levels(&m, 1.0, 0.0), &[None, None, None, None]);
    }

    #[test]
    fn every_ground_light_reaches_its_own_floor() {
        // The white lamp shining every way 21 m up lights the ground too:
        // 100 * 21^2.
        let m = mast(vec![down(20.0, 100.0), omni(21.0, [1.0; 3], 1.0)]);
        assert_levels(light_levels(&m, 1.0, 0.0), &[Some(40000.0), Some(44100.0)]);
    }

    #[test]
    fn a_bright_indoor_lamp_does_not_hold_the_floods_down() {
        // The lamp 3 m above its floor (100 * 3^2 = 900 cd would do) is the
        // brightest light and is not raised; the flood beside the floor still
        // reaches 100 * 25^2.
        let flood = spot([20.0, 25.0, 0.0], [0.0, -1.0, 0.0], 180.0);
        let m = quads(vec![down(13.0, 5000.0), flood], vec![(level(10.0, 5.0), Material::default())]);
        assert_levels(light_levels(&m, 1.0, 0.0), &[Some(5000.0), Some(62500.0)]);
    }

    #[test]
    fn unraised_ground_lights_give_no_factor() {
        let m = quads(vec![down(13.0, 5000.0), up(5.0)], vec![(level(10.0, 5.0), Material::default())]);
        assert_levels(light_levels(&m, 1.0, 0.0), &[Some(5000.0), Some(5.0)]);
    }

    #[test]
    fn ties_go_to_the_greatest_floor() {
        // Both floods are raised from 100, the one 20 m up 400 times and the
        // one 10 m up 100 times; the uplight follows the higher floor.
        let m = mast(vec![down(20.0, 100.0), down(10.0, 100.0), up(1.0)]);
        assert_levels(light_levels(&m, 1.0, 0.0), &[Some(40000.0), Some(10000.0), Some(400.0)]);
        let m = mast(vec![down(10.0, 100.0), down(20.0, 100.0), up(1.0)]);
        assert_levels(light_levels(&m, 1.0, 0.0), &[Some(10000.0), Some(40000.0), Some(400.0)]);
    }

    #[test]
    fn an_indoor_lamp_is_measured_to_its_floor() {
        // 3 m above the floor: 100 * 3^2.
        let m = quads(vec![down(13.0, 2.0)], vec![(level(10.0, 50.0), Material::default())]);
        assert_levels(light_levels(&m, 1.0, 0.0), &[Some(900.0)]);
    }

    #[test]
    fn a_floor_facing_up_is_measured_too() {
        let m = quads(vec![down(13.0, 2.0)], vec![(level_up(10.0, 50.0), Material::default())]);
        assert_levels(light_levels(&m, 1.0, 0.0), &[Some(900.0)]);
    }

    #[test]
    fn the_ray_is_measured_in_scaled_metres() {
        // 1.5 model units above the floor at scale 2 is 3 m: 100 * 3^2.
        let m = quads(vec![down(6.5, 2.0)], vec![(level(5.0, 50.0), Material::default())]);
        assert_levels(light_levels(&m, 2.0, 0.0), &[Some(900.0)]);
    }

    #[test]
    fn a_blended_surface_does_not_block() {
        // The ground 13 m down is lit: 100 * 13^2. Glass lets the beam
        // through too, blended or not.
        for material in [
            Material {
                alpha: AlphaMode::Blend,
                ..Default::default()
            },
            Material {
                glass: true,
                ..Default::default()
            },
        ] {
            let m = quads(vec![down(13.0, 2.0)], vec![(level(10.0, 50.0), material)]);
            assert_levels(light_levels(&m, 1.0, 0.0), &[Some(16900.0)]);
        }
    }

    #[test]
    fn a_grazing_wall_does_not_block() {
        // The beam meets the wall 74 degrees from its normal (cos 0.28), so the
        // ground 20 m down is lit; the 120 degree cone holds the straight-down
        // ray: 100 * 20^2.
        let wall = [[1.5, 0.0, -50.0], [1.5, 0.0, 50.0], [1.5, 30.0, 50.0], [1.5, 30.0, -50.0]];
        let l = spot([0.0, 20.0, 0.0], [0.28, -0.96, 0.0], 100.0);
        let m = quads(vec![l], vec![(wall, Material::default())]);
        assert_levels(light_levels(&m, 1.0, 0.0), &[Some(40000.0)]);
    }

    #[test]
    fn a_lamp_housing_does_not_block_its_beam() {
        // The housing 0.2 m under the lamp is passed over, and the floor
        // 10 m down is lit: 100 * 10^2.
        let m = quads(
            vec![down(20.0, 100.0)],
            vec![(level(19.8, 0.5), Material::default()), (level(10.0, 50.0), Material::default())],
        );
        assert_levels(light_levels(&m, 1.0, 0.0), &[Some(10000.0)]);
    }

    #[test]
    fn the_housing_distance_is_measured_after_scale() {
        // 0.2 model units under the lamp is 0.4 m at scale 2, beyond the
        // housing: that is the lit surface, 0.4 m held to 0.5 m, whose floor
        // (100 * 0.5^2 = 25 cd) is under the lamp's own 100.
        let m = quads(vec![down(5.0, 100.0)], vec![(level(4.8, 0.5), Material::default())]);
        assert_levels(light_levels(&m, 2.0, 0.0), &[Some(100.0)]);
        // At scale 1 it is 0.2 m, passed over: the ground 10 m down is lit.
        let m = quads(vec![down(10.0, 100.0)], vec![(level(9.8, 0.5), Material::default())]);
        assert_levels(light_levels(&m, 1.0, 0.0), &[Some(10000.0)]);
    }

    #[test]
    fn a_pole_placed_above_the_ground_stands_on_its_origin() {
        // Placed 13 m up (on an upper floor), its lamp 4 m above its base:
        // 100 * 4^2.
        assert_levels(light_levels(&lit(vec![down(4.0, 50.0)]), 1.0, 13.0), &[Some(1600.0)]);
    }

    #[test]
    fn a_hung_light_shines_on_the_ground() {
        // A bare light at its origin, raised 10 m by its placement: 100 * 10^2.
        assert_levels(light_levels(&lit(vec![down(0.0, 30.0)]), 1.0, 10.0), &[Some(10000.0)]);
    }

    #[test]
    fn a_light_too_high_is_not_a_flood() {
        assert_levels(light_levels(&lit(vec![down(60.0, 100.0)]), 1.0, 0.0), &[Some(100.0)]);
    }

    #[test]
    fn a_narrow_shallow_beam_is_limited() {
        // A 10 degree cone 72.5 degrees from straight down: its steepest ray
        // is 67.5 degrees off (cos 0.38), held to 0.5: 100 * 10^2 / 0.5^3.
        let l = aimed(10.0, SHALLOW, 10.0, 10.0);
        assert_levels(light_levels(&lit(vec![l]), 1.0, 0.0), &[Some(80000.0)]);
    }

    #[test]
    fn a_wide_shallow_beam_is_measured_under_the_lamp() {
        // A 180 degree cone holds the straight-down ray: 100 * 10^2.
        let l = aimed(10.0, SHALLOW, 180.0, 10.0);
        assert_levels(light_levels(&lit(vec![l]), 1.0, 0.0), &[Some(10000.0)]);
    }

    #[test]
    fn the_ceiling_holds() {
        // 100 * 44^2 / 0.5^3 would be 1,548,800 cd.
        let l = aimed(44.0, SHALLOW, 10.0, 10.0);
        assert_levels(light_levels(&lit(vec![l]), 1.0, 0.0), &[Some(200000.0)]);
    }

    #[test]
    fn a_spot_lights_the_ground_from_ten_degrees_below_level() {
        let below = |deg: f32| {
            let r = deg.to_radians();
            aimed(10.0, [r.cos(), -r.sin(), 0.0], 20.0, 10.0)
        };
        // 5 degrees below horizontal lights no surface, and nothing else does.
        assert_levels(light_levels(&lit(vec![below(5.0)]), 1.0, 0.0), &[Some(10.0)]);
        // 15 degrees lights the ground: its steepest ray is 65 degrees from
        // straight down (cos 0.42), held to 0.5: 100 * 10^2 / 0.5^3.
        assert_levels(light_levels(&lit(vec![below(15.0)]), 1.0, 0.0), &[Some(80000.0)]);
    }

    #[test]
    fn a_light_shining_every_way_lights_the_ground_under_it() {
        // Whatever its axis: 100 * 10^2.
        let l = LightPoint {
            dir: [1.0, 0.0, 0.0],
            ..omni(10.0, [1.0; 3], 1.0)
        };
        assert_levels(light_levels(&lit(vec![l]), 1.0, 0.0), &[Some(10000.0)]);
    }

    #[test]
    fn an_upward_light_is_scaled_with_its_model() {
        // The flood is raised 400 times, and so is the uplight.
        let m = mast(vec![down(20.0, 100.0), up(5.0)]);
        assert_levels(light_levels(&m, 1.0, 0.0), &[Some(40000.0), Some(2000.0)]);
    }

    #[test]
    fn a_light_without_a_surface_never_passes_the_source() {
        // The flood 20 m up is raised 400 times, to 40,000 cd: an uplight
        // follows by that factor but ends no higher, unless brighter already.
        let m = mast(vec![down(20.0, 100.0), up(500.0)]);
        assert_levels(light_levels(&m, 1.0, 0.0), &[Some(40000.0), Some(40000.0)]);
        let m = mast(vec![down(20.0, 100.0), up(50000.0)]);
        assert_levels(light_levels(&m, 1.0, 0.0), &[Some(40000.0), Some(50000.0)]);
        // Istanbul's terminal: lamps 2 m up raised 133 times to 400 cd, and a
        // light 100 m up (no surface) held to them, so it keeps its 2,000.
        let m = mast(vec![down(2.0, 3.0), down(100.0, 2000.0)]);
        assert_levels(light_levels(&m, 1.0, 0.0), &[Some(400.0), Some(2000.0)]);
    }

    #[test]
    fn glare_only_lights_are_scaled_with_their_model() {
        let flare = LightPoint {
            spill: false,
            ..down(20.0, 2.0)
        };
        let m = mast(vec![down(20.0, 100.0), flare]);
        assert_levels(light_levels(&m, 1.0, 0.0), &[Some(40000.0), Some(800.0)]);
    }

    #[test]
    fn scale_counts_in_the_height() {
        assert_levels(light_levels(&lit(vec![down(10.0, 10.0)]), 2.0, 0.0), &[Some(40000.0)]);
    }

    /// `l` as its source gives it: in candela.
    fn candela(l: LightPoint) -> LightPoint {
        LightPoint { candela: true, ..l }
    }

    #[test]
    fn a_light_given_in_candela_keeps_its_value() {
        // The same flood 20 m up: a macro light is raised to 40,000 cd, a
        // street light stays at its 100.
        assert_levels(light_levels(&mast(vec![down(20.0, 100.0)]), 1.0, 0.0), &[Some(40000.0)]);
        assert_levels(light_levels(&mast(vec![candela(down(20.0, 100.0))]), 1.0, 0.0), &[Some(100.0)]);
        // Banana Island's Tornado Tower: a purple 1,000 cd accent light
        // shining every way 40 m up, raised to 160,000 as a macro light.
        let accent = omni(40.0, [0.6, 0.06, 0.9], 1000.0);
        assert_levels(light_levels(&lit(vec![accent.clone()]), 1.0, 0.0), &[Some(160000.0)]);
        assert_levels(light_levels(&lit(vec![candela(accent)]), 1.0, 0.0), &[Some(1000.0)]);
    }

    #[test]
    fn a_light_given_in_candela_neither_leads_nor_follows() {
        // The macro flood is raised 400 times; the candela uplight does not
        // follow it.
        let m = mast(vec![down(20.0, 100.0), candela(up(5.0))]);
        assert_levels(light_levels(&m, 1.0, 0.0), &[Some(40000.0), Some(5.0)]);
        // A bright candela flood is not raised, so it is no source: the
        // macro uplight beside it keeps its 5.
        let m = mast(vec![candela(down(20.0, 100000.0)), up(5.0)]);
        assert_levels(light_levels(&m, 1.0, 0.0), &[Some(100000.0), Some(5.0)]);
        // A candela flood that WOULD be raised 400 times as a macro light
        // leads nothing: the uplight keeps its 5.
        assert_levels(light_levels(&mast(vec![candela(down(20.0, 100.0)), up(5.0)]), 1.0, 0.0), &[Some(100.0), Some(5.0)]);
        // Dead candela lights are dropped like any other.
        assert_levels(light_levels(&lit(vec![candela(down(20.0, 0.0))]), 1.0, 0.0), &[None]);
    }

    #[test]
    fn a_model_without_ground_lights_is_unchanged() {
        assert_levels(light_levels(&lit(vec![up(5.0)]), 1.0, 0.0), &[Some(5.0)]);
    }

    #[test]
    fn a_lone_red_marker_is_not_a_flood() {
        // SAWC's antenna light: as a flood it would be 100 * 37.95^2 = 144,020 cd.
        let marker = omni(37.95, [1.0, 0.0, 0.006], 90.0);
        assert_levels(light_levels(&lit(vec![marker]), 1.0, 0.0), &[Some(90.0)]);
    }

    #[test]
    fn a_red_spot_aimed_down_is_not_a_flood() {
        let red = LightPoint {
            color: [1.0, 0.05, 0.05],
            ..down(20.0, 5.0)
        };
        assert_levels(light_levels(&lit(vec![red]), 1.0, 0.0), &[Some(5.0)]);
    }

    #[test]
    fn a_red_marker_on_a_mast_keeps_its_intensity() {
        // The flood is raised 400 times; the red marker is not.
        let m = mast(vec![down(20.0, 100.0), omni(21.0, [1.0, 0.047, 0.0], 1.0)]);
        assert_levels(light_levels(&m, 1.0, 0.0), &[Some(40000.0), Some(1.0)]);
    }

    #[test]
    fn a_red_uplight_is_not_scaled() {
        // White, it would follow the flood to min(111 * 400, 40000).
        let red = LightPoint {
            color: [0.988, 0.059, 0.012],
            ..up(111.0)
        };
        let m = mast(vec![down(20.0, 100.0), red]);
        assert_levels(light_levels(&m, 1.0, 0.0), &[Some(40000.0), Some(111.0)]);
    }

    #[test]
    fn a_near_red_marker_is_a_marker() {
        // Obstruction lights in the packs reach green and blue 0.24 of red.
        let omni_red = omni(43.0, [0.991, 0.239, 0.239], 2500.0);
        assert_levels(light_levels(&lit(vec![omni_red]), 1.0, 0.0), &[Some(2500.0)]);
        let spot_red = LightPoint {
            color: [1.0, 0.204, 0.204],
            ..down(30.0, 5000.0)
        };
        assert_levels(light_levels(&lit(vec![spot_red]), 1.0, 0.0), &[Some(5000.0)]);
    }

    #[test]
    fn an_orange_flood_is_still_a_flood() {
        // Sodium lamps are orange, not red (green 0.38 to 0.41 of red).
        for color in [[1.0, 0.384, 0.0], [0.933, 0.384, 0.118]] {
            let sodium = LightPoint {
                color,
                ..down(20.0, 100.0)
            };
            assert_levels(light_levels(&lit(vec![sodium]), 1.0, 0.0), &[Some(40000.0)]);
        }
    }

    #[test]
    fn the_source_is_the_strongest_raised_light() {
        // Both floods are raised; the stronger one (I 500, floor 100 * 5^2)
        // is the source, not the one raised higher, so the uplight gets
        // 1 * 2500 / 500.
        let m = mast(vec![down(5.0, 500.0), down(20.0, 100.0), up(1.0)]);
        assert_levels(light_levels(&m, 1.0, 0.0), &[Some(2500.0), Some(40000.0), Some(5.0)]);
    }

    #[test]
    fn a_light_not_raised_is_not_the_source() {
        // The lamp is the strongest light but already above its floor (900),
        // so the flood (raised 62500 / 180 times) is the source.
        let flood = spot([20.0, 25.0, 0.0], [0.0, -1.0, 0.0], 180.0);
        let m = quads(vec![down(13.0, 5000.0), flood, up(1.0)], vec![(level(10.0, 5.0), Material::default())]);
        assert_levels(light_levels(&m, 1.0, 0.0), &[Some(5000.0), Some(62500.0), Some(62500.0 / 180.0)]);
    }

    #[test]
    fn the_axis_is_normalised() {
        // An axis of length 2, 60 degrees from straight down: with the 20
        // degree cone its steepest ray is 50 degrees off, 100 * 10^2 / cos^3.
        let r = 60_f32.to_radians();
        let l = aimed(10.0, [2.0 * r.sin(), -2.0 * r.cos(), 0.0], 20.0, 1.0);
        let c = 50_f32.to_radians().cos();
        assert_levels(light_levels(&lit(vec![l]), 1.0, 0.0), &[Some(10000.0 / c.powi(3))]);
    }

    #[test]
    fn a_spot_without_an_axis_lights_no_surface() {
        let l = spot([0.0, 20.0, 0.0], [f32::NAN; 3], 100.0);
        assert_levels(light_levels(&lit(vec![l]), 1.0, 0.0), &[Some(100.0)]);
    }

    /// A light shining every way at `pos`.
    fn omni_at(pos: [f32; 3], intensity: f32) -> LightPoint {
        LightPoint {
            pos,
            ..omni(0.0, [1.0; 3], intensity)
        }
    }

    #[test]
    fn a_lamp_array_without_a_body_is_held_to_one_storey() {
        // Zvartnots' terminal lamps, placed without a mesh: measured against
        // the ground 17 and 25 m down they would get 100 * 17^2 and
        // 100 * 25^2; held to one storey they get 100 * 4^2. The lamp 2.28 m
        // up keeps its own floor, 100 * 2.28^2; the one MSFS made brighter
        // than a storey keeps its 2,000; the uplight follows the source
        // (500 raised to 1,600) by 3.2.
        let m = lit(vec![
            omni_at([0.0, 17.0, 0.0], 500.0),
            omni_at([5.0, 25.0, 0.0], 500.0),
            omni_at([10.0, 2.28, 0.0], 100.0),
            omni_at([15.0, 25.0, 0.0], 2000.0),
            up(1.0),
        ]);
        let want = [Some(1600.0), Some(1600.0), Some(519.84), Some(2000.0), Some(3.2)];
        assert_levels(light_levels(&m, 1.0, 0.0), &want);
        // At scale 2 the lamps are 34 and 50 m up (the second above the flood
        // height, so it follows the source), and still held to one storey.
        let m = lit(vec![omni_at([0.0, 17.0, 0.0], 500.0), omni_at([5.0, 25.0, 0.0], 500.0)]);
        assert_levels(light_levels(&m, 2.0, 0.0), &[Some(1600.0), Some(1600.0)]);
    }

    #[test]
    fn a_cone_without_a_body_is_held_to_one_storey_along_its_steepest_ray() {
        // The narrow cone of a_narrow_aimed_spot_is_measured_along_its_steepest_ray
        // in a lamp array: 100 * 4^2 / c^3 instead of 100 * 20^2 / c^3.
        let c = (0.8_f32.acos() - 15_f32.to_radians()).cos();
        let m = lit(vec![aimed(20.0, [0.6, -0.8, 0.0], 30.0, 100.0), omni_at([5.0, 20.0, 0.0], 100.0)]);
        assert_levels(light_levels(&m, 1.0, 0.0), &[Some(1600.0 / c.powi(3)), Some(1600.0)]);
    }

    #[test]
    fn a_lone_helper_light_is_not_held_to_a_storey() {
        // A single light with no body (the pole rule moves these) is measured
        // to the ground: 100 * 25^2.
        assert_levels(light_levels(&lit(vec![omni_at([0.0, 25.0, 0.0], 500.0)]), 1.0, 0.0), &[Some(62500.0)]);
    }

    #[test]
    fn one_flood_with_a_marker_or_a_beacon_is_measured_to_the_ground() {
        // A mast head without a body: one flood 20 m up, with a red marker
        // or a flashing beacon beside it. Those light no ground, so the
        // flood is no lamp array: 100 * 20^2, and the beacon follows it.
        let m = lit(vec![down(20.0, 100.0), omni(21.0, [1.0, 0.0, 0.0], 1.0)]);
        assert_levels(light_levels(&m, 1.0, 0.0), &[Some(40000.0), Some(1.0)]);
        let beacon = LightPoint {
            flashing: true,
            ..down(25.0, 100.0)
        };
        let m = lit(vec![down(20.0, 100.0), beacon]);
        assert_levels(light_levels(&m, 1.0, 0.0), &[Some(40000.0), Some(40000.0)]);
    }

    #[test]
    fn two_floods_without_a_body_are_held_to_a_storey() {
        let m = lit(vec![down(20.0, 100.0), down(10.0, 100.0)]);
        assert_levels(light_levels(&m, 1.0, 0.0), &[Some(1600.0), Some(1600.0)]);
    }

    #[test]
    fn the_lamps_of_one_pole_are_each_measured_to_the_ground() {
        // The pole pass's lamps each stood alone as a helper: 100 * 20^2 and
        // 100 * 10^2, as one lamp would be, not held to a storey.
        let m = lit(vec![down(20.0, 100.0), down(10.0, 100.0), up(1.0)]);
        assert_levels(pole_light_levels(&m, 1.0, 0.0), &[Some(40000.0), Some(10000.0), Some(400.0)]);
    }

    #[test]
    fn lamps_with_a_body_are_not_held_to_a_storey() {
        // A small quad on the ground beside the lamps is a body: they light
        // the ground 17 and 25 m down, 100 * 17^2 and 100 * 25^2.
        let lamps = vec![omni_at([10.0, 17.0, 0.0], 500.0), omni_at([20.0, 25.0, 0.0], 500.0)];
        let m = quads(lamps, vec![(level(0.0, 0.5), Material::default())]);
        assert_levels(light_levels(&m, 1.0, 0.0), &[Some(28900.0), Some(62500.0)]);
    }

    /// Two lamps 12 m up pointing straight down, at the origin and 20 m
    /// along +X, with no mesh: a lamp array without a body.
    fn bare_array() -> Model {
        lit(vec![down(12.0, 100.0), spot([20.0, 12.0, 0.0], [0.0, -1.0, 0.0], 100.0)])
    }

    #[test]
    fn an_array_with_a_companion_is_measured_to_the_companions_floor() {
        // The model it shares its spot with has a floor 9 m up under the
        // first lamp only: that lamp lights it from 3 m, 100 * 3^2; the
        // second has open sky above and nothing below, so it lights the
        // ground 12 m down, 100 * 12^2, as a mast's lamp does.
        let array = bare_array();
        let companion = quads(Vec::new(), vec![(level(9.0, 5.0), Material::default())]);
        assert_levels(light_levels_with(&array, 1.0, 0.0, &[(&companion, 0.0)]), &[Some(900.0), Some(14_400.0)]);
        // Alone, both are held to one storey, 100 * 4^2.
        assert_levels(light_levels(&array, 1.0, 0.0), &[Some(1600.0), Some(1600.0)]);
        assert_levels(light_levels_with(&array, 1.0, 0.0, &[]), &[Some(1600.0), Some(1600.0)]);
        // The companion drawn 4 m higher than the array: its floor 5 m up in
        // its own model is 9 m above the ground, 3 m under the first lamp.
        let lower = quads(Vec::new(), vec![(level(5.0, 5.0), Material::default())]);
        assert_levels(light_levels_with(&array, 1.0, 0.0, &[(&lower, 4.0)]), &[Some(900.0), Some(14_400.0)]);
    }

    #[test]
    fn an_array_light_under_a_companion_roof_keeps_the_storey_limit() {
        // A roof 20 m up over the second lamp, with no floor under it: that
        // lamp is indoors, and stays at one storey.
        let array = bare_array();
        let roof = [[15.0, 20.0, -5.0], [25.0, 20.0, -5.0], [25.0, 20.0, 5.0], [15.0, 20.0, 5.0]];
        let companion = quads(
            Vec::new(),
            vec![(level(9.0, 5.0), Material::default()), (roof, Material::default())],
        );
        assert_levels(light_levels_with(&array, 1.0, 0.0, &[(&companion, 0.0)]), &[Some(900.0), Some(1600.0)]);
    }

    #[test]
    fn an_array_light_over_a_floor_and_under_a_roof_keeps_the_storey_limit() {
        // Zvartnots' terminal lamps hang under its roof, 7 to 25 m over its
        // floors: a floor 8 m under the first lamp and a roof 8 m over it.
        // The lamp is indoors and stays at one storey, 100 * 4^2, not the
        // 100 * 8^2 its floor alone would give. The second lamp has open sky
        // above and lights the ground, 100 * 12^2.
        let array = bare_array();
        let companion = quads(
            Vec::new(),
            vec![(level(4.0, 5.0), Material::default()), (level(20.0, 5.0), Material::default())],
        );
        assert_levels(
            light_levels_with(&array, 1.0, 0.0, &[(&companion, 0.0)]),
            &[Some(1600.0), Some(14_400.0)],
        );
        // A floor nearer than a storey keeps its own height: 3 m, 100 * 3^2.
        let near = quads(
            Vec::new(),
            vec![(level(9.0, 5.0), Material::default()), (level(20.0, 5.0), Material::default())],
        );
        assert_levels(
            light_levels_with(&array, 1.0, 0.0, &[(&near, 0.0)]),
            &[Some(900.0), Some(14_400.0)],
        );
    }

    #[test]
    fn an_array_light_under_a_glass_roof_keeps_the_storey_limit() {
        // Zvartnots' atrium: a floor 8 m under the first lamp and a glass
        // roof 8 m over it. Glass lets a beam through, but it is a roof: the
        // lamp is indoors and stays at one storey, 100 * 4^2. A blended roof
        // counts the same.
        let array = bare_array();
        for roof in [
            Material { glass: true, ..Default::default() },
            Material { alpha: AlphaMode::Blend, ..Default::default() },
        ] {
            let surfaces = vec![(level(4.0, 5.0), Material::default()), (level(20.0, 5.0), roof)];
            let companion = quads(Vec::new(), surfaces);
            assert_levels(
                light_levels_with(&array, 1.0, 0.0, &[(&companion, 0.0)]),
                &[Some(1600.0), Some(14_400.0)],
            );
        }
        // A glass floor is no floor: the beam goes through to the ground,
        // 12 m, and with nothing over the lamp it lights the ground.
        let glass = Material { glass: true, ..Default::default() };
        let companion = quads(Vec::new(), vec![(level(4.0, 5.0), glass)]);
        assert_levels(
            light_levels_with(&array, 1.0, 0.0, &[(&companion, 0.0)]),
            &[Some(14_400.0), Some(14_400.0)],
        );
    }

    #[test]
    fn a_mast_lamps_own_housing_above_it_is_not_a_roof() {
        // A mast head's frame 0.5 m over the first lamp: not a roof, so the
        // lamp lights the ground 12 m down, 100 * 12^2, as a mast's does. A
        // surface 1.5 m over it is a roof: one storey, 100 * 4^2.
        let array = bare_array();
        let housing = quads(Vec::new(), vec![(level(12.5, 1.0), Material::default())]);
        assert_levels(
            light_levels_with(&array, 1.0, 0.0, &[(&housing, 0.0)]),
            &[Some(14_400.0), Some(14_400.0)],
        );
        let roof = quads(Vec::new(), vec![(level(13.5, 1.0), Material::default())]);
        assert_levels(
            light_levels_with(&array, 1.0, 0.0, &[(&roof, 0.0)]),
            &[Some(1600.0), Some(14_400.0)],
        );
    }

    #[test]
    fn an_array_is_measured_against_every_model_at_its_spot() {
        // Zvartnots' terminal is ten models at one origin: the floor under
        // the first lamp is in one, the roof over the second in another. The
        // first lights its floor 3 m below, 100 * 3^2; the second is indoors
        // and keeps the storey.
        let array = bare_array();
        let floor = quads(Vec::new(), vec![(level(9.0, 5.0), Material::default())]);
        let roof = [[15.0, 20.0, -5.0], [25.0, 20.0, -5.0], [25.0, 20.0, 5.0], [15.0, 20.0, 5.0]];
        let shell = quads(Vec::new(), vec![(roof, Material::default())]);
        let both = [(&floor, 0.0), (&shell, 0.0)];
        assert_levels(light_levels_with(&array, 1.0, 0.0, &both), &[Some(900.0), Some(1600.0)]);
        // With the floor model alone the second has open sky above: the
        // ground, 100 * 12^2.
        assert_levels(light_levels_with(&array, 1.0, 0.0, &both[..1]), &[Some(900.0), Some(14_400.0)]);
        // The nearest floor of all wins: another model's floor 10 m up, 2 m
        // under the first lamp: 100 * 2^2.
        let high = quads(Vec::new(), vec![(level(10.0, 5.0), Material::default())]);
        assert_levels(light_levels_with(&array, 1.0, 0.0, &[(&floor, 0.0), (&high, 0.0)]), &[Some(400.0), Some(14_400.0)]);
    }

    #[test]
    fn a_companion_changes_nothing_for_a_model_with_a_body() {
        // The lamps of lamps_with_a_body_are_not_held_to_a_storey light the
        // ground, with or without a floor of another model under them.
        let lamps = vec![omni_at([10.0, 17.0, 0.0], 500.0), omni_at([20.0, 25.0, 0.0], 500.0)];
        let m = quads(lamps, vec![(level(0.0, 0.5), Material::default())]);
        let companion = quads(Vec::new(), vec![(level(9.0, 50.0), Material::default())]);
        assert_levels(light_levels_with(&m, 1.0, 0.0, &[(&companion, 0.0)]), &[Some(28900.0), Some(62500.0)]);
    }

    #[test]
    fn has_lamp_body_looks_at_drawn_triangles_only() {
        // A light 10 m up over a level quad `y` metres up in model space.
        let at = |y: f32| quads(vec![down(10.0, 30.0)], vec![(level(y, 5.0), Material::default())]);
        assert!(!has_lamp_body(&lit(vec![down(10.0, 30.0)]), 1.0, 0.0), "no triangles");
        // Ground-level quads (Sheremetyevo's terminal D lights) are a body,
        // and so is a quad a hair under the ground.
        assert!(has_lamp_body(&at(0.0), 1.0, 0.0));
        assert!(has_lamp_body(&at(-0.005), 1.0, 0.0));
        assert!(!has_lamp_body(&at(-0.02), 1.0, 0.0));
        // As drawn: scaled, then lifted or lowered by the height offset.
        assert!(has_lamp_body(&at(-0.5), 2.0, 1.5), "drawn at 0.5 m");
        assert!(!has_lamp_body(&at(-0.5), 2.0, 0.9), "drawn at -0.1 m");
        assert!(!has_lamp_body(&at(1.0), 1.0, -1.5), "lowered under the ground");
        // A vertex no triangle uses is not drawn.
        let mut stray = at(-1.0);
        stray.meshes[0].vertices.push(Vertex {
            pos: [0.0, 5.0, 0.0],
            ..Default::default()
        });
        assert!(!has_lamp_body(&stray, 1.0, 0.0), "stray vertex");
        // An unusable scale counts as 1, as in light_levels.
        assert!(!has_lamp_body(&at(-1.0), 0.0, 0.5), "drawn at -0.5 m");
        assert!(has_lamp_body(&at(-1.0), f32::NAN, 1.0), "drawn at 0 m");
    }

    /// A repeatable stream of numbers in 0..1.
    fn numbers(mut seed: u32) -> impl FnMut() -> f32 {
        move || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) as f32 / (1u32 << 24) as f32
        }
    }

    /// A model of the given triangles, in one opaque mesh.
    fn soup(tris: &[[[f32; 3]; 3]]) -> Model {
        Model {
            meshes: vec![Mesh {
                vertices: tris
                    .iter()
                    .flatten()
                    .map(|&pos| Vertex {
                        pos,
                        ..Default::default()
                    })
                    .collect(),
                indices: (0..tris.len() as u32 * 3).collect(),
                ..Default::default()
            }],
            materials: vec![Material::default()],
            ..Default::default()
        }
    }

    #[test]
    fn the_boxes_find_the_hit_every_triangle_finds() {
        // Small triangles turned every way and beams aimed every way down:
        // the hierarchy must find the same first hit as trying them all.
        let mut rnd = numbers(7);
        let mut tris = Vec::new();
        for _ in 0..3000 {
            let c = [rnd() * 60.0 - 30.0, rnd() * 30.0, rnd() * 60.0 - 30.0];
            let mut corner = || [c[0] + rnd() * 4.0 - 2.0, c[1] + rnd() * 4.0 - 2.0, c[2] + rnd() * 4.0 - 2.0];
            tris.push([corner(), corner(), corner()]);
        }
        let blockers = Blockers::new(&soup(&tris));
        // After 500 random beams, beams with zero components (straight down
        // above all), which the box test must not turn into 0 * infinity.
        let level_axes = [[0.0, -1.0, 0.0], [0.6, -0.8, 0.0], [0.0, -0.6, -0.8]];
        let mut hits = [0; 2];
        for n in 0..800 {
            let from = [rnd() * 60.0 - 30.0, 20.0 + rnd() * 20.0, rnd() * 60.0 - 30.0];
            let d = [rnd() * 2.0 - 1.0, -0.2 - rnd(), rnd() * 2.0 - 1.0];
            let aim = if n < 500 { d.map(|c| c / dot(d, d).sqrt()) } else { level_axes[n % 3] };
            let every = blockers
                .tris
                .iter()
                .filter_map(|t| hit(t, from, aim))
                .filter(|&t| t > 0.3 && t <= 60.0)
                .min_by(f32::total_cmp);
            assert_eq!(blockers.first_hit(from, aim, 0.3, 60.0), every, "from {from:?} along {aim:?}");
            hits[usize::from(n >= 500)] += usize::from(every.is_some());
        }
        assert!(hits[0] > 100 && hits[1] > 60, "{hits:?} of 500 and 300 beams hit");
    }

    #[test]
    #[ignore = "timing: cargo test --release --lib flood -- --ignored --nocapture"]
    fn a_large_lit_model_is_measured_quickly() {
        // Five floors of 100,352 triangles each over 300 m square, under 400
        // lamps aimed every way down.
        let (cells, size) = (224, 300.0 / 224.0);
        let mut tris = Vec::new();
        for floor in 0..5 {
            let y = floor as f32 * 4.0;
            for i in 0..cells {
                for j in 0..cells {
                    let (x, z) = (i as f32 * size - 150.0, j as f32 * size - 150.0);
                    let p = |a: f32, b: f32| [x + a * size, y, z + b * size];
                    tris.push([p(0.0, 0.0), p(1.0, 0.0), p(1.0, 1.0)]);
                    tris.push([p(0.0, 0.0), p(1.0, 1.0), p(0.0, 1.0)]);
                }
            }
        }
        let mut model = soup(&tris);
        let mut rnd = numbers(11);
        for _ in 0..400 {
            let pos = [rnd() * 300.0 - 150.0, 1.0 + rnd() * 30.0, rnd() * 300.0 - 150.0];
            let d = [rnd() * 2.0 - 1.0, -0.2 - rnd(), rnd() * 2.0 - 1.0];
            model.lights.push(spot(pos, d.map(|c| c / dot(d, d).sqrt()), 100.0));
        }
        let start = std::time::Instant::now();
        let blockers = Blockers::new(&model);
        let built = start.elapsed();
        drop(blockers);
        let start = std::time::Instant::now();
        let levels = light_levels(&model, 1.0, 0.0);
        let measured = start.elapsed();
        println!(
            "{} triangles, {} lights: boxes built in {built:?}; light_levels (build and rays) in {measured:?}",
            model.triangle_count(),
            levels.len()
        );
    }

    /// A unit-less steady spill light with a level axis along +X, `y` up.
    fn level_wide(y: f32, cone_deg: f32, color: [f32; 3]) -> LightPoint {
        LightPoint {
            color,
            ..aimed(y, [1.0, 0.0, 0.0], cone_deg, 3.0)
        }
    }

    #[test]
    fn a_level_wide_beam_gets_a_ground_floor_along_its_lowest_ray() {
        // The guard: cone 45, 0.435 m up (held to 0.5 m), the lowest ray 22.5
        // degrees down: c = sin 22.5 = 0.383, held to 0.5; 100 * 0.25 / 0.125.
        let guard = level_wide(0.435, 45.0, [1.0, 0.4256, 0.0]);
        assert_levels(light_levels(&lit(vec![guard]), 1.0, 0.0), &[Some(200.0)]);
        // A splash: cone 180, the lowest ray straight down: 100 * 3.521^2.
        for color in [[1.0, 0.125, 0.125], [0.969, 0.906, 0.204]] {
            let splash = level_wide(3.521, 180.0, color);
            assert_levels(light_levels(&lit(vec![splash]), 1.0, 0.0), &[Some(1239.74)]);
        }
        // At half scale: 1.7605 m; at 0.1 m scale the height is held to 0.5 m.
        let splash = level_wide(3.521, 180.0, [0.969, 0.906, 0.204]);
        assert_levels(light_levels(&lit(vec![splash.clone()]), 0.5, 0.0), &[Some(309.936)]);
        assert_levels(light_levels(&lit(vec![splash]), 0.1, 0.0), &[Some(25.0)]);
    }

    #[test]
    fn the_wide_beam_floor_leaves_other_lights_as_they_were() {
        // A red narrow lamp, a candela light, an omni red marker, a flashing
        // light: unchanged.
        let narrow = level_wide(3.0, 20.0, [1.0, 0.05, 0.05]);
        let cd = LightPoint {
            candela: true,
            ..level_wide(3.0, 180.0, [1.0, 1.0, 1.0])
        };
        let flash = LightPoint {
            flashing: true,
            ..level_wide(3.0, 180.0, [1.0, 1.0, 1.0])
        };
        let marker = omni(3.0, [1.0, 0.0, 0.0], 3.0);
        for l in [narrow, cd, flash, marker] {
            assert_levels(light_levels(&lit(vec![l]), 1.0, 0.0), &[Some(3.0)]);
        }
        // A downward beam keeps its current level (a_mast_spot_is_raised_to_its_floor).
        let m = mast(vec![down(20.0, 1.0)]);
        assert_levels(light_levels(&m, 1.0, 0.0), &[Some(40000.0)]);
    }

    #[test]
    fn a_level_wide_light_raised_by_a_source_keeps_the_larger() {
        // The source mast light raises its light-without-surface neighbour
        // (here a level wide one, 20 m up) by its share;
        // it is above a storey, so no wide floor applies and the share stands.
        let wide = LightPoint { intensity: 30.0, ..level_wide(20.0, 180.0, [1.0; 3]) };
        let m = mast(vec![down(20.0, 100.0), wide]);
        let got = light_levels(&m, 1.0, 0.0);
        
        assert_levels(got, &[Some(40000.0), Some(12000.0)]);
    }

    #[test]
    fn a_level_wide_floor_stays_under_the_flood_threshold() {
        // Above a storey the light keeps its own number; at a storey it gets
        // the highest floor, 100 * 16 = 1,600 cd.
        let high = level_wide(10.0, 180.0, [1.0; 3]);
        let got = light_levels(&lit(vec![high]), 1.0, 0.0)[0].unwrap();
        assert!(got < 30.0, "{got}");
        let storey = level_wide(4.0, 180.0, [1.0; 3]);
        let got = light_levels(&lit(vec![storey]), 1.0, 0.0)[0].unwrap();
        assert!((got - 1600.0).abs() < 1.0, "{got}");
    }
}
