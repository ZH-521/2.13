//! MSFS apron decals as X-Plane draped polygons.
//!
//! MSFS paints markings such as hold-short bars, hatched areas, stop and arrow
//! stencils and tyre grime as textured apron polygons ("decals"). X-Plane's
//! apt.dat cannot draw textured pavement, but a DSF can drape a textured
//! polygon over it, with explicit per-vertex texture coordinates.
//!
//! How the MSFS texture lands on the polygon, checked against O'Hare:
//! - MSFS stores apron texture rotation as a compass heading in radians. The
//!   texture's "up" points along `uv_rotation` (clockwise from north), matching
//!   the heading field written into the BGL apron record.
//! - With flag bit 0x80 (the stretch bit of the decal rule in `airport_decals`;
//!   drawn ground pieces use bit 0x08 for the same whole-image meaning, from a
//!   17-pack census) the texture is stretched once over the polygon, top
//!   edge on the "up" side (runway numbers read correctly from the approach,
//!   and the 60 ft numeral height comes out right).
//! - Without it the texture repeats every `uv_scale` metres from the polygon's
//!   corner, top edge on the side opposite "up": the dashed half of the
//!   hold-short texture then faces the runway, as the FAA pattern requires, for
//!   156 of 176 hold-short bars (the rest sit between two runways).
//!
//! Skipped: runway designators (X-Plane paints its own) and shared label
//! atlases whose per-polygon glyph selection is not present in the records
//! read here. Gate/stand label materials with a dedicated texture are handled
//! as markings; shared number atlases are reported rather than draped whole.
//!
//! The pavement itself is draped the same way: every drawn ground polygon
//! gets its MSFS material texture tiled over it, above the apt.dat pavement
//! (which stays underneath for taxiing physics and as a fallback). X-Plane's
//! own pavement is one flat shade, and a whole airport of it reads as a slab;
//! the package's dark asphalt and light concrete tiles are what make the
//! airport look like itself.

use std::collections::BTreeSet;

use crate::geo::overlap::{intersection_area, overlaps, runway_footprint, Footprint};
use crate::geo::{LatLon, Plane};
use crate::model::{chroma_boost, paint_colour, tint_colour, xp_colour, Apron, PaintedPolygon, Runway, SimKind, Surface, CHROMA_GAIN};

/// What kind of marking a decal is, which sets its draw layer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DecalKind {
    /// The pavement texture itself, over the apt.dat pavement.
    Ground,
    /// Tyre marks and dirt: drawn below the other markings.
    Grime,
    /// Painted markings and stencils.
    Marking,
    /// A flat-colour piece of paint the pack draws on a runway (a drawn apron
    /// piece with no texture), in the runway lane.
    Paint,
    /// A soft flat-colour drape off the runway (rule H-a): a textureless piece
    /// below full opacity, on a slot of its own.
    Stain,
}

impl DecalKind {
    /// Drawing order of the polygons in the DSF, lowest first. The `.pol`
    /// layer offsets stack the same way, with the flat-colour markings placed
    /// between the grime and the textured ones (see [`pol_layer`]).
    fn rank(self) -> u8 {
        match self {
            DecalKind::Ground | DecalKind::Paint | DecalKind::Stain => 0,
            DecalKind::Grime => 1,
            DecalKind::Marking => 2,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            DecalKind::Ground => "ground",
            DecalKind::Grime => "grime",
            DecalKind::Marking => "mark",
            DecalKind::Paint => "paint",
            DecalKind::Stain => "stain",
        }
    }
}

/// One decal polygon ready for a DSF: `(lon, lat, s, t)` per vertex,
/// counter-clockwise, not closed.
#[derive(Debug, Clone, PartialEq)]
pub struct DecalPolygon {
    pub texture: String,
    /// Where the texture is on disk, when known (see `Apron::decal_texture_path`).
    pub texture_path: Option<std::path::PathBuf>,
    /// A generated pavement texture used only when this source texture is
    /// missing or cannot be decoded. Ground polygons keep their geometry even
    /// when the machine has no copy of MSFS's stock MaterialLibs.
    pub fallback_texture: Option<String>,
    pub stretched: bool,
    pub kind: DecalKind,
    pub priority: u32,
    pub points: Vec<(f64, f64, f64, f64)>,
    /// The colour to write for the piece: the colour MSFS tints it by (see
    /// `Apron::colour`), as sRGB, run through `model::xp_colour` so that
    /// X-Plane, which brightens a written colour, shows it at MSFS's value (a
    /// marking first has its chroma scaled by `model::chroma_boost`, a ground
    /// drape does not);
    /// `None` when the tint changes nothing (white, or none given).
    pub colour: Option<[u8; 3]>,
    /// The tier MSFS's draw order gives the piece among the pieces it overlaps,
    /// 1 (nothing overlapping is drawn below it) to 5 (see [`tier_decals`]).
    /// It sets the `.pol` layer offset of a ground piece and of a marking MSFS
    /// draws above the painted lines; the other pieces keep 1 and ignore it.
    pub tier: u8,
    /// The apron's position in its airport's record order (the order the BGL
    /// holds the records in, kept through the merge and ring splits). MSFS
    /// draws records of one priority in this order, the later one above, so it
    /// breaks the tie between equal priorities in [`tier_decals`].
    pub order: u32,
    /// The piece lies on a runway (see [`on_runway`]): it leaves the ground
    /// lane for the runway lane, drawn above X-Plane's runway pavement
    /// (`runways 1` and up, see [`pol_layer_in`]).
    pub on_runway: bool,
    /// How many `runways` slots the runway lane steps up to clear the
    /// airport's projected-mesh ladder (see [`runway_layer`]); set per airport
    /// after the tiers. Read only when `on_runway`.
    pub shift: u8,
    /// The alpha of a flat-colour piece's solid: the record's Opacity where it
    /// is below 255, else 255 (opaque) for paint and [`SHADE_ALPHA`] for a
    /// shade (rule A1'). Whether it is below 255 is part of the piece's look
    /// (a translucent and an opaque solid of one colour are two `.pol` files),
    /// not its value (see [`translucent_solid`]).
    pub alpha: u8,
    /// The record's Opacity, 0..255 ([`OPAQUE`] when the record has none; see
    /// `Apron::opacity`). Every lane writes it as `alpha`: the flat-colour
    /// runway lane as the solid's alpha, the textured lanes as a faded copy
    /// of the texture (see [`opacity_level`]).
    pub opacity: u8,
    /// The record's Falloff in metres, 0 when it has none (see
    /// `Apron::falloff_m`): the width over which MSFS feathers the piece's
    /// edge. Carried into the lanes; it changes no output yet.
    pub falloff_m: f32,
    /// The soft outer ring of a flat-colour runway piece with a falloff (see
    /// [`soft_ring`]): one quad per edge, `(lon, lat, s, t)` per corner,
    /// counter-clockwise, drawn over a ramp texture on the piece's own layer.
    /// A tiled textured ground or grime piece with a falloff has the same ring
    /// (rule C2), ramping from its texture's mean colour. Empty for every other piece.
    pub ring: Vec<RingQuad>,
    /// The piece's outline pushed out by the ring's width (lon, lat), when
    /// every quad of the ring was usable: what [`tier_decals`] measures the
    /// piece by, so a piece the ring reaches is ordered against it.
    pub footprint: Option<Vec<(f64, f64)>>,
    /// The quads of the ring that could not be written (see [`soft_ring`]).
    pub ring_dropped: usize,
}

/// The alpha of an opaque piece.
pub const OPAQUE: u8 = 255;

/// How many levels a textured piece's opacity is quantised to (rule A2): X-Plane
/// has no command that scales a polygon's alpha, so the opacity lives in a faded
/// copy of the texture, one copy per level.
pub const OPACITY_LEVELS: u8 = 8;

/// The level of a textured piece's opacity: the nearest of [`OPACITY_LEVELS`]
/// (`round(opacity x 8 / 255)`), at least 1; 8 is the plain copy. Opacity 0 draws
/// nothing and never gets here.
pub fn opacity_level(opacity: u8) -> u8 {
    debug_assert!(opacity > 0, "a piece of opacity 0 is not written");
    // round(o x 8 / 255) in integers: 255 is odd, so no tie.
    ((u32::from(opacity) * 16 + 255) / 510).clamp(1, u32::from(OPACITY_LEVELS)) as u8
}

/// The factor a level scales a texture's alpha by: `round(255 x level / 8)`
/// (32, 64, 96, 128, 159, 191, 223 and 255 for the plain copy).
pub fn level_factor(level: u8) -> u8 {
    ((255 * u32::from(level.clamp(1, OPACITY_LEVELS)) + 4) / 8) as u8
}

/// The MSFS tint luma (0..255, Rec. 709 weights on the tint bytes) from which a
/// textureless runway piece counts as a shade: the black paint underlays sit
/// at about 0 (tint [1,0,0]) and stay opaque so the marks keep their outlines.
pub const SHADE_LUMA_MIN: f64 = 8.0;

/// The MSFS tint luma below which a textureless runway piece counts as a
/// shade (the runway bands: OMDB [29,28,28] is 28, OTHH [24,22,20] is 22).
pub const SHADE_LUMA_MAX: f64 = 45.0;

/// The most the three tint bytes of a shade may differ (max minus min): the
/// bands are near neutral (OMDB spreads by 1, OTHH by 4).
pub const SHADE_SPREAD_MAX: u8 = 8;

/// The alpha of a runway shade's solid when its record's Opacity is 255
/// (rule A1', the one named exception, D1): MSFS draws the band above the marks
/// and lets them show through it. A shade whose Opacity is below 255 is written
/// at that Opacity instead (the byte is the layer alpha MSFS blends the piece
/// by); a shade at 255 asks MSFS for an opaque stock-textured piece (a
/// `PaintRough01` strip, a patch of `Asphalt`) whose grain the converter cannot
/// read here, and 77 (0.3 of 255) is the translucent stand-in that keeps
/// X-Plane's own asphalt grain showing, where opaque would draw a flat stripe.
/// 0.2 left the band too light against MSFS; the look sets it (0.2 to 0.4).
pub const SHADE_ALPHA: u8 = 77;

/// Whether a tint is a near-black neutral shade: its luma in
/// [`SHADE_LUMA_MIN`]..[`SHADE_LUMA_MAX`] and its bytes spread by at most
/// [`SHADE_SPREAD_MAX`] (the tint bytes are linear light, so the luma window
/// alone would take dark saturated colours such as [97,16,16] or [0,0,150]).
pub fn is_shade_tint(tint: [u8; 4]) -> bool {
    let luma = 0.2126 * f64::from(tint[0]) + 0.7152 * f64::from(tint[1]) + 0.0722 * f64::from(tint[2]);
    let rgb = [tint[0], tint[1], tint[2]];
    let spread = rgb.iter().max().copied().unwrap_or(0) - rgb.iter().min().copied().unwrap_or(0);
    spread <= SHADE_SPREAD_MAX && (SHADE_LUMA_MIN..SHADE_LUMA_MAX).contains(&luma)
}

/// The priority at and above which MSFS draws a marking above the painted
/// lines (the encoding of 19,035 of Dubai's 19,852 decals), as the signed
/// value MSFS stores in a u32.
const DRAW_ABOVE: i32 = 2_000_000_000;

impl DecalPolygon {
    /// Whether MSFS draws the piece above the painted lines (a marking with the
    /// priority at or above 2 000 000 000, read as the signed number it is: a
    /// ground piece's -1 stores as 4294967295 and is not above anything).
    pub fn draw_above(&self) -> bool {
        self.kind == DecalKind::Marking && self.priority as i32 >= DRAW_ABOVE
    }

    /// The tiering lane: only pieces of the same lane can need an order.
    fn lane(&self) -> Option<u8> {
        match self.kind {
            DecalKind::Paint if self.on_runway => Some(2),
            // MSFS PaintedPolygon areas are ordinary airport-surface paint,
            // not runway-only paint. Keep their overlap tiers separate from
            // the runway lane so the OBJ writer can place them above taxiways.
            DecalKind::Paint => Some(3),
            DecalKind::Ground if self.on_runway => Some(2),
            DecalKind::Ground => Some(0),
            DecalKind::Marking if self.draw_above() => Some(1),
            _ => None,
        }
    }
}

/// Which decals to convert, and as what.
pub fn classify(material_name: &str) -> Option<DecalKind> {
    let n = material_name.to_ascii_lowercase();
    if n.contains("atlas") {
        return None;
    }
    // Runway designators ("INI_Decal_4R", "INI_Decal_28C"): X-Plane draws its own.
    let tail = n.rsplit('_').next().unwrap_or("");
    let designator = n.contains("decal_")
        && !tail.is_empty()
        && tail.len() <= 3
        && tail.chars().next().is_some_and(|c| c.is_ascii_digit())
        && tail.chars().all(|c| c.is_ascii_digit() || matches!(c, 'l' | 'r' | 'c'));
    if designator {
        return None;
    }
    // Painted markings first: "INI_Decal_Hatched_Dirty" is a hatched marking,
    // not grime, despite the word "dirty".
    if n.contains("decal") || n.contains("hatch") {
        return Some(DecalKind::Marking);
    }
    if ["dirt", "tire", "tyre", "grime", "stain", "skid"].iter().any(|w| n.contains(w)) {
        Some(DecalKind::Grime)
    } else {
        Some(DecalKind::Marking)
    }
}

/// The outline as texturing sees it: consecutive repeats dropped, and a
/// closing repeat of the first vertex dropped.
fn distinct_vertices(vertices: &[LatLon]) -> Vec<LatLon> {
    let mut v: Vec<LatLon> = Vec::with_capacity(vertices.len());
    for p in vertices {
        if v.last().is_none_or(|q: &LatLon| (q.lat - p.lat).abs() > 1e-9 || (q.lon - p.lon).abs() > 1e-9) {
            v.push(*p);
        }
    }
    if v.len() > 1 && (v[0].lat - v[v.len() - 1].lat).abs() < 1e-9 && (v[0].lon - v[v.len() - 1].lon).abs() < 1e-9 {
        v.pop();
    }
    v
}

/// Infer a textured apron axis from one outline in degrees clockwise from true north.
fn infer_apron_outline_heading(outline: &[LatLon]) -> Option<f32> {
    let outline = distinct_vertices(outline);
    if outline.len() < 3 {
        return None;
    }
    let plane = Plane::new(outline[0]);
    let points: Vec<(f64, f64)> = outline.iter().map(|point| plane.to_xy(*point)).collect();

    let heading_from_covariance = |xx: f64, yy: f64, xy: f64| -> Option<(f32, f64)> {
        if !xx.is_finite() || !yy.is_finite() || !xy.is_finite() {
            return None;
        }
        let discriminant = ((xx - yy).powi(2) + 4.0 * xy * xy).sqrt();
        let major = ((xx + yy) + discriminant) * 0.5;
        let minor = ((xx + yy) - discriminant).max(0.0) * 0.5;
        if !major.is_finite() || !minor.is_finite() || major <= 1.0e-8 || minor <= 1.0e-8 {
            return None;
        }
        let ratio = major / minor;
        if !ratio.is_finite() || ratio < 1.20 {
            return None;
        }
        let theta = 0.5 * (2.0 * xy).atan2(xx - yy);
        let heading = (std::f64::consts::FRAC_PI_2 - theta)
            .to_degrees()
            .rem_euclid(180.0) as f32;
        heading.is_finite().then_some((heading, ratio))
    };

    // Filled-area moments are insensitive to the number of vertices sampled
    // along each edge, which matters for MSFS's irregular triangulated aprons.
    let mut twice_area = 0.0f64;
    let (mut cx_sum, mut cy_sum) = (0.0f64, 0.0f64);
    let (mut x2_sum, mut y2_sum, mut xy_sum) = (0.0f64, 0.0f64, 0.0f64);
    for index in 0..points.len() {
        let (x0, y0) = points[index];
        let (x1, y1) = points[(index + 1) % points.len()];
        let cross = x0 * y1 - x1 * y0;
        twice_area += cross;
        cx_sum += (x0 + x1) * cross;
        cy_sum += (y0 + y1) * cross;
        x2_sum += (x0 * x0 + x0 * x1 + x1 * x1) * cross;
        y2_sum += (y0 * y0 + y0 * y1 + y1 * y1) * cross;
        xy_sum += (2.0 * x0 * y0 + x0 * y1 + x1 * y0 + 2.0 * x1 * y1) * cross;
    }
    if twice_area.is_finite() && twice_area.abs() > 1.0e-6 {
        let cx = cx_sum / (3.0 * twice_area);
        let cy = cy_sum / (3.0 * twice_area);
        let xx = x2_sum / (6.0 * twice_area) - cx * cx;
        let yy = y2_sum / (6.0 * twice_area) - cy * cy;
        let xy = xy_sum / (12.0 * twice_area) - cx * cy;
        if let Some((heading, _)) = heading_from_covariance(xx, yy, xy) {
            return Some(heading);
        }
    }

    // Edge and vertex moments are conservative fallbacks for self-touching or
    // imperfect outlines whose signed filled-area moments cancel.
    let (mut edge_xx, mut edge_yy, mut edge_xy) = (0.0, 0.0, 0.0);
    for index in 0..points.len() {
        let (x0, y0) = points[index];
        let (x1, y1) = points[(index + 1) % points.len()];
        let (dx, dy) = (x1 - x0, y1 - y0);
        edge_xx += dx * dx;
        edge_yy += dy * dy;
        edge_xy += dx * dy;
    }
    if let Some((heading, _)) = heading_from_covariance(edge_xx, edge_yy, edge_xy) {
        return Some(heading);
    }

    let n = points.len() as f64;
    let (mx, my) = points.iter().fold((0.0, 0.0), |sum, point| {
        (sum.0 + point.0 / n, sum.1 + point.1 / n)
    });
    let (mut xx, mut yy, mut xy) = (0.0, 0.0, 0.0);
    for &(x, y) in &points {
        let dx = x - mx;
        let dy = y - my;
        xx += dx * dx;
        yy += dy * dy;
        xy += dx * dy;
    }
    heading_from_covariance(xx / n, yy / n, xy / n).map(|(heading, _)| heading)
}

/// Effective MSFS apron texture heading in degrees clockwise from true north.
/// A non-zero BGL rotation is authoritative. When MSFS leaves the field at
/// zero, use the parent tiling frame if it has a clear major axis; if that
/// frame is degenerate or nearly square, fall back to the actual piece outline.
/// The result is shared by the apt.dat pavement row and its projected texture.
pub fn effective_apron_texture_heading(
    vertices: &[LatLon],
    frame: Option<&[LatLon]>,
    uv_rotation: f32,
) -> f32 {
    if uv_rotation.is_finite() && uv_rotation.abs() > 1.0e-5 {
        return uv_rotation.to_degrees().rem_euclid(360.0);
    }
    if let Some(frame) = frame {
        if let Some(heading) = infer_apron_outline_heading(frame) {
            return heading;
        }
    }
    infer_apron_outline_heading(vertices).unwrap_or(0.0)
}

/// Texture coordinates for a decal outline. `None` for fewer than three
/// distinct vertices or a degenerate texture frame.
pub fn texture_polygon(
    vertices: &[LatLon],
    uv_scale: f32,
    uv_rotation: f32,
    stretched: bool,
) -> Option<Vec<(f64, f64, f64, f64)>> {
    texture_polygon_in(vertices, None, uv_scale, uv_rotation, stretched)
}

/// [`texture_polygon`] for a piece of a larger outline (`frame`, see
/// `Apron::tiling_frame`): the texture is laid out on the whole outline, in
/// a plane at its first vertex, from its corner (tiled) or over its extent
/// (stretched), so the piece's pattern lines up with its siblings' and the
/// parent's. A frame that is not an outline (fewer than three distinct
/// vertices) is ignored, and the piece is laid out on its own.
pub fn texture_polygon_in(
    vertices: &[LatLon],
    frame: Option<&[LatLon]>,
    uv_scale: f32,
    uv_rotation: f32,
    stretched: bool,
) -> Option<Vec<(f64, f64, f64, f64)>> {
    texture_polygon_in_with_bounds(vertices, frame, frame, uv_scale, uv_rotation, stretched)
}

/// Texture projection with separate coordinate-origin and extent frames.
/// `origin_frame` supplies the common local-plane origin (and is also the
/// outline used for heading inference by the caller); `bounds_frame` supplies
/// the combined min/max extent. They differ for disconnected contours from one
/// MSFS BGL apron record, whose texture repeats across every component but
/// whose rotation must not be inferred from imaginary edges between islands.
pub fn texture_polygon_in_with_bounds(
    vertices: &[LatLon],
    origin_frame: Option<&[LatLon]>,
    bounds_frame: Option<&[LatLon]>,
    uv_scale: f32,
    uv_rotation: f32,
    stretched: bool,
) -> Option<Vec<(f64, f64, f64, f64)>> {
    let v = distinct_vertices(vertices);
    if v.len() < 3 {
        return None;
    }
    let origin_frame = origin_frame.map(distinct_vertices).filter(|f| f.len() >= 3);
    let bounds_frame = bounds_frame.map(distinct_vertices).filter(|f| f.len() >= 3);
    let plane_origin = origin_frame.as_ref().map_or_else(
        || bounds_frame.as_ref().map_or(v[0], |f| f[0]),
        |f| f[0],
    );
    let plane = Plane::new(plane_origin);
    let xy: Vec<(f64, f64)> = v.iter().map(|p| plane.to_xy(*p)).collect();
    // MSFS apron MaterialRotation is a compass heading in radians: positive
    // values turn the texture clockwise from north. "Right" is 90° clockwise
    // from that heading.
    let h = uv_rotation as f64;
    let up = (h.sin(), h.cos());
    let right = (h.cos(), -h.sin());
    let pu: Vec<f64> = xy.iter().map(|p| p.0 * up.0 + p.1 * up.1).collect();
    let pr: Vec<f64> = xy.iter().map(|p| p.0 * right.0 + p.1 * right.1).collect();
    // The texture's corner and extent come from the frame when there is one.
    let (umin, umax, rmin, rmax) = {
        let (fu, fr): (Vec<f64>, Vec<f64>) = match &bounds_frame {
            Some(f) => f
                .iter()
                .map(|p| plane.to_xy(*p))
                .map(|p| (p.0 * up.0 + p.1 * up.1, p.0 * right.0 + p.1 * right.1))
                .unzip(),
            None => (pu.clone(), pr.clone()),
        };
        let (umin, umax) = fu.iter().fold((f64::MAX, f64::MIN), |a, &x| (a.0.min(x), a.1.max(x)));
        let (rmin, rmax) = fr.iter().fold((f64::MAX, f64::MIN), |a, &x| (a.0.min(x), a.1.max(x)));
        (umin, umax, rmin, rmax)
    };
    let st: Vec<(f64, f64)> = if stretched {
        let (w, d) = (rmax - rmin, umax - umin);
        if w < 1e-3 || d < 1e-3 {
            return None;
        }
        // X-Plane's T runs up the image, so the top edge (T = 1) is "up".
        pr.iter().zip(&pu).map(|(&r, &u)| ((r - rmin) / w, (u - umin) / d)).collect()
    } else {
        let s = uv_scale as f64;
        if !(s.is_finite() && s > 0.01) {
            return None;
        }
        // Image rows run along "up", so the top edge sits at the "down" side.
        pr.iter().zip(&pu).map(|(&r, &u)| ((r - rmin) / s, 1.0 - (u - umin) / s)).collect()
    };
    let mut out: Vec<(f64, f64, f64, f64)> =
        v.iter().zip(&st).map(|(p, &(s, t))| (p.lon, p.lat, s, t)).collect();
    // X-Plane wants counter-clockwise exteriors.
    let area: f64 = (0..xy.len())
        .map(|i| {
            let (a, b) = (xy[i], xy[(i + 1) % xy.len()]);
            a.0 * b.1 - b.0 * a.1
        })
        .sum();
    if area < 0.0 {
        out.reverse();
    }
    Some(out)
}

/// The largest distance in metres between two vertices of a decal's points
/// `(lon, lat, s, t)`, in a plane at the first one; 0 for fewer than two. The
/// objects pass sizes a decal's texture by it.
pub fn extent_m(points: &[(f64, f64, f64, f64)]) -> f64 {
    let Some(first) = points.first() else { return 0.0 };
    let plane = Plane::new(LatLon::new(first.1, first.0));
    let xy: Vec<(f64, f64)> = points.iter().map(|p| plane.to_xy(LatLon::new(p.1, p.0))).collect();
    let mut far = 0.0f64;
    for (i, a) in xy.iter().enumerate() {
        for b in &xy[i + 1..] {
            far = far.max((a.0 - b.0).hypot(a.1 - b.1));
        }
    }
    far
}

/// A four-cornered outline whose sides are within 10% of each other in length
/// and whose corners are right angles (to 5 degrees): the shape MSFS gives a
/// decal meant to show its square texture exactly once.
pub fn is_square_quad(vertices: &[LatLon]) -> bool {
    let mut v: Vec<LatLon> = vertices.to_vec();
    if v.len() == 5 && (v[0].lat - v[4].lat).abs() < 1e-9 && (v[0].lon - v[4].lon).abs() < 1e-9 {
        v.pop();
    }
    if v.len() != 4 {
        return false;
    }
    let plane = Plane::new(v[0]);
    let p: Vec<(f64, f64)> = v.iter().map(|q| plane.to_xy(*q)).collect();
    let side = |i: usize| {
        let (a, b) = (p[i], p[(i + 1) % 4]);
        (b.0 - a.0, b.1 - a.1)
    };
    let lens: Vec<f64> = (0..4).map(|i| side(i).0.hypot(side(i).1)).collect();
    let (lo, hi) = lens.iter().fold((f64::MAX, f64::MIN), |a, &x| (a.0.min(x), a.1.max(x)));
    if lo < 1e-3 || hi / lo > 1.1 {
        return false;
    }
    (0..4).all(|i| {
        let (a, b) = (side(i), side((i + 1) % 4));
        let cos = (a.0 * b.0 + a.1 * b.1) / (lens[i] * lens[(i + 1) % 4]);
        cos.abs() < 0.087 // within 5 degrees of a right angle
    })
}

/// A square ground piece is stretched only when it is approximately one
/// source-texture tile across. The apron flag also occurs on larger square
/// pavement pieces; stretching those to one UV repeat makes the whole image
/// look grossly enlarged. Larger pieces must tile at their recorded metre scale.
fn is_single_tile_square(vertices: &[LatLon], uv_scale: f32) -> bool {
    if !is_square_quad(vertices) || !uv_scale.is_finite() || uv_scale <= 0.01 {
        return false;
    }
    let v = distinct_vertices(vertices);
    let plane = Plane::new(v[0]);
    let p: Vec<(f64, f64)> = v.iter().map(|q| plane.to_xy(*q)).collect();
    let longest_side = (0..4)
        .map(|i| (p[(i + 1) % 4].0 - p[i].0).hypot(p[(i + 1) % 4].1 - p[i].1))
        .fold(0.0f64, f64::max);
    longest_side <= uv_scale as f64 * 1.5
}

/// The decal polygons of an airport's aprons, lowest priority first.
pub fn airport_decals(aprons: &[Apron]) -> Vec<DecalPolygon> {
    let mut out = Vec::new();
    for (order, a) in aprons.iter().enumerate() {
        // This lane takes the undrawn pieces; a piece of opacity 0 draws nothing
        // whatever its flag.
        if a.draw || a.opacity() == 0 {
            continue;
        }
        let (Some(name), Some(texture)) = (a.material_name.as_deref(), a.decal_texture.as_deref()) else {
            continue;
        };
        let Some(kind) = classify(name) else { continue };
        // Flag 0x80 stretches the texture once only when the decal is a square
        // quad, matching its square texture (stencils, runway numbers, dirt
        // patches). Hatched areas carry the flag on long strips, and stretching
        // them turns fine hatching into two or three giant stripes, so those tile.
        let stretched = a.flags & 0x80 != 0 && is_square_quad(&a.vertices);
        // Tiled grime is cut off hard at the polygon edge, which MSFS feathers
        // and X-Plane cannot; stretched grime textures fade out on their own. Tiled
        // grime with a falloff of a metre or more is written with a ramp ring (rule C2),
        // the rest stays dropped.
        let soft = a.falloff_m.is_finite() && a.falloff_m >= RING_MIN_FALLOFF_M;
        if kind == DecalKind::Grime && !stretched && !soft {
            continue;
        }
        let frame = a.tiling_frame.as_deref();
        if let Some(points) = texture_polygon_in(&a.vertices, frame, a.uv_scale, a.uv_rotation, stretched) {
            // Only tiled grime has a ring here: a marking keeps its edge, a stretched piece fades on its own.
            let SoftRing { quads, dropped, footprint } = if kind == DecalKind::Grime && !stretched {
                soft_ring(&points, a.falloff_m)
            } else {
                SoftRing::default()
            };
            // A grime piece none of whose edges could take a quad would only be a hard edge: dropped as before.
            if kind == DecalKind::Grime && !stretched && quads.is_empty() {
                continue;
            }
            out.push(DecalPolygon {
                texture: texture.to_string(),
                texture_path: a.decal_texture_path.clone(),
                fallback_texture: None,
                stretched,
                kind,
                priority: a.priority,
                points,
                colour: a.colour().map(|c| xp_colour(chroma_boost(c, CHROMA_GAIN))),
                tier: 1,
                order: order as u32,
                on_runway: false,
                shift: 0,
                alpha: a.opacity(),
                opacity: a.opacity(),
                falloff_m: a.falloff_m,
                ring: quads,
                footprint,
                ring_dropped: dropped,
            });
        }
    }
    // MSFS stores the priority as a u32 holding a signed value.
    out.sort_by_key(|d| (d.kind.rank(), d.priority as i32));
    out
}

/// Brick and block paving must keep its recorded metre-based repeat even
/// when the source's one-image flag is also set. Stretching a small square
/// brick apron to one texture image makes its pattern scale differ from the
/// adjacent larger pieces. Material-backed aprons are recognised by their
/// resolved name or texture filename as well as by the explicit BGL surface.
fn is_repeating_brick_pavement(apron: &Apron) -> bool {
    if apron.surface == Surface::Brick {
        return true;
    }
    let has_brick_semantics = |value: &str| {
        let value = value.to_ascii_lowercase();
        ["brick", "paver", "paving_block", "paving-block"]
            .iter()
            .any(|token| value.contains(token))
    };
    apron.material_name.as_deref().is_some_and(has_brick_semantics)
        || apron.decal_texture.as_deref().is_some_and(has_brick_semantics)
}

/// The drawn pavement of an airport's aprons as textured polygons, in the
/// package's drawing order. Exact MaterialLib images are preferred; missing
/// references may already have been filled from a decodable, ground-named
/// image in the source package. No generic X-Plane tile is invented here.
pub fn airport_ground(aprons: &[Apron]) -> Vec<DecalPolygon> {
    airport_ground_for_sim(aprons, SimKind::Unknown)
}

/// Brick/paver aprons in the VHHH source have a metre repeat which renders
/// too tightly in X-Plane: the visible brick courses are markedly narrower
/// than the source appearance. Apply the physical repeat correction based on
/// the material itself, not the source simulator version.
pub fn airport_ground_for_sim(aprons: &[Apron], _sim: SimKind) -> Vec<DecalPolygon> {
    const BRICK_REPEAT_FACTOR: f32 = 1.5;
    let mut out = Vec::new();
    let mut textured_aprons = 0usize;
    let mut degenerate_aprons = 0usize;
    let mut headings_centi_degrees = BTreeSet::new();
    for (order, a) in aprons.iter().enumerate().filter(|(_, a)| a.is_drawn()) {
        let Some(texture) = a.decal_texture.as_deref() else { continue };
        textured_aprons += 1;
        // MSFS tiles ground materials every `uv_scale` metres; a few records
        // leave it unset, and 25 m is what every iniBuilds apron uses.
        let source_scale = if a.uv_scale.is_finite() && a.uv_scale > 0.01 { a.uv_scale } else { 25.0 };
        let scale = if is_repeating_brick_pavement(a) {
            source_scale * BRICK_REPEAT_FACTOR
        } else {
            source_scale
        };
        // Flag bit 0x08 marks a piece whose texture is one whole picture (drain
        // and manhole covers, stencils): on a square quad it is laid once over
        // the quad, not tiled from its corner. Other pieces tile.
        let stretched = a.flags & 0x08 != 0
            && !is_repeating_brick_pavement(a)
            && is_single_tile_square(&a.vertices, scale);
        let heading_deg = a.uv_heading_degrees.unwrap_or_else(|| {
            effective_apron_texture_heading(&a.vertices, a.tiling_frame.as_deref(), a.uv_rotation)
        });
        let heading = heading_deg.to_radians();
        headings_centi_degrees.insert((heading_deg * 100.0).round() as i32);
        tracing::debug!(
            "ground apron {} texture {:?}: effective POL UV heading {:.2}° (stored rotation {:.2}°)",
            order + 1,
            texture,
            heading_deg,
            a.uv_rotation.to_degrees(),
        );
        if let Some(points) = texture_polygon_in_with_bounds(
            &a.vertices,
            a.tiling_frame.as_deref(),
            a.uv_bounds_frame.as_deref().or(a.tiling_frame.as_deref()),
            scale,
            heading,
            stretched,
        ) {
            // A tiled piece with a falloff gets the ramp ring of rule C2; a stretched one fades on its own.
            let SoftRing { quads, dropped, footprint } =
                if stretched { SoftRing::default() } else { soft_ring(&points, a.falloff_m) };
            out.push(DecalPolygon {
                texture: texture.to_string(),
                texture_path: a.decal_texture_path.clone(),
                fallback_texture: None,
                stretched,
                kind: DecalKind::Ground,
                priority: a.priority,
                points,
                colour: a.colour().map(xp_colour),
                tier: 1,
                order: order as u32,
                on_runway: false,
                shift: 0,
                alpha: a.opacity(),
                opacity: a.opacity(),
                falloff_m: a.falloff_m,
                ring: quads,
                footprint,
                ring_dropped: dropped,
            });
        } else {
            degenerate_aprons += 1;
        }
    }
    tracing::info!(
        "ground apron UV setup: {} textured apron component(s), {} emitted POL feature(s), {} degenerate outline(s), {} distinct effective heading(s)",
        textured_aprons,
        out.len(),
        degenerate_aprons,
        headings_centi_degrees.len(),
    );
    out.sort_by_key(|d| d.priority as i32);
    out
}

/// Solid MSFS airport PaintedPolygon regions (including yellow ground patches).
/// They share the same draped-solid writer as flat apron paint, so they remain
/// visible on top of both apt.dat pavement and the generated ground textures.
pub fn airport_painted_polygons(polygons: &[PaintedPolygon]) -> Vec<DecalPolygon> {
    polygons.iter().enumerate().filter_map(|(order, polygon)| {
        if polygon.colour[3] == 0 || polygon.vertices.len() < 3 { return None; }
        let points = texture_polygon_in(&polygon.vertices, None, 25.0, 0.0, false)?;
        let rgb = [polygon.colour[0], polygon.colour[1], polygon.colour[2]];
        let alpha = polygon.colour[3];
        Some(DecalPolygon {
            texture: String::new(),
            texture_path: None,
            fallback_texture: None,
            stretched: false,
            kind: DecalKind::Paint,
            priority: i32::MAX as u32,
            points,
            colour: Some(xp_colour(chroma_boost(rgb, CHROMA_GAIN))),
            tier: 1,
            order: order as u32,
            // PaintedPolygon is an airport-surface patch. It must not be put
            // in the runway lane: taxiway pavement is drawn above runways and
            // would cover a patch incorrectly placed in the runways group.
            on_runway: false,
            shift: 0,
            alpha,
            opacity: alpha,
            falloff_m: 0.0,
            ring: Vec::new(),
            footprint: None,
            ring_dropped: 0,
        })
    }).collect()
}

/// How far beyond a runway's width, on each side, a piece still counts as on
/// the runway: the edge strips MSFS draws sit on the rectangle's edge.
const RUNWAY_SIDE_GROW_M: f64 = 3.0;
/// The share of a piece's own area that must lie inside a runway's grown
/// rectangle for the piece to be on it.
const ON_RUNWAY_SHARE: f64 = 0.5;

/// The grown rectangles of the runways the apt.dat gets rows for (the same
/// test as `convert::runways::build`), in the plane at the first of them:
/// 3 m more on each side and, at each end, the blast-pad length the row writes
/// (the larger of blast pad and overrun, taken as the longer of the two ends
/// at both), so paint on a blast pad is on the runway too.
fn runway_zones(runways: &[Runway]) -> Option<(Plane, Vec<Footprint>)> {
    let valid: Vec<&Runway> = runways
        .iter()
        .filter(|r| r.surface != Surface::Water && r.length_m > 1.0 && r.width_m > 0.0 && r.centre.is_valid())
        .collect();
    let plane = Plane::new(valid.first()?.centre);
    let zones = valid
        .iter()
        .map(|r| {
            let pad = r.ends.iter().map(|e| e.blast_pad_m.max(e.overrun_m)).fold(0.0f32, f32::max) as f64;
            runway_footprint(r, &plane, pad, RUNWAY_SIDE_GROW_M)
        })
        .collect();
    Some((plane, zones))
}

/// Whether a piece is on a runway: at least half of its own area lies inside
/// one of the grown rectangles in `zones` (see [`runway_zones`]). A piece that
/// crosses a runway with most of its area off it is not.
pub fn on_runway(piece: &Footprint, zones: &[Footprint]) -> bool {
    let area = piece.area();
    area > 0.0 && zones.iter().any(|z| intersection_area(piece, z) >= ON_RUNWAY_SHARE * area)
}

/// Lift the ground pieces that lie on a runway into the runway lane (set
/// [`DecalPolygon::on_runway`]); returns how many it lifted.
pub fn lift_runway_ground(decals: &mut [DecalPolygon], runways: &[Runway]) -> usize {
    let Some((plane, zones)) = runway_zones(runways) else { return 0 };
    let mut lifted = 0;
    for d in decals.iter_mut().filter(|d| d.kind == DecalKind::Ground && !d.on_runway) {
        let piece = Footprint::new(d.points.iter().map(|p| plane.to_xy(LatLon::new(p.1, p.0))).collect());
        if on_runway(&piece, &zones) {
            d.on_runway = true;
            lifted += 1;
        }
    }
    lifted
}

/// Mark textured stencil/number decals whose own footprint lies on a runway.
/// These are not runway-surface ground textures: they are glyph artwork and
/// must be exported as OBJ geometry so concave outlines and UVs are preserved.
pub fn lift_runway_markings(decals: &mut [DecalPolygon], runways: &[Runway]) -> usize {
    let Some((plane, zones)) = runway_zones(runways) else { return 0 };
    let mut lifted = 0;
    for decal in decals.iter_mut().filter(|d| d.kind == DecalKind::Marking && !d.on_runway) {
        let footprint = Footprint::new(
            decal.points.iter().map(|point| plane.to_xy(LatLon::new(point.1, point.0))).collect(),
        );
        if on_runway(&footprint, &zones) {
            decal.on_runway = true;
            lifted += 1;
        }
    }
    lifted
}

/// The flat-colour paint of an airport's runways: every drawn apron piece
/// with no texture whose tint gives a colour ([`paint_colour`]) and that lies
/// on a runway ([`on_runway`]), as a [`DecalKind::Paint`] polygon in the
/// runway lane, lowest priority first. MSFS paints a runway with such pieces
/// (a black underlay and white dashes, bars and numerals); the apt.dat can
/// only carry them as pavement rows, which X-Plane draws under its own runway.
pub fn airport_runway_paint(aprons: &[Apron], runways: &[Runway]) -> Vec<DecalPolygon> {
    airport_runway_paint_counted(aprons, runways).0
}

/// [`airport_runway_paint`] with the count of pieces on a runway that were
/// left out because their tint gives no colour.
pub fn airport_runway_paint_counted(aprons: &[Apron], runways: &[Runway]) -> (Vec<DecalPolygon>, usize) {
    let mut out = Vec::new();
    let mut no_colour = 0;
    let Some((plane, zones)) = runway_zones(runways) else { return (out, 0) };
    for (order, a) in aprons.iter().enumerate() {
        if !a.is_drawn() || a.decal_texture.is_some() || a.vertices.len() < 3 {
            continue;
        }
        let piece = Footprint::new(a.vertices.iter().map(|&v| plane.to_xy(v)).collect());
        if !on_runway(&piece, &zones) {
            continue;
        }
        let Some(colour) = paint_colour(a.tint) else {
            no_colour += 1;
            continue;
        };
        // A near-black piece is a shade: the MSFS tint itself, translucent
        // (the paint colour curve would lighten it); any other piece is paint.
        // The alpha is the record's Opacity where it is below 255 (rule A1': the
        // layer alpha MSFS blends the piece by); at 255 a shade keeps
        // `SHADE_ALPHA`, the stand-in for a stock texture's grain, and paint
        // stays opaque.
        let opacity = a.opacity();
        let (colour, alpha) = if is_shade_tint(a.tint) {
            ([a.tint[0], a.tint[1], a.tint[2]], if opacity < OPAQUE { opacity } else { SHADE_ALPHA })
        } else {
            (xp_colour(chroma_boost(colour, CHROMA_GAIN)), opacity)
        };
        // A solid has no texture to lay out; 25 m is the tile the .pol scales.
        if let Some(points) = texture_polygon_in(&a.vertices, None, 25.0, 0.0, false) {
            let SoftRing { quads, dropped, footprint } = soft_ring(&points, a.falloff_m);
            out.push(DecalPolygon {
                texture: String::new(),
                texture_path: None,
                fallback_texture: None,
                stretched: false,
                kind: DecalKind::Paint,
                priority: a.priority,
                points,
                colour: Some(colour),
                tier: 1,
                order: order as u32,
                on_runway: true,
                shift: 0,
                alpha,
                opacity,
                falloff_m: a.falloff_m,
                ring: quads,
                footprint,
                ring_dropped: dropped,
            });
        }
    }
    out.sort_by_key(|d| d.priority as i32);
    (out, no_colour)
}

/// The soft flat-colour drapes of an airport (rule H-a): every drawn apron
/// piece with no texture whose record's Opacity is below 255, that lies off the
/// runways ([`on_runway`]; on a runway the paint lane has it) and whose tint
/// gives a colour ([`tint_colour`]: the identity tint is a texture as it is, not paint), as a [`DecalKind::Stain`] polygon. The
/// piece stays an apt.dat row (the physics and WorldEditor need it); the stain
/// is MSFS's translucent look over it, a solid of its colour at the record's
/// exact opacity with the soft ring of [`soft_ring`] when it has a falloff.
/// The colour is a ground piece's: [`xp_colour`] of the paint colour without the
/// chroma boost a marking gets, and the tint itself for a near-black shade
/// ([`is_shade_tint`]). Stains have no lane in [`tier_decals`]: they are
/// written on the slot `runways -1` (see [`pol_layer_in`]), above every
/// `taxiways` slot, whatever the ground pieces' tiers. Lowest priority first.
pub fn airport_stains(aprons: &[Apron], runways: &[Runway]) -> Vec<DecalPolygon> {
    airport_stains_counted(aprons, runways).0
}

/// [`airport_stains`] with the count of soft off-runway pieces left out
/// because their tint gives no colour.
pub fn airport_stains_counted(aprons: &[Apron], runways: &[Runway]) -> (Vec<DecalPolygon>, usize) {
    let (out, no_colour, _) = airport_stains_report(aprons, runways);
    (out, no_colour)
}

/// [`airport_stains_counted`] plus the count of stains left out because MSFS
/// hides them under an opaque piece (see [`airport_stains_report`]'s rule).
pub fn airport_stains_report(aprons: &[Apron], runways: &[Runway]) -> (Vec<DecalPolygon>, usize, usize) {
    let mut out = Vec::new();
    let mut hidden = 0;
    let mut no_colour = 0;
    // No runway at all: every piece is off it.
    let zones = runway_zones(runways);
    // The opaque drawn pieces' footprints, made when a stain first needs them.
    let plane = aprons.iter().find_map(|a| a.vertices.first()).map(|&v| Plane::new(v));
    let mut covers: Vec<Option<Footprint>> = (0..aprons.len()).map(|_| None).collect();
    for (order, a) in aprons.iter().enumerate() {
        if !a.is_drawn() || a.decal_texture.is_some() || a.vertices.len() < 3 || a.opacity() == OPAQUE {
            continue;
        }
        if let Some((plane, zones)) = &zones {
            let piece = Footprint::new(a.vertices.iter().map(|&v| plane.to_xy(v)).collect());
            if on_runway(&piece, zones) {
                continue;
            }
        }
        // A stain is a stock material with a texture in MSFS: the identity tint
        // (255,255,255) is that texture as it is, not white paint.
        let Some(colour) = tint_colour(a.tint) else {
            no_colour += 1;
            continue;
        };
        let colour = if is_shade_tint(a.tint) { [a.tint[0], a.tint[1], a.tint[2]] } else { xp_colour(colour) };
        if let Some(points) = texture_polygon_in(&a.vertices, None, 25.0, 0.0, false) {
            // An opaque drawn piece MSFS puts above the stain, no smaller than
            // it and covering at least half of it, hides it: X-Plane would draw
            // the stain (slot `runways -1`) over that piece, so none is written.
            if let Some(plane) = &plane {
                let stain_foot = Footprint::new(a.vertices.iter().map(|&v| plane.to_xy(v)).collect());
                let hides = |j: usize, c: &Apron, covers: &mut Vec<Option<Footprint>>| {
                    if j == order || !c.is_drawn() || c.opacity() != OPAQUE || c.vertices.len() < 3 {
                        return false;
                    }
                    if (c.priority as i32, j) <= (a.priority as i32, order) {
                        return false;
                    }
                    let foot = covers[j].get_or_insert_with(|| Footprint::new(c.vertices.iter().map(|&v| plane.to_xy(v)).collect()));
                    foot.area() >= stain_foot.area() && overlaps(&stain_foot, foot, 0.5)
                };
                let mut is_hidden = false;
                for (j, c) in aprons.iter().enumerate() {
                    if hides(j, c, &mut covers) {
                        is_hidden = true;
                        break;
                    }
                }
                if is_hidden {
                    hidden += 1;
                    continue;
                }
            }
            let SoftRing { quads, dropped, footprint } = soft_ring(&points, a.falloff_m);
            out.push(DecalPolygon {
                texture: String::new(),
                texture_path: None,
                fallback_texture: None,
                stretched: false,
                kind: DecalKind::Stain,
                priority: a.priority,
                points,
                colour: Some(colour),
                tier: 1,
                order: order as u32,
                on_runway: false,
                shift: 0,
                alpha: a.opacity(),
                opacity: a.opacity(),
                falloff_m: a.falloff_m,
                ring: quads,
                footprint,
                ring_dropped: dropped,
            });
        }
    }
    out.sort_by_key(|d| d.priority as i32);
    (out, no_colour, hidden)
}

/// How many of `stains` MSFS draws below an overlapping textured drawn piece
/// of `ground` ([`airport_ground`]: a higher priority, or an equal one and a
/// later record) that X-Plane draws below them, since the stains' slot
/// `runways -1` is above every `taxiways` slot. The cost of giving the stains
/// a slot of their own instead of tiering them; reported per airport.
///
/// Only ground pieces that were not lifted onto the runway
/// ([`DecalPolygon::on_runway`], see [`lift_runway_ground`]) count: those
/// are drawn on `runways 1-5`, above the stain, as MSFS draws them. Two biases
/// are kept: the stain is measured by its outline, not by its ring footprint
/// (the ring would add a few overlaps), and an equal-priority pair counts at
/// [`OVERLAP_SHARE`] (0.05) where `tier_impl` uses 0.6, so it counts a little
/// more than the tiering would order.
pub fn stains_below_textured(stains: &[DecalPolygon], ground: &[DecalPolygon]) -> usize {
    let Some(first) = stains.first().and_then(|s| s.points.first()) else { return 0 };
    let plane = Plane::new(LatLon::new(first.1, first.0));
    let foot = |d: &DecalPolygon| Footprint::new(d.points.iter().map(|p| plane.to_xy(LatLon::new(p.1, p.0))).collect());
    let ground: Vec<&DecalPolygon> = ground.iter().filter(|g| !g.on_runway).collect();
    let ground_feet: Vec<Footprint> = ground.iter().map(|g| foot(g)).collect();
    stains
        .iter()
        .filter(|s| {
            let sf = foot(s);
            ground.iter().zip(&ground_feet).any(|(g, gf)| {
                (g.priority as i32, g.order) > (s.priority as i32, s.order) && overlaps(&sf, gf, OVERLAP_SHARE)
            })
        })
        .count()
}

/// How many of `stains` have, over at least half their area, a marking, a grime
/// patch or a piece of runway paint that MSFS draws BELOW the stain (a smaller
/// priority, or an equal one and an earlier record) and that X-Plane draws
/// above it: the slots of the markings and of `runways 1-5` lie above the
/// stains' `runways -1`. The reverse of [`stains_below_textured`]; same
/// biases (the stain's outline, not its ring footprint).
pub fn stains_over_lower(
    stains: &[DecalPolygon],
    markings: &[DecalPolygon],
    grime: &[DecalPolygon],
    paint: &[DecalPolygon],
) -> usize {
    let Some(first) = stains.first().and_then(|s| s.points.first()) else { return 0 };
    let plane = Plane::new(LatLon::new(first.1, first.0));
    let foot = |d: &DecalPolygon| Footprint::new(d.points.iter().map(|p| plane.to_xy(LatLon::new(p.1, p.0))).collect());
    let lower: Vec<(&DecalPolygon, Footprint)> =
        markings.iter().chain(grime).chain(paint).map(|d| (d, foot(d))).collect();
    stains
        .iter()
        .filter(|s| {
            let sf = foot(s);
            lower.iter().any(|(m, mf)| {
                (m.priority as i32, m.order) < (s.priority as i32, s.order) && overlaps(&sf, mf, 0.5)
            })
        })
        .count()
}

/// The width of a soft ring as a share of the piece's falloff (rule C1, D3):
/// the 30L fit of the MSFS shot puts the edge ramp about 0.6 of the falloff
/// wide, centred 0.2 outside the outline; the SDK card says the full falloff.
/// One constant, settled by the editor round trip.
pub const RING_WIDTH_PER_FALLOFF: f64 = 0.5;

/// The smallest falloff, in metres, that gets a ring: under it the edge is
/// left as hard as it is (the four 0.5 m strips of Dubai's 30L).
pub const RING_MIN_FALLOFF_M: f32 = 1.0;

/// Two outline vertices closer than this, in metres, are one for the ring: a
/// quad on an edge a millimetre long is a sliver with nothing to show.
const RING_MERGE_M: f64 = 0.001;

/// One quad of a soft ring: `(lon, lat, s, t)` per corner, counter-clockwise,
/// in the order inner, outer, outer, inner.
pub type RingQuad = [(f64, f64, f64, f64); 4];

/// What [`soft_ring`] makes of a piece.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SoftRing {
    /// The usable quads, one per edge of the piece.
    pub quads: Vec<RingQuad>,
    /// The edges whose quad could not be written (flipped or a bow-tie).
    pub dropped: usize,
    /// The outset outline (lon, lat), when no quad was dropped.
    pub footprint: Option<Vec<(f64, f64)>>,
}

/// The soft outer ring of a flat-colour piece with a falloff (rule C1): MSFS
/// ramps the piece's alpha across its edge, and a DSF polygon steps at it, so
/// the piece is kept as it is and a ring of quads, the outline pushed out by
/// [`RING_WIDTH_PER_FALLOFF`] times `falloff_m` with mitred corners, one quad
/// per edge, fades from the piece's alpha on the outline to nothing outside
/// it. The quads carry `s` 0.5 everywhere and `t` 1 on the two corners on the
/// outline, 0 on the two outside, to be drawn over a ramp texture whose top
/// row is the piece's alpha and bottom row clear (`texture::ramp_png`).
///
/// `points` is the piece's outline as a polygon (lon, lat, s, t), counter-
/// clockwise as [`texture_polygon_in`] gives it (a clockwise one is read the
/// other way round). The quads are counter-clockwise, in the order inner,
/// outer, outer, inner, and their inner corners are the piece's own (lon,
/// lat) values, never recomputed, so they decode to the piece's vertices
/// (the DSF writer pools a piece and its quads together). A quad that cannot
/// be a polygon (see [`quad_usable`]: a notch narrower than twice the ring
/// flips or twists it) is dropped and counted, the piece and the other quads
/// kept. Nothing for a falloff under [`RING_MIN_FALLOFF_M`] or a degenerate
/// outline. The footprint is the outset outline, given only when no quad was
/// dropped (an outset that crosses itself measures nothing).
pub fn soft_ring(points: &[(f64, f64, f64, f64)], falloff_m: f32) -> SoftRing {
    if !(falloff_m.is_finite() && falloff_m >= RING_MIN_FALLOFF_M) {
        return SoftRing::default();
    }
    let w = RING_WIDTH_PER_FALLOFF * f64::from(falloff_m);
    let Some(first) = points.first() else { return SoftRing::default() };
    let plane = Plane::new(LatLon::new(first.1, first.0));
    // The distinct vertices (two within a millimetre are one, and a closing repeat is
    // dropped), with the (lon, lat) each came from.
    let near = |a: (f64, f64), b: (f64, f64)| (a.0 - b.0).abs() < RING_MERGE_M && (a.1 - b.1).abs() < RING_MERGE_M;
    let mut ring: Vec<((f64, f64), (f64, f64))> = Vec::with_capacity(points.len());
    for p in points {
        let xy = plane.to_xy(LatLon::new(p.1, p.0));
        if !(xy.0.is_finite() && xy.1.is_finite()) {
            continue;
        }
        if ring.last().is_none_or(|q| !near(q.1, xy)) {
            ring.push(((p.0, p.1), xy));
        }
    }
    if ring.len() > 1 && near(ring[0].1, ring[ring.len() - 1].1) {
        ring.pop();
    }
    let xy: Vec<(f64, f64)> = ring.iter().map(|v| v.1).collect();
    if ring.len() < 3 || crate::geo::poly::signed_area(&xy) == 0.0 {
        return SoftRing::default();
    }
    if crate::geo::poly::signed_area(&xy) < 0.0 {
        ring.reverse();
    }
    let xy: Vec<(f64, f64)> = ring.iter().map(|v| v.1).collect();
    let outer = crate::geo::poly::outset_ring(&xy, w);
    if outer.len() != ring.len() {
        return SoftRing::default();
    }
    let lonlat = |o: (f64, f64)| {
        let p = plane.to_latlon(o.0, o.1);
        (p.lon, p.lat)
    };
    let n = ring.len();
    let mut out = SoftRing::default();
    for i in 0..n {
        let j = (i + 1) % n;
        if !quad_usable(xy[i], outer[i], outer[j], xy[j]) {
            out.dropped += 1;
            continue;
        }
        let (oi, oj) = (lonlat(outer[i]), lonlat(outer[j]));
        out.quads.push([
            (ring[i].0 .0, ring[i].0 .1, 0.5, 1.0),
            (oi.0, oi.1, 0.5, 0.0),
            (oj.0, oj.1, 0.5, 0.0),
            (ring[j].0 .0, ring[j].0 .1, 0.5, 1.0),
        ]);
    }
    if out.dropped == 0 {
        out.footprint = Some(outer.into_iter().map(lonlat).collect());
    }
    out
}

/// Whether the quad `r_i`, `o_i`, `o_j`, `r_j` (the inner edge's ends and the
/// outer edge's, metres, the ring counter-clockwise) can be a DSF polygon,
/// which may not cross itself and is drawn counter-clockwise. Not when it is
/// flipped: its signed area is 0 or less, or the outer edge runs against the
/// inner one; nor when it is a bow-tie: its two side edges `r_i o_i` and
/// `r_j o_j` cross, or its outer edge crosses its inner edge.
fn quad_usable(r_i: (f64, f64), o_i: (f64, f64), o_j: (f64, f64), r_j: (f64, f64)) -> bool {
    let corners = [r_i, o_i, o_j, r_j];
    if !corners.iter().all(|c| c.0.is_finite() && c.1.is_finite()) {
        return false;
    }
    if crate::geo::poly::signed_area(&corners) <= 0.0 {
        return false;
    }
    let (inner, outer) = ((r_j.0 - r_i.0, r_j.1 - r_i.1), (o_j.0 - o_i.0, o_j.1 - o_i.1));
    if outer.0 * inner.0 + outer.1 * inner.1 <= 0.0 {
        return false;
    }
    !(segments_cross(r_i, o_i, r_j, o_j) || segments_cross(r_i, r_j, o_i, o_j))
}

/// Whether the segments `a b` and `c d` cross at a point inside both.
fn segments_cross(a: (f64, f64), b: (f64, f64), c: (f64, f64), d: (f64, f64)) -> bool {
    let side = |p: (f64, f64), q: (f64, f64), r: (f64, f64)| (q.0 - p.0) * (r.1 - p.1) - (q.1 - p.1) * (r.0 - p.0);
    let (s1, s2, s3, s4) = (side(a, b, c), side(a, b, d), side(c, d, a), side(c, d, b));
    ((s1 > 0.0 && s2 < 0.0) || (s1 < 0.0 && s2 > 0.0)) && ((s3 > 0.0 && s4 < 0.0) || (s3 < 0.0 && s4 > 0.0))
}

/// The layer group and offset of a decal's `.pol` (`LAYER_GROUP` line), from
/// its role and its tier. X-Plane draws definitions that share a layer group
/// and offset in an order of its own, whatever the order of the DSF rows, so
/// pieces that must stack get an offset each. The groups run taxiways <
/// runways < markings < airports, and the offsets -5..5 inside a group:
/// - ground textures sit just above the apt.dat pavement: `taxiways 1` to `5`,
///   by tier (nothing else uses `taxiways 2` to `5`);
/// - grime is `markings -5` at any depth (below the projected-mesh ladder's
///   `markings -4` and `-3`, which nothing else shares);
/// - a marking MSFS draws above the painted lines ([`DecalPolygon::draw_above`])
///   is `markings 1` to `5` by tier, above apt.dat's lines at `markings 0`;
/// - any other marking keeps the flat-colour borders and fills at `markings -2`
///   and the textured ones (glyphs, stripes, stencils) at `markings -1`;
/// - a [`DecalKind::Stain`] (a soft flat-colour piece off the runway) is
///   `runways -1` at any tier: above every `taxiways` slot, below X-Plane's own
///   runway pavement at `runways 0`.
///
/// A tier above 5 counts as 5. A piece in the runway lane has its layer from
/// [`pol_layer_in`] and [`runway_layer`].
pub fn pol_layer(kind: DecalKind, solid: bool, draw_above: bool, tier: u8) -> String {
    pol_layer_in(kind, solid, draw_above, tier, None)
}

/// [`pol_layer`] for a piece that may be in the runway lane: `runway` is
/// `Some(shift)` for a ground or paint piece on a runway (see
/// [`DecalPolygon::on_runway`], [`DecalPolygon::shift`]).
pub fn pol_layer_in(kind: DecalKind, solid: bool, draw_above: bool, tier: u8, runway: Option<u8>) -> String {
    if let (Some(shift), DecalKind::Ground | DecalKind::Paint) = (runway, kind) {
        return runway_layer(tier, shift);
    }
    let tier = tier.clamp(1, 5);
    match kind {
        DecalKind::Ground => format!("taxiways {tier}"),
        DecalKind::Paint => runway_layer(tier, 0),
        DecalKind::Stain => "runways -1".to_string(),
        DecalKind::Grime => "markings -5".to_string(),
        DecalKind::Marking if draw_above => format!("markings {tier}"),
        DecalKind::Marking if solid => "markings -2".to_string(),
        DecalKind::Marking => "markings -1".to_string(),
    }
}

/// The layer of the runway lane (the pieces on a runway, over X-Plane's own
/// runway pavement, which is drawn at `runways 0`): tier 1 is `runways 1`
/// (Laminar's slot for a drape over airport pavement), tier `t` of 2 and above
/// is `runways t + shift`, at most 5. The shift keeps the lane's tiers clear of
/// the slots the airport's projected-mesh ladder uses (see [`runway_shift`]).
pub fn runway_layer(tier: u8, shift: u8) -> String {
    let tier = tier.clamp(1, 5);
    if tier == 1 {
        "runways 1".to_string()
    } else {
        format!("runways {}", (tier + shift).min(5))
    }
}

/// The shift of an airport's runway lane: `mesh_slots` is the number of
/// `runways` slots its projected-mesh ladder uses (`runways 2` up, at most 4)
/// and `top` the lane's highest tier. Tiers 2 and up move up by the number of
/// mesh slots, but never past `runways 5`, so the lane's tiers stay distinct
/// (paint of two tiers never shares a slot, since X-Plane ignores the DSF
/// order inside one) and any sharing is with a mesh slot.
pub fn runway_shift(mesh_slots: u8, top: u8) -> u8 {
    mesh_slots.min(5u8.saturating_sub(top))
}

/// The short tag of a layer for a `.pol` file name: `x2` for `taxiways 2`,
/// `mp3` for `markings 3`, `mm1` for `markings -1`, `m0` for `markings 0`, `rm1`
/// for `runways -1`.
pub fn layer_tag(layer: &str) -> String {
    let (group, offset) = layer.split_once(' ').unwrap_or((layer, ""));
    let n: i32 = offset.parse().unwrap_or(0);
    match (group, n) {
        ("taxiways", n) => format!("x{n}"),
        ("runways", n) if n < 0 => format!("rm{}", -n),
        ("markings", n) if n > 0 => format!("mp{n}"),
        ("markings", n) if n < 0 => format!("mm{}", -n),
        ("markings", _) => "m0".to_string(),
        (g, n) => format!("{}{n}", g.chars().next().unwrap_or('l')),
    }
}

/// The `.pol` definition for a decal texture. `solid` says the planned
/// texture is one flat colour (a `solid_*.png` shared with every piece of that
/// colour), which the writer knows from the texture's plan; `draw_above` and
/// `tier` are the piece's (see [`pol_layer`]).
pub fn pol_text(texture_path: &str, stretched: bool, kind: DecalKind, solid: bool, draw_above: bool, tier: u8) -> String {
    pol_text_in(texture_path, stretched, kind, solid, draw_above, tier, None)
}

/// [`pol_text`] for a piece that may be in the runway lane (see [`pol_layer_in`]).
pub fn pol_text_in(
    texture_path: &str,
    stretched: bool,
    kind: DecalKind,
    solid: bool,
    draw_above: bool,
    tier: u8,
    runway: Option<u8>,
) -> String {
    let tex = if stretched { "TEXTURE_NOWRAP" } else { "TEXTURE" };
    let layer = pol_layer_in(kind, solid, draw_above, tier, runway);
    format!("A\n850\nDRAPED_POLYGON\n\n{tex} {texture_path}\nSCALE 25 25\nLAYER_GROUP {layer}\n")
}

/// What [`tier_decals_counted`] saw, for the development tools.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct TierStats {
    /// Pieces in the two lanes that get tiers (ground, draw-above markings).
    pub pieces: usize,
    /// Pairs of overlapping pieces of different look that were put in an order.
    pub edges: usize,
    /// Of those, the pairs of equal priority, ordered by record position.
    pub record_order_edges: usize,
    /// Overlapping pairs of different look with the same priority and the
    /// same record position, which get no order (counted only on request).
    pub tied_pairs: usize,
    /// Overlapping pairs of different look and equal priority that share
    /// 5 % but under [`EQUAL_PRIORITY_SHARE`] of the smaller piece: left
    /// unordered (counted only on request).
    pub weak_pairs: usize,
    /// The deepest chain of overlapping pieces, before the clamp.
    pub deepest: usize,
    /// Ordered pairs of pieces ordered against each other (different look, overlapping) that the
    /// clamp to five tiers put in one slot (one tier), where X-Plane's own draw order decides.
    pub shared_tier_pairs: usize,
    /// Overlapping pairs of equal priority between two glyphs (see
    /// [`tier_decals`]) that were left unordered so they do not consume tiers.
    pub glyph_edges_skipped: usize,
}

/// What decides the `.pol` a piece is written from: texture (lower case) and
/// the file it is read from (two material folders can hold one name and plan
/// two copies), colour, stretched flag, kind and whether the piece is a
/// translucent solid (a shade and a paint of one colour are two looks; see
/// [`translucent_solid`]).
type Look = (String, Option<std::path::PathBuf>, Option<[u8; 3]>, bool, DecalKind, bool);

/// Whether a piece is a flat-colour solid written below full alpha: the one
/// piece whose alpha enters its look, and only as this yes or no. Translucent
/// solids of one colour commute (the composite is `c (1 - prod T) + bare prod T`
/// whatever the order), so two of them at different alphas need no order and
/// are one look; with the exact alpha in the key the runway lane of Dubai would
/// go from 5 looks to 12 and its deepest chain from 6 to 8. A textured piece's
/// look ignores its alpha altogether, so the pieces of one texture stay one look
/// at any opacity (the faded copies of the textured lanes share it).
fn translucent_solid(d: &DecalPolygon) -> bool {
    d.kind == DecalKind::Paint && d.alpha < OPAQUE
}

/// A piece's overlap with another counts at this share of the smaller piece.
const OVERLAP_SHARE: f64 = 0.05;
/// The share of the smaller piece a pair of EQUAL priority must overlap to be
/// ordered. Equal priority is MSFS's weak signal (the record order decides),
/// so it orders only pieces that truly stack, most of the smaller one covered
/// (a rim over a fill); glyph quads that touch only by their transparent
/// margins (the letters of one box share a priority and overlap each other)
/// stay unordered, which keeps their chains from pushing the pieces below them
/// to the bottom of the clamp. Pairs of different priority keep
/// [`OVERLAP_SHARE`].
const EQUAL_PRIORITY_SHARE: f64 = 0.6;
/// Pieces whose box is wider than this skip the grid and meet every piece by box.
const BIG_M: f64 = 400.0;
/// The grid's cell, in metres.
const GRID_M: f64 = 25.0;

/// Give every ground piece and every draw-above marking its tier: the layer
/// offset that makes X-Plane stack overlapping pieces in MSFS's order.
///
/// MSFS draws a higher priority above a lower one, and among equal priorities
/// the later record above the earlier ([`DecalPolygon::order`]). Two pieces
/// need an order when they are of the same lane (ground, or draw-above
/// markings), their looks differ (texture, colour, stretched flag, kind; pieces
/// of one look are written from one `.pol` and never need one) and they
/// really overlap (at least 5 % of the smaller piece's area, or
/// [`EQUAL_PRIORITY_SHARE`] when the priorities are equal). With `b` the
/// longest chain of such pieces from the bottom up to and including the piece
/// and `h` the longest chain from it up, counting itself, the tier is
/// `max(1, min(b, 6 - h))`: the clamp to five tiers anchors at the top, so the
/// five pieces on top of any chain keep distinct tiers and the pieces below
/// them share tier 1. Pieces of other roles (grime, other markings) keep tier 1.
/// The pieces' order, geometry and priority are not changed.
///
/// Glyph pairs add nothing to the chains: two stretched pieces of equal
/// priority and different textures, both of textures that are stretched in at
/// least 90 % of their pieces (the letters and numbers of a board), are left
/// unordered however much they overlap (counted in
/// [`TierStats::glyph_edges_skipped`]), so a word of overlapping letters does
/// not push the frame under it to the bottom of the clamp. Edges to tiled
/// pieces (frames, fills, arrows) and to pieces of other priority stay.
///
/// A piece with a soft ring ([`soft_ring`]) is measured by its outline pushed
/// out by the ring ([`DecalPolygon::footprint`]), not by its authored outline,
/// and its ring quads are written on its tier: a piece MSFS draws above it that
/// the ring reaches is ordered above it.
///
/// `order` is the apron's index in its airport's records and restarts at 0 per
/// airport, so equal-priority pieces of different airports in one pack are
/// ordered by unrelated indices (rare, as airports seldom overlap, and
/// harmless). The records of merged BGL files follow load order.
pub fn tier_decals(decals: &mut [DecalPolygon]) {
    tier_impl(decals, false);
}

/// [`tier_decals`] with the figures a development tool reports, and the count
/// of overlapping pairs of different look and equal priority.
pub fn tier_decals_counted(decals: &mut [DecalPolygon]) -> TierStats {
    tier_impl(decals, true)
}

fn tier_impl(decals: &mut [DecalPolygon], count_ties: bool) -> TierStats {
    use std::collections::HashMap;
    let mut stats = TierStats::default();
    for d in decals.iter_mut() {
        d.tier = 1;
    }
    // The tiered pieces in MSFS's drawing order, lowest first: by priority, and
    // among equal priorities by record order (the later record is drawn above).
    let mut seq: Vec<usize> = (0..decals.len()).filter(|&i| decals[i].lane().is_some()).collect();
    seq.sort_by_key(|&i| (decals[i].priority as i32, decals[i].order));
    stats.pieces = seq.len();
    let Some(&first) = seq.first() else { return stats };
    let plane = Plane::new(LatLon::new(decals[first].points[0].1, decals[first].points[0].0));
    // A piece with a soft ring is measured by its outline pushed out by the ring
    // ([`DecalPolygon::footprint`]), so a piece the ring reaches is ordered against
    // it and its quads, written on the piece's tier, never lie over a piece MSFS
    // draws above it; every other piece by its outline.
    let feet: Vec<Footprint> = seq
        .iter()
        .map(|&i| {
            let d = &decals[i];
            Footprint::new(match &d.footprint {
                Some(outline) => outline.iter().map(|&(lon, lat)| plane.to_xy(LatLon::new(lat, lon))).collect(),
                None => d.points.iter().map(|p| plane.to_xy(LatLon::new(p.1, p.0))).collect(),
            })
        })
        .collect();
    // The look of a piece: what decides the `.pol` it is written from.
    let mut looks: HashMap<Look, u32> = HashMap::new();
    let look: Vec<u32> = seq
        .iter()
        .map(|&i| {
            let d = &decals[i];
            let next = looks.len() as u32;
            *looks
                .entry((d.texture.to_ascii_lowercase(), d.texture_path.clone(), d.colour, d.stretched, d.kind, translucent_solid(d)))
                .or_insert(next)
        })
        .collect();
    let lane: Vec<u8> = seq.iter().map(|&i| decals[i].lane().unwrap_or(0)).collect();
    let prio: Vec<i32> = seq.iter().map(|&i| decals[i].priority as i32).collect();
    let rec: Vec<u32> = seq.iter().map(|&i| decals[i].order).collect();
    // A glyph: a stretched piece whose texture is stretched almost everywhere
    // it is used (letters, numbers: stencils). A texture that is mostly tiled
    // (the frame atlas, the arrows) makes no glyph, even for its stretched
    // pieces, so frames and arrows keep their edges.
    let tex_id: Vec<String> = seq.iter().map(|&i| decals[i].texture.to_ascii_lowercase()).collect();
    let mut use_count: HashMap<&str, (usize, usize)> = HashMap::new();
    for (p, &i) in seq.iter().enumerate() {
        let e = use_count.entry(tex_id[p].as_str()).or_default();
        e.1 += 1;
        if decals[i].stretched {
            e.0 += 1;
        }
    }
    let glyph: Vec<bool> = seq
        .iter()
        .enumerate()
        .map(|(p, &i)| {
            let (stretched, total) = use_count[tex_id[p].as_str()];
            decals[i].stretched && stretched * 10 >= total * 9
        })
        .collect();

    let n = seq.len();
    let cell_of = |v: f64| (v / GRID_M).floor() as i64;
    let mut grid: HashMap<(i64, i64), Vec<u32>> = HashMap::new();
    let mut big: Vec<u32> = Vec::new();
    let mut stamp: Vec<u32> = vec![u32::MAX; n];
    let mut below: Vec<Vec<u32>> = vec![Vec::new(); n];
    let mut above: Vec<Vec<u32>> = vec![Vec::new(); n];
    for p in 0..n {
        let b = feet[p].bounds();
        let is_big = b.1 - b.0 > BIG_M || b.3 - b.2 > BIG_M;
        let mut cand: Vec<u32> = big.clone();
        if is_big {
            // A big piece meets every earlier piece by its box.
            cand.extend(0..p as u32);
        } else {
            for cx in cell_of(b.0)..=cell_of(b.1) {
                for cy in cell_of(b.2)..=cell_of(b.3) {
                    if let Some(v) = grid.get(&(cx, cy)) {
                        cand.extend(v.iter().copied());
                    }
                }
            }
        }
        for j in cand {
            let ju = j as usize;
            if stamp[ju] == p as u32 {
                continue;
            }
            stamp[ju] = p as u32;
            if lane[ju] != lane[p] || look[ju] == look[p] {
                continue;
            }
            let equal = prio[ju] == prio[p];
            if equal && rec[ju] == rec[p] {
                // Same priority and same record position (pieces of two
                // airports, or a split record): MSFS gives no order.
                if count_ties && overlaps(&feet[ju], &feet[p], OVERLAP_SHARE) {
                    stats.tied_pairs += 1;
                }
                continue;
            }
            let share = if equal { EQUAL_PRIORITY_SHARE } else { OVERLAP_SHARE };
            if overlaps(&feet[ju], &feet[p], share) {
                if equal && glyph[ju] && glyph[p] && tex_id[ju] != tex_id[p] {
                    // Two glyphs of one board: the letters of a word do not
                    // stack, so the pair adds to no chain.
                    stats.glyph_edges_skipped += 1;
                    continue;
                }
                // `seq` runs in drawing order, so j (earlier) is below p.
                below[p].push(j);
                above[ju].push(p as u32);
                stats.edges += 1;
                if equal {
                    stats.record_order_edges += 1;
                }
            } else if equal && count_ties && overlaps(&feet[ju], &feet[p], OVERLAP_SHARE) {
                stats.weak_pairs += 1;
            }
        }
        if is_big {
            big.push(p as u32);
        } else {
            for cx in cell_of(b.0)..=cell_of(b.1) {
                for cy in cell_of(b.2)..=cell_of(b.3) {
                    grid.entry((cx, cy)).or_default().push(p as u32);
                }
            }
        }
    }
    // Depth from the bottom (pieces run bottom-up) and height to the top.
    let mut from_bottom = vec![1usize; n];
    for p in 0..n {
        from_bottom[p] = 1 + below[p].iter().map(|&j| from_bottom[j as usize]).max().unwrap_or(0);
    }
    let mut to_top = vec![1usize; n];
    for p in (0..n).rev() {
        to_top[p] = 1 + above[p].iter().map(|&k| to_top[k as usize]).max().unwrap_or(0);
    }
    for (p, &i) in seq.iter().enumerate() {
        let tier = from_bottom[p].min(6usize.saturating_sub(to_top[p])).max(1);
        decals[i].tier = tier.min(5) as u8;
        stats.deepest = stats.deepest.max(from_bottom[p]);
    }
    // The ordered pairs the clamp left in one slot: a piece below another with a tier not under it.
    for (p, &i) in seq.iter().enumerate() {
        stats.shared_tier_pairs += below[p].iter().filter(|&&j| decals[seq[j as usize]].tier >= decals[i].tier).count();
    }
    stats
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A square `side` metres wide around a point, counter-clockwise from the SW corner.
    fn square(lat: f64, lon: f64, side: f64) -> Vec<LatLon> {
        let dlat = side / 110_574.0;
        let dlon = side / (111_320.0 * lat.to_radians().cos());
        vec![
            LatLon::new(lat, lon),
            LatLon::new(lat, lon + dlon),
            LatLon::new(lat + dlat, lon + dlon),
            LatLon::new(lat + dlat, lon),
        ]
    }

    #[test]
    fn classifies_markings_grime_and_skips() {
        assert_eq!(classify("INI_Decal_Holdshort"), Some(DecalKind::Marking));
        assert_eq!(classify("INI_Decal_Hatched_Thin"), Some(DecalKind::Marking));
        assert_eq!(classify("INI_Dirt_Turn90"), Some(DecalKind::Grime));
        assert_eq!(classify("INI_Decal_28C"), None, "runway numbers are X-Plane's");
        assert_eq!(classify("INI_Decal_4R"), None);
        assert_eq!(classify("KORD_ACF_ATLAS"), None);
        assert_eq!(classify("INI_Decal_20MPH_Box"), Some(DecalKind::Marking));
        assert_eq!(classify("INI_Decal_Hatched_Dirty"), Some(DecalKind::Marking), "dirty is not dirt");
        assert_eq!(classify("INI_Dirt_TireBend"), Some(DecalKind::Grime));
    }

    #[test]
    fn dedicated_gate_and_stand_number_decals_are_markings() {
        assert_eq!(classify("INI_Gate_12"), Some(DecalKind::Marking));
        assert_eq!(classify("INI_Stand_B7"), Some(DecalKind::Marking));
        assert_eq!(classify("INI_GateNo_15"), Some(DecalKind::Marking));
    }

    #[test]
    fn stretched_decals_put_the_texture_top_up() {
        // Rotation 0: up is north. The northern edge must be T = 1.
        let p = texture_polygon(&square(41.97, -87.9, 46.0), 25.0, 0.0, true).unwrap();
        let north = p.iter().filter(|q| q.1 > 41.97 + 1e-6).collect::<Vec<_>>();
        assert!(north.iter().all(|q| (q.3 - 1.0).abs() < 1e-6), "{p:?}");
        let east = p.iter().filter(|q| q.0 > -87.9 + 1e-6).collect::<Vec<_>>();
        assert!(east.iter().all(|q| (q.2 - 1.0).abs() < 1e-6), "stretched once across");
    }

    #[test]
    fn stretched_decals_follow_the_rotation() {
        // A +90° clockwise heading points texture up east, so the eastern edge is T = 1.
        let p = texture_polygon(&square(41.97, -87.9, 20.0), 25.0, std::f32::consts::FRAC_PI_2, true).unwrap();
        let east = p.iter().filter(|q| q.0 > -87.9 + 1e-6).collect::<Vec<_>>();
        assert!(east.iter().all(|q| (q.3 - 1.0).abs() < 1e-4), "{p:?}");
    }

    #[test]
    fn tiled_decals_follow_the_clockwise_heading() {
        let square = square(41.97, -87.9, 20.0);
        // A +90° clockwise texture heading points its up vector east.
        let p = texture_polygon(&square, 20.0, std::f32::consts::FRAC_PI_2, false).unwrap();
        let east = p.iter().filter(|q| q.0 > -87.9 + 1e-6).collect::<Vec<_>>();
        assert!(east.iter().all(|q| q.3 < 1e-6), "tiled top edge remains opposite the up heading: {p:?}");
    }

    #[test]
    fn tiled_decals_repeat_and_put_the_top_down() {
        // A 40 m by 4 m bar running east, rotation 0 (up north), 4 m repeats.
        let dlat = 4.0 / 110_574.0;
        let dlon = 40.0 / (111_320.0 * 41.97f64.to_radians().cos());
        let bar = vec![
            LatLon::new(41.97, -87.9),
            LatLon::new(41.97, -87.9 + dlon),
            LatLon::new(41.97 + dlat, -87.9 + dlon),
            LatLon::new(41.97 + dlat, -87.9),
        ];
        let p = texture_polygon(&bar, 4.0, 0.0, false).unwrap();
        let smax = p.iter().map(|q| q.2).fold(f64::MIN, f64::max);
        assert!((smax - 10.0).abs() < 0.1, "ten repeats along the bar: {smax}");
        // The southern ("down") edge carries the texture's top, T = 1.
        let south = p.iter().filter(|q| q.1 < 41.97 + 1e-7).collect::<Vec<_>>();
        assert!(south.iter().all(|q| (q.3 - 1.0).abs() < 1e-6), "{p:?}");
    }

    #[test]
    fn clockwise_outlines_are_reversed() {
        let mut cw = square(41.97, -87.9, 10.0);
        cw.reverse();
        let p = texture_polygon(&cw, 5.0, 0.0, false).unwrap();
        let plane = Plane::new(LatLon::new(p[0].1, p[0].0));
        let xy: Vec<(f64, f64)> = p.iter().map(|q| plane.to_xy(LatLon::new(q.1, q.0))).collect();
        let area: f64 = (0..4).map(|i| xy[i].0 * xy[(i + 1) % 4].1 - xy[(i + 1) % 4].0 * xy[i].1).sum();
        assert!(area > 0.0);
    }

    #[test]
    fn only_square_quads_count_as_square() {
        assert!(is_square_quad(&square(41.97, -87.9, 3.0)), "a 3 m stencil");
        let mut closed = square(41.97, -87.9, 46.0);
        closed.push(closed[0]);
        assert!(is_square_quad(&closed), "a closed ring of a square");
        let dlat = 22.0 / 110_574.0;
        let dlon = 12.0 / (111_320.0 * 41.97f64.to_radians().cos());
        let strip = vec![
            LatLon::new(41.97, -87.9),
            LatLon::new(41.97, -87.9 + dlon),
            LatLon::new(41.97 + dlat, -87.9 + dlon),
            LatLon::new(41.97 + dlat, -87.9),
        ];
        assert!(!is_square_quad(&strip), "a 12 m by 22 m hatched strip tiles");
        let mut five = square(41.97, -87.9, 10.0);
        five.insert(2, LatLon::new(41.97005, -87.8999));
        assert!(!is_square_quad(&five));
    }

    #[test]
    fn stretched_flag_needs_a_square_and_tiled_grime_is_dropped() {
        let base = Apron {
            draw: false,
            decal_texture: Some("T.PNG.KTX2".into()),
            uv_scale: 15.0,
            priority: 1,
            flags: 0x80,
            ..Default::default()
        };
        let dlat = 22.0 / 110_574.0;
        let dlon = 12.0 / (111_320.0 * 41.97f64.to_radians().cos());
        let strip = vec![
            LatLon::new(41.97, -87.9),
            LatLon::new(41.97, -87.9 + dlon),
            LatLon::new(41.97 + dlat, -87.9 + dlon),
            LatLon::new(41.97 + dlat, -87.9),
        ];
        let hatched = Apron {
            material_name: Some("INI_Decal_Hatched_Thin".into()),
            vertices: strip.clone(),
            ..base.clone()
        };
        let stencil = Apron {
            material_name: Some("INI_Decal_Stop_Long".into()),
            vertices: square(41.97, -87.9, 3.0),
            ..base.clone()
        };
        let tiled_dirt = Apron {
            material_name: Some("INI_Dirt_01".into()),
            vertices: strip,
            flags: 0x03,
            uv_scale: 25.0,
            ..base.clone()
        };
        let patch_dirt = Apron {
            material_name: Some("INI_Dirt_02".into()),
            vertices: square(41.97, -87.9, 50.0),
            ..base
        };
        let d = airport_decals(&[hatched, stencil, tiled_dirt, patch_dirt]);
        assert_eq!(d.len(), 3, "tiled grime is dropped: {d:?}");
        assert!(d.iter().any(|x| x.kind == DecalKind::Grime && x.stretched), "a square dirt patch stays");
        let stripes = d.iter().find(|x| x.texture == "T.PNG.KTX2" && !x.stretched && x.kind == DecalKind::Marking);
        assert!(stripes.is_some(), "the hatched strip tiles despite flag 0x80");
        assert!(d.iter().any(|x| x.stretched && x.kind == DecalKind::Marking), "the square stencil stretches");
    }

    /// A drawn ground piece of the given flags over the given outline.
    fn ground_piece(flags: u8, vertices: Vec<LatLon>) -> Apron {
        Apron {
            draw: true,
            decal_texture: Some("COVER.PNG.KTX2".into()),
            uv_scale: 25.0,
            priority: 1,
            flags,
            vertices,
            ..Default::default()
        }
    }

    #[test]
    fn zero_rotation_ground_texture_uses_the_same_inferred_heading_as_apt_dat() {
        let datum = LatLon::new(22.31610842, 113.91379014);
        let plane = Plane::new(datum);
        let expected_heading = 79.64f64;
        let angle = expected_heading.to_radians();
        let along = (angle.sin(), angle.cos());
        let across = (angle.cos(), -angle.sin());
        let vertices = [(-300.0, -70.0), (300.0, -70.0), (300.0, 70.0), (-300.0, 70.0)]
            .into_iter()
            .map(|(x, y)| plane.to_latlon(
                along.0 * x + across.0 * y,
                along.1 * x + across.1 * y,
            ))
            .collect::<Vec<_>>();
        let heading = effective_apron_texture_heading(&vertices, None, 0.0);
        assert!((heading - expected_heading as f32).abs() < 0.1,
            "zero BGL rotation must infer the outline axis, got {heading:.2}°");
        let square_frame = square(datum.lat, datum.lon, 140.0);
        let frame_fallback = effective_apron_texture_heading(&vertices, Some(&square_frame), 0.0);
        assert!((frame_fallback - expected_heading as f32).abs() < 0.1,
            "a square parent tiling frame must fall back to the elongated piece outline");

        let framed_piece = Apron {
            tiling_frame: Some(square_frame.clone()),
            ..ground_piece(0, vertices.clone())
        };
        let actual = airport_ground(&[framed_piece])
            .into_iter().next().expect("drawn ground apron should produce a draped texture");
        let expected = texture_polygon_in(
            &vertices,
            Some(&square_frame),
            25.0,
            heading.to_radians(),
            false,
        ).expect("the expected framed texture projection should be valid");
        assert_eq!(actual.points, expected,
            "the .pol ground texture UVs must use the same inferred heading as apt.dat");
        let north_aligned = texture_polygon(&vertices, 25.0, 0.0, false).unwrap();
        assert_ne!(actual.points, north_aligned,
            "the output must not silently keep the raw zero BGL rotation");
    }

    #[test]
    fn hard_surface_apron_without_a_material_texture_is_not_given_a_generic_fallback() {
        let asphalt = Apron {
            draw: true,
            surface: Surface::Asphalt,
            vertices: square(25.25, 55.36, 45.0),
            ..Default::default()
        };
        let ground = airport_ground(&[asphalt]);
        assert!(ground.is_empty(), "never invent a generic texture for an untextured apron");

        let grass = Apron {
            draw: true,
            surface: Surface::Grass,
            vertices: square(25.25, 55.36, 45.0),
            ..Default::default()
        };
        assert!(airport_ground(&[grass]).is_empty(), "do not texture grass as asphalt");
    }

    /// The s and t extents of a piece's points.
    fn st_span(d: &DecalPolygon) -> (f64, f64) {
        let span = |f: fn(&(f64, f64, f64, f64)) -> f64| {
            let (lo, hi) = d.points.iter().fold((f64::MAX, f64::MIN), |a, p| (a.0.min(f(p)), a.1.max(f(p))));
            hi - lo
        };
        (span(|p| p.2), span(|p| p.3))
    }

    #[test]
    fn brick_pavement_keeps_metre_repeat_even_when_single_tile_flag_is_set() {
        let mut brick = ground_piece(0x08, square(22.30, 113.90, 9.0));
        brick.surface = Surface::Brick;
        brick.uv_scale = 25.0;
        brick.decal_texture = Some("VHHH_BRICK_PAVEMENT.PNG".into());
        let ground = airport_ground(&[brick]);
        assert_eq!(ground.len(), 1);
        assert!(!ground[0].stretched,
            "brick texture must repeat at its BGL metre scale, not stretch to one image");
        let (s, t) = st_span(&ground[0]);
        assert!(s > 0.1 && s < 1.0 && t > 0.1 && t < 1.0,
            "an approximately 9 m brick piece at a 25 m repeat should retain sub-tile UV spans, got ({s}, {t})");
    }

    #[test]
    fn material_named_brick_pavement_keeps_metre_repeat_even_when_surface_is_unknown() {
        let mut brick = ground_piece(0x08, square(22.30, 113.90, 9.0));
        brick.surface = Surface::Unknown;
        brick.material_name = Some("MSFS_Brick_Pavers".into());
        brick.uv_scale = 25.0;
        brick.decal_texture = Some("PAVEMENT_ALBEDO.PNG".into());
        let ground = airport_ground(&[brick]);
        assert_eq!(ground.len(), 1);
        assert!(!ground[0].stretched,
            "material semantics must protect brick scale even when the surface code is generic");
    }

    #[test]
    fn brick_pavement_uses_corrected_physical_repeat_for_vhhh_source_versions() {
        let mut brick = ground_piece(0x08, square(22.30, 113.90, 9.0));
        brick.surface = Surface::Brick;
        brick.uv_scale = 25.0;
        brick.decal_texture = Some("VHHH_BRICK_PAVEMENT.PNG".into());

        let msfs2020 = airport_ground_for_sim(&[brick.clone()], SimKind::Msfs2020);
        let msfs2024 = airport_ground_for_sim(&[brick], SimKind::Msfs2024);
        assert_eq!(msfs2020.len(), 1);
        assert_eq!(msfs2024.len(), 1);
        let (s20, t20) = st_span(&msfs2020[0]);
        let (s24, t24) = st_span(&msfs2024[0]);
        assert!((s20 - s24).abs() < 1e-5 && (t20 - t24).abs() < 1e-5,
            "VHHH's brick scale correction must apply equally to 2020 and 2024 source packages");
        let mut plain = ground_piece(0x00, square(22.30, 113.90, 9.0));
        plain.surface = Surface::Concrete;
        plain.uv_scale = 25.0;
        plain.decal_texture = Some("VHHH_CONCRETE.PNG".into());
        let unscaled = airport_ground_for_sim(&[plain], SimKind::Msfs2020);
        let (plain_s, plain_t) = st_span(&unscaled[0]);
        assert!((s20 / plain_s - 1.0 / 1.5).abs() < 0.02,
            "brick texture repeat should be 1.5× larger than the uncorrected 25 m repeat: {s20} vs {plain_s}");
        assert!((t20 / plain_t - 1.0 / 1.5).abs() < 0.02,
            "both UV axes should use the corrected physical repeat: {t20} vs {plain_t}");
    }

    #[test]
    fn whole_image_ground_squares_stretch_and_the_rest_tile() {
        // Bit 0x08 marks a drawn piece whose texture is one whole picture.
        for flags in [0x1D, 0x9D] {
            let g = airport_ground(&[ground_piece(flags, square(25.25, 55.36, 2.4))]);
            assert!(g[0].stretched, "square {flags:#x} stretches");
            let (s, t) = st_span(&g[0]);
            assert!((s - 1.0).abs() < 1e-6 && (t - 1.0).abs() < 1e-6, "{flags:#x}: {:?}", g[0].points);
            assert!(g[0].points.iter().all(|p| (-1e-9..=1.0 + 1e-9).contains(&p.2) && (-1e-9..=1.0 + 1e-9).contains(&p.3)));
        }
        let tiled = airport_ground(&[ground_piece(0x11, square(25.25, 55.36, 2.4))]);
        assert!(!tiled[0].stretched, "a square without 0x08 tiles");
        assert!(st_span(&tiled[0]).0 < 0.2, "{:?}", tiled[0].points);
        let dlat = 5.0 / 110_574.0;
        let dlon = 2.4 / (111_320.0 * 25.25f64.to_radians().cos());
        let strip = vec![
            LatLon::new(25.25, 55.36),
            LatLon::new(25.25, 55.36 + dlon),
            LatLon::new(25.25 + dlat, 55.36 + dlon),
            LatLon::new(25.25 + dlat, 55.36),
        ];
        let strip = airport_ground(&[ground_piece(0x1D, strip)]);
        assert!(!strip[0].stretched, "a non-square 0x1D piece tiles");
        assert!(st_span(&strip[0]).0 < 0.2, "{:?}", strip[0].points);
    }

    #[test]
    fn a_whole_image_ground_square_is_not_mirrored_against_a_stretched_marking() {
        // The same square, texture turned 0.7 rad: the ground path must give the
        // corner (s, t) values the 0x80 marking path gives.
        let sq = square(25.25, 55.36, 3.0);
        let ground = Apron { uv_rotation: 0.7, ..ground_piece(0x1D, sq.clone()) };
        let marking = Apron {
            draw: false,
            material_name: Some("INI_Decal_Stop_Long".into()),
            flags: 0x80,
            ..ground.clone()
        };
        let key = |d: &DecalPolygon| {
            let mut v: Vec<(i64, i64, i64, i64)> = d
                .points
                .iter()
                .map(|p| ((p.0 * 1e7).round() as i64, (p.1 * 1e7).round() as i64, (p.2 * 1e4).round() as i64, (p.3 * 1e4).round() as i64))
                .collect();
            v.sort();
            v
        };
        let g = airport_ground(&[ground]);
        let m = airport_decals(&[marking]);
        assert!(g[0].stretched && m[0].stretched);
        assert_eq!(key(&g[0]), key(&m[0]));
    }

    #[test]
    fn a_stretched_ground_square_follows_its_frame_when_it_has_one() {
        // Decision: the parent ring is the MSFS record the image belongs to, so
        // a piece with a frame is stretched over the frame's extent.
        let frame = square(25.25, 55.36, 6.0);
        let inner = square(25.25, 55.36 + 1.5 / (111_320.0 * 25.25f64.to_radians().cos()), 3.0);
        let framed = Apron { tiling_frame: Some(frame), ..ground_piece(0x1D, inner.clone()) };
        let alone = ground_piece(0x1D, inner);
        let f = airport_ground(&[framed]);
        let a = airport_ground(&[alone]);
        let (fs, ft) = st_span(&f[0]);
        assert!(f[0].stretched && fs < 0.6 && ft < 0.6, "sub-range of the frame: {:?}", f[0].points);
        let (s, t) = st_span(&a[0]);
        assert!((s - 1.0).abs() < 1e-6 && (t - 1.0).abs() < 1e-6, "{:?}", a[0].points);
    }

    #[test]
    fn degenerate_outlines_give_nothing() {
        let line = vec![LatLon::new(41.97, -87.9), LatLon::new(41.971, -87.9)];
        assert!(texture_polygon(&line, 4.0, 0.0, false).is_none());
    }

    #[test]
    fn pol_files_use_x_plane_keywords() {
        let t = pol_text("../textures/HOLDSHORT.dds", false, DecalKind::Marking, false, false, 1);
        assert!(t.starts_with("A\n850\nDRAPED_POLYGON\n"));
        assert!(t.contains("\nTEXTURE ../textures/HOLDSHORT.dds\n"));
        assert!(t.contains("LAYER_GROUP markings -1"));
        assert!(!t.contains("NO_ALPHA"), "decals need their alpha");
        assert!(pol_text("x.dds", true, DecalKind::Grime, false, false, 1).contains("TEXTURE_NOWRAP x.dds"));
        assert!(pol_text("x.dds", false, DecalKind::Ground, false, false, 1).contains("LAYER_GROUP taxiways 1"));
    }

    #[test]
    fn pol_layers_stack_grime_then_solid_markings_then_textured_markings() {
        // X-Plane may reorder definitions that share a layer group and offset,
        // so each role gets an offset of its own: a glyph texture always lies
        // above the flat border and fill it is written on, and grime under both.
        let layer = |kind, solid, above, tier| {
            let t = pol_text("x.dds", false, kind, solid, above, tier);
            t.lines().find_map(|l| l.strip_prefix("LAYER_GROUP ").map(str::to_string)).unwrap()
        };
        assert_eq!(layer(DecalKind::Marking, false, false, 1), "markings -1", "a textured marking");
        assert_eq!(layer(DecalKind::Marking, true, false, 1), "markings -2", "a flat-colour marking");
        assert_eq!(layer(DecalKind::Marking, true, false, 4), "markings -2", "a plain marking ignores its tier");
        assert_eq!(layer(DecalKind::Grime, false, false, 1), "markings -5");
        assert_eq!(layer(DecalKind::Grime, true, false, 1), "markings -5", "grime is under all markings whatever its texture");
        assert_eq!(layer(DecalKind::Grime, false, true, 5), "markings -5", "grime stays at -5 at any depth");
        assert_eq!(layer(DecalKind::Ground, false, false, 1), "taxiways 1");
        assert_eq!(layer(DecalKind::Ground, true, false, 1), "taxiways 1", "pavement is one layer, solid or not");
    }

    #[test]
    fn tiers_map_to_taxiways_for_ground_and_to_markings_above_the_lines_for_draw_above_markings() {
        for tier in 1..=5u8 {
            assert_eq!(pol_layer(DecalKind::Ground, false, false, tier), format!("taxiways {tier}"));
            assert_eq!(pol_layer(DecalKind::Marking, true, true, tier), format!("markings {tier}"), "solid or not");
            assert_eq!(pol_layer(DecalKind::Marking, false, true, tier), format!("markings {tier}"));
        }
        assert_eq!(pol_layer(DecalKind::Ground, false, false, 9), "taxiways 5", "clamped");
        assert_eq!(pol_layer(DecalKind::Marking, false, true, 0), "markings 1", "clamped");
        // Offsets +1..+5 sit above apt.dat's lines at markings 0, the plain ones below.
        assert_eq!(pol_layer(DecalKind::Marking, true, false, 3), "markings -2");
        assert_eq!(pol_layer(DecalKind::Marking, false, false, 3), "markings -1");
    }

    #[test]
    fn layer_tags_tell_every_layer_apart() {
        assert_eq!(layer_tag("taxiways 2"), "x2");
        assert_eq!(layer_tag("markings 3"), "mp3");
        assert_eq!(layer_tag("markings -1"), "mm1");
        assert_eq!(layer_tag("markings -5"), "mm5");
        assert_eq!(layer_tag("markings 0"), "m0");
    }

    /// A decal of `side` metres at `east` metres from a fixed corner, of the
    /// given texture, kind and MSFS priority (the u32 holding a signed value).
    fn piece(texture: &str, kind: DecalKind, priority: i32, east: f64, side: f64) -> DecalPolygon {
        let (lat, lon) = (25.25f64, 55.37f64);
        let dlon = east / (111_320.0 * lat.to_radians().cos());
        let points = square(lat, lon + dlon, side).iter().map(|p| (p.lon, p.lat, 0.0, 0.0)).collect();
        DecalPolygon {
            texture: texture.into(),
            texture_path: None,
            fallback_texture: None,
            stretched: true,
            kind,
            priority: priority as u32,
            points,
            colour: None,
            tier: 1,
            order: 0,
            on_runway: false,
            shift: 0,
            alpha: OPAQUE,
            opacity: OPAQUE,
            falloff_m: 0.0,
            ring: Vec::new(),
            footprint: None,
            ring_dropped: 0,
        }
    }

    const ABOVE: i32 = 2_000_000_000;

    fn tiers(list: &[DecalPolygon]) -> Vec<u8> {
        list.iter().map(|d| d.tier).collect()
    }

    #[test]
    fn shared_tier_pairs_counts_the_ordered_pairs_the_clamp_puts_in_one_slot() {
        // A chain of 7 stacked pieces of different looks: the clamp to five tiers gives
        // 1, 1, 1, 2, 3, 4, 5, so the three bottom pieces share a slot (3 ordered pairs).
        let mut chain: Vec<DecalPolygon> = (0..7).map(|k| piece(&format!("T{k}"), DecalKind::Ground, 5 + k, 0.0, 10.0)).collect();
        let census = tier_decals_counted(&mut chain);
        assert_eq!((tiers(&chain), census.edges, census.deepest), (vec![1, 1, 1, 2, 3, 4, 5], 21, 7));
        assert_eq!(census.shared_tier_pairs, 3);
        // Five deep fits the five tiers: no pair shares one.
        let mut five: Vec<DecalPolygon> = (0..5).map(|k| piece(&format!("T{k}"), DecalKind::Ground, 5 + k, 0.0, 10.0)).collect();
        let census = tier_decals_counted(&mut five);
        assert_eq!((tiers(&five), census.shared_tier_pairs), (vec![1, 2, 3, 4, 5], 0));
    }

    #[test]
    fn a_border_fill_and_glyph_stack_gets_tiers_one_two_three() {
        // A 12 m border, a 10 m fill and a 6 m glyph piece, nested, in MSFS's order.
        let mut list = vec![
            piece("BORDER", DecalKind::Marking, ABOVE + 1, 0.0, 12.0),
            piece("FILL", DecalKind::Marking, ABOVE + 2, 1.0, 10.0),
            piece("GLYPH", DecalKind::Marking, ABOVE + 3, 3.0, 6.0),
        ];
        tier_decals(&mut list);
        assert_eq!(tiers(&list), [1, 2, 3]);
        let layers: Vec<String> = list.iter().map(|d| pol_layer(d.kind, true, d.draw_above(), d.tier)).collect();
        assert_eq!(layers, ["markings 1", "markings 2", "markings 3"]);
        // The order of the list does not matter, the priority does.
        let mut shuffled = vec![list[2].clone(), list[0].clone(), list[1].clone()];
        tier_decals(&mut shuffled);
        assert_eq!(tiers(&shuffled), [3, 1, 2]);
    }

    #[test]
    fn pieces_of_one_look_make_no_edge() {
        let mut list = vec![
            piece("PAINT", DecalKind::Marking, ABOVE + 1, 0.0, 10.0),
            piece("PAINT", DecalKind::Marking, ABOVE + 2, 2.0, 10.0),
        ];
        tier_decals(&mut list);
        assert_eq!(tiers(&list), [1, 1], "the same texture, colour and stretched flag");
        let mut tinted = list.clone();
        tinted[1].colour = Some([200, 10, 10]);
        tier_decals(&mut tinted);
        assert_eq!(tiers(&tinted), [1, 2], "a different colour is a different look");
        let mut tiled = list.clone();
        tiled[1].stretched = false;
        tier_decals(&mut tiled);
        assert_eq!(tiers(&tiled), [1, 2], "a different stretched flag is a different look");
    }

    #[test]
    fn equal_priorities_of_different_look_are_ordered_by_record_position() {
        // MSFS draws equal priorities in record order, the later above.
        let at = |texture: &str, order: u32| DecalPolygon { order, stretched: false, ..piece(texture, DecalKind::Marking, ABOVE + 5, 0.0, 10.0) };
        let mut list = vec![at("A", 4), at("B", 9)];
        list[1].points = piece("B", DecalKind::Marking, 0, 2.0, 10.0).points;
        let stats = tier_decals_counted(&mut list);
        assert_eq!(tiers(&list), [1, 2], "the later record is on top");
        assert_eq!((stats.edges, stats.record_order_edges, stats.tied_pairs), (1, 1, 0));
        // The index decides, not the position in the list: shuffle the list.
        let mut shuffled = vec![list[1].clone(), list[0].clone()];
        tier_decals(&mut shuffled);
        assert_eq!(tiers(&shuffled), [2, 1]);
        // Reverse the records: the other piece is on top.
        let mut swapped = vec![DecalPolygon { order: 9, ..list[0].clone() }, DecalPolygon { order: 4, ..list[1].clone() }];
        tier_decals(&mut swapped);
        assert_eq!(tiers(&swapped), [2, 1]);
    }

    #[test]
    fn glyph_edges_do_not_consume_tiers() {
        // A rim and a fill (tiled), four overlapping stretched letters of one
        // priority and a tiled arrow of the same priority, in record order.
        let tiled = |texture: &str, prio: i32, order: u32, east: f64, side: f64| DecalPolygon {
            order,
            stretched: false,
            ..piece(texture, DecalKind::Marking, prio, east, side)
        };
        let letter = |texture: &str, prio: i32, order: u32, east: f64| DecalPolygon { order, ..piece(texture, DecalKind::Marking, prio, east, 4.0) };
        let mut list = vec![
            tiled("RIM", ABOVE + 1, 0, -5.0, 14.0),
            tiled("FILL", ABOVE + 2, 1, -4.0, 12.0),
            letter("L1", ABOVE + 3, 2, 0.0),
            letter("L2", ABOVE + 3, 3, 1.0),
            letter("L3", ABOVE + 3, 4, 2.0),
            letter("L4", ABOVE + 3, 5, 3.0),
            tiled("ARROW", ABOVE + 3, 6, 0.0, 6.0),
        ];
        let stats = tier_decals_counted(&mut list);
        assert_eq!(tiers(&list), [1, 2, 3, 3, 3, 3, 4], "no letter is pushed down by its neighbours");
        assert!(stats.glyph_edges_skipped >= 3, "the letter-letter edges are counted: {}", stats.glyph_edges_skipped);
        // Two stretched glyphs of different priority still order.
        let mut two = vec![letter("L1", ABOVE + 3, 0, 0.0), letter("L2", ABOVE + 4, 1, 1.0)];
        tier_decals(&mut two);
        assert_eq!(tiers(&two), [1, 2]);
    }

    #[test]
    fn equal_priority_and_same_look_still_make_no_edge_and_a_priority_beats_the_record_order() {
        let at = |texture: &str, prio: i32, order: u32, east: f64| DecalPolygon { order, ..piece(texture, DecalKind::Marking, prio, east, 10.0) };
        let mut same = vec![at("A", ABOVE + 5, 1, 0.0), at("A", ABOVE + 5, 2, 2.0)];
        tier_decals(&mut same);
        assert_eq!(tiers(&same), [1, 1]);
        // The record before has the higher priority: it is on top.
        let mut list = vec![at("A", ABOVE + 9, 1, 0.0), at("B", ABOVE + 5, 2, 2.0)];
        tier_decals(&mut list);
        assert_eq!(tiers(&list), [2, 1]);
        // The same priority and the same record position: no order, counted.
        let mut tie = vec![at("A", ABOVE + 5, 3, 0.0), at("B", ABOVE + 5, 3, 2.0)];
        let stats = tier_decals_counted(&mut tie);
        assert_eq!((tiers(&tie), stats.edges, stats.tied_pairs), (vec![1, 1], 0, 1));
    }

    #[test]
    fn one_texture_name_in_two_material_folders_is_two_looks() {
        // Two folders hold a file of one name; the pieces plan two copies and
        // two .pol files, so they need an order when they overlap. Equal
        // priority, 70 % shared, record order decides.
        let at = |folder: &str, order: u32, east: f64| DecalPolygon {
            order,
            texture_path: Some(std::path::PathBuf::from(folder).join("PAINT.DDS")),
            ..piece("PAINT.DDS", DecalKind::Marking, ABOVE + 5, east, 10.0)
        };
        let mut list = vec![at("pack_a", 1, 0.0), at("pack_b", 2, 3.0)];
        tier_decals(&mut list);
        assert_eq!(tiers(&list), [1, 2]);
        let mut same_folder = vec![at("pack_a", 1, 0.0), at("pack_a", 2, 3.0)];
        tier_decals(&mut same_folder);
        assert_eq!(tiers(&same_folder), [1, 1], "one file is one look");
    }

    #[test]
    fn equal_priority_orders_only_pieces_that_truly_stack() {
        // Pieces 10 m wide; the second is `east` metres to the east, so it shares
        // (10 - east) / 10 of the smaller piece.
        let pair = |prio_b: i32, east: f64| {
            let a = DecalPolygon { order: 1, stretched: false, ..piece("A", DecalKind::Marking, ABOVE + 5, 0.0, 10.0) };
            let b = DecalPolygon { order: 2, stretched: false, ..piece("B", DecalKind::Marking, prio_b, east, 10.0) };
            let mut list = vec![a, b];
            let stats = tier_decals_counted(&mut list);
            (tiers(&list), stats)
        };
        let (t, s) = pair(ABOVE + 5, 7.0); // 30 % shared
        assert_eq!((t, s.edges, s.tied_pairs, s.weak_pairs), (vec![1, 1], 0, 0, 1), "30 % at equal priority: unordered, not tied");
        let (t, s) = pair(ABOVE + 5, 3.0); // 70 % shared
        assert_eq!((t, s.edges, s.record_order_edges, s.weak_pairs), (vec![1, 2], 1, 1, 0), "70 %: the later record on top");
        let (t, s) = pair(ABOVE + 6, 9.0); // 10 % shared, priorities differ
        assert_eq!((t, s.edges, s.record_order_edges), (vec![1, 2], 1, 0), "a priority-ordered pair keeps the 5 % rule");
        let (t, _) = pair(ABOVE + 5, 9.8); // 2 % shared
        assert_eq!(t, vec![1, 1]);
    }

    #[test]
    fn source_orders_follow_the_record_order_of_the_aprons() {
        let apron = |east: f64, draw: bool| Apron {
            draw,
            material_name: Some("INI_Decal_Box".into()),
            decal_texture: Some("T.PNG".into()),
            uv_scale: 10.0,
            priority: 7,
            vertices: square(41.97, -87.9 + east / 83_000.0, 10.0),
            ..Default::default()
        };
        // Records 0 and 2 are decals, 1 and 3 drawn ground.
        let aprons = [apron(0.0, false), apron(1.0, true), apron(2.0, false), apron(3.0, true)];
        let marks: Vec<u32> = airport_decals(&aprons).iter().map(|d| d.order).collect();
        let ground: Vec<u32> = airport_ground(&aprons).iter().map(|d| d.order).collect();
        assert_eq!((marks, ground), (vec![0, 2], vec![1, 3]));
    }

    #[test]
    fn pieces_that_only_touch_or_barely_overlap_make_no_edge() {
        let mut list = vec![
            piece("A", DecalKind::Marking, ABOVE + 1, 0.0, 10.0),
            piece("B", DecalKind::Marking, ABOVE + 2, 10.0, 10.0),
            piece("C", DecalKind::Marking, ABOVE + 3, 19.8, 10.0),
        ];
        tier_decals(&mut list);
        assert_eq!(tiers(&list), [1, 1, 1], "touching edges, and 2 % shared");
    }

    #[test]
    fn a_chain_of_seven_clamps_at_the_top_and_a_chain_of_three_does_not() {
        let chain = |n: usize| -> Vec<DecalPolygon> {
            // Each piece 1 m east of the one below it, 10 m wide: all overlap their neighbours
            // (and the pieces within 5 m of them): a chain of n.
            (0..n).map(|i| piece(&format!("T{i}"), DecalKind::Marking, ABOVE + i as i32, 0.5 * i as f64, 10.0)).collect()
        };
        let mut seven = chain(7);
        tier_decals(&mut seven);
        assert_eq!(tiers(&seven), [1, 1, 1, 2, 3, 4, 5], "the top five keep tiers 1..5, the bottom three share 1");
        let mut three = chain(3);
        tier_decals(&mut three);
        assert_eq!(tiers(&three), [1, 2, 3]);
    }

    #[test]
    fn ground_pieces_stack_on_taxiways_by_their_signed_priority() {
        // Ground priorities are negative numbers stored as u32 (-26 = 4294967270):
        // they are not "draw above" and sort by their signed value.
        let mut list = vec![
            piece("DRAPE", DecalKind::Ground, -1, 0.0, 30.0),
            piece("BAND", DecalKind::Ground, -26, 5.0, 10.0),
            piece("STRIP", DecalKind::Ground, 3, 8.0, 10.0),
        ];
        assert!(list.iter().all(|d| !d.draw_above()), "a negative priority is not draw-above");
        tier_decals(&mut list);
        assert_eq!(tiers(&list), [2, 1, 3], "-26 under -1 under 3");
        let layers: Vec<String> = list.iter().map(|d| pol_layer(d.kind, false, d.draw_above(), d.tier)).collect();
        assert_eq!(layers, ["taxiways 2", "taxiways 1", "taxiways 3"]);
    }

    #[test]
    fn plain_markings_and_grime_keep_their_lanes_and_never_take_a_tier() {
        let mut list = vec![
            piece("A", DecalKind::Marking, 5, 0.0, 10.0),
            piece("B", DecalKind::Marking, 6, 2.0, 10.0),
            piece("D", DecalKind::Grime, 7, 1.0, 10.0),
            piece("G", DecalKind::Ground, 2, 1.0, 10.0),
            piece("H", DecalKind::Marking, ABOVE + 1, 1.0, 10.0),
        ];
        assert!(!list[0].draw_above() && list[4].draw_above());
        tier_decals(&mut list);
        // The ground piece and the draw-above marking are in different lanes: no edge.
        assert_eq!(tiers(&list), [1, 1, 1, 1, 1]);
        assert_eq!(pol_layer(DecalKind::Marking, true, false, 1), "markings -2");
        assert_eq!(pol_layer(DecalKind::Marking, false, false, 1), "markings -1");
    }

    #[test]
    fn the_draw_above_test_is_signed() {
        let mut d = piece("A", DecalKind::Marking, 0, 0.0, 5.0);
        d.priority = 4_294_967_270; // -26
        assert!(!d.draw_above());
        d.priority = 2_000_000_000;
        assert!(d.draw_above());
        d.priority = 1_999_999_999;
        assert!(!d.draw_above());
        d.kind = DecalKind::Ground;
        d.priority = 2_100_000_000;
        assert!(!d.draw_above(), "a ground piece keeps its lane");
    }

    #[test]
    fn drawn_pavement_is_draped_with_its_texture_in_priority_order() {
        let apron = |draw: bool, priority: u32, texture: Option<&str>, uv_scale: f32| Apron {
            draw,
            priority,
            decal_texture: texture.map(str::to_string),
            uv_scale,
            vertices: square(41.97, -87.9, 50.0),
            ..Default::default()
        };
        let g = airport_ground(&[
            apron(true, 5, Some("A.DDS"), 25.0),
            apron(true, u32::MAX, Some("B.DDS"), 0.0), // priority -1, unset tiling
            apron(false, 0, Some("D.DDS"), 25.0),      // a decal, not pavement
            apron(true, 2, None, 25.0),                // no texture to drape
        ]);
        assert_eq!(g.iter().map(|d| d.texture.as_str()).collect::<Vec<_>>(), ["B.DDS", "A.DDS"]);
        assert!(g.iter().all(|d| d.kind == DecalKind::Ground && !d.stretched));
        // 50 m square tiled every 25 m spans two texture repeats.
        let s_max = g[1].points.iter().map(|p| p.2).fold(f64::MIN, f64::max);
        assert!((s_max - 2.0).abs() < 0.05, "{s_max}");
    }

    #[test]
    fn large_square_ground_polygons_tile_instead_of_stretching_one_texture() {
        let apron = |side: f64| Apron {
            draw: true,
            flags: 0x08,
            uv_scale: 25.0,
            decal_texture: Some("A.DDS".into()),
            vertices: square(41.97, -87.9, side),
            ..Default::default()
        };
        let ground = airport_ground(&[apron(25.0), apron(100.0)]);
        assert_eq!(ground.len(), 2);
        assert!(ground[0].stretched, "a single-tile square may use the whole image");
        assert!(!ground[1].stretched, "a 100 m square must tile a 25 m texture");
        let s_max = ground[1].points.iter().map(|p| p.2).fold(f64::MIN, f64::max);
        assert!((s_max - 4.0).abs() < 0.05, "100 m at 25 m per tile: {s_max}");
    }

    #[test]
    fn each_lane_copies_the_records_opacity_and_falloff_onto_its_polygon() {
        let soft = |a: Apron| Apron { clear: 255 - 138, falloff_m: 20.0, ..a };
        let ground = Apron {
            draw: true,
            decal_texture: Some("A.DDS".into()),
            uv_scale: 25.0,
            vertices: square(41.97, -87.9, 50.0),
            ..Default::default()
        };
        let marking = Apron {
            draw: false,
            material_name: Some("INI_Decal_Hatched".into()),
            decal_texture: Some("T.DDS".into()),
            uv_scale: 25.0,
            vertices: square(41.97, -87.9, 50.0),
            ..Default::default()
        };
        let paint = drawn(rect((-100.0, -70.0), (-1.0, 1.0)), [185, 185, 185, 255], 2_000_000_006, None);
        let runways = [east_runway()];
        // A default record is opaque with no falloff, in every lane.
        let plain = airport_ground(std::slice::from_ref(&ground));
        assert_eq!((plain[0].opacity, plain[0].falloff_m), (OPAQUE, 0.0));
        let plain = airport_decals(std::slice::from_ref(&marking));
        assert_eq!((plain[0].opacity, plain[0].falloff_m), (OPAQUE, 0.0));
        let plain = airport_runway_paint(std::slice::from_ref(&paint), &runways);
        assert_eq!((plain[0].opacity, plain[0].falloff_m), (OPAQUE, 0.0));
        // A soft record hands both on: the ground lane, the decal lane (markings
        // and grime) and the runway paint lane.
        let g = airport_ground(&[soft(ground)]);
        assert_eq!(g.len(), 1);
        assert_eq!((g[0].opacity, g[0].falloff_m), (138, 20.0), "ground lane");
        let d = airport_decals(&[soft(marking)]);
        assert_eq!(d.len(), 1);
        assert_eq!((d[0].opacity, d[0].falloff_m), (138, 20.0), "decal lane");
        let p = airport_runway_paint(&[soft(paint)], &runways);
        assert_eq!(p.len(), 1);
        assert_eq!((p[0].opacity, p[0].falloff_m), (138, 20.0), "paint lane");
        assert_eq!(p[0].alpha, 138, "the paint lane writes the record's byte 7 as its alpha (rule A1')");
    }

    #[test]
    fn decals_and_ground_carry_the_aprons_colour_as_x_plane_must_be_given_it() {
        let apron = |draw: bool, tint: [u8; 4]| Apron {
            draw,
            tint,
            material_name: Some("INI_Decal_Hatched".into()),
            decal_texture: Some("T.DDS".into()),
            uv_scale: 25.0,
            vertices: square(41.97, -87.9, 50.0),
            ..Default::default()
        };
        // MSFS's yellow, stored (188, 166, 57), is (223, 211, 130) on screen.
        // X-Plane brightens a written colour (1.39 times, then a shoulder), so
        // the ground carries the colour to write for that: (189, 168, 94). A marking
        // is a saturated tint: its chroma is first scaled (model::chroma_boost), so
        // it is written (200, 171, 78).
        let yellow = [188, 166, 57, 255];
        assert_eq!(apron(true, yellow).colour(), Some([223, 211, 130]), "the apron keeps the colour MSFS shows");
        assert_eq!(airport_ground(&[apron(true, yellow)])[0].colour, Some([189, 168, 94]));
        assert_eq!(airport_decals(&[apron(false, yellow)])[0].colour, Some([200, 171, 78]));
        assert_eq!(airport_decals(&[apron(false, yellow)])[0].colour, apron(false, yellow).colour().map(|c| crate::model::xp_colour(crate::model::chroma_boost(c, crate::model::CHROMA_GAIN))));
        // A tinted apron used as ground (a grey or soft colour, or a saturated one) keeps xp_colour only.
        assert_eq!(airport_ground(&[apron(true, yellow)])[0].colour, apron(true, yellow).colour().map(crate::model::xp_colour));
        let red = [97, 16, 16, 255];
        assert_eq!(airport_ground(&[apron(true, red)])[0].colour, Some([120, 51, 51]));
        assert_eq!(airport_decals(&[apron(false, red)])[0].colour, Some([136, 45, 45]));
        // A soft colour (distance under 30) is the same in a marking and in the ground.
        let teal = [25, 45, 47, 255];
        assert_eq!(apron(true, teal).colour(), Some([88, 117, 119]));
        assert_eq!(airport_decals(&[apron(false, teal)])[0].colour, Some([63, 84, 86]));
        // White (the texture as it is), no colour given and a clear tint change nothing.
        for tint in [[255, 255, 255, 255], [0, 0, 0, 0], [9, 9, 9, 0]] {
            assert_eq!(airport_ground(&[apron(true, tint)])[0].colour, None, "{tint:?}");
            assert_eq!(airport_decals(&[apron(false, tint)])[0].colour, None, "{tint:?}");
        }
    }

    /// The (s, t) a polygon gives the vertex at `at`.
    fn st_at(points: &[(f64, f64, f64, f64)], at: LatLon) -> (f64, f64) {
        let p = points.iter().find(|p| (p.0 - at.lon).abs() < 1e-12 && (p.1 - at.lat).abs() < 1e-12);
        let p = p.unwrap_or_else(|| panic!("no vertex at {at:?} in {points:?}"));
        (p.2, p.3)
    }

    #[test]
    fn a_split_piece_tiles_on_its_parents_frame() {
        // A 60 m square on a texture turned half a radian, and the triangle
        // that is its far half: its own corner is not the parent's, so tiled
        // from its own bounds its pattern would shift against the parent's.
        let parent = square(41.97, -87.9, 60.0);
        let whole = Apron {
            draw: true,
            decal_texture: Some("A.DDS".into()),
            uv_scale: 25.0,
            uv_rotation: 0.5,
            vertices: parent.clone(),
            ..Default::default()
        };
        let piece = Apron {
            vertices: vec![parent[3], parent[1], parent[2]],
            tiling_frame: Some(parent.clone()),
            ..whole.clone()
        };
        let alone = Apron { tiling_frame: None, ..piece.clone() };
        let whole = airport_ground(&[whole])[0].points.clone();
        let framed = airport_ground(&[piece])[0].points.clone();
        let own = airport_ground(&[alone])[0].points.clone();
        for corner in [parent[1], parent[2], parent[3]] {
            let (want, got) = (st_at(&whole, corner), st_at(&framed, corner));
            assert!((want.0 - got.0).abs() < 1e-9 && (want.1 - got.1).abs() < 1e-9, "{corner:?}: {want:?} {got:?}");
        }
        let (want, shifted) = (st_at(&whole, parent[2]), st_at(&own, parent[2]));
        // With a rotated texture the frame-origin displacement can fall on
        // either S or T. Check the UV-vector displacement, not S alone.
        let delta = (want.0 - shifted.0).hypot(want.1 - shifted.1);
        assert!(delta > 0.5, "without the frame the pattern moves: {want:?} {shifted:?}");
    }

    #[test]
    fn a_stretched_piece_stretches_over_its_frame() {
        // The south-west quarter of a 20 m square, rotation 0 (up is north):
        // stretched over the square, its corners are at 0 and 0.5.
        let parent = square(41.97, -87.9, 20.0);
        let mid = |a: LatLon, b: LatLon| LatLon::new((a.lat + b.lat) / 2.0, (a.lon + b.lon) / 2.0);
        let quarter = [parent[0], mid(parent[0], parent[1]), mid(parent[0], parent[2]), mid(parent[0], parent[3])];
        let framed = texture_polygon_in(&quarter, Some(&parent), 25.0, 0.0, true).unwrap();
        for (corner, (s, t)) in quarter.into_iter().zip([(0.0, 0.0), (0.5, 0.0), (0.5, 0.5), (0.0, 0.5)]) {
            let got = st_at(&framed, corner);
            assert!((got.0 - s).abs() < 1e-9 && (got.1 - t).abs() < 1e-9, "{corner:?}: {got:?}");
        }
        // No frame, or one that is not an outline, is the polygon's own: the
        // quarter stretched over itself.
        let own = texture_polygon(&quarter, 25.0, 0.0, true).unwrap();
        assert!((st_at(&own, quarter[2]).0 - 1.0).abs() < 1e-9);
        assert_eq!(texture_polygon_in(&quarter, None, 25.0, 0.0, true).as_ref(), Some(&own));
        assert_eq!(texture_polygon_in(&quarter, Some(&parent[..2]), 25.0, 0.0, true).as_ref(), Some(&own));
    }

    #[test]
    fn the_extent_is_the_largest_distance_between_two_vertices() {
        let points = |v: &[LatLon]| -> Vec<(f64, f64, f64, f64)> {
            v.iter().map(|p| (p.lon, p.lat, 0.0, 1.0)).collect()
        };
        let square = points(&square(41.97, -87.9, 2.0));
        let e = extent_m(&square);
        assert!((e - 2.0 * 2f64.sqrt()).abs() < 0.03, "a 2 m square spans its diagonal: {e}");
        assert_eq!(extent_m(&square[..1]), 0.0);
        assert_eq!(extent_m(&[]), 0.0);
        // The first vertex is no special end: the far pair is found anywhere.
        let metres = |x: f64, y: f64| {
            LatLon::new(41.97 + y / 111_132.0, -87.9 + x / (111_412.84 * 41.97f64.to_radians().cos()))
        };
        let strip = points(&[
            metres(10.0, 0.0),
            metres(0.0, 0.0),
            metres(0.0, 4.0),
            metres(20.0, 4.0),
            metres(20.0, 0.0),
        ]);
        let e = extent_m(&strip);
        assert!((e - 20.0f64.hypot(4.0)).abs() < 0.1, "a 20 m by 4 m strip spans 20.4 m: {e}");
    }

    #[test]
    fn a_draped_polygon_keeps_where_its_texture_is() {
        let path = std::path::PathBuf::from(r"MaterialLibs\lib\Textures\A.DDS");
        let apron = Apron {
            draw: true,
            decal_texture: Some("A.DDS".into()),
            decal_texture_path: Some(path.clone()),
            uv_scale: 25.0,
            vertices: square(41.97, -87.9, 50.0),
            ..Default::default()
        };
        assert_eq!(airport_ground(std::slice::from_ref(&apron)).iter().map(|d| d.texture_path.clone()).collect::<Vec<_>>(), [Some(path.clone())]);
        let marking = Apron { draw: false, material_name: Some("INI_Decal_Hatched".into()), ..apron };
        assert_eq!(airport_decals(&[marking]).iter().map(|d| d.texture_path.clone()).collect::<Vec<_>>(), [Some(path)]);
    }

    // ---- the runway lane ----

    /// A 3000 m by 60 m runway heading east, centred at (25.25, 55.37); x is
    /// metres east of the centre and y metres north.
    fn east_runway() -> Runway {
        Runway {
            centre: LatLon::new(25.25, 55.37),
            heading_true: 90.0,
            length_m: 3000.0,
            width_m: 60.0,
            ..Default::default()
        }
    }

    /// A rectangle `x0..x1` east and `y0..y1` north of the runway's centre.
    fn rect(x: (f64, f64), y: (f64, f64)) -> Vec<LatLon> {
        let plane = Plane::new(east_runway().centre);
        vec![plane.to_latlon(x.0, y.0), plane.to_latlon(x.1, y.0), plane.to_latlon(x.1, y.1), plane.to_latlon(x.0, y.1)]
    }

    fn footprint(v: &[LatLon]) -> Footprint {
        let plane = Plane::new(east_runway().centre);
        Footprint::new(v.iter().map(|&p| plane.to_xy(p)).collect())
    }

    /// A drawn apron piece, textureless unless a texture is given.
    fn drawn(v: Vec<LatLon>, tint: [u8; 4], priority: u32, texture: Option<&str>) -> Apron {
        Apron {
            draw: true,
            vertices: v,
            tint,
            priority,
            uv_scale: 25.0,
            decal_texture: texture.map(str::to_string),
            ..Default::default()
        }
    }

    #[test]
    fn a_piece_is_on_a_runway_when_half_its_area_lies_in_the_grown_rectangle() {
        let mut r = east_runway();
        r.ends[0].blast_pad_m = 100.0;
        let (_, zones) = runway_zones(std::slice::from_ref(&r)).unwrap();
        let on = |x: (f64, f64), y: (f64, f64)| on_runway(&footprint(&rect(x, y)), &zones);
        assert!(on((-100.0, 100.0), (-10.0, 10.0)), "fully inside");
        assert!(on((-100.0, 100.0), (18.0, 43.0)), "60 % inside (the grown side reaches 33 m)");
        assert!(!on((-100.0, 100.0), (23.0, 48.0)), "40 % inside");
        assert!(on((-1450.0, -1400.0), (-5.0, 5.0)), "the displaced-threshold part is inside the record's rectangle");
        assert!(on((-1580.0, -1520.0), (-5.0, 5.0)), "a blast pad of 100 m is on the runway");
        assert!(on((-1000.0, 1000.0), (29.25, 30.75)), "an edge strip centred on the edge");
    }

    #[test]
    fn textured_markings_over_runway_are_identified_separately_from_ground() {
        let runway = east_runway();
        let vertices = rect((-100.0, -70.0), (-1.0, 1.0));
        let mut marking = DecalPolygon {
            texture: "RUNWAY_NUMBER.dds".into(), texture_path: None, fallback_texture: None,
            stretched: true, kind: DecalKind::Marking, priority: 0,
            points: vertices.iter().enumerate().map(|(i, p)| {
                (p.lon, p.lat, if i == 1 || i == 2 { 1.0 } else { 0.0 }, if i >= 2 { 1.0 } else { 0.0 })
            }).collect(),
            colour: None, tier: 1, order: 0, on_runway: false, shift: 0,
            alpha: OPAQUE, opacity: OPAQUE, falloff_m: 0.0, ring: Vec::new(),
            footprint: None, ring_dropped: 0,
        };
        assert_eq!(lift_runway_markings(std::slice::from_mut(&mut marking), std::slice::from_ref(&runway)), 1);
        assert!(marking.on_runway);

        let mut off_runway = marking.clone();
        off_runway.on_runway = false;
        let off = rect((-100.0, -70.0), (100.0, 102.0));
        off_runway.points = off.iter().enumerate().map(|(i, p)| {
            (p.lon, p.lat, if i == 1 || i == 2 { 1.0 } else { 0.0 }, if i >= 2 { 1.0 } else { 0.0 })
        }).collect();
        assert_eq!(lift_runway_markings(std::slice::from_mut(&mut off_runway), std::slice::from_ref(&runway)), 0);
        assert!(!off_runway.on_runway);
    }

    #[test]
    fn the_pad_grows_both_ends_by_the_longer_pad() {
        let mut r = east_runway();
        r.ends[0].blast_pad_m = 100.0;
        let (_, zones) = runway_zones(std::slice::from_ref(&r)).unwrap();
        assert!(on_runway(&footprint(&rect((1520.0, 1580.0), (-5.0, 5.0))), &zones));
        let (_, plain) = runway_zones(&[east_runway()]).unwrap();
        assert!(!on_runway(&footprint(&rect((1520.0, 1580.0), (-5.0, 5.0))), &plain), "no pad, no lane past the end");
    }

    #[test]
    fn paint_colour_keeps_white_and_drops_no_colouration() {
        let near_black = paint_colour([1, 0, 0, 255]).unwrap();
        assert!(near_black.iter().all(|&c| c < 20), "{near_black:?}");
        assert_eq!(paint_colour([185, 185, 185, 255]), Some([221, 221, 221]), "the sRGB encoding of the tint bytes");
        assert_eq!(paint_colour([255, 255, 255, 255]), Some([255, 255, 255]), "white paint is written white");
        assert_eq!(crate::model::tint_colour([255, 255, 255, 255]), None, "a texture's identity tint is still none");
        assert_eq!(paint_colour([0, 0, 0, 255]), None);
        assert_eq!(paint_colour([185, 185, 185, 0]), None);
    }

    #[test]
    fn a_textureless_tinted_piece_on_a_runway_is_paint_and_one_off_it_is_not() {
        let r = east_runway();
        let on = drawn(rect((-100.0, -70.0), (-1.0, 1.0)), [185, 185, 185, 255], 2_000_000_006, None);
        let off = drawn(rect((-100.0, -70.0), (200.0, 202.0)), [185, 185, 185, 255], 2_000_000_006, None);
        let nothing = drawn(rect((-60.0, -50.0), (-1.0, 1.0)), [0, 0, 0, 255], 2_000_000_006, None);
        let textured = drawn(rect((-40.0, -30.0), (-1.0, 1.0)), [185, 185, 185, 255], 0, Some("A.dds"));
        let undrawn = Apron { draw: false, ..drawn(rect((-20.0, -10.0), (-1.0, 1.0)), [185, 185, 185, 255], 0, None) };
        let (paint, no_colour) =
            airport_runway_paint_counted(&[on, off, nothing, textured, undrawn], std::slice::from_ref(&r));
        assert_eq!(paint.len(), 1, "{paint:?}");
        assert_eq!(no_colour, 1, "the on-runway piece with no colouration is counted");
        assert_eq!((paint[0].kind, paint[0].on_runway, paint[0].order), (DecalKind::Paint, true, 0));
        assert_eq!(paint[0].colour, Some(xp_colour(chroma_boost([221, 221, 221], CHROMA_GAIN))));
        assert!(airport_runway_paint(&[drawn(rect((-100.0, -70.0), (-1.0, 1.0)), [185, 185, 185, 255], 0, None)], &[]).is_empty());
    }

    /// A shade-lane scene: a black underlay, a white mark and the near-black
    /// band over the mark (the band has the highest priority).
    fn shade_lane() -> Vec<DecalPolygon> {
        let r = east_runway();
        let underlay = drawn(rect((-30.0, 30.0), (-3.0, 3.0)), [1, 0, 0, 255], 2_000_000_001, None);
        let mark = drawn(rect((-20.0, 20.0), (-1.0, 1.0)), [185, 185, 185, 255], 2_000_000_006, None);
        let band = drawn(rect((-25.0, 25.0), (-12.0, 12.0)), [29, 28, 28, 255], 2_000_000_027, None);
        let (mut paint, _) = airport_runway_paint_counted(&[underlay, mark, band], std::slice::from_ref(&r));
        tier_decals(&mut paint);
        paint
    }

    #[test]
    fn a_near_black_runway_piece_is_a_translucent_solid_of_its_tint_above_the_marks() {
        let paint = shade_lane();
        let by = |p: u32| paint.iter().find(|d| d.priority == p).unwrap();
        let band = by(2_000_000_027);
        assert_eq!((band.alpha, band.colour), (77, Some([29, 28, 28])));
        assert!(band.tier > by(2_000_000_006).tier, "the band keeps its tier above the white mark: {paint:?}");
        assert!(by(2_000_000_006).tier > by(2_000_000_001).tier);
    }

    #[test]
    fn black_underlays_and_white_marks_stay_opaque() {
        let paint = shade_lane();
        for p in [2_000_000_001u32, 2_000_000_006] {
            assert_eq!(paint.iter().find(|d| d.priority == p).unwrap().alpha, OPAQUE, "{p}");
        }
        assert!(!is_shade_tint([1, 0, 0, 255]) && !is_shade_tint([255, 255, 255, 255]) && !is_shade_tint([45, 45, 45, 255]) && !is_shade_tint([63, 60, 60, 255]));
        for saturated in [[97, 16, 16, 255], [0, 0, 150, 255], [20, 50, 20, 255]] {
            assert!(!is_shade_tint(saturated), "{saturated:?}");
        }
        assert!(is_shade_tint([29, 28, 28, 255]) && is_shade_tint([24, 22, 20, 255]));
    }

    #[test]
    fn a_near_black_textured_ground_piece_lifted_onto_a_runway_stays_opaque() {
        let r = east_runway();
        let a = drawn(rect((-20.0, 20.0), (-5.0, 5.0)), [29, 28, 28, 255], 0, Some("A.dds"));
        let mut g = airport_ground(&[a]);
        assert_eq!(lift_runway_ground(&mut g, std::slice::from_ref(&r)), 1);
        assert!(g[0].on_runway);
        assert_eq!(g[0].alpha, OPAQUE);
    }

    #[test]
    fn two_pieces_of_one_colour_and_two_alphas_are_two_looks_with_an_order_edge() {
        let at = |alpha: u8, prio: i32| DecalPolygon {
            kind: DecalKind::Paint,
            on_runway: true,
            colour: Some([29, 28, 28]),
            alpha,
            ..piece("", DecalKind::Paint, prio, 0.0, 10.0)
        };
        let mut two = vec![at(255, ABOVE + 1), at(51, ABOVE + 2)];
        tier_decals(&mut two);
        assert_eq!(tiers(&two), vec![1, 2]);
        let mut same = vec![at(51, ABOVE + 1), at(51, ABOVE + 2)];
        tier_decals(&mut same);
        assert_eq!(tiers(&same), vec![1, 1], "one look is one .pol: no edge");
    }

    // ---- the record's opacity as the alpha of a flat-colour runway piece (rule A1') ----

    /// A drawn textureless 50 m by 24 m piece on the runway with the given tint
    /// and Opacity byte (the record's byte 7).
    fn with_opacity(tint: [u8; 4], opacity: u8, priority: u32) -> Apron {
        Apron { clear: 255 - opacity, ..drawn(rect((-25.0, 25.0), (-12.0, 12.0)), tint, priority, None) }
    }

    #[test]
    fn a_shade_below_full_opacity_takes_the_records_byte_7_as_its_alpha_with_its_raw_tint() {
        for opacity in [138u8, 121, 115, 74, 254, 1] {
            let p = lane_of(with_opacity([29, 28, 28, 255], opacity, 2_000_000_027));
            assert_eq!((p.alpha, p.colour, p.opacity), (opacity, Some([29, 28, 28]), opacity), "opacity {opacity}");
        }
        // Doha's band: byte 7 191, tint (24, 22, 20).
        let othh = lane_of(with_opacity([24, 22, 20, 255], 191, 2_000_000_027));
        assert_eq!((othh.alpha, othh.colour), (191, Some([24, 22, 20])));
    }

    // ---- a piece of opacity 0 is written nowhere (rule A0) ----

    #[test]
    fn a_piece_of_opacity_zero_gives_no_decal_whatever_its_draw_flag() {
        let marking = |draw: bool, opacity: u8| Apron {
            draw,
            clear: 255 - opacity,
            material_name: Some("INI_Decal_Stop_Long".into()),
            decal_texture: Some("T.PNG.KTX2".into()),
            uv_scale: 15.0,
            priority: 1,
            flags: 0x80,
            vertices: square(41.97, -87.9, 3.0),
            ..Default::default()
        };
        assert_eq!(airport_decals(&[marking(false, 255)]).len(), 1, "an undrawn decal is a decal");
        assert_eq!(airport_decals(&[marking(false, 1)]).len(), 1, "opacity 1 is written as before");
        assert!(airport_decals(&[marking(false, 0)]).is_empty(), "an undrawn decal of opacity 0 is skipped");
        assert!(airport_decals(&[marking(true, 0)]).is_empty(), "a drawn piece is no decal of this lane");
    }

    #[test]
    fn a_drawn_piece_of_opacity_zero_gives_no_ground_drape() {
        let ground = |opacity: u8| Apron { clear: 255 - opacity, ..ground_piece(0x11, square(25.25, 55.36, 20.0)) };
        assert_eq!(airport_ground(&[ground(255)]).len(), 1);
        assert_eq!(airport_ground(&[ground(1)]).len(), 1, "opacity 1 is written as before");
        assert!(airport_ground(&[ground(0)]).is_empty());
    }

    #[test]
    fn a_drawn_piece_of_opacity_zero_gives_no_runway_paint() {
        let paint = |opacity: u8| {
            let a = with_opacity([185, 185, 185, 255], opacity, 2_000_000_006);
            airport_runway_paint_counted(&[a], std::slice::from_ref(&east_runway())).0.len()
        };
        assert_eq!(paint(255), 1);
        assert_eq!(paint(1), 1, "opacity 1 is written as before");
        assert_eq!(paint(0), 0);
    }

    #[test]
    fn a_shade_at_full_opacity_keeps_the_stand_in_alpha_of_77() {
        // D1: for a stock-textured piece asked for opaque, 77 stands in for the texture's grain.
        let p = lane_of(with_opacity([29, 28, 28, 255], 255, 2_000_000_027));
        assert_eq!((p.alpha, p.colour), (SHADE_ALPHA, Some([29, 28, 28])));
        assert_eq!(SHADE_ALPHA, 77);
    }

    #[test]
    fn a_paint_piece_takes_the_records_byte_7_and_stays_opaque_at_255() {
        let white = |opacity: u8| lane_of(with_opacity([185, 185, 185, 255], opacity, 2_000_000_006));
        let (full, faint, mid) = (white(255), white(25), white(189));
        assert_eq!(full.alpha, OPAQUE);
        assert_eq!((faint.alpha, mid.alpha), (25, 189));
        assert_eq!(full.colour, Some(xp_colour(chroma_boost([221, 221, 221], CHROMA_GAIN))));
        assert_eq!((mid.colour, faint.colour), (full.colour, full.colour), "the colour does not depend on the opacity");
    }

    #[test]
    fn translucent_solids_of_one_colour_are_one_look_whatever_their_alphas_and_make_no_edge() {
        let at = |alpha: u8, prio: i32| DecalPolygon {
            kind: DecalKind::Paint,
            on_runway: true,
            colour: Some([29, 28, 28]),
            alpha,
            ..piece("", DecalKind::Paint, prio, 0.0, 10.0)
        };
        let mut two = vec![at(138, ABOVE + 1), at(121, ABOVE + 2)];
        let census = tier_decals_counted(&mut two);
        assert_eq!((tiers(&two), census.edges, census.deepest), (vec![1, 1], 0, 1));
        // The same pair at the stand-in alpha has the same census.
        let mut stand_in = vec![at(SHADE_ALPHA, ABOVE + 1), at(SHADE_ALPHA, ABOVE + 2)];
        assert_eq!(tier_decals_counted(&mut stand_in), census);
        // End to end: two overlapping shades of byte 7 138 and 121 are written at those alphas, in one look.
        let a = with_opacity([29, 28, 28, 255], 138, 2_000_000_027);
        let b = Apron { vertices: rect((-20.0, 20.0), (-5.0, 5.0)), ..with_opacity([29, 28, 28, 255], 121, 2_000_000_028) };
        let (mut paint, _) = airport_runway_paint_counted(&[a, b], std::slice::from_ref(&east_runway()));
        assert_eq!(paint.iter().map(|d| d.alpha).collect::<Vec<_>>(), [138, 121]);
        let census = tier_decals_counted(&mut paint);
        assert_eq!((tiers(&paint), census.edges), (vec![1, 1], 0), "no order between translucent solids of one colour");
    }

    #[test]
    fn a_translucent_and_an_opaque_solid_of_one_colour_are_two_looks() {
        let at = |alpha: u8, prio: i32| DecalPolygon {
            kind: DecalKind::Paint,
            on_runway: true,
            colour: Some([221, 221, 221]),
            alpha,
            ..piece("", DecalKind::Paint, prio, 0.0, 10.0)
        };
        let mut two = vec![at(OPAQUE, ABOVE + 1), at(138, ABOVE + 2)];
        let census = tier_decals_counted(&mut two);
        assert_eq!((tiers(&two), census.edges), (vec![1, 2], 1));
    }

    #[test]
    fn an_opaque_and_a_translucent_textured_piece_of_one_texture_are_one_look() {
        // REVIEW M6: a textured piece's look ignores its alpha, so the pieces of one texture
        // stay one look at any opacity (the faded copies of a later task share it).
        for (kind, prio) in [(DecalKind::Marking, ABOVE), (DecalKind::Ground, 5)] {
            let opaque = piece("PAINT", kind, prio + 1, 0.0, 10.0);
            let faded = DecalPolygon { alpha: 138, ..piece("PAINT", kind, prio + 2, 2.0, 10.0) };
            let mut list = vec![opaque, faded];
            let census = tier_decals_counted(&mut list);
            assert_eq!((tiers(&list), census.edges, census.deepest), (vec![1, 1], 0, 1), "{kind:?}");
        }
    }

    #[test]
    fn white_paint_over_a_black_underlay_writes_both_with_the_white_above() {
        let r = east_runway();
        let under = drawn(rect((-100.0, -70.0), (-1.5, 1.5)), [1, 0, 0, 255], 2_000_000_005, None);
        let white = drawn(rect((-95.0, -75.0), (-1.0, 1.0)), [255, 255, 255, 255], 2_000_000_006, None);
        let mut paint = airport_runway_paint(&[white, under], std::slice::from_ref(&r));
        assert_eq!(paint.len(), 2);
        assert_eq!(paint[0].priority, 2_000_000_005, "lowest priority first");
        assert_eq!(paint[1].colour, Some(xp_colour(chroma_boost([255, 255, 255], CHROMA_GAIN))), "white is written");
        tier_decals(&mut paint);
        assert_eq!((paint[0].tier, paint[1].tier), (1, 2));
    }

    #[test]
    fn asphalt_on_a_runway_is_lifted_and_the_paint_over_it_tiers_one_two_three() {
        let r = east_runway();
        let aprons = [
            drawn(rect((-1500.0, 1500.0), (-30.0, 30.0)), [63, 60, 60, 255], u32::MAX, Some("A.dds")),
            drawn(rect((-100.0, -70.0), (-1.5, 1.5)), [1, 0, 0, 255], 2_000_000_005, None),
            drawn(rect((-95.0, -75.0), (-1.0, 1.0)), [185, 185, 185, 255], 2_000_000_006, None),
            // A ground piece off the runway keeps the ground lane.
            drawn(rect((-100.0, 100.0), (200.0, 260.0)), [63, 60, 60, 255], 0, Some("B.dds")),
        ];
        let mut list = airport_ground(&aprons);
        assert_eq!(lift_runway_ground(&mut list, std::slice::from_ref(&r)), 1);
        assert_eq!(list.iter().filter(|d| d.on_runway).count(), 1);
        list.extend(airport_runway_paint(&aprons, std::slice::from_ref(&r)));
        tier_decals(&mut list);
        let layer = |d: &DecalPolygon| pol_layer_in(d.kind, true, d.draw_above(), d.tier, d.on_runway.then_some(d.shift));
        let asphalt = list.iter().find(|d| d.on_runway && d.kind == DecalKind::Ground).unwrap();
        assert_eq!((asphalt.tier, layer(asphalt).as_str()), (1, "runways 1"));
        let paint: Vec<(u8, String)> =
            list.iter().filter(|d| d.kind == DecalKind::Paint).map(|d| (d.tier, layer(d))).collect();
        assert_eq!(paint, [(2, "runways 2".to_string()), (3, "runways 3".to_string())], "black, then white");
        let off = list.iter().find(|d| !d.on_runway).unwrap();
        assert_eq!((off.tier, layer(off).as_str()), (1, "taxiways 1"));
    }

    #[test]
    fn the_runway_lane_layers_step_over_the_mesh_slots_and_stay_distinct() {
        let lane = |shift: u8| -> Vec<String> { (1..=3).map(|t| runway_layer(t, shift)).collect() };
        assert_eq!(lane(0), ["runways 1", "runways 2", "runways 3"]);
        // S = 2 mesh slots and a top tier of 3: shift 2.
        assert_eq!(runway_shift(2, 3), 2);
        assert_eq!(lane(runway_shift(2, 3)), ["runways 1", "runways 4", "runways 5"]);
        // S = 4 never pushes the top past 5: shift 2, not 4.
        assert_eq!(runway_shift(4, 3), 2);
        assert_eq!(lane(runway_shift(4, 3)), ["runways 1", "runways 4", "runways 5"]);
        assert_eq!(runway_shift(0, 3), 0, "no meshes, no shift");
        assert_eq!(runway_shift(4, 5), 0, "a lane already at the top stays");
        assert_eq!(runway_layer(1, 3), "runways 1", "the asphalt tier is never shifted");
        assert_eq!(pol_layer_in(DecalKind::Ground, false, false, 2, Some(1)), "runways 3");
        assert_eq!(pol_layer_in(DecalKind::Ground, false, false, 2, None), "taxiways 2");
    }

    #[test]
    fn a_paint_pol_names_its_solid_and_the_runway_layer() {
        let t = pol_text_in("../textures/solid_ddddddff.png", false, DecalKind::Paint, true, false, 2, Some(0));
        assert!(t.contains("TEXTURE ../textures/solid_ddddddff.png") && t.contains("LAYER_GROUP runways 2"), "{t}");
        assert_eq!(layer_tag("runways 2"), "r2");
    }

    // ---- the soft ring of a flat-colour runway piece (rule C1) ----

    /// A drawn textureless piece with a falloff, over the given outline.
    fn soft(v: Vec<LatLon>, tint: [u8; 4], falloff_m: f32) -> Apron {
        Apron { falloff_m, ..drawn(v, tint, 2_000_000_027, None) }
    }

    /// A point of a polygon in metres east and north of the runway's centre.
    fn metres_of(p: &(f64, f64, f64, f64)) -> (f64, f64) {
        Plane::new(east_runway().centre).to_xy(LatLon::new(p.1, p.0))
    }

    /// The signed area of a quad in metres (positive: counter-clockwise).
    fn quad_area(q: &RingQuad) -> f64 {
        crate::geo::poly::signed_area(&q.iter().map(metres_of).collect::<Vec<_>>())
    }

    /// How far the outer corner `q[1]` of a quad lies from the line of its inner edge.
    fn width_of(q: &RingQuad) -> f64 {
        let (a, b, o) = (metres_of(&q[0]), metres_of(&q[3]), metres_of(&q[1]));
        ((b.0 - a.0) * (o.1 - a.1) - (b.1 - a.1) * (o.0 - a.0)).abs() / (b.0 - a.0).hypot(b.1 - a.1)
    }

    fn lane_of(a: Apron) -> DecalPolygon {
        let (mut paint, _) = airport_runway_paint_counted(&[a], std::slice::from_ref(&east_runway()));
        assert_eq!(paint.len(), 1, "{paint:?}");
        paint.remove(0)
    }

    #[test]
    fn a_shade_with_a_falloff_of_20_gets_one_10_m_quad_per_edge_and_its_own_vertices_untouched() {
        let band = lane_of(soft(rect((-100.0, 100.0), (-5.0, 5.0)), [29, 28, 28, 255], 20.0));
        assert_eq!((band.alpha, band.ring.len(), band.ring_dropped), (SHADE_ALPHA, 4, 0));
        for q in &band.ring {
            // s 0.5 everywhere; t 1 on the two inner corners (the outline), 0 on the outer ones.
            for (k, t) in [(0, 1.0), (1, 0.0), (2, 0.0), (3, 1.0)] {
                assert_eq!((q[k].2, q[k].3), (0.5, t), "corner {k}: {q:?}");
            }
            // The inner corners are the piece's vertices, bit for bit.
            for k in [0, 3] {
                assert!(band.points.iter().any(|v| v.0 == q[k].0 && v.1 == q[k].1), "corner {k} is not a vertex: {q:?}");
            }
            assert!(quad_area(q) > 0.0, "counter-clockwise: {q:?}");
            assert!((width_of(q) - 10.0).abs() < 0.01, "0.5 x the falloff of 20: {}", width_of(q));
        }
        // The footprint tiering measures is the outline grown by 10 m all round.
        let plane = Plane::new(east_runway().centre);
        let foot: Vec<(f64, f64)> =
            band.footprint.as_ref().expect("every quad usable").iter().map(|&(lon, lat)| plane.to_xy(LatLon::new(lat, lon))).collect();
        let area = crate::geo::poly::signed_area(&foot);
        assert!((area - 220.0 * 30.0).abs() < 2.0, "{area}");
    }

    #[test]
    fn a_falloff_under_a_metre_gets_no_ring_and_a_metre_gets_half_a_metre() {
        let ring_of = |f: f32| lane_of(soft(rect((-100.0, 100.0), (-5.0, 5.0)), [29, 28, 28, 255], f));
        for f in [0.0, 0.5, 0.99, -3.0, f32::NAN] {
            let p = ring_of(f);
            assert!(p.ring.is_empty() && p.footprint.is_none() && p.ring_dropped == 0, "falloff {f}: {p:?}");
        }
        let p = ring_of(1.0);
        assert_eq!(p.ring.len(), 4);
        assert!(p.ring.iter().all(|q| (width_of(q) - 0.5).abs() < 0.001), "{:?}", p.ring);
        assert_eq!((RING_WIDTH_PER_FALLOFF, RING_MIN_FALLOFF_M), (0.5, 1.0));
    }

    #[test]
    fn opaque_paint_with_a_falloff_gets_a_ring_and_a_marking_does_not() {
        let white = lane_of(soft(rect((-100.0, -70.0), (-1.0, 1.0)), [185, 185, 185, 255], 10.0));
        assert_eq!((white.alpha, white.ring.len()), (OPAQUE, 4));
        let marking = Apron {
            draw: false,
            material_name: Some("INI_Decal_Hatched".into()),
            decal_texture: Some("T.DDS".into()),
            uv_scale: 25.0,
            falloff_m: 20.0,
            vertices: square(41.97, -87.9, 50.0),
            ..Default::default()
        };
        let d = airport_decals(&[marking]);
        assert!(d[0].ring.is_empty() && d[0].footprint.is_none());
    }

    // ---- the ramp ring of a tiled textured drape (rule C2) ----

    /// The signed area of a quad in metres, in the plane at its first corner.
    fn area_here(q: &RingQuad) -> f64 {
        let plane = Plane::new(LatLon::new(q[0].1, q[0].0));
        crate::geo::poly::signed_area(&q.iter().map(|p| plane.to_xy(LatLon::new(p.1, p.0))).collect::<Vec<_>>())
    }

    /// How far the outer corner `q[1]` lies from the line of the inner edge, in metres.
    fn width_here(q: &RingQuad) -> f64 {
        let plane = Plane::new(LatLon::new(q[0].1, q[0].0));
        let xy = |p: &(f64, f64, f64, f64)| plane.to_xy(LatLon::new(p.1, p.0));
        let (a, b, o) = (xy(&q[0]), xy(&q[3]), xy(&q[1]));
        ((b.0 - a.0) * (o.1 - a.1) - (b.1 - a.1) * (o.0 - a.0)).abs() / (b.0 - a.0).hypot(b.1 - a.1)
    }

    /// A tiled grime piece (flags 0x03, a strip) with a falloff.
    fn tiled_dirt(falloff_m: f32) -> Apron {
        let dlat = 22.0 / 110_574.0;
        let dlon = 12.0 / (111_320.0 * 41.97f64.to_radians().cos());
        Apron {
            draw: false,
            material_name: Some("INI_Dirt_01".into()),
            decal_texture: Some("T.PNG.KTX2".into()),
            uv_scale: 25.0,
            priority: 1,
            flags: 0x03,
            falloff_m,
            vertices: vec![
                LatLon::new(41.97, -87.9),
                LatLon::new(41.97, -87.9 + dlon),
                LatLon::new(41.97 + dlat, -87.9 + dlon),
                LatLon::new(41.97 + dlat, -87.9),
            ],
            ..Default::default()
        }
    }

    #[test]
    fn a_tiled_ground_piece_with_a_falloff_of_10_gets_5_m_quads_and_a_footprint() {
        let g = airport_ground(&[Apron { falloff_m: 10.0, ..ground_piece(0x11, square(41.97, -87.9, 50.0)) }]);
        assert_eq!(g.len(), 1);
        let p = &g[0];
        assert!(!p.stretched);
        assert_eq!((p.ring.len(), p.ring_dropped), (4, 0));
        for q in &p.ring {
            for (k, t) in [(0, 1.0), (1, 0.0), (2, 0.0), (3, 1.0)] {
                assert_eq!((q[k].2, q[k].3), (0.5, t), "corner {k}: {q:?}");
            }
            assert!(area_here(q) > 0.0, "counter-clockwise: {q:?}");
            assert!((width_here(q) - 5.0).abs() < 0.01, "0.5 x the falloff of 10: {}", width_here(q));
            for k in [0, 3] {
                assert!(p.points.iter().any(|v| v.0 == q[k].0 && v.1 == q[k].1), "corner {k} is not a vertex: {q:?}");
            }
        }
        assert!(p.footprint.is_some(), "tiering measures the piece by the outset outline");
        // A falloff under a metre, or none, gets no ring.
        for f in [0.0f32, 0.9] {
            let g = airport_ground(&[Apron { falloff_m: f, ..ground_piece(0x11, square(41.97, -87.9, 50.0)) }]);
            assert!(g[0].ring.is_empty() && g[0].footprint.is_none(), "falloff {f}");
        }
    }

    #[test]
    fn a_stretched_ground_piece_gets_no_ring() {
        // Flag 0x08 on a square quad is one whole picture: its texture fades on its own.
        let g = airport_ground(&[Apron { falloff_m: 20.0, ..ground_piece(0x08, square(41.97, -87.9, 3.0)) }]);
        assert!(g[0].stretched);
        assert!(g[0].ring.is_empty() && g[0].footprint.is_none() && g[0].ring_dropped == 0);
    }

    #[test]
    fn tiled_grime_with_a_falloff_of_a_metre_or_more_is_written_with_a_ring_and_less_stays_dropped() {
        let d = airport_decals(&[tiled_dirt(20.0)]);
        assert_eq!(d.len(), 1, "{d:?}");
        assert_eq!((d[0].kind, d[0].stretched, d[0].falloff_m), (DecalKind::Grime, false, 20.0));
        assert_eq!(d[0].ring.len(), 4);
        assert!(d[0].ring.iter().all(|q| (width_here(q) - 10.0).abs() < 0.01 && area_here(q) > 0.0));
        assert_eq!(airport_decals(&[tiled_dirt(1.0)]).len(), 1, "a metre is enough");
        assert!(airport_decals(&[tiled_dirt(0.0)]).is_empty(), "no falloff: still dropped");
        assert!(airport_decals(&[tiled_dirt(0.9)]).is_empty(), "under a metre: still dropped");
        // A stretched dirt patch keeps its place and gets no ring.
        let patch = Apron { flags: 0x80, vertices: square(41.97, -87.9, 50.0), falloff_m: 20.0, ..tiled_dirt(20.0) };
        let d = airport_decals(&[patch]);
        assert_eq!(d.len(), 1);
        assert!(d[0].stretched && d[0].ring.is_empty());
    }

    #[test]
    fn a_tiled_marking_with_a_falloff_gets_no_ring() {
        let hatched = Apron { material_name: Some("INI_Decal_Hatched_Thin".into()), ..tiled_dirt(20.0) };
        let d = airport_decals(&[hatched]);
        assert_eq!(d.len(), 1);
        assert!(d[0].kind == DecalKind::Marking && d[0].ring.is_empty() && d[0].footprint.is_none());
    }

    /// A ring of the given (x, y) metres around the runway's centre as texture points.
    fn points_of(xy: &[(f64, f64)]) -> Vec<(f64, f64, f64, f64)> {
        let plane = Plane::new(east_runway().centre);
        xy.iter().map(|&(x, y)| plane.to_latlon(x, y)).map(|p| (p.lon, p.lat, 0.0, 0.0)).collect()
    }

    #[test]
    fn a_clockwise_piece_gives_counter_clockwise_quads_all_the_same() {
        let ccw = points_of(&[(0.0, 0.0), (40.0, 0.0), (40.0, 8.0), (0.0, 8.0)]);
        let mut cw = ccw.clone();
        cw.reverse();
        let (a, b) = (soft_ring(&ccw, 10.0), soft_ring(&cw, 10.0));
        assert_eq!((a.quads.len(), b.quads.len(), a.dropped, b.dropped), (4, 4, 0, 0));
        for q in a.quads.iter().chain(&b.quads) {
            assert!(quad_area(q) > 0.0, "{q:?}");
            assert!((width_of(q) - 5.0).abs() < 0.01);
            for k in [0, 3] {
                assert!(ccw.iter().any(|v| v.0 == q[k].0 && v.1 == q[k].1), "an inner corner that is not the piece's: {q:?}");
            }
        }
        // The same quads whichever way round the outline is given.
        let key = |q: &RingQuad| q.iter().map(|c| ((c.0 * 1e9).round() as i64, (c.1 * 1e9).round() as i64)).collect::<Vec<_>>();
        let (mut ka, mut kb): (Vec<_>, Vec<_>) = (a.quads.iter().map(key).collect(), b.quads.iter().map(key).collect());
        ka.iter_mut().for_each(|k| k.sort());
        kb.iter_mut().for_each(|k| k.sort());
        ka.sort();
        kb.sort();
        assert_eq!(ka, kb);
    }

    #[test]
    fn a_flipped_quad_and_a_bow_tie_are_dropped_and_the_piece_kept() {
        // The quad test, by hand: r_i, o_i, o_j, r_j.
        assert!(quad_usable((0.0, 0.0), (0.0, -5.0), (10.0, -5.0), (10.0, 0.0)), "a plain strip");
        assert!(!quad_usable((0.0, 0.0), (10.0, -5.0), (0.0, -5.0), (10.0, 0.0)), "the outer edge runs against the inner one");
        assert!(!quad_usable((0.0, 0.0), (12.0, -5.0), (-2.0, -5.0), (10.0, 0.0)), "the side edges cross");
        assert!(!quad_usable((0.0, 0.0), (0.0, -5.0), (10.0, 2.0), (10.0, 0.0)), "the outer edge crosses the inner one");
        assert!(!quad_usable((0.0, 0.0), (0.0, 0.0), (10.0, 0.0), (10.0, 0.0)), "no area");
        // A 10 m square with a slot 0.5 m wide and 6 m deep cut into its top edge and a 5 m
        // ring (falloff 10): the slot is narrower than twice the ring, so the quad of the
        // slot's floor is flipped. The piece stays, with every other quad.
        let slot = points_of(&[
            (0.0, 0.0),
            (10.0, 0.0),
            (10.0, 10.0),
            (5.25, 10.0),
            (5.25, 4.0),
            (4.75, 4.0),
            (4.75, 10.0),
            (0.0, 10.0),
        ]);
        let ring = soft_ring(&slot, 10.0);
        assert!(ring.dropped >= 1, "{ring:?}");
        assert_eq!(ring.quads.len() + ring.dropped, 8, "one quad per edge, kept or dropped");
        assert!(ring.quads.iter().all(|q| quad_area(q) > 0.0));
        let floor = |q: &RingQuad| {
            let m = |k: usize| metres_of(&q[k]);
            (m(0).1 - 4.0).abs() < 1e-6 && (m(3).1 - 4.0).abs() < 1e-6
        };
        assert!(!ring.quads.iter().any(floor), "the slot's floor quad is the flipped one");
        assert!(ring.footprint.is_none(), "an outset that crosses itself is not a footprint");
    }

    #[test]
    fn a_ring_reaches_the_piece_it_overlaps_that_the_outline_does_not() {
        // A 10 m shade and a white mark 4 m beside it, drawn above it: the outlines do not
        // meet, but a 5 m ring (falloff 10) reaches 1 m into the mark.
        let shade = DecalPolygon {
            kind: DecalKind::Paint,
            on_runway: true,
            colour: Some([29, 28, 28]),
            alpha: SHADE_ALPHA,
            ..piece("", DecalKind::Paint, ABOVE + 1, 0.0, 10.0)
        };
        let white = DecalPolygon {
            kind: DecalKind::Paint,
            on_runway: true,
            colour: Some([221, 221, 221]),
            order: 1,
            ..piece("", DecalKind::Paint, ABOVE + 2, 14.0, 10.0)
        };
        let mut apart = vec![shade.clone(), white.clone()];
        tier_decals(&mut apart);
        assert_eq!(tiers(&apart), [1, 1], "a piece without a ring is tiered by its outline, as before");
        let ring = soft_ring(&shade.points, 10.0);
        assert_eq!(ring.quads.len(), 4);
        let ringed = DecalPolygon { ring: ring.quads, footprint: ring.footprint, ..shade };
        let mut list = vec![ringed, white];
        let stats = tier_decals_counted(&mut list);
        assert_eq!(tiers(&list), [1, 2], "the ring, not the outline, meets the mark: it is drawn above");
        assert_eq!(stats.edges, 1);
    }

    // ---- the record's opacity in the textured lanes (rule A2) ----

    #[test]
    fn the_opacity_levels_are_the_nearest_of_eight_and_never_zero() {
        let level = |o: u8| (opacity_level(o), level_factor(opacity_level(o)));
        assert_eq!(level(255), (8, 255), "opaque is the plain copy");
        assert_eq!(level(254), (8, 255));
        assert_eq!(level(223), (7, 223));
        assert_eq!(level(200), (6, 191));
        assert_eq!(level(128), (4, 128));
        assert_eq!(level(16), (1, 32));
        assert_eq!(level(1), (1, 32));
        let factors: Vec<u8> = (1..=8).map(level_factor).collect();
        assert_eq!(factors, [32, 64, 96, 128, 159, 191, 223, 255]);
        assert!((1..=255u8).all(|o| (1..=8).contains(&opacity_level(o))));
    }

    #[test]
    fn the_ground_and_marking_lanes_write_the_records_opacity_as_the_alpha() {
        let ground = |opacity: u8| Apron { clear: 255 - opacity, ..ground_piece(0x11, square(25.25, 55.36, 20.0)) };
        assert_eq!(airport_ground(&[ground(138)])[0].alpha, 138);
        assert_eq!(airport_ground(&[ground(255)])[0].alpha, OPAQUE);
        let marking = |opacity: u8| Apron {
            draw: false,
            clear: 255 - opacity,
            material_name: Some("INI_Decal_Stop_Long".into()),
            decal_texture: Some("T.PNG.KTX2".into()),
            uv_scale: 15.0,
            priority: 1,
            flags: 0x80,
            vertices: square(41.97, -87.9, 3.0),
            ..Default::default()
        };
        assert_eq!(airport_decals(&[marking(77)])[0].alpha, 77);
        assert_eq!(airport_decals(&[marking(255)])[0].alpha, OPAQUE);
    }

    // ---- the soft textureless piece off the runway: a stain (rule H-a) ----

    /// A drawn textureless piece at a record opacity and falloff.
    fn stain_apron(v: Vec<LatLon>, tint: [u8; 4], opacity: u8, falloff_m: f32) -> Apron {
        Apron { clear: 255 - opacity, falloff_m, ..drawn(v, tint, 2_000_000_027, None) }
    }

    /// Off the runway: 200 m north of its centre line.
    fn off_runway() -> Vec<LatLon> {
        rect((-60.0, 60.0), (200.0, 206.0))
    }

    #[test]
    fn a_soft_textureless_piece_off_the_runway_is_a_stain_with_a_ring_on_runways_minus_one() {
        let a = stain_apron(off_runway(), [29, 28, 28, 255], 85, 20.0);
        let (stains, no_colour) = airport_stains_counted(&[a], std::slice::from_ref(&east_runway()));
        assert_eq!((stains.len(), no_colour), (1, 0), "{stains:?}");
        let s = &stains[0];
        assert_eq!((s.kind, s.colour, s.alpha, s.opacity), (DecalKind::Stain, Some([29, 28, 28]), 85, 85));
        assert!(s.texture.is_empty() && s.texture_path.is_none() && !s.on_runway);
        assert_eq!((s.ring.len(), s.ring_dropped, s.falloff_m), (4, 0, 20.0), "the ring of T3 on the same piece");
        assert!(s.footprint.is_some());
        let layer = |s: &DecalPolygon| pol_layer_in(s.kind, true, s.draw_above(), s.tier, s.on_runway.then_some(s.shift));
        assert_eq!(layer(s), "runways -1");
        assert_eq!(layer_tag("runways -1"), "rm1", "a name of its own, not r-1");
        let text = pol_text_in("../textures/solid_1d1c1c55.png", false, s.kind, true, false, 1, None);
        assert!(text.contains("LAYER_GROUP runways -1"), "{text}");
        assert!(s.lane().is_none(), "no lane in tier_impl");
        // No falloff of a metre: no ring.
        let plain = airport_stains(&[stain_apron(off_runway(), [29, 28, 28, 255], 85, 0.5)], &[east_runway()]);
        assert_eq!((plain.len(), plain[0].ring.len()), (1, 0));
        // No runway at all: every piece is off it.
        let none = airport_stains(&[stain_apron(off_runway(), [29, 28, 28, 255], 85, 0.0)], &[]);
        assert_eq!(none.len(), 1);
    }

    #[test]
    fn a_stain_needs_a_soft_drawn_textureless_coloured_piece_off_the_runway() {
        let runways = [east_runway()];
        let count = |a: Apron| airport_stains(&[a], &runways).len();
        assert_eq!(count(stain_apron(off_runway(), [29, 28, 28, 255], 255, 20.0)), 0, "opaque with a falloff: a hard row");
        assert_eq!(count(stain_apron(off_runway(), [29, 28, 28, 255], 254, 0.0)), 1, "254 is soft");
        assert_eq!(count(stain_apron(rect((-100.0, -70.0), (-1.0, 1.0)), [29, 28, 28, 255], 85, 20.0)), 0, "on the runway: the paint lane has it");
        assert_eq!(count(stain_apron(off_runway(), [29, 28, 28, 255], 0, 20.0)), 0, "opacity 0 is written nowhere");
        let textured = Apron { decal_texture: Some("A.DDS".into()), ..stain_apron(off_runway(), [29, 28, 28, 255], 85, 20.0) };
        assert_eq!(count(textured), 0, "T6 has the textured soft piece");
        let undrawn = Apron { draw: false, ..stain_apron(off_runway(), [29, 28, 28, 255], 85, 20.0) };
        assert_eq!(count(undrawn), 0);
        let (none, no_colour) = airport_stains_counted(&[stain_apron(off_runway(), [0, 0, 0, 255], 85, 20.0)], &runways);
        assert_eq!((none.len(), no_colour), (0, 1), "a tint that gives no colour is counted, not written");
        let two = Apron { vertices: off_runway()[..2].to_vec(), ..stain_apron(off_runway(), [29, 28, 28, 255], 85, 0.0) };
        assert_eq!(count(two), 0, "not a polygon");
    }

    #[test]
    fn a_stain_takes_the_ground_colour_without_the_chroma_boost_and_a_shade_its_raw_tint() {
        let runways = [east_runway()];
        let tint = [188, 166, 57, 255];
        let s = &airport_stains(&[stain_apron(off_runway(), tint, 138, 0.0)], &runways)[0];
        assert_eq!(s.colour, paint_colour(tint).map(xp_colour), "a ground piece: xp_colour only");
        assert_ne!(s.colour, paint_colour(tint).map(|c| xp_colour(chroma_boost(c, CHROMA_GAIN))), "no chroma boost");
        let shade = &airport_stains(&[stain_apron(off_runway(), [29, 28, 28, 255], 138, 0.0)], &runways)[0];
        assert_eq!(shade.colour, Some([29, 28, 28]), "the raw tint of a near-black shade");
        assert_eq!(shade.alpha, 138, "the record's opacity, exact");
    }

    #[test]
    fn a_stain_adds_no_order_edge_and_moves_no_tier() {
        let ground = |texture: &str, priority: i32, east: f64| DecalPolygon { order: east as u32, ..piece(texture, DecalKind::Ground, priority, east, 30.0) };
        let base = vec![ground("A", 1, 0.0), ground("B", 2, 10.0), ground("C", 3, 20.0)];
        let mut plain = base.clone();
        let before = tier_decals_counted(&mut plain);
        let stain = DecalPolygon {
            kind: DecalKind::Stain,
            colour: Some([29, 28, 28]),
            alpha: 85,
            opacity: 85,
            order: 7,
            ..piece("", DecalKind::Stain, 2_000_000_027, 5.0, 30.0)
        };
        let mut with = base;
        with.push(stain);
        let after = tier_decals_counted(&mut with);
        assert_eq!(tiers(&with[..3]), tiers(&plain), "the ground pieces keep their tiers");
        assert_eq!((after.edges, after.deepest, after.pieces), (before.edges, before.deepest, before.pieces));
        assert_eq!(with[3].tier, 1);
    }

    #[test]
    fn a_stain_below_a_textured_drawn_piece_in_msfs_is_counted_once() {
        let runways = [east_runway()];
        let textured = |priority: u32| Apron { priority, ..drawn(rect((-30.0, 30.0), (195.0, 203.0)), [255, 255, 255, 255], priority, Some("A.DDS")) };
        let stain = |priority: u32| Apron { priority, ..stain_apron(off_runway(), [29, 28, 28, 255], 85, 0.0) };
        let below = |aprons: &[Apron]| {
            let stains = airport_stains(aprons, &runways);
            stains_below_textured(&stains, &airport_ground(aprons))
        };
        assert_eq!(below(&[stain(5), textured(9)]), 1, "the textured piece has the higher priority: MSFS draws it above");
        assert_eq!(below(&[stain(9), textured(5)]), 0, "the stain is above, as X-Plane draws it");
        assert_eq!(below(&[stain(5), textured(5)]), 1, "equal priority: the later record is above");
        assert_eq!(below(&[textured(5), stain(5)]), 0);
        assert_eq!(below(&[stain(5), textured(9), textured(9)]), 1, "a stain, not a pair");
        let apart = Apron { vertices: rect((-30.0, 30.0), (300.0, 310.0)), ..textured(9) };
        assert_eq!(below(&[stain(5), apart]), 0, "no overlap");
    }

    /// A stain on `off_runway()` and an opaque piece over it, at the given priorities.
    fn hidden_case(stain_priority: u32, cover: Apron) -> (usize, usize) {
        let stain = Apron { priority: stain_priority, ..stain_apron(off_runway(), [29, 28, 28, 255], 85, 0.0) };
        let (stains, _, hidden) = airport_stains_report(&[stain, cover], &[east_runway()]);
        (stains.len(), hidden)
    }

    #[test]
    fn a_stain_under_an_opaque_textured_piece_that_covers_it_is_not_written_but_counted() {
        let cover = |priority: u32| drawn(rect((-70.0, 70.0), (190.0, 210.0)), [255, 255, 255, 255], priority, Some("A.DDS"));
        assert_eq!(hidden_case(5, cover(9)), (0, 1), "MSFS draws the opaque piece above the stain: hidden");
        assert_eq!(hidden_case(9, cover(5)), (1, 0), "the opaque piece is below the stain: the stain shows");
    }

    #[test]
    fn a_stain_under_an_opaque_textureless_piece_that_covers_it_is_hidden_too() {
        let cover = drawn(rect((-70.0, 70.0), (190.0, 210.0)), [60, 60, 60, 255], 9, None);
        assert_eq!(hidden_case(5, cover), (0, 1));
        // Later record at equal priority is above.
        let cover = drawn(rect((-70.0, 70.0), (190.0, 210.0)), [60, 60, 60, 255], 5, None);
        assert_eq!(hidden_case(5, cover), (0, 1));
        // A soft cover does not hide: the stain shows through it.
        let soft = Apron { clear: 100, ..drawn(rect((-70.0, 70.0), (190.0, 210.0)), [60, 60, 60, 255], 9, None) };
        assert_eq!(hidden_case(5, soft), (2, 0));
    }

    #[test]
    fn a_large_stain_with_a_small_opaque_piece_above_it_is_written_and_counted_below() {
        let runways = [east_runway()];
        let big = Apron { priority: 5, ..stain_apron(rect((-300.0, 300.0), (190.0, 400.0)), [29, 28, 28, 255], 85, 0.0) };
        let small = Apron { priority: 9, ..drawn(rect((-30.0, 30.0), (195.0, 203.0)), [255, 255, 255, 255], 9, Some("A.DDS")) };
        let aprons = [big, small];
        let (stains, _, hidden) = airport_stains_report(&aprons, &runways);
        assert_eq!((stains.len(), hidden), (1, 0), "the cover is smaller than the stain and covers little of it");
        assert_eq!(stains_below_textured(&stains, &airport_ground(&aprons)), 1);
        // A bigger cover that overlaps only a third of the stain does not hide it.
        let side = Apron { priority: 9, ..drawn(rect((200.0, 900.0), (190.0, 400.0)), [255, 255, 255, 255], 9, Some("A.DDS")) };
        assert_eq!(airport_stains_report(&[aprons[0].clone(), side], &runways).2, 0);
    }

    #[test]
    fn a_soft_textureless_piece_at_the_identity_tint_is_no_stain() {
        let a = stain_apron(off_runway(), [255, 255, 255, 255], 150, 0.0);
        let (stains, no_colour) = airport_stains_counted(&[a], &[east_runway()]);
        assert_eq!((stains.len(), no_colour), (0, 1), "the identity tint is the texture as it is");
    }

    #[test]
    fn a_textured_piece_lifted_onto_the_runway_is_not_counted_over_a_stain() {
        let stain = |order: u32| DecalPolygon { order, ..piece("", DecalKind::Stain, 5, 0.0, 30.0) };
        let ground = |on_runway: bool| DecalPolygon { order: 1, on_runway, ..piece("A.DDS", DecalKind::Ground, 9, 0.0, 30.0) };
        assert_eq!(stains_below_textured(&[stain(0)], &[ground(false)]), 1, "off the runway: X-Plane draws the stain above");
        assert_eq!(stains_below_textured(&[stain(0)], &[ground(true)]), 0, "lifted: X-Plane draws it above the stain too");
    }

    #[test]
    fn a_lower_marking_over_half_a_stain_is_counted_over_one_third_is_not() {
        let stain = DecalPolygon { order: 5, ..piece("", DecalKind::Stain, 5, 0.0, 30.0) };
        let lower = |kind: DecalKind, east: f64| DecalPolygon { order: 2, ..piece("M.DDS", kind, 5, east, 30.0) };
        let count = |markings: &[DecalPolygon], grime: &[DecalPolygon], paint: &[DecalPolygon]| {
            stains_over_lower(std::slice::from_ref(&stain), markings, grime, paint)
        };
        assert_eq!(count(&[lower(DecalKind::Marking, 14.0)], &[], &[]), 1, "covering a little over half");
        assert_eq!(count(&[lower(DecalKind::Marking, 20.0)], &[], &[]), 0, "covering a third");
        assert_eq!(count(&[], &[lower(DecalKind::Grime, 14.0)], &[]), 1, "grime counts");
        assert_eq!(count(&[], &[], &[lower(DecalKind::Paint, 14.0)]), 1, "runway paint counts");
        assert_eq!(count(&[lower(DecalKind::Marking, 14.0), lower(DecalKind::Marking, 14.0)], &[], &[]), 1, "a stain, not a pair");
        let above = DecalPolygon { order: 9, ..lower(DecalKind::Marking, 14.0) };
        assert_eq!(count(&[above], &[], &[]), 0, "MSFS draws it above the stain: X-Plane agrees");
        let higher = DecalPolygon { priority: 9, order: 0, ..lower(DecalKind::Marking, 14.0) };
        assert_eq!(count(&[higher], &[], &[]), 0, "a higher priority is drawn above whatever its index");
    }

    #[test]
    fn msfs_painted_yellow_polygon_becomes_solid_draped_decal() {
        let polygon = PaintedPolygon {
            colour: [255, 205, 0, 220],
            vertices: vec![
                LatLon::new(25.0, 55.0),
                LatLon::new(25.0, 55.001),
                LatLon::new(25.001, 55.001),
                LatLon::new(25.001, 55.0),
            ],
        };
        let decals = airport_painted_polygons(&[polygon]);
        assert_eq!(decals.len(), 1);
        let decal = &decals[0];
        assert_eq!(decal.kind, DecalKind::Paint);
        assert_eq!(decal.alpha, 220);
        assert_eq!(decal.opacity, 220);
        assert_eq!(decal.colour, Some(xp_colour(chroma_boost([255, 205, 0], CHROMA_GAIN))));
        assert_eq!(decal.points.len(), 4);
        assert!(!decal.on_runway, "solid PaintedPolygon areas belong above airport pavement, not in the runway-only lane");
        let mut overlapping = decal.clone();
        overlapping.colour = Some([240, 190, 0]);
        overlapping.order += 1;
        let mut tiers = vec![decal.clone(), overlapping];
        tier_decals(&mut tiers);
        assert_eq!(tiers[0].tier, 1);
        assert_eq!(tiers[1].tier, 2, "later overlapping PaintedPolygon areas must retain source draw order");
    }

}
