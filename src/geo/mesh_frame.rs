//! The frames of a projected mesh: how MSFS lays a flat ground model's
//! metres on the globe, and how X-Plane turns an object's metres into
//! latitude and longitude. A mesh larger than one tile is cut into tiles
//! (see `crate::meshtiles`), and each tile is placed so that its vertices
//! land where MSFS draws them.
//!
//! # MSFS's frame (measured)
//!
//! A projected mesh's metres are laid out LINEARLY in latitude and longitude
//! about the mesh's origin, not on a tangent plane, with a different constant
//! per axis:
//!
//! - north: [`MSFS_M_PER_DEG_LAT`] = 111,137 m per degree of latitude
//!   (+- 5 m; a mean meridian degree: the legacy 10,001,750 m quadrant gives
//!   111,130.6, the WGS84 rectifying radius 111,132.95, both within the
//!   error);
//! - east: [`MSFS_M_PER_DEG_LON_EQUATOR`] x cos(lat0) m per degree of
//!   longitude, with lat0 the MESH ORIGIN's latitude for every point of the
//!   mesh (the equatorial radius 6,378,137 m x pi / 180; measured
//!   56,252.4 +- 1.3 at lat0 = 59.6464).
//!
//! Measured at Stockholm Arlanda on 2026-10-20 from 99 straight light
//! strings (fit rms 0.07 m): K_N = 6,367,700 +- 300 m, K_E = a, no rotation
//! (0 +- 1.4e-5 rad), a constant offset of 5-7 cm. ONE airport at one
//! latitude. Unknown: whether MSFS rotates by the heading before or after
//! its per-axis mapping (every measured mesh has heading 180, which commutes
//! with a per-axis scale; this module rotates first, the natural order), and
//! whether the north constant varies with latitude. The converter's own
//! plane (`geo::plane`, the WGS84 series: 111,406 / 56,394 m per degree
//! here) is 0.24 % / 0.25 % off this frame and must not be used for tiles.
//!
//! # X-Plane's frame (one switch)
//!
//! An object's vertices are metres in X-Plane's local Cartesian frame (+X
//! east, +Z south): a tangent plane at the object's origin. Which earth the
//! sim uses to turn those metres into degrees is [`XPLANE_EARTH`]. The
//! default is the WGS84 ellipsoid: Laminar's WorldEditor source (xptools
//! `src/XESCore/XESConstants.h:45-50`, `src/WEDMap/WED_MapZoomerNew.cpp:92-113`,
//! `src/Utils/GISUtils.cpp:280-321`, "first used in X-Plane 12"), and the 12.00
//! alpha note "XPD-12488 Fixed broken WGS84 scenery shift"; X-Plane 11 was a
//! perfect sphere. The sim's executable holds both a 6,378,145 m sphere and a
//! WGS84 ellipsoid constructor, so which one places DSF objects is NOT
//! established. If the default is wrong, tile seams show steps of up to
//! 0.25 % of 400 m (1.0 m east at ESSA, 0.3 m north, 2 m north at 25 N).
//!
//! To settle it, either (a) in an installed ESSA conversion (one object,
//! heading 180) look at a north-south taxi line 1.5-2 km east or west of the
//! mesh origin (59.64640684, 17.94458181): its lights are 4-5 m beside the
//! paint under WGS84 and within 0.5 m under the sphere; or (b) run the probe
//! `examples/xpframe.rs`, which reads the running sim's own frame. Then
//! change the one constant and convert again.

use std::f64::consts::PI;

/// North: metres per degree of latitude in MSFS's mesh frame.
pub const MSFS_M_PER_DEG_LAT: f64 = 111_137.0;

/// East: metres per degree of longitude at the equator in MSFS's mesh frame
/// (multiply by the cosine of the mesh origin's latitude).
pub const MSFS_M_PER_DEG_LON_EQUATOR: f64 = 111_319.49;

/// The earth X-Plane turns an object's metres into degrees with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum XPlaneEarth {
    /// The WGS84 ellipsoid: a = 6,378,137 m, e^2 = 0.00669437999014.
    Wgs84,
    /// A sphere of radius 6,378,145 m.
    Sphere6378145,
}

/// The earth the tile placement assumes (see the module doc for the
/// evidence and the way to settle it).
pub const XPLANE_EARTH: XPlaneEarth = XPlaneEarth::Wgs84;

const WGS84_A: f64 = 6_378_137.0;
const WGS84_E2: f64 = 0.006_694_379_990_14;
const SPHERE_R: f64 = 6_378_145.0;

/// Metres per degree of latitude in X-Plane's frame at latitude `phi` degrees.
pub fn m_xp_lat(earth: XPlaneEarth, phi: f64) -> f64 {
    match earth {
        XPlaneEarth::Wgs84 => {
            let s = phi.to_radians().sin();
            let w = 1.0 - WGS84_E2 * s * s;
            WGS84_A * (1.0 - WGS84_E2) / (w * w.sqrt()) * PI / 180.0
        }
        XPlaneEarth::Sphere6378145 => SPHERE_R * PI / 180.0,
    }
}

/// Metres per degree of longitude in X-Plane's frame at latitude `phi` degrees.
pub fn m_xp_lon(earth: XPlaneEarth, phi: f64) -> f64 {
    let (s, c) = phi.to_radians().sin_cos();
    match earth {
        XPlaneEarth::Wgs84 => WGS84_A / (1.0 - WGS84_E2 * s * s).sqrt() * c * PI / 180.0,
        XPlaneEarth::Sphere6378145 => SPHERE_R * c * PI / 180.0,
    }
}

/// The factors `(north, east)` that turn a vertex's metres in MSFS's frame
/// (about a mesh origin at latitude `lat0`) into X-Plane object metres at a
/// tile centred at latitude `phi_c`.
pub fn scales(earth: XPlaneEarth, phi_c: f64, lat0: f64) -> (f64, f64) {
    let north = m_xp_lat(earth, phi_c) / MSFS_M_PER_DEG_LAT;
    let east = m_xp_lon(earth, phi_c) / (MSFS_M_PER_DEG_LON_EQUATOR * lat0.to_radians().cos());
    (north, east)
}

/// The isotropic part of the correction for a small mesh at latitude `lat0`:
/// the mean of the two factors at that latitude.
pub fn s_iso(earth: XPlaneEarth, lat0: f64) -> f64 {
    let (n, e) = scales(earth, lat0, lat0);
    (n + e) / 2.0
}

/// The east and north metres, in the mesh's own frame before the heading,
/// of a model vertex's `x` and `z` at `scale`. The writer maps a vertex to
/// the object frame as `x = -x, z = -z` (`model3d::obj8`), and the object's
/// +X is east and +Z south.
pub fn east_north(x: f32, z: f32, scale: f32) -> (f64, f64) {
    (-f64::from(x) * f64::from(scale), f64::from(z) * f64::from(scale))
}

/// Rotate `(east, north)` metres by `heading` degrees clockwise from north
/// (a heading of 90 sends +north to east): the offsets from the mesh origin
/// in the east and north directions.
pub fn rotate(e: f64, n: f64, heading: f64) -> (f64, f64) {
    let (s, c) = heading.to_radians().sin_cos();
    (e * c + n * s, -e * s + n * c)
}

/// A mesh origin and MSFS's linear mapping about it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MeshFrame {
    pub lat0: f64,
    pub lon0: f64,
    /// Metres per degree of longitude: the equatorial constant times the
    /// cosine of `lat0`.
    m_per_deg_lon: f64,
}

impl MeshFrame {
    pub fn new(lat0: f64, lon0: f64) -> Self {
        MeshFrame {
            lat0,
            lon0,
            m_per_deg_lon: MSFS_M_PER_DEG_LON_EQUATOR * lat0.to_radians().cos(),
        }
    }

    /// Latitude and longitude of the point `e` metres east and `n` metres
    /// north of the origin.
    pub fn latlon_of(&self, e: f64, n: f64) -> (f64, f64) {
        (self.lat0 + n / MSFS_M_PER_DEG_LAT, self.lon0 + e / self.m_per_deg_lon)
    }

    /// The inverse of [`MeshFrame::latlon_of`]: `(east, north)` metres.
    pub fn en_of(&self, lat: f64, lon: f64) -> (f64, f64) {
        (
            (lon - self.lon0) * self.m_per_deg_lon,
            (lat - self.lat0) * MSFS_M_PER_DEG_LAT,
        )
    }

    /// The east positions in `[lo, hi]` of every integer degree of longitude.
    pub fn lon_cuts(&self, lo: f64, hi: f64) -> Vec<f64> {
        let (l0, l1) = (self.lon0 + lo / self.m_per_deg_lon, self.lon0 + hi / self.m_per_deg_lon);
        degrees_between(l0, l1)
            .map(|k| (k - self.lon0) * self.m_per_deg_lon)
            .filter(|e| (lo..=hi).contains(e))
            .collect()
    }

    /// The north positions in `[lo, hi]` of every integer degree of latitude.
    pub fn lat_cuts(&self, lo: f64, hi: f64) -> Vec<f64> {
        let (l0, l1) = (self.lat0 + lo / MSFS_M_PER_DEG_LAT, self.lat0 + hi / MSFS_M_PER_DEG_LAT);
        degrees_between(l0, l1)
            .map(|k| (k - self.lat0) * MSFS_M_PER_DEG_LAT)
            .filter(|n| (lo..=hi).contains(n))
            .collect()
    }
}

/// The integer degrees in `[a, b]`, ascending, as floats.
fn degrees_between(a: f64, b: f64) -> impl Iterator<Item = f64> {
    let first = a.ceil() as i64;
    let last = b.floor() as i64;
    (first..=last).map(|k| k as f64)
}

#[cfg(test)]
mod tests {
    use super::*;

    const LAT0: f64 = 59.646_406_84;
    const LON0: f64 = 17.944_581_81;

    #[test]
    fn latlon_of_is_linear_in_degrees_about_the_origin() {
        let f = MeshFrame::new(LAT0, LON0);
        let (lat, lon) = f.latlon_of(-593.0, 779.0);
        let m_lon = MSFS_M_PER_DEG_LON_EQUATOR * LAT0.to_radians().cos();
        assert!(((lat - (LAT0 + 779.0 / 111_137.0)) * 111_137.0).abs() < 1e-3);
        assert!(((lon - (LON0 - 593.0 / m_lon)) * m_lon).abs() < 1e-3);
        let (e, n) = f.en_of(lat, lon);
        assert!((e + 593.0).abs() < 1e-6 && (n - 779.0).abs() < 1e-6, "{e} {n}");
    }

    #[test]
    fn the_isotropic_and_per_axis_factors_follow_the_two_earths() {
        let (n, e) = scales(XPlaneEarth::Wgs84, 59.65, LAT0);
        assert!((n - 1.002_423).abs() < 1e-6, "{n}");
        assert!((e - 1.002_394).abs() < 2e-6, "{e}");
        let (n, e) = scales(XPlaneEarth::Sphere6378145, 59.65, LAT0);
        assert!((n - 1.001_643).abs() < 1e-6, "{n}");
        // (The spec's 1.000023 does not follow from its own formula: the sphere's
        // east factor at 59.65 N against the origin's cosine is cos(59.65)/cos(59.6464).)
        assert!((e - 0.999_894).abs() < 1e-6, "{e}");
        let (_, e) = scales(XPlaneEarth::Sphere6378145, LAT0, LAT0);
        assert!((e - 1.000_001).abs() < 1e-6, "{e}");
        // The isotropic factor is the mean at the airport's own latitude.
        let iso = s_iso(XPlaneEarth::Wgs84, LAT0);
        let (n, e) = scales(XPlaneEarth::Wgs84, LAT0, LAT0);
        assert!((iso - (n + e) / 2.0).abs() < 1e-12);
        assert!((n - e).abs() < 8e-5, "under WGS84 the two agree at ESSA: {n} {e}");
    }

    #[test]
    fn the_heading_turns_the_mesh_clockwise_from_north() {
        let (e, n) = rotate(0.0, 100.0, 90.0);
        assert!((e - 100.0).abs() < 1e-3 && n.abs() < 1e-3, "{e} {n}");
        let (e, n) = rotate(0.0, 100.0, 180.0);
        assert!(e.abs() < 1e-3 && (n + 100.0).abs() < 1e-3, "{e} {n}");
        let (e, n) = rotate(100.0, 0.0, 0.0);
        assert!((e - 100.0).abs() < 1e-9 && n.abs() < 1e-9);
    }

    #[test]
    fn a_model_vertex_is_east_and_north_by_the_writers_axes() {
        // The writer maps x to object x = -x (east) and z to object z = -z
        // (south): model +z is north.
        let (e, n) = east_north(10.0, 20.0, 1.5);
        assert_eq!((e, n), (-15.0, 30.0));
    }

    #[test]
    fn integer_degree_cuts_land_at_their_metres() {
        let f = MeshFrame::new(LAT0, LON0);
        // 60 N is 0.353593 degrees, about 39.3 km north of the origin.
        let cuts = f.lat_cuts(-2300.0, 2300.0);
        assert_eq!(cuts.len(), 0, "{cuts:?}");
        let cuts = f.lat_cuts(-2300.0, 45_000.0);
        assert_eq!(cuts.len(), 1);
        assert!((cuts[0] - (60.0 - LAT0) * 111_137.0).abs() < 1e-6, "{cuts:?}");
        // 18 E is east of the origin by (18 - lon0) degrees.
        let cuts = f.lon_cuts(-2300.0, 4000.0);
        assert_eq!(cuts.len(), 1);
        assert!((cuts[0] - (18.0 - LON0) * MSFS_M_PER_DEG_LON_EQUATOR * LAT0.to_radians().cos()).abs() < 1e-6);
        // Near 50 N (EDDF): a mesh reaching 300 m south of the line.
        let g = MeshFrame::new(50.0 + 300.0 / 111_137.0, 8.5);
        let cuts = g.lat_cuts(-2000.0, 2000.0);
        assert_eq!(cuts.len(), 1);
        assert!((cuts[0] + 300.0).abs() < 1e-6, "{cuts:?}");
    }
}
