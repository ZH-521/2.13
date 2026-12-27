//! The simulator-neutral airport model.
//!
//! Everything upstream (BGL records, SDK XML) is converted into these types, and
//! everything downstream (apt.dat rows, previews, reports) is generated from
//! them. Keeping a neutral layer in the middle means a new input format needs
//! one new parser rather than changes throughout the converter, and it is where
//! units are normalised: every distance here is metres, every angle is degrees
//! true, and every position is WGS84.

pub mod from_bgl;
pub mod merge;
pub mod rings;

use crate::geo::LatLon;

/// Which simulator a package came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SimKind {
    Msfs2020,
    Msfs2024,
    Fsx,
    #[default]
    Unknown,
}

impl SimKind {
    pub fn label(self) -> &'static str {
        match self {
            SimKind::Msfs2020 => "MSFS 2020",
            SimKind::Msfs2024 => "MSFS 2024",
            SimKind::Fsx => "FSX/P3D",
            SimKind::Unknown => "unknown",
        }
    }
}

/// Ground surface material, normalised across simulators.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Surface {
    #[default]
    Concrete,
    Cement,
    Asphalt,
    Bituminous,
    Tarmac,
    Macadam,
    OilTreated,
    Brick,
    SteelMats,
    Planks,
    Grass,
    Dirt,
    Clay,
    Sand,
    Shale,
    Coral,
    Gravel,
    Snow,
    Ice,
    Water,
    Transparent,
    Unknown,
}

impl Surface {
    pub fn is_water(&self) -> bool {
        matches!(self, Surface::Water)
    }

    pub fn is_hard(&self) -> bool {
        matches!(
            self,
            Surface::Concrete
                | Surface::Cement
                | Surface::Asphalt
                | Surface::Bituminous
                | Surface::Tarmac
                | Surface::Macadam
        )
    }
}

/// Light intensity, as MSFS grades it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LightLevel {
    #[default]
    None,
    Low,
    Medium,
    High,
}

impl LightLevel {
    pub fn is_on(self) -> bool {
        !matches!(self, LightLevel::None)
    }
}

/// Approach lighting system.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AlsSystem {
    #[default]
    None,
    Odals,
    Malsf,
    Malsr,
    Mals,
    Ssalf,
    Ssalr,
    Ssals,
    Sals,
    Salsf,
    Alsf1,
    Alsf2,
    Rail,
    Calvert,
    Calvert2,
}

/// Visual glideslope indicator type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum VasiKind {
    #[default]
    None,
    Vasi,
    Papi2,
    Papi4,
    TriColor,
    PulsatingVasi,
    TVasi,
    Ball,
    Apap,
}

/// Which side of the runway a light unit sits on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Left,
    Right,
}

/// A visual glideslope indicator.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Vasi {
    pub kind: VasiKind,
    pub side: Side,
    /// Glide path angle in degrees.
    pub angle: f32,
    /// Metres from the runway centre line to the unit, outward on `side`
    /// (the record's `biasX`; unsigned, 0 when the source left it unset).
    pub bias_x: f32,
    /// Metres from the runway centre point toward this end's own threshold
    /// (the record's `biasZ`; unsigned, 0 when the source left it unset).
    pub bias_z: f32,
    /// Metres between light rows (the record's `spacing`; VASI types only).
    pub spacing: f32,
}

/// Approach lighting at one runway end.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ApproachLights {
    pub system: AlsSystem,
    pub reil: bool,
    pub touchdown: bool,
    pub end_lights: bool,
}

/// Which painted markings a runway carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RunwayMarkings {
    pub edges: bool,
    pub threshold: bool,
    pub fixed_distance: bool,
    pub touchdown: bool,
    pub dashes: bool,
    pub ident: bool,
    pub precision: bool,
    /// International rather than US marking style.
    pub alternate: bool,
    pub edge_pavement: bool,
}

/// One end of a runway.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct RunwayEnd {
    /// Full name such as `09L`, `27` or `NE`.
    pub name: String,
    pub closed: bool,
    pub stol: bool,
    /// Displaced threshold, part of the runway length.
    pub displaced_m: f32,
    /// Blast pad, added beyond the runway end.
    pub blast_pad_m: f32,
    pub overrun_m: f32,
    pub vasi: Vec<Vasi>,
    pub approach_lights: Option<ApproachLights>,
    pub takeoff: bool,
    pub landing: bool,
    pub ils_ident: Option<String>,
}

/// A runway, held as a centre point plus heading and length as MSFS stores it.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Runway {
    pub centre: LatLon,
    pub elevation_m: f64,
    pub heading_true: f32,
    pub length_m: f32,
    pub width_m: f32,
    pub surface: Surface,
    /// MSFS ground material, its name once resolved, and the mean brightness
    /// (0..=255) of its texture, which picks the X-Plane pavement shade.
    pub material_guid: Option<crate::bgl::guid::Guid>,
    pub material_name: Option<String>,
    pub brightness: Option<u8>,
    pub ends: [RunwayEnd; 2],
    pub edge_lights: LightLevel,
    pub centre_lights: LightLevel,
    pub centre_lights_red_end: bool,
    pub markings: RunwayMarkings,
}

/// Helipad marking style.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HelipadKind {
    #[default]
    None,
    H,
    Square,
    Circle,
    Medical,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Helipad {
    pub pos: LatLon,
    pub elevation_m: f64,
    pub heading: f32,
    pub length_m: f32,
    pub width_m: f32,
    pub surface: Surface,
    pub kind: HelipadKind,
    pub closed: bool,
    pub transparent: bool,
}

/// Radio service type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ComKind {
    Atis,
    Awos,
    Asos,
    Unicom,
    Ctaf,
    Multicom,
    Clearance,
    ClearancePreTaxi,
    RemoteClearance,
    Ground,
    Tower,
    Approach,
    Departure,
    Center,
    Fss,
    #[default]
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Com {
    pub kind: ComKind,
    /// Frequency in kilohertz.
    pub freq_khz: u32,
    pub name: String,
}

/// What a taxi network node represents.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NodeKind {
    #[default]
    Normal,
    HoldShort,
    IlsHoldShort,
    /// Hold short without the painted bar (grass and gravel taxiways).
    HoldShortNoDraw,
    IlsHoldShortNoDraw,
    /// A parking stand, which is also a node in the MSFS index space.
    Parking,
}

impl NodeKind {
    pub fn is_hold_short(self) -> bool {
        matches!(
            self,
            NodeKind::HoldShort | NodeKind::IlsHoldShort | NodeKind::HoldShortNoDraw | NodeKind::IlsHoldShortNoDraw
        )
    }

    pub fn is_ils(self) -> bool {
        matches!(self, NodeKind::IlsHoldShort | NodeKind::IlsHoldShortNoDraw)
    }

    pub fn draws_bar(self) -> bool {
        matches!(self, NodeKind::HoldShort | NodeKind::IlsHoldShort)
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct TaxiNode {
    /// Index in the airport's own node space, as taxi paths reference it.
    pub index: usize,
    pub pos: LatLon,
    pub kind: NodeKind,
    /// Hold-short bars are directional; true when the orientation is reversed.
    pub reverse: bool,
}

/// What a taxi path segment is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PathKind {
    #[default]
    Unknown,
    Taxi,
    Runway,
    Parking,
    Path,
    Closed,
    Vehicle,
    /// MSFS 2024 service road.
    Road,
    /// MSFS 2024 painted line carried on a path.
    PaintedLine,
}

impl PathKind {
    /// Paths aircraft actually taxi on, which become the ATC network.
    pub fn is_aircraft_route(self) -> bool {
        matches!(
            self,
            PathKind::Taxi | PathKind::Runway | PathKind::Parking | PathKind::Path
        )
    }

    /// Paths ground vehicles use, which become X-Plane service roads.
    pub fn is_ground_vehicle(self) -> bool {
        matches!(self, PathKind::Vehicle | PathKind::Road)
    }
}

/// Edge line style along a taxiway.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EdgeLine {
    #[default]
    None,
    Solid,
    Dashed,
    SolidDashed,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct TaxiPath {
    pub start: usize,
    pub end: usize,
    pub kind: PathKind,
    /// Taxiway name, or the runway name for runway paths.
    pub name: String,
    pub width_m: f32,
    pub surface: Surface,
    pub draw_surface: bool,
    pub centre_line: bool,
    pub centre_line_lit: bool,
    pub left_edge: EdgeLine,
    pub left_edge_lit: bool,
    pub right_edge: EdgeLine,
    pub right_edge_lit: bool,
    /// MSFS ground material the path is painted with, and its name once
    /// resolved from the material libraries.
    pub material_guid: Option<crate::bgl::guid::Guid>,
    pub material_name: Option<String>,
    /// Mean brightness (0..=255) of the material's texture, when known.
    pub brightness: Option<u8>,
}

/// Stand category.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ParkingKind {
    #[default]
    Unknown,
    RampGa,
    RampGaSmall,
    RampGaMedium,
    RampGaLarge,
    RampGaExtra,
    RampCargo,
    RampMilCargo,
    RampMilCombat,
    GateSmall,
    GateMedium,
    GateHeavy,
    GateExtra,
    DockGa,
    Fuel,
    Vehicle,
}

impl ParkingKind {
    pub fn is_gate(self) -> bool {
        matches!(
            self,
            ParkingKind::GateSmall | ParkingKind::GateMedium | ParkingKind::GateHeavy | ParkingKind::GateExtra
        )
    }

    pub fn is_cargo(self) -> bool {
        matches!(self, ParkingKind::RampCargo | ParkingKind::RampMilCargo)
    }

    pub fn is_military(self) -> bool {
        matches!(self, ParkingKind::RampMilCargo | ParkingKind::RampMilCombat)
    }

    /// Stands that hold an aircraft, as opposed to fuel points and vehicle bays.
    pub fn is_aircraft_stand(self) -> bool {
        !matches!(self, ParkingKind::Fuel | ParkingKind::Vehicle | ParkingKind::Unknown)
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Parking {
    pub index: usize,
    pub pos: LatLon,
    pub heading: f32,
    pub radius_m: f32,
    pub kind: ParkingKind,
    /// Display name such as `A12` or `Parking 5`.
    pub name: String,
    pub airlines: Vec<String>,
    /// The jetways serving this stand, as placed in the source scenery.
    pub jetways: Vec<StandJetway>,
}

/// A jetway as MSFS places it.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct StandJetway {
    /// Rotunda position and the placement heading, when the record has them.
    pub base: Option<(LatLon, f32)>,
    /// What was placed: a SimObject by title or a library model.
    pub model: JetwayModel,
    /// The model's parked shape and reach, read from the package.
    pub spec: Option<JetwaySpec>,
    /// The model's own art, when it can be written as a docking object of
    /// its own (see `crate::jetways::read_rig`).
    pub art: Option<JetwayArt>,
    /// A scenery jetway far from every stand, or parked right of the nearest
    /// stand's centre line: written at
    /// its own spot, kept on the nearest stand only to be written, and left
    /// out of that stand's door order (see `crate::jetways`).
    pub off_stand: bool,
}

/// A custom SimObject jetway model written as its own docking object, named
/// by apt.dat `1501` rows under its jetway's `1500` row.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct JetwayArt {
    /// The SimObject model folder.
    pub folder: std::path::PathBuf,
    /// The rotunda's place (x, z) in the model's own axes, metres from the
    /// placement point: +Z forward, +X left. The object's origin is there.
    pub rotunda: [f32; 2],
    /// The objects its `1501` rows name (`objects/<stem>.obj`, one object on
    /// a texture atlas), set by the object pass; empty until then, and for a
    /// model it did not write.
    pub objects: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub enum JetwayModel {
    #[default]
    Unknown,
    SimObject(String),
    Library(crate::bgl::guid::Guid),
}

/// A jetway model's shape, from its IK chain in the rest pose.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct JetwaySpec {
    /// Rotunda to cab pivot, parked, in metres.
    pub rest_m: f32,
    /// Rotunda to cab pivot, fully retracted and fully extended.
    pub reach_m: (f32, f32),
    /// Which way the parked tunnel points: degrees from the model's forward
    /// axis (+Z) towards its left (+X).
    pub angle_deg: f32,
    pub glass: bool,
    /// The second cab design (X-Plane's jetway 2 styles).
    pub second_design: bool,
    /// A fixed bridge whose bend comes in over the sim's travel from its
    /// size code's shortest length (see `jetways::read_rig_noting`): the
    /// `1500` row of one drawn as its own object parks it there, not at
    /// [`rest_m`](Self::rest_m).
    pub fixed_bridge: bool,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Apron {
    pub surface: Surface,
    pub draw: bool,
    pub vertices: Vec<LatLon>,
    /// The MSFS material, when the record names one.
    pub material_guid: Option<crate::bgl::guid::Guid>,
    /// The material's library name, once resolved.
    pub material_name: Option<String>,
    /// The colour MSFS gives the apron, R,G,B,A (all zero when the record has
    /// none: FSX and P3D layouts). Read it through [`Apron::colour`].
    pub tint: [u8; 4],
    /// MSFS apron flag byte; bit 0x80 stretches a decal texture over the shape.
    pub flags: u8,
    /// Decal texture repeat size in metres and effective rotation in radians.
    /// A zero MSFS source rotation is replaced with the outline's major-axis
    /// heading during BGL-to-model conversion when that axis is unambiguous.
    pub uv_scale: f32,
    pub uv_rotation: f32,
    /// Effective compass heading in degrees, resolved once from the original
    /// MSFS apron record and shared by every disconnected component. `Some(0)`
    /// is meaningful: it prevents a secondary island from inventing a heading
    /// from its own shape when the primary outline was square/ambiguous.
    pub uv_heading_degrees: Option<f32>,
    /// Draw order: lower values are painted first.
    pub priority: u32,
    /// 255 minus the record's Opacity (0..255, 255 opaque), so that a derived
    /// `Default` is opaque and never transparent. Read it through
    /// [`Apron::opacity`]. FSX and P3D records carry none and are opaque.
    pub clear: u8,
    /// The record's Falloff in metres: the width over which the MSFS editor
    /// feathers the piece's alpha at its edge. 0 when the record has none, or
    /// a negative or non-finite value.
    pub falloff_m: f32,
    /// Decal texture file name, once the material is resolved.
    pub decal_texture: Option<String>,
    /// Where that texture is on disk, when its material library was read
    /// from a file.
    pub decal_texture_path: Option<std::path::PathBuf>,
    /// Mean brightness (0..=255) of the material's texture, when known.
    pub brightness: Option<u8>,
    /// The outline whose texture origin and heading this apron carries on:
    /// set on pieces of a self-crossing outline that was split (see [`rings`])
    /// to the parent's vertices. Disconnected MSFS apron components use the
    /// primary component here so their compass heading is not inferred from
    /// artificial joins between separate contours.
    pub tiling_frame: Option<Vec<LatLon>>,
    /// Optional union of all vertices in the original MSFS apron record. Used
    /// only for the min/max texture bounds so separate components keep one
    /// repeating-texture phase without changing heading inference. `None`
    /// unless one BGL record contains multiple exterior components.
    pub uv_bounds_frame: Option<Vec<LatLon>>,
}

impl Apron {
    /// The record's Opacity, 0 (clear) to 255 (opaque); 255 for a piece whose
    /// record has none.
    pub fn opacity(&self) -> u8 {
        255 - self.clear
    }

    /// Whether the piece draws pavement: flagged drawn and above opacity 0
    /// (MSFS draws nothing for an apron of opacity 0; authors use it to exclude
    /// grass).
    pub fn is_drawn(&self) -> bool {
        self.draw && self.opacity() > 0
    }

    /// The colour MSFS shows this apron in, when the tint gives one (see
    /// [`tint_colour`]). Reads only the tint, which is set when the record is
    /// parsed.
    pub fn colour(&self) -> Option<[u8; 3]> {
        tint_colour(self.tint)
    }
}

/// The colour a tint stands for, as an sRGB triple.
///
/// MSFS shows a tinted piece at the sRGB encoding of the tint bytes read as
/// linear light; the texture adds only its detail around its own mean. `None`
/// when the tint has no effect: alpha 0, all of R,G,B zero (the SDK's "no
/// colouration"; iniBuilds writes 0,0,1 for black), or all 255 (the identity:
/// the texture as it is).
pub fn tint_colour(tint: [u8; 4]) -> Option<[u8; 3]> {
    let [r, g, b, _] = tint;
    if r == 255 && g == 255 && b == 255 {
        return None;
    }
    paint_colour(tint)
}

/// The colour a flat piece of paint is shown in: [`tint_colour`] without its
/// identity rule. A piece with no texture of its own has nothing to fall back
/// to, so 255,255,255 is white paint and is written white. `None` for alpha 0
/// and for all of R,G,B zero (the SDK's "no colouration").
pub fn paint_colour(tint: [u8; 4]) -> Option<[u8; 3]> {
    let [r, g, b, a] = tint;
    if a == 0 || (r == 0 && g == 0 && b == 0) {
        return None;
    }
    let encode = |v: u8| -> u8 {
        let l = v as f64 / 255.0;
        let s = if l <= 0.003_130_8 { 12.92 * l } else { 1.055 * l.powf(1.0 / 2.4) - 0.055 };
        (255.0 * s).round().clamp(0.0, 255.0) as u8
    };
    Some([encode(r), encode(g), encode(b)])
}

/// The colour to write into X-Plane so that it shows `c`.
///
/// X-Plane does not display a written colour as it is written. On a ground
/// drape (a draped polygon's texture or a flat-colour texture, measured on 40
/// points written 71 to 231, rms 2.8, the same curve in R, G and B) the screen
/// value is 1.39 times the written one up to a written 115 (screen 160), then
/// bends into a shoulder that flattens towards 256. MSFS shows the colour
/// [`tint_colour`] gives, so this is the inverse of that curve: a wanted value
/// `t` is written as `t / 1.39` up to 160, as `115 - 69.2 ln((256 - t) / 96.15)`
/// from 160 to 250, and as 255 from 250 up. The shoulder itself passes 255
/// from 244 (243 gives 253, 244 gives 259) and the clamp holds it there, so
/// every wanted value from 244 up is written 255 and the 250 branch is only
/// the explicit cap. Each channel is rounded half away from zero. The apt.dat pavement rows follow another, brighter curve
/// (`convert::tables::row_albedo`); this one is for colours written into
/// textures and decal solids only.
pub fn xp_colour(c: [u8; 3]) -> [u8; 3] {
    let channel = |t: u8| -> u8 {
        let t = t as f64;
        let written = if t <= 160.0 {
            t / 1.39
        } else if t < 250.0 {
            115.0 - 69.2 * ((256.0 - t) / 96.15).ln()
        } else {
            255.0
        };
        written.round().clamp(0.0, 255.0) as u8
    };
    [channel(c[0]), channel(c[1]), channel(c[2])]
}

/// The luma of an sRGB colour, 0.299 R + 0.587 G + 0.114 B rounded, the
/// weights `materials::brightness` uses for a texture's mean.
pub fn luma(c: [u8; 3]) -> u8 {
    (0.299 * c[0] as f64 + 0.587 * c[1] as f64 + 0.114 * c[2] as f64).round() as u8
}

/// The gain [`chroma_boost`] applies to a saturated marking tint.
///
/// MSFS shows a strongly coloured marking with more chroma than the plain
/// reading of its tint gives. The fit rests on ONE clean MSFS/X-Plane pair,
/// the yellow frame: the reading is (223, 211, 130), luma 205, and MSFS shows
/// (233, 216, 109) on the decal itself (`msfs3_decal_boxes.txt`, medians of
/// two 72- and 36-pixel boxes, p10 to p90 spread 2). Against the reading's own
/// luma the chroma of the blue goes from -75 to -96, k = 1.28; the red and
/// green channels (chroma +18 and +6, too small to size a ratio from) give
/// 1.57 and 1.89 against that luma and 1.37 and 1.26 against MSFS's own luma
/// 209, so the blue, the channel with the room, sets the gain. The teal pair
/// (reading (88, 117, 119), MSFS (96, 124, 131) on a ground box) gives about
/// 1.0 (chroma -21/+8/+10 against -20/+8/+15), and the red pair has no clean
/// MSFS sample (the box MSFS shows, (198, 145, 146), mixes the mark's edge),
/// so neither moves the fit; the teal lies under [`CHROMA_MIN`] anyway.
pub const CHROMA_GAIN: f64 = 1.28;

/// The largest gain [`chroma_boost`] accepts; a larger request is cut to it.
pub const CHROMA_GAIN_MAX: f64 = 1.3;

/// A colour is boosted only when its largest channel is at least this far
/// from its luma: the yellow (75) and the red (67) are, greys, near-greys and
/// the teal (21) are not.
pub const CHROMA_MIN: u8 = 30;

/// A saturated tint with its chroma (each channel's distance from the
/// [`luma`]) scaled by `k` (at most [`CHROMA_GAIN_MAX`]), clamped to 0..=255.
/// The luma stays. A colour whose largest channel distance from its luma is
/// under [`CHROMA_MIN`] is returned as it is, so greys and soft colours never
/// move, and `k = 1` is the identity. Apply it before [`xp_colour`], to the
/// colour of a marking only (the ground drapes are not boosted).
pub fn chroma_boost(c: [u8; 3], k: f64) -> [u8; 3] {
    let y = luma(c);
    if c.iter().map(|&v| v.abs_diff(y)).max().unwrap_or(0) < CHROMA_MIN {
        return c;
    }
    let k = k.min(CHROMA_GAIN_MAX);
    let channel = |v: u8| -> u8 { (y as f64 + k * (v as f64 - y as f64)).round().clamp(0.0, 255.0) as u8 };
    [channel(c[0]), channel(c[1]), channel(c[2])]
}

/// Painted ground marking style, as named in the MSFS scenery editor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PaintedLineKind {
    #[default]
    Default,
    HoldShortForward,
    HoldShortBackward,
    HoldShortTaxiway,
    IlsHoldShort,
    EdgeDashed,
    EdgeSolid,
    EdgeServiceDashed,
    EdgeServiceSolid,
    ServiceDashed,
    WideYellow,
    WideWhite,
    WideRed,
    SlimRed,
    NonMovement,
    NonMovementBack,
    EnhancedCentre,
    EdgeSolidOrtho,
    Other(u16),
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct PaintedLine {
    pub kind: PaintedLineKind,
    /// MSFS PaintedLine `trueAngle`: 0 none, 1 begin, 2 end, 3 both ends,
    /// 4 all points. Values outside this range are treated as all-points.
    /// This is preserved from the BGL because it controls when MSFS keeps a
    /// path corner exact instead of smoothing it into a spline.
    pub true_angle: u8,
    /// The lighted variant of the style (centreline, hold-short or edge lights).
    pub lit: bool,
    pub vertices: Vec<LatLon>,
    pub material_guid: Option<crate::bgl::guid::Guid>,
    pub material_name: Option<String>,
    /// Where the material's line texture is on disk, when it was found.
    pub texture_path: Option<std::path::PathBuf>,
    /// What that texture draws across the line, read from its colours (never
    /// from the material's name), when X-Plane has a line of its own for it.
    pub strip: Option<crate::texture::linestrip::LineStrip>,
}

/// A solid coloured polygon from the MSFS airport PaintedElements collection.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct PaintedPolygon {
    pub colour: [u8; 4],
    pub vertices: Vec<LatLon>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Sign {
    pub pos: LatLon,
    pub heading: f32,
    /// MSFS size 1 (smallest) to 5 (largest).
    pub size: u8,
    /// The raw MSFS label, translated to X-Plane syntax during conversion.
    pub label: String,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Tower {
    pub pos: LatLon,
    pub elevation_m: f64,
    pub has_object: bool,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Windsock {
    pub pos: LatLon,
    pub lit: bool,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Beacon {
    pub pos: LatLon,
}

/// A projected mesh: a flat ground model MSFS projects onto the terrain,
/// drawn in X-Plane as a draped object (see `objects`). `layer` orders the
/// airport's meshes, higher on top.
#[derive(Debug, Clone, PartialEq)]
pub struct ProjectedMesh {
    pub placement: crate::bgl::records::scenery::RawPlacement,
    pub layer: u8,
}

/// A runway, water or helipad start position.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct StartPos {
    pub pos: LatLon,
    pub elevation_m: f64,
    pub heading: f32,
    pub runway: String,
    pub is_helipad: bool,
}

/// Where an airport came from, for reports and diagnostics.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SourceInfo {
    pub file: String,
    pub package: String,
    pub sim: SimKind,
    pub layout: String,
}

/// One light of an MSFS light preset, as the BGL defines it.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct PresetLight {
    /// 1 omnidirectional, 2 unidirectional; anything else is not understood.
    pub kind: u8,
    /// Colour as `[r, g, b]`.
    pub rgb: [u8; 3],
    /// Height above the ground in metres (taxiway, edge and bridge presets sit
    /// at 7.8 m or less; obstruction lights on buildings at 67 m and more).
    pub height: f32,
    /// The direction vector's component across the string; its sign says which
    /// side, its magnitude means nothing (-90 or +90 and -1 or +1 both occur);
    /// 0 when none.
    pub across: f32,
    /// The direction vector's component along the string, in the same way.
    pub along: f32,
    /// Blink period, 0 for a steady light.
    pub period: f32,
}

/// A string of taxiway lights and the MSFS preset that styles it.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct LightString {
    /// Preset name ("ini-blue-edge", "Stop Bar Lights"); empty when unknown.
    pub name: String,
    pub points: Vec<LatLon>,
    /// The preset's definition, one entry per light, when the package carries it.
    pub preset: Option<Vec<PresetLight>>,
    /// The MSFS spacing between two lights along the string, in metres; 0
    /// when the package does not say.
    pub spacing: f32,
}

/// The tallest a preset light can be and still lie flush in the pavement
/// (metres). MSFS's stop bar sits 0.01 m up; X-Plane's elevated units stand
/// well above that.
pub const FLUSH_HEIGHT_MAX: f32 = 0.05;

impl PresetLight {
    /// Whether the light lies flush in the pavement.
    pub fn is_flush(&self) -> bool {
        self.height <= FLUSH_HEIGHT_MAX
    }
}

/// Whether every light of a preset definition lies flush (and there is at
/// least one). The one test lines and the object writer share.
pub fn preset_is_flush(def: &[PresetLight]) -> bool {
    !def.is_empty() && def.iter().all(PresetLight::is_flush)
}

/// A complete airport, independent of which simulator described it.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Airport {
    pub icao: String,
    pub name: String,
    pub city: Option<String>,
    pub state: Option<String>,
    pub country: Option<String>,
    pub region: Option<String>,
    pub datum: LatLon,
    pub elevation_m: f64,
    /// Magnetic variation, negative east and positive west.
    pub magvar: f32,
    pub closed: bool,
    pub flatten: bool,
    pub tower: Option<Tower>,
    pub runways: Vec<Runway>,
    pub helipads: Vec<Helipad>,
    pub starts: Vec<StartPos>,
    pub coms: Vec<Com>,
    pub taxi_nodes: Vec<TaxiNode>,
    pub taxi_paths: Vec<TaxiPath>,
    pub parkings: Vec<Parking>,
    pub aprons: Vec<Apron>,
    pub apron_edge_lights: Vec<LightString>,
    pub painted_lines: Vec<PaintedLine>,
    pub painted_polygons: Vec<PaintedPolygon>,
    pub signs: Vec<Sign>,
    pub windsocks: Vec<Windsock>,
    pub beacons: Vec<Beacon>,
    pub projected_meshes: Vec<ProjectedMesh>,
    /// True when the source declared a delete record, meaning it replaces a
    /// stock airport rather than adding to one.
    pub replaces_stock: bool,
    pub source: SourceInfo,
    pub warnings: Vec<String>,
}

impl Airport {
    /// A node by its index in the airport's own index space.
    pub fn node(&self, index: usize) -> Option<&TaxiNode> {
        self.taxi_nodes.iter().find(|n| n.index == index)
    }

    /// True when the airport has nothing worth writing out.
    pub fn is_empty(&self) -> bool {
        self.runways.is_empty()
            && self.helipads.is_empty()
            && self.taxi_paths.is_empty()
            && self.parkings.is_empty()
            && self.painted_lines.is_empty()
            && self.painted_polygons.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_piece_is_drawn_when_it_is_flagged_drawn_and_not_clear() {
        let drawn = |draw: bool, opacity: u8| Apron { draw, clear: 255 - opacity, ..Default::default() };
        assert!(drawn(true, 255).is_drawn());
        assert!(drawn(true, 1).is_drawn(), "opacity 1 is still drawn");
        assert!(!drawn(true, 0).is_drawn(), "opacity 0 draws nothing");
        assert!(!drawn(false, 255).is_drawn(), "an undrawn piece is not drawn");
        assert!(!drawn(false, 0).is_drawn());
    }

    #[test]
    fn surface_classification() {
        assert!(Surface::Asphalt.is_hard());
        assert!(Surface::Concrete.is_hard());
        assert!(!Surface::Grass.is_hard());
        assert!(Surface::Water.is_water());
        assert!(!Surface::Ice.is_water());
    }

    #[test]
    fn node_kind_helpers() {
        assert!(NodeKind::IlsHoldShort.is_hold_short());
        assert!(NodeKind::IlsHoldShort.is_ils());
        assert!(NodeKind::IlsHoldShortNoDraw.is_ils());
        assert!(!NodeKind::IlsHoldShortNoDraw.draws_bar());
        assert!(NodeKind::HoldShort.draws_bar());
        assert!(!NodeKind::Normal.is_hold_short());
    }

    #[test]
    fn path_kind_routing() {
        assert!(PathKind::Taxi.is_aircraft_route());
        assert!(PathKind::Runway.is_aircraft_route());
        assert!(!PathKind::Vehicle.is_aircraft_route());
        assert!(PathKind::Vehicle.is_ground_vehicle());
        assert!(PathKind::Road.is_ground_vehicle());
        assert!(!PathKind::Closed.is_ground_vehicle());
    }

    #[test]
    fn parking_classification() {
        assert!(ParkingKind::GateHeavy.is_gate());
        assert!(!ParkingKind::RampGa.is_gate());
        assert!(ParkingKind::RampMilCargo.is_cargo());
        assert!(ParkingKind::RampMilCargo.is_military());
        assert!(ParkingKind::RampGa.is_aircraft_stand());
        assert!(!ParkingKind::Fuel.is_aircraft_stand());
        assert!(!ParkingKind::Vehicle.is_aircraft_stand());
    }

    #[test]
    fn tint_colour_is_the_srgb_encoding_of_the_bytes_read_as_linear_light() {
        assert_eq!(tint_colour([188, 166, 57, 255]), Some([223, 211, 130]));
        assert_eq!(tint_colour([97, 16, 16, 255]), Some([166, 71, 71]));
        assert_eq!(tint_colour([63, 60, 60, 255]), Some([136, 133, 133]));
        assert_eq!(tint_colour([25, 45, 47, 255]), Some([88, 117, 119]));
        assert_eq!(tint_colour([203, 203, 203, 255]), Some([231, 231, 231]));
        // iniBuilds' "black" is stored 00 00 01, which reads (1,0,0); it stays a colour.
        assert_eq!(tint_colour([1, 0, 0, 255]), Some([13, 0, 0]));
    }

    #[test]
    fn tint_colour_is_none_for_no_colouration_and_for_the_identity() {
        assert_eq!(tint_colour([0, 0, 0, 255]), None, "all zero: the SDK's no colouration");
        assert_eq!(tint_colour([9, 9, 9, 0]), None, "alpha 0");
        assert_eq!(tint_colour([255, 255, 255, 255]), None, "identity: the texture as it is");
    }

    #[test]
    fn xp_colour_is_the_inverse_of_x_planes_brightening_curve() {
        // The measured table: written value for a wanted on-screen value.
        for (wanted, written) in [(40, 29), (80, 58), (120, 86), (142, 102), (180, 131), (220, 183), (240, 239), (250, 255), (255, 255)] {
            assert_eq!(xp_colour([wanted, wanted, wanted]), [written; 3], "wanted {wanted}");
        }
        // The worked colours: yellow paint, red fill, the teal ground, white.
        assert_eq!(xp_colour([223, 211, 130]), [189, 168, 94]);
        assert_eq!(xp_colour([166, 71, 71]), [120, 51, 51]);
        assert_eq!(xp_colour([88, 117, 119]), [63, 84, 86]);
        assert_eq!(xp_colour([231, 231, 231]), [208, 208, 208]);
        assert_eq!(xp_colour([0, 0, 0]), [0, 0, 0]);
    }

    #[test]
    fn xp_colour_joins_its_two_branches_at_160() {
        // Below the knee a straight division, above it the shoulder's inverse:
        // both give 115 there, so the curve has no step.
        assert_eq!(xp_colour([160; 3]), [115; 3]);
        let shoulder = 115.0 - 69.2 * ((256.0 - 160.0_f64) / 96.15).ln();
        assert_eq!(shoulder.round() as u8, 115);
        assert!((shoulder - 160.0 / 1.39).abs() < 0.2, "{shoulder}");
        assert_eq!(xp_colour([159; 3]), [114; 3]);
        assert_eq!(xp_colour([161; 3]), [116; 3]);
    }

    #[test]
    fn xp_colour_never_goes_down_as_the_wanted_value_goes_up() {
        let mut last = 0;
        for t in 0..=255u8 {
            let [r, g, b] = xp_colour([t, t, t]);
            assert!(r == g && g == b, "channels share one curve at {t}");
            assert!(r >= last, "{t}: {r} after {last}");
            last = r;
        }
        assert_eq!(last, 255);
    }

    #[test]
    fn the_apron_colour_reads_only_its_tint() {
        let mut a = Apron { tint: [97, 16, 16, 255], ..Default::default() };
        assert_eq!(a.colour(), Some([166, 71, 71]));
        a.tint = [0; 4];
        assert_eq!(a.colour(), None);
    }

    #[test]
    fn an_apron_is_opaque_unless_its_record_says_otherwise() {
        assert_eq!(Apron::default().opacity(), 255, "a default piece is opaque, never clear");
        assert_eq!(Apron::default().falloff_m, 0.0);
        assert_eq!(Apron { clear: 255 - 138, ..Default::default() }.opacity(), 138);
        assert_eq!(Apron { clear: 255, ..Default::default() }.opacity(), 0);
    }

    #[test]
    fn chroma_boost_leaves_greys_and_soft_colours_alone() {
        for c in [[0, 0, 0], [94, 94, 94], [255, 255, 255], [127, 124, 121], [136, 133, 133]] {
            assert_eq!(chroma_boost(c, CHROMA_GAIN), c, "{c:?}");
        }
        // The teal ground (88, 117, 119) lies 21 from its luma 109: under the threshold.
        assert_eq!(chroma_boost([88, 117, 119], CHROMA_GAIN), [88, 117, 119]);
        // A near-grey whose largest distance from its luma is 28 (luma 112) stays as it is.
        let c: [u8; 3] = [140, 100, 100];
        assert_eq!(c[0].abs_diff(luma(c)), 28);
        assert_eq!(chroma_boost(c, CHROMA_GAIN), c);
        // At the threshold itself (distance 30) the boost applies.
        let c: [u8; 3] = [143, 100, 100];
        assert_eq!(c[0].abs_diff(luma(c)), CHROMA_MIN);
        assert_ne!(chroma_boost(c, CHROMA_GAIN), c);
    }

    #[test]
    fn chroma_boost_with_one_is_the_identity() {
        for c in [[223, 211, 130], [166, 71, 71], [88, 117, 119], [10, 200, 30], [0, 0, 0]] {
            assert_eq!(chroma_boost(c, 1.0), c, "{c:?}");
        }
    }

    #[test]
    fn chroma_boost_keeps_the_luma_and_scales_the_chroma_of_a_saturated_tint() {
        // Yellow (223, 211, 130): luma 205, chroma (+18, +6, -75); times 1.28 is
        // (+23.04, +7.68, -96): (228, 213, 109).
        let b = chroma_boost([223, 211, 130], CHROMA_GAIN);
        assert_eq!(b, [228, 213, 109]);
        assert!(luma(b).abs_diff(205) <= 1, "luma kept: {}", luma(b));
        // Red (166, 71, 71): distance 67, boosted too: luma 99, (+67, -28, -28) -> (185, 63, 63).
        assert_eq!(chroma_boost([166, 71, 71], CHROMA_GAIN), [185, 63, 63]);
    }

    #[test]
    fn chroma_boost_moves_the_written_yellow_to_the_msfs_reading() {
        // MSFS shows this tint as (233, 216, 109); X-Plane shows the plain
        // reading (223, 211, 130) at about (222, 209, 125). The boosted colour,
        // written through xp_colour, is (200, 171, 78): its blue is 1.28 times
        // as far from the luma as the plain reading's.
        let w = xp_colour(chroma_boost([223, 211, 130], CHROMA_GAIN));
        for (got, want) in w.iter().zip([200u8, 171, 78]) {
            assert!(got.abs_diff(want) <= 2, "{w:?}");
        }
        // The plan's first estimate, k = 1.27, wrote (199, 173, 82) by hand; the
        // fitted 1.28 lands within 4 of that.
        for (got, want) in w.iter().zip([199u8, 173, 82]) {
            assert!(got.abs_diff(want) <= 4, "{w:?}");
        }
    }

    #[test]
    fn chroma_boost_clamps_and_caps_the_gain() {
        // A strong red pushed past both ends of the range.
        assert_eq!(chroma_boost([255, 0, 0], CHROMA_GAIN_MAX), [255, 0, 0]);
        let b = chroma_boost([250, 10, 10], CHROMA_GAIN_MAX);
        assert_eq!((b[0], b[1], b[2]), (255, 0, 0));
        // The gain never goes past the cap, whatever is asked for.
        assert_eq!(chroma_boost([223, 211, 130], 5.0), chroma_boost([223, 211, 130], CHROMA_GAIN_MAX));
        const { assert!(CHROMA_GAIN <= CHROMA_GAIN_MAX && CHROMA_GAIN_MAX <= 1.3) };
        const { assert!(CHROMA_MIN == 30) };
    }

    #[test]
    fn luma_weights_the_channels_like_the_material_brightness() {
        assert_eq!(luma([94, 94, 95]), 94);
        assert_eq!(luma([0, 0, 0]), 0);
        assert_eq!(luma([255, 255, 255]), 255);
        // 0.299 * 255 = 76.2, 0.587 * 255 = 149.7, 0.114 * 255 = 29.1
        assert_eq!(luma([255, 0, 0]), 76);
        assert_eq!(luma([0, 255, 0]), 150);
        assert_eq!(luma([0, 0, 255]), 29);
    }

    #[test]
    fn empty_airport_is_reported_empty() {
        let mut ap = Airport::default();
        assert!(ap.is_empty());
        ap.runways.push(Runway::default());
        assert!(!ap.is_empty());
    }

    #[test]
    fn node_lookup_uses_the_index_field_not_position() {
        let ap = Airport {
            taxi_nodes: vec![
                TaxiNode {
                    index: 7,
                    ..Default::default()
                },
                TaxiNode {
                    index: 3,
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        assert_eq!(ap.node(3).map(|n| n.index), Some(3));
        assert!(ap.node(0).is_none());
    }
}
