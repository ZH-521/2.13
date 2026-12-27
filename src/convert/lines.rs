//! Painted lines, hold-short bars and light strings.
//!
//! MSFS 2024 airports paint nearly all of their markings as explicit PaintedLine
//! records. With the object/DSF pass enabled, these are drawn from package-local
//! X-Plane `.lin` resources; otherwise their closest apt.dat line style is used.
//! Taxi-path centre/edge flags supplement explicit painted lines only where
//! no corresponding painted marking covers that path segment. This lets mixed
//! airports retain both sources without drawing the same marking twice.

use std::path::PathBuf;

use crate::geo::poly::offset_polyline;
use crate::geo::{LatLon, Plane};
use crate::materials::{classify_line_name, LineColour};
use crate::model::{Airport, EdgeLine, LightString, PaintedLine, PaintedLineKind, PathKind, PresetLight};
use crate::xplane::apt::{AptAirport, LinearFeature, Node};

use super::Report;

/// X-Plane line codes used here.
mod code {
    pub const CENTRE: u8 = 1;
    pub const BOUNDARY: u8 = 2;
    pub const EDGE: u8 = 3;
    pub const RUNWAY_HOLD: u8 = 4;
    pub const OTHER_HOLD: u8 = 5;
    pub const ILS_HOLD: u8 = 6;
    pub const WIDE_DOUBLE_BROKEN: u8 = 9;
    pub const WHITE_SOLID: u8 = 20;
    pub const WHITE_BROKEN: u8 = 22;
    pub const RED: u8 = 30;
    pub const RED_BROKEN: u8 = 31;
    pub const RED_WIDE: u8 = 32;
    pub const CENTRE_BORDERED: u8 = 51;
    pub const BOUNDARY_BORDERED: u8 = 52;
    pub const EDGE_BORDERED: u8 = 53;
    pub const LIGHT_CENTRE: u8 = 101;
    pub const LIGHT_EDGE: u8 = 102;
    pub const LIGHT_HOLD: u8 = 103;
    pub const LIGHT_RUNWAY_HOLD: u8 = 104;
    pub const LIGHT_ILS_HOLD: u8 = 105;
    pub const LIGHT_RED: u8 = 106;
    pub const LIGHT_LEAD_OFF: u8 = 107;
    pub const LIGHT_LEAD_OFF_ALT: u8 = 108;
}

/// X-Plane line code for an MSFS painted line style, or `None` when X-Plane has
/// nothing comparable (red lines, for instance).
pub fn painted_line_code(k: PaintedLineKind) -> Option<u8> {
    Some(match k {
        PaintedLineKind::Default | PaintedLineKind::EnhancedCentre | PaintedLineKind::WideYellow => code::CENTRE,
        PaintedLineKind::HoldShortForward | PaintedLineKind::HoldShortBackward => code::RUNWAY_HOLD,
        PaintedLineKind::HoldShortTaxiway => code::OTHER_HOLD,
        PaintedLineKind::IlsHoldShort => code::ILS_HOLD,
        PaintedLineKind::EdgeSolid | PaintedLineKind::EdgeSolidOrtho => code::EDGE,
        PaintedLineKind::EdgeDashed => code::BOUNDARY,
        PaintedLineKind::NonMovement | PaintedLineKind::NonMovementBack => code::BOUNDARY,
        PaintedLineKind::EdgeServiceSolid | PaintedLineKind::WideWhite => code::WHITE_SOLID,
        PaintedLineKind::EdgeServiceDashed | PaintedLineKind::ServiceDashed => code::WHITE_BROKEN,
        PaintedLineKind::SlimRed => code::RED,
        PaintedLineKind::WideRed => code::RED_WIDE,
        PaintedLineKind::Other(_) => return None,
    })
}

/// A painted line is closed when it has four or more points and ends where it
/// starts (the closing point is then a repeat of the first).
fn is_closed(points: &[LatLon]) -> bool {
    points.len() >= 4 && {
        let (a, b) = (points[0], points[points.len() - 1]);
        (a.lat - b.lat).abs() < 1e-9 && (a.lon - b.lon).abs() < 1e-9
    }
}

/// One MSFS painted-line path written with a package-local X-Plane `.lin`
/// definition. Its source texture and material identity travel with the path
/// so the object writer can retain the authored line artwork. Light nodes are
/// kept separately in apt.dat because `.lin` resources have no light channel.
#[derive(Debug, Clone, PartialEq)]
pub struct DsfLine {
    /// The vertices as the painted line has them, the repeated closing point
    /// of a closed line dropped.
    pub points: Vec<LatLon>,
    pub closed: bool,
    pub texture_path: Option<PathBuf>,
    pub material_name: Option<String>,
    pub material_guid: Option<crate::bgl::guid::Guid>,
    /// A known across-line texture profile, retained for the generated fallback
    /// when the original image itself cannot be exported.
    pub strip: Option<crate::texture::linestrip::LineStrip>,
    pub kind: PaintedLineKind,
}

/// The DSF line geometry for any valid MSFS painted line. The MSFS material
/// texture is retained when it has been resolved; otherwise the object writer
/// creates a style-coloured line texture rather than forcing an X-Plane line
/// code. Consecutive points closer than 1 cm are merged; fewer than 2 distinct
/// points is `None`.
pub fn dsf_line(l: &PaintedLine) -> Option<DsfLine> {
    if l.vertices.len() < 2 {
        return None;
    }
    let closed = is_closed(&l.vertices);
    let n = l.vertices.len() - usize::from(closed);
    let mut points: Vec<LatLon> = Vec::with_capacity(n);
    for &p in &l.vertices[..n] {
        let apart = points.last().is_none_or(|q| {
            let dy = (p.lat - q.lat) * 111_320.0;
            let dx = (p.lon - q.lon) * 111_320.0 * p.lat.to_radians().cos();
            dx.hypot(dy) >= 0.01
        });
        if apart {
            points.push(p);
        }
    }
    (points.len() >= 2).then(|| {
        let closed = closed && points.len() >= 3;
        let plane = Plane::new(points[0]);
        let points = painted_curve_points(l, &points, &plane, closed);
        DsfLine {
            points,
            closed,
            texture_path: l.texture_path.clone().filter(|p| p.is_file()),
            material_name: l.material_name.clone(),
            material_guid: l.material_guid,
            strip: l.strip,
            kind: l.kind,
        }
    })
}

/// The painted lines (indices) that go to the DSF. Every valid MSFS painted
/// line is eligible; its row is retained only when it carries lights.
fn painted_line_candidates(ap: &Airport, painted_rows: &[Option<usize>]) -> Vec<usize> {
    (0..ap.painted_lines.len())
        .filter(|&i| dsf_line(&ap.painted_lines[i]).is_some() && painted_rows[i].is_some())
        .collect()
}

/// The airport's MSFS painted lines that go to the DSF, for the object writer.
/// [`build_with`] leaves exactly these out of apt.dat (the lit ones as line
/// code 0 with their lights) when the DSF route is enabled.
pub fn dsf_lines(ap: &Airport) -> Vec<DsfLine> {
    if ap.painted_lines.iter().all(|l| dsf_line(l).is_none()) {
        return Vec::new();
    }
    let (mut out, mut report) = (AptAirport::default(), Report::default());
    // The same switch the apt.dat pass uses with it: the flush stop bars are left out.
    let (candidates, _) = build_inner(ap, &Plane::new(ap.datum), &mut out, &mut report, true);
    candidates.into_iter().filter_map(|i| dsf_line(&ap.painted_lines[i])).collect()
}

fn feature(name: &str, points: &[LatLon], line: u8, light: u8) -> Option<LinearFeature> {
    if points.len() < 2 {
        return None;
    }
    let closed = is_closed(points);
    let pts = if closed { &points[..points.len() - 1] } else { points };
    Some(LinearFeature {
        name: name.to_string(),
        nodes: pts
            .iter()
            .map(|p| Node {
                lat: p.lat,
                lon: p.lon,
                control: None,
                line,
                light,
            })
            .collect(),
        closed,
    })
}

/// The MSFS PaintedLine editor draws ordinary multi-point lines as splines,
/// but keeps right-angle, acute and explicitly true-angle sections exact. Its
/// BGL `true_angle` field was previously discarded, leaving every X-Plane
/// apt.dat node straight. X-Plane's apt.dat supports one mirrored Bezier handle
/// per node (rows 112/114/116), so use a conservative Catmull-Rom-style handle
/// at gentle turns and leave sharp corners untouched.
///
/// This reconstructs the spline from the stored path vertices; MSFS's exact
/// internal tangent calculation is not present in the BGL record.
fn painted_controls(line: &PaintedLine, points: &[LatLon], closed: bool, plane: &Plane) -> Vec<Option<(f64, f64)>> {
    let mut controls = vec![None; points.len()];
    if points.len() < 3 {
        return controls;
    }
    // MSFS always keeps hold-short bars straight, regardless of `trueAngle`.
    let always_exact = matches!(
        line.kind,
        PaintedLineKind::HoldShortForward
            | PaintedLineKind::HoldShortBackward
            | PaintedLineKind::HoldShortTaxiway
            | PaintedLineKind::IlsHoldShort
            | PaintedLineKind::EdgeSolidOrtho
    );
    if always_exact || line.true_angle >= 4 {
        return controls;
    }

    let xy: Vec<(f64, f64)> = points.iter().map(|&p| plane.to_xy(p)).collect();
    let n = xy.len();
    let first = if closed { 0 } else { 1 };
    let end = if closed { n } else { n - 1 };
    for i in first..end {
        if !closed {
            // BEGIN/END reserve the corresponding join to meet adjacent lines
            // exactly; BOTH_ENDS reserves both. The endpoints themselves have
            // no interior vertex and are straight in either case.
            let at_start_join = i == 1 && matches!(line.true_angle, 1 | 3);
            let at_end_join = i + 2 == n && matches!(line.true_angle, 2 | 3);
            if at_start_join || at_end_join {
                continue;
            }
        }
        let prev = if i == 0 { n - 1 } else { i - 1 };
        let next = if i + 1 == n { 0 } else { i + 1 };
        let p = xy[i];
        let a = (p.0 - xy[prev].0, p.1 - xy[prev].1);
        let b = (xy[next].0 - p.0, xy[next].1 - p.1);
        let la = a.0.hypot(a.1);
        let lb = b.0.hypot(b.1);
        if la < 0.25 || lb < 0.25 {
            continue;
        }
        let ua = (a.0 / la, a.1 / la);
        let ub = (b.0 / lb, b.1 / lb);
        let dot = (ua.0 * ub.0 + ua.1 * ub.1).clamp(-1.0, 1.0);
        let turn = dot.acos().to_degrees();
        // Straight runs need no handle. Near-right-angle corners snap to a
        // right angle in MSFS; severe turns conform to the authored path.
        if !(3.0..65.0).contains(&turn) {
            continue;
        }
        let tangent = (ua.0 + ub.0, ua.1 + ub.1);
        let magnitude = tangent.0.hypot(tangent.1);
        if magnitude < 1e-6 {
            continue;
        }
        let handle = la.min(lb) / 3.0;
        let control_xy = (
            p.0 + tangent.0 / magnitude * handle,
            p.1 + tangent.1 / magnitude * handle,
        );
        let control = plane.to_latlon(control_xy.0, control_xy.1);
        controls[i] = Some((control.lat, control.lon));
    }
    controls
}

/// Write an MSFS painted line as an apt.dat feature, retaining its curve
/// handles when the MSFS path permits smoothing.
fn painted_feature(name: &str, line: &PaintedLine, points: &[LatLon], paint: u8, light: u8, plane: &Plane) -> Option<LinearFeature> {
    if points.len() < 2 {
        return None;
    }
    let closed = is_closed(points);
    let pts = if closed { &points[..points.len() - 1] } else { points };
    let controls = painted_controls(line, pts, closed, plane);
    Some(LinearFeature {
        name: name.to_string(),
        nodes: pts
            .iter()
            .zip(controls)
            .map(|(p, control)| Node { lat: p.lat, lon: p.lon, control, line: paint, light })
            .collect(),
        closed,
    })
}

/// Sample the same cubic curves used by apt.dat for a DSF-painted strip. The
/// DSF line primitive has no Bezier handles, so it needs explicit intermediate
/// points to avoid reverting these special-material lines to straight chords.
fn painted_curve_points(line: &PaintedLine, points: &[LatLon], plane: &Plane, closed: bool) -> Vec<LatLon> {
    let controls = painted_controls(line, points, closed, plane);
    if controls.iter().all(Option::is_none) {
        return points.to_vec();
    }
    const STEPS: usize = 6;
    let xy: Vec<(f64, f64)> = points.iter().map(|&p| plane.to_xy(p)).collect();
    let n = xy.len();
    let segments = if closed { n } else { n.saturating_sub(1) };
    let mut out = Vec::with_capacity(segments * STEPS + 1);
    for i in 0..segments {
        let j = (i + 1) % n;
        let p0 = xy[i];
        let p1 = xy[j];
        let c1 = controls[i].map(|(lat, lon)| plane.to_xy(LatLon::new(lat, lon))).unwrap_or(p0);
        // X-Plane mirrors the next node's handle about that node for the
        // incoming side of the Bezier segment.
        let c2 = controls[j]
            .map(|(lat, lon)| {
                let c = plane.to_xy(LatLon::new(lat, lon));
                (2.0 * p1.0 - c.0, 2.0 * p1.1 - c.1)
            })
            .unwrap_or(p1);
        let start = if i == 0 { 0 } else { 1 };
        for step in start..=STEPS {
            if closed && i + 1 == segments && step == STEPS {
                continue; // the loop is closed by the DSF line flag
            }
            let t = step as f64 / STEPS as f64;
            let u = 1.0 - t;
            let x = u.powi(3) * p0.0 + 3.0 * u.powi(2) * t * c1.0 + 3.0 * u * t.powi(2) * c2.0 + t.powi(3) * p1.0;
            let y = u.powi(3) * p0.1 + 3.0 * u.powi(2) * t * c1.1 + 3.0 * u * t.powi(2) * c2.1 + t.powi(3) * p1.1;
            out.push(plane.to_latlon(x, y));
        }
    }
    out
}

pub fn build(ap: &Airport, plane: &Plane, out: &mut AptAirport, report: &mut Report) {
    build_with(ap, plane, out, report, false, false);
}

/// Build the airport's painted lines and light strings. With `inset_stop_bars`
/// a stop bar whose MSFS lights lie flush in the pavement is not written as a
/// code 106 string, which X-Plane draws as elevated units standing 2 m beside
/// it; the object writer places inset lights along it instead (see
/// [`stop_bar_lights`]). Such a string still takes part in the stacking pass,
/// so the hold, lead-off, edge and centre lights lying along it stay dark.
/// With `dsf_lines`, every valid painted line the object writer draws using a
/// package-local `.lin` resource is removed from apt.dat paint; a lit row stays
/// only with line code 0 so its light data is preserved.
pub fn build_with(
    ap: &Airport,
    plane: &Plane,
    out: &mut AptAirport,
    report: &mut Report,
    inset_stop_bars: bool,
    dsf_lines: bool,
) {
    let (candidates, rows) = build_inner(ap, plane, out, report, inset_stop_bars);
    if dsf_lines {
        // A routed line's row goes, unless it carries lights: then it stays as line code 0
        // with them. The painted rows come before every string, so removing them last
        // moves no other index.
        let (mut at, mut lit) = (Vec::new(), 0usize);
        for r in candidates.iter().filter_map(|&i| rows[i]) {
            if out.lines[r].nodes.iter().any(|n| n.light != 0) {
                for n in &mut out.lines[r].nodes {
                    n.line = 0;
                }
                lit += 1;
            } else {
                at.push(r);
            }
        }
        at.sort_unstable();
        for &r in at.iter().rev() {
            out.lines.remove(r);
        }
        report.converted("MSFS painted lines left out of apt.dat (written as custom DSF lines)", at.len());
        report.converted("MSFS painted lines written as custom DSF lines whose apt.dat row stays as line code 0 with its lights", lit);
    }
}

/// [`build_with`] without leaving the DSF lines out: the painted lines (indices)
/// that are DSF lines, and each painted line's row in `out.lines` (none when it
/// has no row).
fn build_inner(
    ap: &Airport,
    plane: &Plane,
    out: &mut AptAirport,
    report: &mut Report,
    inset_stop_bars: bool,
) -> (Vec<usize>, Vec<Option<usize>>) {
    let mut rows = Vec::new();
    let flush_bars = build_lines(ap, plane, out, report, inset_stop_bars, &mut rows);
    let dark = drop_stacked_lights(&mut out.lines, plane);
    // The flush bars have done their part; the object writer draws them.
    for &i in flush_bars.iter().rev() {
        out.lines.remove(i);
    }
    report.converted("flush stop bars written as inset light objects", flush_bars.len());
    if dark > 0 {
        report.dropped("light segments lying on another light string", dark);
    }
    let coincident = merge_coincident_features(&mut out.lines, plane);
    if coincident > 0 {
        report.dropped("coincident duplicate lines/light strings merged", coincident);
    }
    // How many lit lines carry each light code, once the stacked ones are dark.
    for f in &out.lines {
        if let Some(c) = f.nodes.iter().map(|n| n.light).find(|&l| l != 0) {
            report.converted(&format!("light lines, code {c} ({})", light_code_label(c)), 1);
        }
    }
    (painted_line_candidates(ap, &rows), rows)
}

/// Merge duplicate linear features occupying the same path. Coordinates
/// are compared in the local metric plane with a 3 cm tolerance; both forward
/// and reverse node order are accepted. A merge is allowed only when line and
/// light codes are compatible, so distinct markings or light colours are not
/// silently collapsed. A line-only and a light-only copy become one feature.
fn merge_coincident_features(lines: &mut Vec<LinearFeature>, plane: &Plane) -> usize {
    const TOLERANCE_M: f64 = 0.03;
    fn compatible(a: &Node, b: &Node) -> bool {
        (a.line == b.line || a.line == 0 || b.line == 0)
            && (a.light == b.light || a.light == 0 || b.light == 0)
    }
    fn key(f: &LinearFeature, plane: &Plane) -> Vec<(i64, i64)> {
        let mut points: Vec<_> = f.nodes.iter().map(|n| {
            let (x, y) = plane.to_xy(LatLon::new(n.lat, n.lon));
            ((x / TOLERANCE_M).round() as i64, (y / TOLERANCE_M).round() as i64)
        }).collect();
        let mut reverse = points.clone();
        reverse.reverse();
        if reverse < points { points = reverse; }
        points
    }
    fn same_path(a: &LinearFeature, b: &LinearFeature, plane: &Plane) -> Option<bool> {
        if a.closed != b.closed || a.nodes.len() != b.nodes.len() || a.nodes.len() < 2 { return None; }
        let xy = |f: &LinearFeature| f.nodes.iter().map(|n| plane.to_xy(LatLon::new(n.lat, n.lon))).collect::<Vec<_>>();
        let (aa, bb) = (xy(a), xy(b));
        for reverse in [false, true] {
            if (0..aa.len()).all(|i| {
                let j = if reverse { bb.len() - 1 - i } else { i };
                (aa[i].0 - bb[j].0).hypot(aa[i].1 - bb[j].1) <= TOLERANCE_M
                    && compatible(&a.nodes[i], &b.nodes[j])
            }) { return Some(reverse); }
        }
        None
    }
    let mut kept: Vec<LinearFeature> = Vec::with_capacity(lines.len());
    let mut by_path: std::collections::HashMap<(bool, Vec<(i64, i64)>), Vec<usize>> = std::collections::HashMap::new();
    let mut removed = 0;
    for feature in lines.drain(..) {
        let path_key = (feature.closed, key(&feature, plane));
        let mut merged = false;
        if let Some(candidates) = by_path.get(&path_key) {
            for &index in candidates {
                let existing = &mut kept[index];
                let Some(reverse) = same_path(existing, &feature, plane) else { continue };
                for i in 0..existing.nodes.len() {
                    let j = if reverse { feature.nodes.len() - 1 - i } else { i };
                    if existing.nodes[i].line == 0 { existing.nodes[i].line = feature.nodes[j].line; }
                    if existing.nodes[i].light == 0 { existing.nodes[i].light = feature.nodes[j].light; }
                }
                if existing.name.is_empty() { existing.name = feature.name.clone(); }
                removed += 1;
                merged = true;
                break;
            }
        }
        if !merged {
            let index = kept.len();
            kept.push(feature);
            by_path.entry(path_key).or_default().push(index);
        }
    }
    *lines = kept;
    removed
}

/// Returns the indices in `out.lines` of the flush stop bars kept for the
/// stacking pass (only with `inset_stop_bars`).
fn build_lines(
    ap: &Airport,
    plane: &Plane,
    out: &mut AptAirport,
    report: &mut Report,
    inset_stop_bars: bool,
    painted_rows: &mut Vec<Option<usize>>,
) -> Vec<usize> {
    let mut flush_bars = Vec::new();
    painted_rows.clear();
    painted_rows.resize(ap.painted_lines.len(), None);
    let geometry = TaxiGeometry::new(ap, plane);
    let lit_geometry = LitGeometry::new(ap, plane);
    let first_painted = out.lines.len();
    // The lights the painted lines carried before R1 (the material's line code
    // fed to `light_for`), to tell which lit path flags the change affects.
    let mut legacy: Vec<LinearFeature> = Vec::new();
    // Painted lines (index in out.lines, length in metres) that lie off taxi and runway geometry.
    let mut off_geometry: Vec<(usize, f64)> = Vec::new();
    for (pi, l) in ap.painted_lines.iter().enumerate() {
        match line_code_for(l) {
            Some(line) => {
                // Hold-short bars are directional in both simulators: MSFS
                // encodes the flip in the style, X-Plane in the node order.
                let mut pts = l.vertices.clone();
                if l.kind == PaintedLineKind::HoldShortBackward || l.kind == PaintedLineKind::NonMovementBack {
                    pts.reverse();
                }
                let name = format!("{:?}", l.kind);
                let mut light = 0;
                let mut off_len = None;
                if l.lit {
                    let xy: Vec<(f64, f64)> = l.vertices.iter().map(|&p| plane.to_xy(p)).collect();
                    // The light follows the line's role: the material's when it names a
                    // centreline, the line KIND otherwise.
                    let kind_line = role_code(l);
                    let kind_bar = kind_line != code::RUNWAY_HOLD || geometry.is_bar(&xy);
                    let wanted = light_for(l, kind_line, kind_bar);
                    light = wanted;
                    if wanted != 0 && !lit_geometry.allows(&xy, wanted == code::LIGHT_CENTRE) {
                        // Darkened after the strings have had their say (below).
                        off_len = Some(path_length(&xy));
                    }
                    let old_bar = line != code::RUNWAY_HOLD || geometry.is_bar(&xy);
                    if let Some(f) = painted_feature(&name, l, &pts, line, light_for(l, line, old_bar), plane) {
                        legacy.push(f);
                    }
                }
                if let Some(f) = painted_feature(&name, l, &pts, line, light, plane) {
                    if let Some(len) = off_len {
                        off_geometry.push((out.lines.len(), len));
                    }
                    painted_rows[pi] = Some(out.lines.len());
                    out.lines.push(f);
                    report.converted("painted lines", 1);
                }
            }
            None => report.dropped(&format!("painted lines with no X-Plane style ({:?})", l.kind), 1),
        }
    }
    let first_string = out.lines.len();

    for s in &ap.apron_edge_lights {
        let Some((light, reverse)) = string_light(s, &geometry, plane, &ap.runways, report) else {
            continue;
        };
        let name = if s.name.is_empty() { "Apron edge lights" } else { &s.name };
        let mut points = s.points.clone();
        if reverse {
            // X-Plane lights a unidirectional string to its right (hold lines) or
            // toward its first node (lead-off lights); MSFS lights the other way.
            points.reverse();
            report.converted("light strings reversed to face the lit side", 1);
        }
        if let Some(f) = feature(name, &points, 0, light) {
            if inset_stop_bars && flush_stop_bar(s, light, plane).is_some() {
                flush_bars.push(out.lines.len());
            } else {
                report.converted("light strings", 1);
            }
            out.lines.push(f);
        }
    }

    // The taxi path flags supplement explicit painted lines wherever their
    // centre/edge geometry is not already represented. A lit flag is a lit path unless
    // a lit line or string of the same role already lies along it.
    // A lit painted line that a light string duplicates leaves the lights to
    // the string (the stacking pass used to darken the string instead).
    let handed = hand_lit_lines_to_strings(&mut out.lines, first_painted, first_string, plane);
    report.dropped(HANDED_TO_STRING, handed);
    for (i, len) in off_geometry {
        if out.lines[i].nodes.iter().any(|n| n.light != 0) {
            for n in &mut out.lines[i].nodes {
                n.light = 0;
            }
            report.dropped(NO_TAXIWAY, 1);
            report.dropped(NO_TAXIWAY_M, len.round() as usize);
        }
    }
    legacy.extend(out.lines[first_string..].iter().cloned());
    let legacy_lines = LineIndex::new(&legacy, plane);

    // Painted markings replace taxi-path markings only where their geometry
    // actually follows the same centreline or edge. Do not use the presence
    // of any PaintedLine record as an airport-wide switch: MSFS packages can
    // contain explicit markings in one part of an airport while relying on
    // TAXI_PATH_MSFS centre/edge flags elsewhere.
    //
    // Keep two indexes: unlit paint suppresses a duplicate path-light flag,
    // while all paint (lit or unlit) suppresses duplicate path-line geometry.
    let mut unlit_painted_features = Vec::new();
    let mut unlit_painted_roles = Vec::new();
    let mut painted_marking_features = Vec::new();
    let mut painted_marking_roles = Vec::new();
    for (i, painted_line) in ap.painted_lines.iter().enumerate() {
        let Some(row) = painted_rows.get(i).copied().flatten() else { continue };
        let role = match line_code_for(painted_line) {
            Some(code::CENTRE | code::CENTRE_BORDERED) => Some(Role::Centre),
            Some(code::EDGE | code::EDGE_BORDERED | code::WIDE_DOUBLE_BROKEN) => Some(Role::Edge),
            _ => None,
        };
        let Some(role) = role else { continue };
        let Some(feature) = out.lines.get(row) else { continue };
        painted_marking_features.push(feature.clone());
        painted_marking_roles.push(Some(role));
        if !painted_line.lit {
            unlit_painted_features.push(feature.clone());
            unlit_painted_roles.push(Some(role));
        }
    }
    let unlit_painted_lines = LineIndex::for_markings(&unlit_painted_features, &unlit_painted_roles, plane);
    let painted_markings = LineIndex::for_markings(&painted_marking_features, &painted_marking_roles, plane);

    // The existence of painted lines still changes how a centreline light flag
    // is interpreted, but it must not disable otherwise-unrepresented path paint.
    let any_painted = !ap.painted_lines.is_empty();
    let lit_lines = LineIndex::new(&out.lines, plane);
    let nodes: std::collections::HashMap<usize, LatLon> = ap.taxi_nodes.iter().map(|n| (n.index, n.pos)).collect();
    for p in &ap.taxi_paths {
        // MSFS 2024's TAXI_PATH_MSFS includes a dedicated PAINTEDLINE path
        // type. The earlier line pass handled only aircraft taxi routes and
        // silently discarded its centreline flag. Markings also exist on
        // CLOSED, VEHICLE and ROAD paths; these are not ATC taxi routes, but
        // their visual markings still need to be exported.
        let centre_kind = matches!(
            p.kind,
            PathKind::Taxi
                | PathKind::Parking
                | PathKind::Path
                | PathKind::Closed
                | PathKind::Vehicle
                | PathKind::Road
                | PathKind::PaintedLine
        );
        let edge_kind = matches!(
            p.kind,
            PathKind::Taxi
                | PathKind::Parking
                | PathKind::Closed
                | PathKind::Vehicle
                | PathKind::Road
                | PathKind::PaintedLine
        );
        if !centre_kind && !edge_kind {
            continue;
        }
        let (Some(&a), Some(&b)) = (nodes.get(&p.start), nodes.get(&p.end)) else {
            continue;
        };
        let xy = [plane.to_xy(a), plane.to_xy(b)];
        // MSFS does not display centre-line lights on Path or Road paths, nor
        // edge lights on Path or Road paths. Their paint remains visible.
        let centre_light_kind = !matches!(p.kind, PathKind::Path | PathKind::Road);
        let edge_light_kind = !matches!(p.kind, PathKind::Path | PathKind::Road);
        // With any explicit painted-line records, a lit centre flag remains
        // meaningful even if this individual path has no centre paint.
        let lit_centre = centre_light_kind
            && p.centre_line_lit
            && (any_painted || p.centre_line);
        if centre_kind && (p.centre_line || lit_centre) {
            let mut light = 0;
            if lit_centre {
                let was = legacy_lines.covers(Role::Centre, &xy);
                if lit_lines.covers(Role::Centre, &xy) {
                    report.dropped(ALREADY_LIT, 1);
                    if !was {
                        report.dropped(FLAG_NOW_COVERED, 1);
                    }
                } else if !unlit_painted_lines.covers(Role::Centre, &xy) {
                    light = code::LIGHT_CENTRE;
                    if was {
                        report.converted(FLAG_NOW_LIT, 1);
                    }
                }
            }
            let centre_style = if matches!(p.kind, PathKind::Road | PathKind::Vehicle) {
                code::WHITE_BROKEN
            } else {
                code::CENTRE
            };
            let line = if centre_kind
                && p.centre_line
                && !painted_markings.covers_marking(Role::Centre, &xy)
            {
                centre_style
            } else {
                0
            };
            if line != 0 || light != 0 {
                if let Some(f) = feature(&p.name, &[a, b], line, light) {
                    out.lines.push(f);
                    report.converted(if line == 0 { "lit taxiway flags" } else { "taxiway centrelines" }, 1);
                }
            }
        }
        if edge_kind {
            for (edge, lit, sign) in [
                (p.left_edge, p.left_edge_lit && edge_light_kind, 1.0),
                (p.right_edge, p.right_edge_lit && edge_light_kind, -1.0),
            ] {
                let off = offset_polyline(&xy, sign * p.width_m as f64 / 2.0);
                let line = match edge {
                    EdgeLine::None => 0,
                    EdgeLine::Solid if !painted_markings.covers_marking(Role::Edge, &off) => code::EDGE,
                    // X-Plane code 2 is a broken yellow line. Code 9 is a widely
                    // separated broken-double queue lane, not a taxiway edge line.
                    EdgeLine::Dashed if !painted_markings.covers_marking(Role::Edge, &off) => code::BOUNDARY,
                    // Code 5 has the same broken+solid visual pair. Keep the solid
                    // stripe on the pavement side: reverse the right-edge string
                    // because code 5 places its broken stripe on the string's left.
                    EdgeLine::SolidDashed if !painted_markings.covers_marking(Role::Edge, &off) => code::OTHER_HOLD,
                    _ => 0,
                };
                if line == 0 && !lit {
                    continue;
                }
                let mut light = 0;
                if lit {
                    let was = legacy_lines.covers(Role::Edge, &off);
                    if lit_lines.covers(Role::Edge, &off) {
                        report.dropped(ALREADY_LIT, 1);
                        if !was {
                            report.dropped(FLAG_NOW_COVERED, 1);
                        }
                    } else if !unlit_painted_lines.covers(Role::Edge, &off) {
                        light = code::LIGHT_EDGE;
                        if was {
                            report.converted(FLAG_NOW_LIT, 1);
                        }
                    }
                }
                if line == 0 && light == 0 {
                    continue;
                }
                let mut pts: Vec<LatLon> = off.iter().map(|&(x, y)| plane.to_latlon(x, y)).collect();
                if line == code::OTHER_HOLD && sign < 0.0 {
                    pts.reverse();
                }
                if let Some(f) = feature(&p.name, &pts, line, light) {
                    out.lines.push(f);
                    report.converted(if line == 0 { "lit taxiway flags" } else { "taxiway edge lines" }, 1);
                }
            }
        }

    }

    if any_painted {
        let removed = suppress_blue_lights_on_runways(&mut out.lines, &ap.runways, plane);
        report.dropped("blue runway-edge light features suppressed after all line sources", removed);
        return flush_bars;
    }

    // Hold-short bars across the taxiway at each drawn hold node.
    for n in ap.taxi_nodes.iter().filter(|n| n.kind.draws_bar()) {
        let Some(path) = ap
            .taxi_paths
            .iter()
            .find(|p| (p.start == n.index || p.end == n.index) && p.kind != PathKind::Runway)
        else {
            continue;
        };
        let other = if path.start == n.index { path.end } else { path.start };
        let Some(&o) = nodes.get(&other) else { continue };
        let (cx, cy) = plane.to_xy(n.pos);
        let (ox, oy) = plane.to_xy(o);
        let (dx, dy) = (ox - cx, oy - cy);
        let len = (dx * dx + dy * dy).sqrt();
        if len < 0.1 {
            continue;
        }
        let half = path.width_m.max(10.0) as f64 / 2.0;
        let (px, py) = (-dy / len * half, dx / len * half);
        let mut ends = [plane.to_latlon(cx + px, cy + py), plane.to_latlon(cx - px, cy - py)];
        if n.reverse {
            ends.reverse();
        }
        let (line, light) = if n.kind.is_ils() {
            (code::ILS_HOLD, code::LIGHT_ILS_HOLD)
        } else {
            (code::RUNWAY_HOLD, code::LIGHT_RUNWAY_HOLD)
        };
        if let Some(f) = feature("Hold short", &ends, line, light) {
            out.lines.push(f);
            report.converted("hold-short bars", 1);
        }
    }
    let removed = suppress_blue_lights_on_runways(&mut out.lines, &ap.runways, plane);
    report.dropped("blue runway-edge light features suppressed after all line sources", removed);
    flush_bars
}

/// The lowest spacing between two inset lights worth placing, in metres, and
/// the most lights one string may get; a string outside these keeps its
/// code 106 row.
const STOP_BAR_SPACING_MIN: f32 = 0.1;
const STOP_BAR_LIGHTS_MAX: usize = 4000;

/// Which side of its string a stop bar lights.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LitSide {
    Right,
    Left,
    /// Toward the string's first node.
    First,
    /// Toward the string's last node.
    Last,
}

/// A stop bar the object writer places as inset lights: its nodes as the
/// apt.dat string would have them, the MSFS spacing and the lit side.
struct FlushBar {
    nodes: Vec<LatLon>,
    spacing: f32,
    side: LitSide,
}

/// The stop bar a string is, when it is written as inset lights instead of
/// code 106: it would be written as code 106 (`light`), its MSFS preset is
/// all red and flush in the pavement (see [`crate::model::preset_is_flush`]),
/// and its spacing is known. A flush blue string keeps its code (there is no
/// blue inset light); an elevated red string keeps 106.
fn flush_stop_bar(s: &LightString, light: u8, plane: &Plane) -> Option<FlushBar> {
    let def = s.preset.as_deref()?;
    let ok = light == code::LIGHT_RED
        && crate::model::preset_is_flush(def)
        && def.iter().all(|e| hue_of(e.rgb) == Hue::Red)
        && s.spacing >= STOP_BAR_SPACING_MIN
        && s.spacing.is_finite()
        && s.points.len() >= 2;
    if !ok {
        return None;
    }
    let length: f64 = s.points.windows(2).map(|w| {
        let (a, b) = (plane.to_xy(w[0]), plane.to_xy(w[1]));
        ((b.0 - a.0).powi(2) + (b.1 - a.1).powi(2)).sqrt()
    }).sum();
    if length / f64::from(s.spacing) > STOP_BAR_LIGHTS_MAX as f64 {
        return None;
    }
    // The first light that faces anywhere says where the bar is lit; an
    // omnidirectional one is lit to the right, as X-Plane lights its strings.
    let side = def
        .iter()
        .find_map(|e| match facing_of(e) {
            Facing::All => None,
            // A negative direction across lights the string's right.
            Facing::Across(pos) => Some(if pos { LitSide::Left } else { LitSide::Right }),
            Facing::Along(pos) => Some(if pos { LitSide::Last } else { LitSide::First }),
        })
        .unwrap_or(LitSide::Right);
    Some(FlushBar { nodes: Vec::new(), spacing: s.spacing, side })
}

/// The object placed once per light of a flush stop bar: Laminar's low-power
/// inset red edge light and its ground sprite (`lights.txt`), the pair the
/// glow cards get (see `model3d::obj8::InsetKind`). The light shines along
/// +Z, so the placement heading turns +Z toward the lit side.
pub const STOP_BAR_OBJ: &str = "I\n800\nOBJ\n\nPOINT_COUNTS 0 0 0 0\n\n\n\n\
    LIGHT_NAMED inset_edge_r 0.0000 0.0146 0.0000\n\
    LIGHT_NAMED inset_edge_r_halo 0.0000 0.0000 0.0000\n";

/// One inset light of a flush stop bar: where it stands and the DSF heading
/// (degrees clockwise from north) that turns the object's +Z axis, the axis
/// the named inset light shines along, toward the lit side.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StopBarLight {
    pub lat: f64,
    pub lon: f64,
    pub heading: f64,
}

/// The inset lights of an airport's flush stop bars, one per light of the
/// MSFS string, from its first node along it at the MSFS spacing. A segment
/// that another stop bar lies along (see [`drop_stacked_lights`]) gets none.
/// The strings are the ones [`build_with`] leaves out of apt.dat when asked to.
pub fn stop_bar_lights(ap: &Airport, plane: &Plane) -> Vec<StopBarLight> {
    let geometry = TaxiGeometry::new(ap, plane);
    let mut scratch = Report::default();
    let mut bars: Vec<FlushBar> = Vec::new();
    let mut features: Vec<LinearFeature> = Vec::new();
    for s in &ap.apron_edge_lights {
        let Some((light, _)) = string_light(s, &geometry, plane, &ap.runways, &mut scratch) else {
            continue;
        };
        let Some(mut bar) = flush_stop_bar(s, light, plane) else {
            continue;
        };
        let Some(f) = feature("Stop bar", &s.points, 0, light) else {
            continue;
        };
        bar.nodes = f.nodes.iter().map(|n| LatLon::new(n.lat, n.lon)).collect();
        bars.push(bar);
        features.push(f);
    }
    drop_stacked_lights(&mut features, plane);

    let mut lights = Vec::new();
    for (bar, f) in bars.iter().zip(&features) {
        let xy: Vec<(f64, f64)> = bar.nodes.iter().map(|&p| plane.to_xy(p)).collect();
        let n = xy.len();
        let segments = if f.closed { n } else { n.saturating_sub(1) };
        let spacing = f64::from(bar.spacing);
        // The distance of the next light from the first node, and of the segment's start.
        let (mut next, mut start) = (0.0_f64, 0.0_f64);
        for i in 0..segments {
            let (a, b) = (xy[i], xy[(i + 1) % n]);
            let len = ((b.0 - a.0).powi(2) + (b.1 - a.1).powi(2)).sqrt();
            if len <= 0.0 {
                continue;
            }
            let (dx, dy) = ((b.0 - a.0) / len, (b.1 - a.1) / len);
            // Degrees clockwise from north of the direction of travel.
            let along = dx.atan2(dy).to_degrees();
            let lit = along
                + match bar.side {
                    LitSide::Right => 90.0,
                    LitSide::Left => -90.0,
                    LitSide::First => 180.0,
                    LitSide::Last => 0.0,
                };
            // +Z is the south of an object turned to heading 0: it looks at heading + 180.
            let heading = (lit - 180.0).rem_euclid(360.0);
            while next <= start + len + 1e-9 {
                if f.nodes[i].light != 0 {
                    let d = (next - start).clamp(0.0, len);
                    let p = plane.to_latlon(a.0 + dx * d, a.1 + dy * d);
                    lights.push(StopBarLight { lat: p.lat, lon: p.lon, heading });
                }
                next += spacing;
            }
            start += len;
        }
    }
    lights
}

/// What an apt.dat light line code lights, for the report.
fn light_code_label(c: u8) -> &'static str {
    match c {
        code::LIGHT_CENTRE => "green centre",
        code::LIGHT_EDGE => "blue edge",
        code::LIGHT_HOLD => "amber hold bar",
        code::LIGHT_RUNWAY_HOLD => "pulsating runway hold bar",
        code::LIGHT_ILS_HOLD => "green and amber alternating",
        code::LIGHT_RED => "red",
        code::LIGHT_LEAD_OFF => "green lead-off",
        code::LIGHT_LEAD_OFF_ALT => "green and amber lead-off",
        _ => "other",
    }
}

/// Counter for lit path flags left out because something already lights them.
const ALREADY_LIT: &str = "lit taxiway flags already lit by lines or strings";
/// Lit painted lines left unlit because no taxi or runway path lies beside them (count, then metres).
const NO_TAXIWAY: &str = "lit painted lines left unlit (no taxiway or runway beside them)";
const NO_TAXIWAY_M: &str = "lit painted lines left unlit (no taxiway or runway beside them), metres";
/// Lit painted lines whose lights a light string already carries.
const HANDED_TO_STRING: &str = "lit painted lines handed to the light string along them";
/// Lit path flags that are lit now that the painted line along them lost its lights.
const FLAG_NOW_LIT: &str = "lit taxiway flags lit now that the painted line along them is dark";
/// Lit path flags covered now by a painted line whose light changed role.
const FLAG_NOW_COVERED: &str = "lit taxiway flags covered now by a painted line of their role";

/// What a lit line lights: the middle of a taxiway or its edge.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Role {
    Centre,
    Edge,
}

type Seg = ((f64, f64), (f64, f64));
type Grid = std::collections::HashMap<(i64, i64), Vec<Seg>>;

/// Segments indexed by taxiway role. The lit index determines whether a path
/// flag is already carried by a painted line or light string; the unlit-marking
/// index prevents a second path flag from being added over an existing marking.
struct LineIndex {
    centre: Grid,
    edge: Grid,
}

impl LineIndex {
    /// Within this distance (metres) of the path's centreline or edge a line
    /// is considered to cover the same marking or row of lights.
    const NEAR: f64 = 2.0;
    /// Spacing of the points tested along a path, in metres.
    const STEP: f64 = 10.0;
    /// Cell size of the grids, in metres.
    const CELL: f64 = 20.0;
    /// The share of the points that must be covered, in percent.
    const MOST: usize = 80;

    fn new(lines: &[LinearFeature], plane: &Plane) -> Self {
        Self::with_roles(lines, plane, |_, _, _, node| match node.light {
            code::LIGHT_EDGE => Some(Role::Edge),
            code::LIGHT_CENTRE | code::LIGHT_ILS_HOLD | code::LIGHT_LEAD_OFF | code::LIGHT_LEAD_OFF_ALT => {
                Some(Role::Centre)
            }
            _ => None,
        })
    }

    /// Index painted marking geometry even when it carries no lights. This is
    /// kept separate from `new`: an unlit painted centre/edge line suppresses
    /// the coincident taxi-path flag, but must not be reported as an already-lit
    /// line or prevent unrelated lit path flags from being retained.
    fn for_markings(lines: &[LinearFeature], roles: &[Option<Role>], plane: &Plane) -> Self {
        Self::with_roles(lines, plane, |feature_index, _, _, _| roles.get(feature_index).copied().flatten())
    }

    fn with_roles<F>(lines: &[LinearFeature], plane: &Plane, mut role_for: F) -> Self
    where
        F: FnMut(usize, &LinearFeature, usize, &Node) -> Option<Role>,
    {
        let mut idx = LineIndex {
            centre: Default::default(),
            edge: Default::default(),
        };
        for (feature_index, f) in lines.iter().enumerate() {
            let n = f.nodes.len();
            let segments = if f.closed { n } else { n.saturating_sub(1) };
            if n < 2 {
                continue;
            }
            let xy: Vec<(f64, f64)> = f.nodes.iter().map(|p| plane.to_xy(LatLon::new(p.lat, p.lon))).collect();
            for i in 0..segments {
                let Some(role) = role_for(feature_index, f, i, &f.nodes[i]) else { continue };
                idx.insert(role, (xy[i], xy[(i + 1) % n]));
            }
        }
        idx
    }

    fn cell(x: f64) -> i64 {
        (x / Self::CELL).floor() as i64
    }

    fn insert(&mut self, role: Role, seg: Seg) {
        let grid = match role {
            Role::Centre => &mut self.centre,
            Role::Edge => &mut self.edge,
        };
        let (x0, x1) = (seg.0 .0.min(seg.1 .0) - Self::NEAR, seg.0 .0.max(seg.1 .0) + Self::NEAR);
        let (y0, y1) = (seg.0 .1.min(seg.1 .1) - Self::NEAR, seg.0 .1.max(seg.1 .1) + Self::NEAR);
        for cx in Self::cell(x0)..=Self::cell(x1) {
            for cy in Self::cell(y0)..=Self::cell(y1) {
                grid.entry((cx, cy)).or_default().push(seg);
            }
        }
    }

    /// Whether most of the polyline `path` (sampled every 10 m) lies within
    /// 2 m of an indexed line of this role.
    fn covers(&self, role: Role, path: &[(f64, f64)]) -> bool {
        let grid = match role {
            Role::Centre => &self.centre,
            Role::Edge => &self.edge,
        };
        let (mut total, mut covered) = (0usize, 0usize);
        for w in path.windows(2) {
            let len = (w[1].0 - w[0].0).hypot(w[1].1 - w[0].1);
            let samples = ((len / Self::STEP).ceil() as usize).max(1);
            for k in 0..=samples {
                // The last point of one segment is the first of the next.
                if k == 0 && total > 0 {
                    continue;
                }
                let t = k as f64 / samples as f64;
                let p = (w[0].0 + (w[1].0 - w[0].0) * t, w[0].1 + (w[1].1 - w[0].1) * t);
                total += 1;
                if grid
                    .get(&(Self::cell(p.0), Self::cell(p.1)))
                    .is_some_and(|v| v.iter().any(|&s| seg_dist(p, s) < Self::NEAR))
                {
                    covered += 1;
                }
            }
        }
        total > 0 && covered * 100 >= total * Self::MOST
    }

    /// A painted marking replaces a taxi-path marking only when the actual
    /// centre/edge line lies close to it. This tolerance is tighter than the
    /// 2 m used to associate lights with taxiway paths, preventing nearby
    /// stand-box or parallel paint from suppressing an unrelated path flag.
    fn covers_marking(&self, role: Role, path: &[(f64, f64)]) -> bool {
        let grid = match role {
            Role::Centre => &self.centre,
            Role::Edge => &self.edge,
        };
        const MARKING_NEAR_M: f64 = 0.75;
        const MARKING_STEP_M: f64 = 2.0;
        const MARKING_MOST: usize = 90;
        let (mut total, mut covered) = (0usize, 0usize);
        for w in path.windows(2) {
            let len = (w[1].0 - w[0].0).hypot(w[1].1 - w[0].1);
            let samples = ((len / MARKING_STEP_M).ceil() as usize).max(1);
            for k in 0..=samples {
                if k == 0 && total > 0 { continue; }
                let t = k as f64 / samples as f64;
                let point = (w[0].0 + (w[1].0 - w[0].0) * t, w[0].1 + (w[1].1 - w[0].1) * t);
                total += 1;
                if grid.get(&(Self::cell(point.0), Self::cell(point.1)))
                    .is_some_and(|segments| segments.iter().any(|&seg| seg_dist(point, seg) < MARKING_NEAR_M))
                {
                    covered += 1;
                }
            }
        }
        total > 0 && covered * 100 >= total * MARKING_MOST
    }
}

/// The apt.dat light code a light string is written with, and whether its
/// nodes run the other way for X-Plane to light the side MSFS does; `None`
/// when the string is not drawn (too few points, an obstruction or approach
/// string, a guard string, one far from every taxiway).
fn string_light(
    s: &LightString,
    geometry: &TaxiGeometry,
    plane: &Plane,
    runways: &[crate::model::Runway],
    report: &mut Report,
) -> Option<(u8, bool)> {
    if s.points.len() < 2 {
        return None;
    }
    if let Some(def) = &s.preset {
        if !def.is_empty() && def.iter().all(|e| e.height > STRING_HEIGHT_MAX) {
            report.dropped("approach or obstruction light strings", 1);
            return None;
        }
    }
    // The preset's definition decides when the package carries one; the
    // name is the fallback. Obstruction, approach and helipad names stay
    // out whatever the definition says (they are not taxiway lights), and a
    // guard string is drawn only when its definition says steady red.
    let by_name = light_code_for_preset(&s.name);
    let by_definition = match (&by_name, &s.preset) {
        (Preset::NotTaxiway(Skip::Approach), _) | (_, None) => None,
        (Preset::NotTaxiway(Skip::Guard), Some(def)) => match light_code_for_definition(&s.name, def) {
            Defined::Code(c) if c.code == code::LIGHT_RED && def.iter().all(|e| e.period == 0.0) => Some(c),
            _ => None,
        },
        (_, Some(def)) => match light_code_for_definition(&s.name, def) {
            Defined::Code(c) => Some(c),
            Defined::NoCode => {
                report.converted("light strings whose preset colour has no apt.dat code (named instead)", 1);
                None
            }
            Defined::Unknown => None,
        },
    };
    let mut reverse = false;
    let light = if let Some(c) = by_definition {
        reverse = c.reverse;
        report.converted("light strings coded from the preset definition", 1);
        c.code
    } else {
        match by_name {
            Preset::Code(c) => {
                report.converted("light strings coded from the preset name", 1);
                c
            }
            Preset::NotTaxiway(Skip::Guard) => {
                // Runway guard lights are type 6 light objects in X-Plane, not strings.
                report.dropped("runway guard light strings (not drawn yet)", 1);
                return None;
            }
            Preset::NotTaxiway(Skip::Approach) => {
                report.dropped("approach or obstruction light strings", 1);
                return None;
            }
            Preset::Undecided => {
                let xy: Vec<(f64, f64)> = s.points.iter().map(|&p| plane.to_xy(p)).collect();
                match geometry.classify(&xy) {
                    Placed::Code(c) => {
                        report.converted("light strings coded from their place", 1);
                        c
                    }
                    Placed::Far => {
                        report.dropped("light strings far from any taxiway", 1);
                        return None;
                    }
                }
            }
        }
    };
    if light == code::LIGHT_EDGE && blue_string_is_on_runway(&s.points, runways, plane) {
        report.dropped("blue taxiway-edge light strings on runway", 1);
        return None;
    }
    Some((light, reverse))
}

/// True when most of a blue edge-light string lies on a physical runway.
/// Runway edge lighting is white/yellow; apt.dat 102 is the blue taxiway-edge
/// code. A modestly expanded runway rectangle catches strings laid exactly on
/// the shoulder without suppressing nearby parallel taxiway lights.
fn blue_string_is_on_runway(points: &[LatLon], runways: &[crate::model::Runway], plane: &Plane) -> bool {
    blue_string_is_on_runway_with_margin(points, runways, plane, 2.0)
}

/// Remove blue taxiway-edge light code 102 from every emitted line source when
/// the feature itself follows a physical runway. Blue lights can originate
/// from painted-line records, taxi-path edge flags, or apron light strings;
/// filtering only the latter two before their own writers misses taxi-path
/// flags. Keep the line paint and remove only its light attribute.
fn suppress_blue_lights_on_runways(
    lines: &mut [LinearFeature],
    runways: &[crate::model::Runway],
    plane: &Plane,
) -> usize {
    if runways.is_empty() {
        return 0;
    }
    let mut suppressed = 0;
    for feature in lines {
        if !feature.nodes.iter().any(|node| node.light == code::LIGHT_EDGE) {
            continue;
        }
        let points: Vec<LatLon> = feature.nodes.iter()
            .map(|node| LatLon::new(node.lat, node.lon))
            .collect();
        // Keep this margin smaller than the taxiway-clearance fixture's 25 m
        // offset: the physical runway half-width is already included by the
        // footprint test. Five metres catches the immediate runway shoulder
        // without swallowing a parallel taxiway edge row.
        if !blue_string_is_on_runway_with_margin(&points, runways, plane, 5.0) {
            continue;
        }
        let mut changed = false;
        for node in &mut feature.nodes {
            if node.light == code::LIGHT_EDGE {
                node.light = 0;
                changed = true;
            }
        }
        if changed { suppressed += 1; }
    }
    suppressed
}

/// Same physical runway test with a caller-specific safety margin. The final
/// pass uses a 5 m shoulder margin: enough to catch lights immediately beside
/// a runway while preserving parallel taxiway rows just beyond that shoulder.
fn blue_string_is_on_runway_with_margin(
    points: &[LatLon],
    runways: &[crate::model::Runway],
    plane: &Plane,
    margin_m: f64,
) -> bool {
    if points.len() < 2 || runways.is_empty() {
        return false;
    }
    let samples: Vec<(f64, f64)> = sample_along(
        &points.iter().map(|&point| plane.to_xy(point)).collect::<Vec<_>>(),
        5.0,
    );
    if samples.is_empty() { return false; }
    let inside = samples.iter().filter(|&&(east, north)| {
        runways.iter().any(|runway| {
            if runway.surface == crate::model::Surface::Water
                || runway.length_m <= 1.0
                || runway.width_m <= 0.0
                || !runway.centre.is_valid()
            { return false; }
            let (centre_east, centre_north) = plane.to_xy(runway.centre);
            let de = east - centre_east;
            let dn = north - centre_north;
            let heading = f64::from(runway.heading_true).to_radians();
            let along = de * heading.sin() + dn * heading.cos();
            let across = de * heading.cos() - dn * heading.sin();
            along.abs() <= f64::from(runway.length_m) * 0.5 + margin_m
                && across.abs() <= f64::from(runway.width_m) * 0.5 + margin_m
        })
    }).count();
    inside * 100 >= samples.len() * 80
}

/// Light strings drawn on top of each other flicker: two rows of lights a few
/// centimetres apart, and temporal anti-aliasing picks a different one each
/// frame. MSFS sceneries stack them freely (O'Hare lays its amber lead-off
/// strings over the green centrelines), so where a lit segment runs along one
/// that is already lit, its lights are switched off. Stop bars win over hold
/// lights, then lead-off, edge and centre lights. Returns the segments darkened.
fn drop_stacked_lights(lines: &mut [LinearFeature], plane: &Plane) -> usize {
    // Close enough to read as the same row of lights, in metres.
    const NEAR: f64 = 1.5;
    const CELL: f64 = 10.0;
    type Seg = ((f64, f64), (f64, f64));

    fn rank(light: u8) -> u8 {
        match light {
            code::LIGHT_RED => 0,
            code::LIGHT_HOLD | code::LIGHT_RUNWAY_HOLD => 1,
            // Exits are laid as identical green and amber pairs; the pair reads as green and amber.
            code::LIGHT_ILS_HOLD | code::LIGHT_LEAD_OFF_ALT => 2,
            code::LIGHT_LEAD_OFF => 3,
            code::LIGHT_EDGE => 4,
            code::LIGHT_CENTRE => 5,
            _ => 6,
        }
    }
    fn cell(x: f64) -> i64 {
        (x / CELL).floor() as i64
    }
    fn dist(p: (f64, f64), (a, b): Seg) -> f64 {
        let (dx, dy) = (b.0 - a.0, b.1 - a.1);
        let len2 = dx * dx + dy * dy;
        let t = if len2 > 0.0 {
            (((p.0 - a.0) * dx + (p.1 - a.1) * dy) / len2).clamp(0.0, 1.0)
        } else {
            0.0
        };
        ((p.0 - a.0 - t * dx).powi(2) + (p.1 - a.1 - t * dy).powi(2)).sqrt()
    }
    let parallel = |(a, b): Seg, (c, d): Seg| {
        let (ux, uy, vx, vy) = (b.0 - a.0, b.1 - a.1, d.0 - c.0, d.1 - c.1);
        let l = ((ux * ux + uy * uy) * (vx * vx + vy * vy)).sqrt();
        l > 0.0 && (ux * vx + uy * vy).abs() / l > 0.87 // within 30 degrees
    };

    let mut grid: std::collections::HashMap<(i64, i64), Vec<Seg>> = std::collections::HashMap::new();
    let first_light = |f: &LinearFeature| f.nodes.iter().map(|n| n.light).find(|&l| l != 0);
    let mut order: Vec<usize> = (0..lines.len()).filter(|&i| first_light(&lines[i]).is_some()).collect();
    order.sort_by_key(|&i| rank(first_light(&lines[i]).unwrap_or(0)));

    let mut dark = 0;
    for fi in order {
        let f = &lines[fi];
        let n = f.nodes.len();
        let segments = if f.closed { n } else { n.saturating_sub(1) };
        let xy: Vec<(f64, f64)> = f.nodes.iter().map(|p| plane.to_xy(LatLon::new(p.lat, p.lon))).collect();
        let (mut keep, mut off) = (Vec::new(), Vec::new());
        for i in 0..segments {
            if f.nodes[i].light == 0 {
                continue;
            }
            let seg = (xy[i], xy[(i + 1) % n]);
            let len = dist(seg.1, (seg.0, seg.0));
            let samples = ((len / 2.0).ceil() as usize).max(1);
            let near = (0..=samples)
                .filter(|&k| {
                    let t = k as f64 / samples as f64;
                    let p = (seg.0 .0 + (seg.1 .0 - seg.0 .0) * t, seg.0 .1 + (seg.1 .1 - seg.0 .1) * t);
                    grid.get(&(cell(p.0), cell(p.1)))
                        .is_some_and(|v| v.iter().any(|&o| dist(p, o) < NEAR && parallel(seg, o)))
                })
                .count();
            if near * 5 >= (samples + 1) * 4 {
                off.push(i);
            } else {
                keep.push(seg);
            }
        }
        dark += off.len();
        for i in off {
            lines[fi].nodes[i].light = 0;
        }
        for seg in keep {
            let (x0, x1) = (seg.0 .0.min(seg.1 .0) - NEAR, seg.0 .0.max(seg.1 .0) + NEAR);
            let (y0, y1) = (seg.0 .1.min(seg.1 .1) - NEAR, seg.0 .1.max(seg.1 .1) + NEAR);
            for cx in cell(x0)..=cell(x1) {
                for cy in cell(y0)..=cell(y1) {
                    grid.entry((cx, cy)).or_default().push(seg);
                }
            }
        }
    }
    dark
}

/// Why a light string is not a taxiway light.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Skip {
    /// Runway guard lights (wig-wags, elevated guard lights).
    Guard,
    /// Approach, runway-end, obstruction, helipad and similar lights.
    Approach,
}

/// What a light preset's name says about its string.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Preset {
    /// An apt.dat light line code (101 to 108).
    Code(u8),
    /// Not a row of taxiway lights; nothing is written for it.
    NotTaxiway(Skip),
    /// The name does not say; the string's geometry decides.
    Undecided,
}

/// Classify an MSFS light preset by its name. Sceneries put every kind of
/// light in the "apron edge lights" record and name the preset for its use
/// and colour, so the words of the name decide what they can; whatever the
/// name leaves open (an empty name, a bare "taxi") goes to the geometry.
///
/// The apt.dat 1200 specification gives these light line codes: 101 green
/// embedded lights, bidirectional along the string axis (taxiway centrelines);
/// 102 blue lights, omnidirectional (taxiway edge); 103 closely spaced,
/// embedded amber lights, unidirectional to the right of the string (hold
/// lines); 104 the same pulsating (runway hold lines); 105 alternating green
/// and amber embedded lights, bidirectional (centrelines in runway safety
/// zones); 106 red lights, omnidirectional; 107 unidirectional steady green
/// lights (runway lead-off lights); 108 unidirectional, alternating green and
/// amber lights (runway lead-off lights inside runway safety zones).
fn light_code_for_preset(name: &str) -> Preset {
    let lower = name.to_ascii_lowercase();
    let words: Vec<&str> = lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();
    let has = |prefixes: &[&str]| words.iter().any(|w| prefixes.iter().any(|p| w.starts_with(p)));
    let amber = has(&["orange", "amber", "yellow"]);
    if has(&["stop"]) {
        Preset::Code(code::LIGHT_RED)
    } else if has(&["hold"]) {
        Preset::Code(code::LIGHT_HOLD)
    } else if has(&["exit", "lead"]) {
        // Lead-off lights: steady green, or alternating green and amber.
        Preset::Code(if amber { code::LIGHT_LEAD_OFF_ALT } else { code::LIGHT_LEAD_OFF })
    } else if has(&["guard", "wig"]) {
        Preset::NotTaxiway(Skip::Guard)
    } else if has(&[
        "approach", "appr", "tips", "obs", "level", "flash", "strobe", "helipad", "heli", "chimney", "komin", "tower",
    ]) {
        Preset::NotTaxiway(Skip::Approach)
    } else if has(&["ils"]) {
        // After the approach words: "Approach_ILS" is an approach string, not a hold.
        Preset::Code(code::LIGHT_ILS_HOLD)
    } else if has(&["red"]) {
        Preset::Code(code::LIGHT_RED)
    } else if amber {
        // Alternating green and amber, like X-Plane's centre lights in runway safety zones.
        Preset::Code(code::LIGHT_ILS_HOLD)
    } else if has(&["green"]) {
        // A colour in the name is the colour of the lights, edge row or not.
        Preset::Code(code::LIGHT_CENTRE)
    } else if has(&["blue"]) {
        Preset::Code(code::LIGHT_EDGE)
    } else if has(&["edge"]) {
        // Tested before the centre words: "DEFAULT_TAXI_EDGE" is a row of edge lights.
        Preset::Code(code::LIGHT_EDGE)
    } else if has(&["cent"]) {
        Preset::Code(code::LIGHT_CENTRE)
    } else {
        Preset::Undecided
    }
}

/// What the lights of a preset definition do, from the BGL's light preset
/// records (see `RawPresetEntry`): an entry's direction is a vector (x across
/// the string, z along it) whose magnitude means nothing, so its dominant
/// horizontal component says across or along; below this it points nowhere.
const DIRECTION_MIN: f32 = 1e-3;

/// A string whose lights all sit higher than this above the ground (metres) is
/// an obstruction or approach light, not a taxiway string: taxiway, edge and
/// bridge presets sit at 7.8 m or less, building lights at 67 m and more.
const STRING_HEIGHT_MAX: f32 = 20.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Hue {
    Red,
    Amber,
    Green,
    Blue,
    White,
    Other,
}

fn hue_of(rgb: [u8; 3]) -> Hue {
    let (r, g, b) = (rgb[0] as f32, rgb[1] as f32, rgb[2] as f32);
    if r.max(g).max(b) < 30.0 {
        Hue::Other
    } else if r > 200.0 && g > 200.0 && b > 200.0 {
        Hue::White
    } else if b > r && b > g {
        Hue::Blue
    } else if g > r * 1.15 && g >= b {
        Hue::Green
    } else if r > g * 2.2 && r > b * 2.2 {
        Hue::Red
    } else if r > g && g > b * 1.3 {
        Hue::Amber
    } else {
        Hue::Other
    }
}

/// Which way one light of a definition faces.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Facing {
    /// Omnidirectional, or a unidirectional light whose direction is not given.
    All,
    /// Toward one side of the string; `true` is the positive direction.
    Across(bool),
    /// Toward one end of the string; `true` is the positive direction.
    Along(bool),
}

fn facing_of(e: &PresetLight) -> Facing {
    if e.kind != 2 || (e.across.abs() < DIRECTION_MIN && e.along.abs() < DIRECTION_MIN) {
        Facing::All
    } else if e.across.abs() >= e.along.abs() {
        Facing::Across(e.across > 0.0)
    } else {
        Facing::Along(e.along > 0.0)
    }
}

/// An apt.dat light code chosen from a definition, and whether the string's
/// nodes must run the other way for X-Plane to light the side MSFS does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Coded {
    code: u8,
    reverse: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Defined {
    Code(Coded),
    /// The definition is understood but X-Plane has no string of its colour (white).
    NoCode,
    /// The definition holds a light type this reader does not decode.
    Unknown,
}

/// Choose the apt.dat light code from a preset's definition: the colour and
/// facing of its lights. Evidence for the direction rule, from the MSFS
/// packs (hold bars and stop bars next to a runway, lead-off strings) and the
/// X-Plane Global Airports data (103/104 run with the runway on their left,
/// 107/108 run away from the runway): a negative direction lights the right
/// of the string, or toward its first node, which is how X-Plane lights its
/// unidirectional codes; a positive one lights the other way, so the string's
/// nodes are reversed. Names only separate what a definition cannot (a
/// lead-off string from a centreline, by the words exit and lead).
fn light_code_for_definition(name: &str, def: &[PresetLight]) -> Defined {
    if def.is_empty() || def.iter().any(|e| e.kind != 1 && e.kind != 2) {
        return Defined::Unknown;
    }
    let hues: Vec<Hue> = def.iter().map(|e| hue_of(e.rgb)).collect();
    let all = |h: Hue| hues.iter().all(|&x| x == h);
    let some = |h: Hue| hues.contains(&h);
    let coded = |code, reverse| Defined::Code(Coded { code, reverse });
    if all(Hue::Red) {
        // Stop bars, ILS holds, runway guard lights: X-Plane's red string is omnidirectional.
        return coded(code::LIGHT_RED, false);
    }
    if all(Hue::Blue) {
        return coded(code::LIGHT_EDGE, false);
    }
    if hues.iter().any(|h| !matches!(h, Hue::Green | Hue::Amber)) {
        // White and anything unclear: X-Plane has no string of that colour.
        return if some(Hue::White) { Defined::NoCode } else { Defined::Unknown };
    }
    let amber = some(Hue::Amber);
    let lower = name.to_ascii_lowercase();
    let lead_off = lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|w| w.starts_with("exit") || w.starts_with("lead"));
    if def.len() == 1 {
        match facing_of(&def[0]) {
            Facing::Across(pos) if amber => return coded(code::LIGHT_HOLD, pos),
            Facing::Along(pos) => {
                return coded(if amber { code::LIGHT_LEAD_OFF_ALT } else { code::LIGHT_LEAD_OFF }, pos);
            }
            _ => {}
        }
        if lead_off {
            return coded(if amber { code::LIGHT_LEAD_OFF_ALT } else { code::LIGHT_LEAD_OFF }, false);
        }
    }
    // Lights both ways, omni, or one-sided across a green string (no code
    // for that): a centreline, alternating green and amber when amber is in it.
    coded(if amber { code::LIGHT_ILS_HOLD } else { code::LIGHT_CENTRE }, false)
}

/// What the geometry says about a light string no name placed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Placed {
    Code(u8),
    /// Too far from every taxiway to be a taxiway light.
    Far,
}

/// A taxi path as plane metres: start, end and half width.
type PathSeg = ((f64, f64), (f64, f64), f64);

/// The airport's taxi paths as plane segments with their half widths, for
/// judging where a light string lies against them.
struct TaxiGeometry {
    /// Start, end and half width (at least 1 m) of each path.
    segs: Vec<PathSeg>,
}

impl TaxiGeometry {
    fn new(ap: &Airport, plane: &Plane) -> Self {
        Self::of_kinds(ap, plane, &[PathKind::Taxi, PathKind::Parking, PathKind::Path])
    }

    /// The airport's paths of the given kinds only.
    fn of_kinds(ap: &Airport, plane: &Plane, kinds: &[PathKind]) -> Self {
        let nodes: std::collections::HashMap<usize, (f64, f64)> =
            ap.taxi_nodes.iter().map(|n| (n.index, plane.to_xy(n.pos))).collect();
        let segs = ap
            .taxi_paths
            .iter()
            .filter(|p| kinds.contains(&p.kind))
            .filter_map(|p| Some((*nodes.get(&p.start)?, *nodes.get(&p.end)?, p.width_m as f64 / 2.0)))
            .collect();
        Self::from_segments(segs)
    }

    /// The median distance, in half widths, of `pts` from the nearest path;
    /// `None` without paths or points.
    fn median_hw(&self, pts: &[(f64, f64)]) -> Option<f64> {
        let mut d: Vec<f64> = pts.iter().filter_map(|&p| self.nearest(p).map(|n| n.0)).collect();
        if d.is_empty() {
            return None;
        }
        d.sort_by(|a, b| a.total_cmp(b));
        Some(d[(d.len() - 1) / 2])
    }

    fn from_segments(mut segs: Vec<PathSeg>) -> Self {
        for s in &mut segs {
            s.2 = s.2.max(1.0);
        }
        TaxiGeometry { segs }
    }

    /// Whether a string lies across a path like a hold bar: its direction within
    /// 30 degrees of the nearest path's normal, no longer than 1.5 path widths,
    /// and its two ends on opposite sides of the path's line, so a short stub
    /// beside a path that points the same way does not count.
    fn crosses(&self, pts: &[(f64, f64)]) -> bool {
        if pts.len() < 2 {
            return false;
        }
        let mid = (
            pts.iter().map(|p| p.0).sum::<f64>() / pts.len() as f64,
            pts.iter().map(|p| p.1).sum::<f64>() / pts.len() as f64,
        );
        let Some((_, k)) = self.nearest(mid) else { return false };
        let (a, b, hw) = self.segs[k];
        let (first, last) = (pts[0], pts[pts.len() - 1]);
        let (sx, sy) = (last.0 - first.0, last.1 - first.1);
        let (px, py) = (b.0 - a.0, b.1 - a.1);
        let norm = ((sx * sx + sy * sy) * (px * px + py * py)).sqrt();
        let length: f64 = pts.windows(2).map(|w| (w[1].0 - w[0].0).hypot(w[1].1 - w[0].1)).sum();
        let side = |q: (f64, f64)| px * (q.1 - a.1) - py * (q.0 - a.0);
        norm > 0.0 && (sx * px + sy * py).abs() / norm < 0.5 && length <= 3.0 * hw && side(first) * side(last) < 0.0
    }

    /// Whether a runway-hold line is a bar that can pulse: it crosses a taxi
    /// path, or the airport has no taxi paths to judge it against.
    fn is_bar(&self, pts: &[(f64, f64)]) -> bool {
        self.segs.is_empty() || self.crosses(pts)
    }

    /// The nearest path to `p`: its distance in half widths and its index.
    fn nearest(&self, p: (f64, f64)) -> Option<(f64, usize)> {
        self.segs
            .iter()
            .enumerate()
            .map(|(i, &(a, b, hw))| (seg_dist(p, (a, b)) / hw, i))
            .min_by(|x, y| x.0.total_cmp(&y.0))
    }

    /// Where an unnamed string lies, judged by the median distance of its
    /// vertices from the nearest path's centreline in half widths of that
    /// path (the census of 59 airports found named strings fall in the same
    /// bands): below 0.3 a centre row; a short string crossing a path at
    /// right angles a hold bar; beyond 3 half widths not a taxiway light;
    /// anything else, along an edge or not, the SDK's blue edge lights.
    fn classify(&self, pts: &[(f64, f64)]) -> Placed {
        if self.segs.is_empty() || pts.len() < 2 {
            return Placed::Code(code::LIGHT_EDGE);
        }
        let mut dists: Vec<f64> = pts.iter().filter_map(|&p| self.nearest(p).map(|n| n.0)).collect();
        dists.sort_by(|a, b| a.total_cmp(b));
        let median = dists[(dists.len() - 1) / 2];
        if median > 3.0 {
            return Placed::Far;
        }
        if self.crosses(pts) {
            return Placed::Code(code::LIGHT_HOLD);
        }
        if median < 0.3 {
            return Placed::Code(code::LIGHT_CENTRE);
        }
        Placed::Code(code::LIGHT_EDGE)
    }
}

/// Where a lit painted line may carry lights (task R1): MSFS sets the "lit"
/// bit on whole line families (white service-road edges, stand boxes, seams)
/// that have no lights in the sim, so the bit counts only along taxi and
/// runway geometry.
struct LitGeometry {
    /// Taxi and Path paths may carry blue taxiway-edge lights.
    taxi_path: TaxiGeometry,
    /// Runway paths may validate centreline lights, but never blue edge lights.
    runway: TaxiGeometry,
    parking: TaxiGeometry,
}

impl LitGeometry {
    /// A lit line's points (every 5 m) must lie this many half widths from the geometry, at the median.
    const REACH: f64 = 1.5;
    /// Spacing of the points tested along a line, in metres.
    const STEP: f64 = 5.0;

    fn new(ap: &Airport, plane: &Plane) -> Self {
        let mut runway = TaxiGeometry::of_kinds(ap, plane, &[PathKind::Runway]);
        // Runway records are authoritative even when the scenery's taxi-path
        // network omits explicit RUNWAY-kind segments. Add their centre axes
        // so an edge-lit painted marking cannot retain blue code 102 merely
        // because no matching taxi-path runway segment was exported.
        for r in &ap.runways {
            if r.surface == crate::model::Surface::Water
                || r.length_m <= 1.0
                || r.width_m <= 0.0
                || !r.centre.is_valid()
            {
                continue;
            }
            let (east, north) = plane.to_xy(r.centre);
            let heading = f64::from(r.heading_true).to_radians();
            let dx = heading.sin() * f64::from(r.length_m) * 0.5;
            let dz = heading.cos() * f64::from(r.length_m) * 0.5;
            runway.segs.push(((east - dx, north - dz), (east + dx, north + dz), f64::from(r.width_m) * 0.5));
        }
        LitGeometry {
            taxi_path: TaxiGeometry::of_kinds(ap, plane, &[PathKind::Taxi, PathKind::Path]),
            runway,
            parking: TaxiGeometry::of_kinds(ap, plane, &[PathKind::Parking]),
        }
    }

    /// Whether a lit painted line (plane metres) keeps its lights. Taxi and
    /// Path geometry can validate centre or blue edge lights. Runway geometry
    /// validates centre lights only: X-Plane code 102 is specifically a blue
    /// taxiway-edge light and must not be drawn along a runway. A stand lead-in
    /// along a Parking path counts as a centre light; stand-box edges do not.
    fn allows(&self, line: &[(f64, f64)], centre: bool) -> bool {
        if self.taxi_path.segs.is_empty() && self.runway.segs.is_empty() {
            return true;
        }
        let pts = sample_along(line, Self::STEP);
        let near = |g: &TaxiGeometry| g.median_hw(&pts).is_some_and(|m| m <= Self::REACH);
        let near_taxi = near(&self.taxi_path);
        let near_runway = near(&self.runway);
        if centre {
            near_taxi || near_runway || near(&self.parking)
        } else {
            // Even when a path is mislabeled Taxi/Path and overlaps the
            // runway, the physical runway footprint wins: blue code 102 is a
            // taxiway-edge light, never a runway-edge light.
            near_taxi && !near_runway
        }
    }
}

/// The points of a polyline every `step` metres (its vertices when shorter), the last vertex included.
fn sample_along(line: &[(f64, f64)], step: f64) -> Vec<(f64, f64)> {
    let mut out = Vec::new();
    for w in line.windows(2) {
        let n = ((w[1].0 - w[0].0).hypot(w[1].1 - w[0].1) / step).ceil().max(1.0) as usize;
        for k in 0..n {
            let t = k as f64 / n as f64;
            out.push((w[0].0 + (w[1].0 - w[0].0) * t, w[0].1 + (w[1].1 - w[0].1) * t));
        }
    }
    out.extend(line.last().copied());
    out
}

fn path_length(line: &[(f64, f64)]) -> f64 {
    line.windows(2).map(|w| (w[1].0 - w[0].0).hypot(w[1].1 - w[0].1)).sum()
}

/// Darkens the painted lines in `lines[first_painted..first_string]` that a
/// lit light string (`lines[first_string..]`) runs along: most of their points
/// (every 5 m) lie within 2.5 m of a lit string segment. Returns how many.
fn hand_lit_lines_to_strings(lines: &mut [LinearFeature], first_painted: usize, first_string: usize, plane: &Plane) -> usize {
    const NEAR: f64 = 2.5;
    const CELL: f64 = 20.0;
    let cell = |x: f64| (x / CELL).floor() as i64;
    let to_xy = |f: &LinearFeature| -> Vec<(f64, f64)> {
        let mut xy: Vec<(f64, f64)> = f.nodes.iter().map(|p| plane.to_xy(LatLon::new(p.lat, p.lon))).collect();
        if f.closed && !xy.is_empty() {
            xy.push(xy[0]);
        }
        xy
    };
    let mut grid: Grid = Default::default();
    for f in &lines[first_string..] {
        let xy = to_xy(f);
        for (i, w) in xy.windows(2).enumerate() {
            if f.nodes[i].light == 0 {
                continue;
            }
            let (x0, x1) = (w[0].0.min(w[1].0) - NEAR, w[0].0.max(w[1].0) + NEAR);
            let (y0, y1) = (w[0].1.min(w[1].1) - NEAR, w[0].1.max(w[1].1) + NEAR);
            for cx in cell(x0)..=cell(x1) {
                for cy in cell(y0)..=cell(y1) {
                    grid.entry((cx, cy)).or_default().push((w[0], w[1]));
                }
            }
        }
    }
    if grid.is_empty() {
        return 0;
    }
    let mut handed = 0;
    for f in &mut lines[first_painted..first_string] {
        if f.nodes.iter().all(|n| n.light == 0) {
            continue;
        }
        let pts = sample_along(&to_xy(f), 5.0);
        // Along means within 30 degrees of the string's segment, as in the stacking pass.
        let covered = (0..pts.len())
            .filter(|&k| {
                let p = pts[k];
                let dir = if k + 1 < pts.len() {
                    (pts[k + 1].0 - p.0, pts[k + 1].1 - p.1)
                } else if k > 0 {
                    (p.0 - pts[k - 1].0, p.1 - pts[k - 1].1)
                } else {
                    (0.0, 0.0)
                };
                let along = |s: Seg| {
                    let (vx, vy) = (s.1 .0 - s.0 .0, s.1 .1 - s.0 .1);
                    let l = ((dir.0 * dir.0 + dir.1 * dir.1) * (vx * vx + vy * vy)).sqrt();
                    l == 0.0 || (dir.0 * vx + dir.1 * vy).abs() / l > 0.87
                };
                grid.get(&(cell(p.0), cell(p.1)))
                    .is_some_and(|v| v.iter().any(|&s| seg_dist(p, s) < NEAR && along(s)))
            })
            .count();
        if !pts.is_empty() && covered * 100 >= pts.len() * LineIndex::MOST {
            for n in &mut f.nodes {
                n.light = 0;
            }
            handed += 1;
        }
    }
    handed
}

/// Distance from `p` to the segment `a`-`b`.
fn seg_dist(p: (f64, f64), (a, b): ((f64, f64), (f64, f64))) -> f64 {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let len2 = dx * dx + dy * dy;
    let t = if len2 > 0.0 {
        (((p.0 - a.0) * dx + (p.1 - a.1) * dy) / len2).clamp(0.0, 1.0)
    } else {
        0.0
    };
    ((p.0 - a.0 - t * dx).powi(2) + (p.1 - a.1 - t * dy).powi(2)).sqrt()
}

/// The light string that goes with a lighted painted line.
///
/// apt.dat 103 is the amber hold-line light ("hold lines") and 104 its pulsating
/// twin ("runway hold lines"), so a runway hold bar gets 104 and any other hold
/// bar 103. A painted runway-hold line that does not cross a taxi path (some
/// packs lay over a thousand such lines along their taxi centrelines) is
/// not a bar across a taxiway and keeps the steady 103; `bar` says whether it
/// crosses one. The specification names no light of its own for the ILS hold line
/// (it lists line 6 only among the hold lines whose runway lies to the left of
/// the string), so ILS holds keep the alternating green and amber 105.
fn light_for(l: &PaintedLine, line: u8, bar: bool) -> u8 {
    if !l.lit {
        return 0;
    }
    match line {
        code::RUNWAY_HOLD if bar => code::LIGHT_RUNWAY_HOLD,
        code::RUNWAY_HOLD => code::LIGHT_HOLD,
        code::OTHER_HOLD => code::LIGHT_HOLD,
        code::ILS_HOLD => code::LIGHT_ILS_HOLD,
        code::EDGE | code::EDGE_BORDERED | code::WIDE_DOUBLE_BROKEN | code::BOUNDARY | code::BOUNDARY_BORDERED => {
            code::LIGHT_EDGE
        }
        _ => code::LIGHT_CENTRE,
    }
}

/// The role a lit line's light follows: a centre line when its material names a
/// centreline, otherwise the code of its MSFS line kind (0 for none).
fn role_code(l: &PaintedLine) -> u8 {
    let centre = l
        .material_name
        .as_deref()
        .map(classify_line_name)
        .is_some_and(|k| k.centre && !k.hold_short);
    if centre {
        code::CENTRE
    } else {
        painted_line_code(l.kind).unwrap_or(0)
    }
}

/// The line code for a painted line: its material name when the library
/// knows it (iniBuilds names say colour and dash pattern outright), otherwise
/// its MSFS line type.
fn line_code_for(l: &PaintedLine) -> Option<u8> {
    if let Some(name) = &l.material_name {
        let look = classify_line_name(name);
        if look.skip {
            // Its exact appearance is carried by the material's custom DSF
            // texture. Keep a harmless placeholder row so the DSF pass can
            // remove the airport line paint without losing its light data.
            return Some(code::CENTRE);
        }
        if look.hold_short {
            return Some(code::RUNWAY_HOLD);
        }
        let bordered = |plain, with_border| Some(if look.bordered { with_border } else { plain });
        match (look.colour, look.dashed) {
            (LineColour::Yellow, _) if look.edge => return bordered(code::EDGE, code::EDGE_BORDERED),
            (LineColour::Yellow, false) => return bordered(code::CENTRE, code::CENTRE_BORDERED),
            (LineColour::Yellow, true) => return bordered(code::BOUNDARY, code::BOUNDARY_BORDERED),
            (LineColour::White, false) => return Some(code::WHITE_SOLID),
            (LineColour::White, true) => return Some(code::WHITE_BROKEN),
            (LineColour::Red, false) => return Some(code::RED),
            (LineColour::Red, true) => return Some(code::RED_BROKEN),
            (LineColour::Unknown, _) => {}
        }
    }
    // Newer and add-on-specific MSFS kinds can outgrow X-Plane's apt.dat
    // catalogue. Preserve their geometry; the DSF `.lin` asset supplies the
    // marking appearance. This code is only a placeholder for light handling
    // and is removed when custom DSF lines are enabled.
    painted_line_code(l.kind).or(Some(code::CENTRE))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::*;

    fn run(ap: &Airport) -> AptAirport {
        let mut out = AptAirport::default();
        build(ap, &Plane::new(ap.datum), &mut out, &mut Report::default());
        out
    }

    #[test]
    fn coincident_line_and_light_features_are_merged_in_either_direction() {
        let plane = Plane::new(LatLon::new(25.0, 55.0));
        let a = LatLon::new(25.0, 55.0);
        let b = LatLon::new(25.001, 55.0);
        let line = LinearFeature {
            name: "paint".into(),
            nodes: vec![Node { lat: a.lat, lon: a.lon, line: code::CENTRE, light: 0, control: None }, Node { lat: b.lat, lon: b.lon, line: code::CENTRE, light: 0, control: None }],
            closed: false,
        };
        let lights = LinearFeature {
            name: "lights".into(),
            nodes: vec![Node { lat: b.lat, lon: b.lon, line: 0, light: code::LIGHT_CENTRE, control: None }, Node { lat: a.lat, lon: a.lon, line: 0, light: code::LIGHT_CENTRE, control: None }],
            closed: false,
        };
        let mut features = vec![line, lights];
        assert_eq!(merge_coincident_features(&mut features, &plane), 1);
        assert_eq!(features.len(), 1);
        assert!(features[0].nodes.iter().all(|n| n.line == code::CENTRE && n.light == code::LIGHT_CENTRE));
    }

    #[test]
    fn painted_line_styles_map() {
        assert_eq!(painted_line_code(PaintedLineKind::HoldShortForward), Some(4));
        assert_eq!(painted_line_code(PaintedLineKind::IlsHoldShort), Some(6));
        assert_eq!(painted_line_code(PaintedLineKind::EdgeSolid), Some(3));
        assert_eq!(painted_line_code(PaintedLineKind::EdgeDashed), Some(2),
            "a single dashed edge line must not use the wide double-broken style");
        assert_eq!(painted_line_code(PaintedLineKind::ServiceDashed), Some(22));
        assert_eq!(painted_line_code(PaintedLineKind::WideRed), Some(32));
        assert_eq!(painted_line_code(PaintedLineKind::SlimRed), Some(30));
    }

    #[test]
    fn painted_lines_become_features_and_closed_loops_close() {
        let loop_pts = vec![
            LatLon::new(25.0, 55.0),
            LatLon::new(25.001, 55.0),
            LatLon::new(25.001, 55.001),
            LatLon::new(25.0, 55.0),
        ];
        let ap = Airport {
            datum: LatLon::new(25.0, 55.0),
            painted_lines: vec![
                PaintedLine {
                    kind: PaintedLineKind::Default,
                    vertices: vec![LatLon::new(25.0, 55.0), LatLon::new(25.001, 55.0)],
                    ..Default::default()
                },
                PaintedLine {
                    kind: PaintedLineKind::EdgeSolid,
                    vertices: loop_pts,
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        let out = run(&ap);
        assert_eq!(out.lines.len(), 2);
        assert!(!out.lines[0].closed);
        assert!(out.lines[1].closed);
        assert_eq!(out.lines[1].nodes.len(), 3, "the repeated closing vertex is dropped");
        assert_eq!(out.lines[1].nodes[0].line, 3);
    }

    #[test]
    fn material_names_override_the_line_type() {
        let pts = vec![LatLon::new(25.0, 55.0), LatLon::new(25.001, 55.0)];
        let line = |name: &str| PaintedLine {
            kind: PaintedLineKind::Default,
            vertices: pts.clone(),
            material_name: Some(name.to_string()),
            ..Default::default()
        };
        let ap = Airport {
            datum: LatLon::new(25.0, 55.0),
            painted_lines: vec![
                line("INI_Lines_Dashed_White"),
                line("INI_CenterLine_Black"),
                line("INI_Yellow_Lines"),
                line("INI_Edge_Line_Black"),
                line("INI_Seam"),
            ],
            ..Default::default()
        };
        let out = run(&ap);
        assert_eq!(out.lines.len(), 4, "the seam is dropped");
        assert_eq!(out.lines[0].nodes[0].line, 22);
        assert_eq!(out.lines[1].nodes[0].line, 51, "yellow centreline with a black border");
        assert_eq!(out.lines[2].nodes[0].line, 1);
        assert_eq!(out.lines[3].nodes[0].line, 53, "yellow edge line with a black border");
    }

    #[test]
    fn lighted_lines_get_matching_light_strings() {
        // Side by side, 100 m apart, so no string lies on another.
        let line = |kind, lit, lon: f64| PaintedLine {
            kind,
            lit,
            vertices: vec![LatLon::new(25.0, lon), LatLon::new(25.001, lon)],
            ..Default::default()
        };
        let ap = Airport {
            datum: LatLon::new(25.0, 55.0),
            painted_lines: vec![
                line(PaintedLineKind::HoldShortForward, true, 55.0),
                line(PaintedLineKind::Default, true, 55.001),
                line(PaintedLineKind::EdgeSolid, false, 55.002),
            ],
            ..Default::default()
        };
        let out = run(&ap);
        assert_eq!(out.lines[0].nodes[0].light, 104, "a runway hold bar pulses");
        assert_eq!(out.lines[1].nodes[0].light, 101);
        assert_eq!(out.lines[2].nodes[0].light, 0);
    }

    #[test]
    fn light_presets_keep_their_colour() {
        for (name, want) in [
            ("ini-green-centre-custom", 101),
            ("DEFAULT_TAXI_CENTER", 101),
            ("Center Lights REV", 101),
            ("ini-green-edge", 101),
            ("ini-blue-edge", 102),
            ("Edge Light Blue", 102),
            ("", 0),
            ("Holdshort Lights", 103),
            ("ini-hold-short-bar REV", 103),
            ("ILS", 105),
            ("Exit Orange REV", 108),
            ("ini-orange-centre-custom", 105),
            ("Stop Bar Lights", 106),
            ("taxi light red_edge", 106),
        ] {
            assert_eq!(light_code_for_preset(name), if want == 0 { Preset::Undecided } else { Preset::Code(want) }, "{name}");
        }
    }

    #[test]
    fn light_strings_use_their_preset_colour() {
        let ap = Airport {
            datum: LatLon::new(25.0, 55.0),
            apron_edge_lights: vec![LightString {
                name: "ini-green-centre-custom".into(),
                points: vec![LatLon::new(25.0, 55.0), LatLon::new(25.001, 55.0)],
                ..Default::default()
            }],
            ..Default::default()
        };
        let out = run(&ap);
        assert_eq!(out.lines[0].nodes[0].light, 101);
        assert_eq!(out.lines[0].name, "ini-green-centre-custom");
    }

    #[test]
    fn stacked_light_strings_are_lit_once() {
        let along = |name: &str| LightString {
            name: name.into(),
            points: vec![LatLon::new(25.0, 55.0), LatLon::new(25.0, 55.001)],
            ..Default::default()
        };
        let ap = Airport {
            datum: LatLon::new(25.0, 55.0),
            apron_edge_lights: vec![
                along("ini-green-centre-custom"),
                along("ini-orange-centre-custom"),
                along("ini-green-centre-custom"),
                // Crosses the others at right angles, so it keeps its lights.
                LightString {
                    name: "Holdshort Lights".into(),
                    points: vec![LatLon::new(24.9999, 55.0005), LatLon::new(25.0001, 55.0005)],
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        let mut report = Report::default();
        let mut out = AptAirport::default();
        build(&ap, &Plane::new(ap.datum), &mut out, &mut report);
        assert_eq!(out.lines.len(), 3, "the coincident green duplicates merge into one row");
        assert_eq!(out.lines[0].nodes[0].light, 0, "green under the lead-off string goes dark");
        assert_eq!(out.lines[1].nodes[0].light, 105, "the orange lead-off string keeps its lights");
        assert_eq!(out.lines[2].nodes[0].light, 103, "the crossing hold-short string keeps its lights");
        assert_eq!(out.lines[0].name, "ini-green-centre-custom");
    }

    #[test]
    fn a_stacked_green_and_amber_exit_pair_keeps_the_alternating_row() {
        let along = |name: &str| LightString {
            name: name.into(),
            points: vec![LatLon::new(25.0, 55.0), LatLon::new(25.0, 55.001)],
            ..Default::default()
        };
        for names in [["ini-exit-green", "ini-exit-orange"], ["ini-exit-orange", "ini-exit-green"]] {
            let ap = Airport {
                datum: LatLon::new(25.0, 55.0),
                apron_edge_lights: names.iter().map(|n| along(n)).collect(),
                ..Default::default()
            };
            let out = run(&ap);
            let mut lit: Vec<u8> = out.lines.iter().map(|l| l.nodes[0].light).collect();
            lit.sort();
            assert_eq!(lit, vec![0, 108], "{names:?}: the pair is lit once, as green and amber");
        }
    }

    #[test]
    fn red_lines_are_drawn_red() {
        let line = |kind, name: Option<&str>, lon: f64| PaintedLine {
            kind,
            vertices: vec![LatLon::new(25.0, lon), LatLon::new(25.001, lon)],
            material_name: name.map(str::to_string),
            ..Default::default()
        };
        let ap = Airport {
            datum: LatLon::new(25.0, 55.0),
            painted_lines: vec![
                line(PaintedLineKind::SlimRed, None, 55.0),
                line(PaintedLineKind::Default, Some("INI_Red_Lines"), 55.001),
                line(PaintedLineKind::WideRed, None, 55.002),
            ],
            ..Default::default()
        };
        let codes: Vec<u8> = run(&ap).lines.iter().map(|l| l.nodes[0].line).collect();
        assert_eq!(codes, vec![30, 30, 32]);
    }

    #[test]
    fn backward_hold_short_is_reversed() {
        let pts = vec![LatLon::new(25.0, 55.0), LatLon::new(25.0, 55.001)];
        let ap = Airport {
            datum: LatLon::new(25.0, 55.0),
            painted_lines: vec![PaintedLine {
                kind: PaintedLineKind::HoldShortBackward,
                vertices: pts,
                ..Default::default()
            }],
            ..Default::default()
        };
        let out = run(&ap);
        assert!(out.lines[0].nodes[0].lon > out.lines[0].nodes[1].lon);
    }

    #[test]
    fn path_flags_supplement_painted_lines_only_where_geometry_is_missing() {
        let n = |index, lat| TaxiNode {
            index,
            pos: LatLon::new(lat, 55.0),
            kind: if index == 1 {
                NodeKind::HoldShort
            } else {
                NodeKind::Normal
            },
            ..Default::default()
        };
        let mut ap = Airport {
            datum: LatLon::new(25.0, 55.0),
            taxi_nodes: vec![n(0, 25.0), n(1, 25.001)],
            taxi_paths: vec![TaxiPath {
                start: 0,
                end: 1,
                kind: PathKind::Taxi,
                name: "A".into(),
                width_m: 20.0,
                centre_line: true,
                centre_line_lit: true,
                left_edge: EdgeLine::Solid,
                ..Default::default()
            }],
            ..Default::default()
        };
        let out = run(&ap);
        assert_eq!(out.lines.len(), 3, "centreline, one edge and a hold-short bar");
        assert_eq!(out.lines[0].nodes[0].light, 101);
        ap.painted_lines.push(PaintedLine {
            kind: PaintedLineKind::Default,
            vertices: vec![LatLon::new(25.0, 55.0), LatLon::new(25.001, 55.0)],
            ..Default::default()
        });
        let out = run(&ap);
        assert_eq!(out.lines.len(), 2, "the painted centreline replaces only the coincident centre flag; the unpainted edge remains");
        assert_eq!(out.lines.iter().filter(|f| f.nodes[0].line == code::CENTRE).count(), 1);
        assert_eq!(out.lines.iter().filter(|f| f.nodes[0].line == code::EDGE).count(), 1);
    }

    fn preset(name: &str) -> Preset {
        light_code_for_preset(name)
    }

    #[test]
    fn census_names_get_their_colour() {
        for (name, want) in [
            ("DEFAULT_TAXI_EDGE", 102),
            ("EDDF_lightrow_taxiway_edge_002", 102),
            ("DEFAULT_TAXI_CENTER", 101),
            ("ESSA_TAXI_Centre_Orange", 105),
            ("ESSA_Taxi_Centre_Green", 101),
            ("ini-exit-green", 107),
            ("ini-exit-orange", 108),
            ("Exit Orange", 108),
            ("Stop Bar Lights", 106),
            ("ini-green-edge", 101),
        ] {
            assert_eq!(preset(name), Preset::Code(want), "{name}");
        }
    }

    #[test]
    fn guard_approach_and_obstruction_names_are_not_taxiway_strings() {
        for name in ["EDDF_RWY_guard_emb", "wig-wag lights"] {
            assert_eq!(preset(name), Preset::NotTaxiway(Skip::Guard), "{name}");
        }
        for name in [
            "White_Approach",
            "Runway_Appr_White",
            "rwy-appr-white",
            "runway_Tips_White",
            "red_obs",
            "Komin_level2",
            "Helipad_Light_1",
            "Approach_ILS_EDDL",
            "Approach_ILS_2_Static",
        ] {
            assert_eq!(preset(name), Preset::NotTaxiway(Skip::Approach), "{name}");
        }
        assert_eq!(preset("ini-ILS-hold-short"), Preset::Code(103), "the hold word still comes first");
        assert_eq!(preset("ILS_green"), Preset::Code(105));
        assert_eq!(preset(""), Preset::Undecided);
        assert_eq!(preset("taxi lights"), Preset::Undecided);
    }

    /// A 30 m wide taxi path running east for 200 m, as the geometry helper sees it.
    fn path() -> TaxiGeometry {
        TaxiGeometry::from_segments(vec![((0.0, 0.0), (200.0, 0.0), 15.0)])
    }

    #[test]
    fn geometry_places_unnamed_strings() {
        let g = path();
        assert_eq!(g.classify(&[(20.0, 0.0), (100.0, 0.0)]), Placed::Code(101), "on the centreline");
        assert_eq!(g.classify(&[(20.0, 15.0), (100.0, 15.0)]), Placed::Code(102), "along the edge");
        assert_eq!(g.classify(&[(100.0, -15.0), (100.0, 15.0)]), Placed::Code(103), "across the path");
        // A short stub beside the path, perpendicular to it but not reaching across it, is no hold bar.
        assert_eq!(g.classify(&[(100.0, 16.0), (100.0, 22.0)]), Placed::Code(102), "a stub that does not cross");
        assert_eq!(g.classify(&[(100.0, -3.0), (100.0, 3.0)]), Placed::Code(103), "a bar across the centreline");
        assert_eq!(g.classify(&[(20.0, 100.0), (100.0, 100.0)]), Placed::Far, "far from every path");
        assert_eq!(g.classify(&[(20.0, 8.0), (100.0, 8.0)]), Placed::Code(102), "anything else stays blue");
        assert_eq!(
            TaxiGeometry::from_segments(Vec::new()).classify(&[(0.0, 0.0), (9.0, 0.0)]),
            Placed::Code(102),
            "with no taxi paths nothing is judged"
        );
    }

    fn light_ap(strings: Vec<LightString>) -> Airport {
        Airport {
            datum: LatLon::new(25.0, 55.0),
            taxi_nodes: vec![
                TaxiNode {
                    index: 0,
                    pos: LatLon::new(25.0, 55.0),
                    ..Default::default()
                },
                TaxiNode {
                    index: 1,
                    pos: LatLon::new(25.0, 55.002),
                    ..Default::default()
                },
            ],
            taxi_paths: vec![TaxiPath {
                start: 0,
                end: 1,
                kind: PathKind::Taxi,
                width_m: 30.0,
                ..Default::default()
            }],
            apron_edge_lights: strings,
            ..Default::default()
        }
    }

    #[test]
    fn strings_that_are_not_taxiway_lights_are_dropped_and_counted() {
        let along = |name: &str, dlat: f64| LightString {
            name: name.into(),
            points: vec![LatLon::new(25.0 + dlat, 55.0003), LatLon::new(25.0 + dlat, 55.0015)],
            ..Default::default()
        };
        let ap = light_ap(vec![
            along("EDDF_RWY_guard_emb", 0.0),
            along("White_Approach", 0.0),
            along("", 0.001), // 111 m north of the path
            along("DEFAULT_TAXI_EDGE", 0.00012),
            along("", 0.0),
        ]);
        let mut report = Report::default();
        let mut out = AptAirport::default();
        build(&ap, &Plane::new(ap.datum), &mut out, &mut report);
        assert_eq!(out.lines.len(), 2, "only the edge and the centre string are written");
        assert_eq!(out.lines[0].nodes[0].light, 102, "an edge row named taxi is blue");
        assert_eq!(out.lines[1].nodes[0].light, 101);
        assert_eq!(report.dropped.get("runway guard light strings (not drawn yet)"), Some(&1));
        assert_eq!(report.dropped.get("approach or obstruction light strings"), Some(&1));
        assert_eq!(report.dropped.get("light strings far from any taxiway"), Some(&1));
        assert_eq!(report.converted.get("light strings"), Some(&2));
        assert_eq!(report.converted.get("light lines, code 101 (green centre)"), Some(&1));
        assert_eq!(report.converted.get("light lines, code 102 (blue edge)"), Some(&1));
    }
    #[test]
    fn hold_bars_use_the_runway_hold_code_for_runways_only() {
        let line = |kind, lit, lon: f64| PaintedLine {
            kind,
            lit,
            vertices: vec![LatLon::new(25.0, lon), LatLon::new(25.001, lon)],
            ..Default::default()
        };
        let ap = Airport {
            datum: LatLon::new(25.0, 55.0),
            painted_lines: vec![
                line(PaintedLineKind::HoldShortForward, true, 55.0),
                line(PaintedLineKind::HoldShortBackward, true, 55.001),
                line(PaintedLineKind::HoldShortTaxiway, true, 55.002),
                line(PaintedLineKind::IlsHoldShort, true, 55.003),
                line(PaintedLineKind::HoldShortForward, false, 55.004),
            ],
            ..Default::default()
        };
        let codes: Vec<u8> = run(&ap).lines.iter().map(|l| l.nodes[0].light).collect();
        assert_eq!(codes, vec![104, 104, 103, 105, 0]);
    }

    #[test]
    fn painted_runway_hold_lines_pulse_only_where_they_cross_a_taxi_path() {
        let hold = |a: (f64, f64), b: (f64, f64)| PaintedLine {
            kind: PaintedLineKind::HoldShortBackward,
            lit: true,
            vertices: vec![LatLon::new(a.0, a.1), LatLon::new(b.0, b.1)],
            ..Default::default()
        };
        let mut ap = light_ap(Vec::new());
        ap.painted_lines = vec![
            // Across the 30 m path, 22 m long: a bar.
            hold((24.9999, 55.001), (25.0001, 55.001)),
            // Along the path, 130 m long (Tuwaiq lays such lines): not a bar.
            hold((25.00005, 55.0003), (25.00005, 55.0015)),
            // A short stub along the path: not a bar.
            hold((25.00005, 55.0016), (25.00005, 55.0017)),
        ];
        let codes: Vec<u8> = run(&ap).lines.iter().map(|l| l.nodes[0].light).collect();
        assert_eq!(codes, vec![104, 103, 103]);
    }

    #[test]
    fn an_unlit_painted_line_elsewhere_does_not_suppress_path_lights() {
        let mut ap = Airport {
            datum: LatLon::new(25.0, 55.0),
            taxi_nodes: vec![
                TaxiNode { index: 0, pos: LatLon::new(25.0, 55.0), ..Default::default() },
                TaxiNode { index: 1, pos: LatLon::new(25.001, 55.0), ..Default::default() },
            ],
            taxi_paths: vec![TaxiPath {
                start: 0,
                end: 1,
                kind: PathKind::Taxi,
                centre_line_lit: true,
                ..Default::default()
            }],
            ..Default::default()
        };
        ap.painted_lines.push(PaintedLine {
            kind: PaintedLineKind::Default,
            vertices: vec![LatLon::new(25.01, 55.0), LatLon::new(25.011, 55.0)],
            ..Default::default()
        });
        let out = run(&ap);
        assert!(
            out.lines.iter().any(|line| line.nodes.iter().any(|node| node.light == code::LIGHT_CENTRE)),
            "the painted marking is remote from this path, so its lit path flag remains"
        );
    }

    #[test]
    fn hold_nodes_without_painted_lines_are_runway_holds() {
        let n = |index, lat, kind| TaxiNode {
            index,
            pos: LatLon::new(lat, 55.0),
            kind,
            ..Default::default()
        };
        let ap = Airport {
            datum: LatLon::new(25.0, 55.0),
            taxi_nodes: vec![n(0, 25.0, NodeKind::Normal), n(1, 25.001, NodeKind::HoldShort)],
            taxi_paths: vec![TaxiPath {
                start: 0,
                end: 1,
                kind: PathKind::Taxi,
                width_m: 20.0,
                ..Default::default()
            }],
            ..Default::default()
        };
        let out = run(&ap);
        assert_eq!(out.lines.len(), 1);
        assert_eq!(out.lines[0].nodes[0].light, 104);
    }

    #[test]
    fn lit_path_flags_are_kept_unless_a_lit_line_already_covers_them() {
        // One 200 m taxi path, lit centreline and lit left edge, painted lines elsewhere.
        let mut ap = light_ap(Vec::new());
        ap.taxi_paths[0].centre_line_lit = true;
        ap.taxi_paths[0].left_edge_lit = true;
        ap.painted_lines.push(PaintedLine {
            kind: PaintedLineKind::EdgeSolid,
            vertices: vec![LatLon::new(25.01, 55.0), LatLon::new(25.01, 55.001)],
            ..Default::default()
        });
        let lit_codes = |out: &AptAirport| -> Vec<u8> {
            out.lines
                .iter()
                .filter_map(|l| l.nodes.iter().map(|n| n.light).find(|&c| c != 0))
                .collect()
        };
        let mut report = Report::default();
        let mut out = AptAirport::default();
        build(&ap, &Plane::new(ap.datum), &mut out, &mut report);
        assert_eq!(lit_codes(&out), vec![101, 102], "drawn although the pack has painted lines");
        assert_eq!(report.dropped.get("lit taxiway flags already lit by lines or strings"), None);

        // A lit centre string lying on the path covers the centre flag only.
        ap.apron_edge_lights = vec![LightString {
            name: "ini-green-centre-custom".into(),
            points: vec![LatLon::new(25.0, 55.0), LatLon::new(25.0, 55.002)],
            ..Default::default()
        }];
        let mut report = Report::default();
        let mut out = AptAirport::default();
        build(&ap, &Plane::new(ap.datum), &mut out, &mut report);
        assert_eq!(lit_codes(&out), vec![101, 102], "the string, then the edge flag");
        assert_eq!(out.lines[1].name, "ini-green-centre-custom", "the painted line comes first");
        assert_eq!(report.dropped.get("lit taxiway flags already lit by lines or strings"), Some(&1));
    }
    #[test]
    fn without_painted_lines_an_unmarked_lit_centre_flag_stays_undrawn() {
        let mut ap = light_ap(Vec::new());
        ap.taxi_paths[0].centre_line_lit = true;
        assert!(run(&ap).lines.is_empty(), "as before: no centre marking, no lit centre flag");
        ap.painted_lines.push(PaintedLine {
            kind: PaintedLineKind::EdgeSolid,
            vertices: vec![LatLon::new(25.01, 55.0), LatLon::new(25.01, 55.001)],
            ..Default::default()
        });
        let mut report = Report::default();
        let mut out = AptAirport::default();
        build(&ap, &Plane::new(ap.datum), &mut out, &mut report);
        assert_eq!(report.converted.get("lit taxiway flags"), Some(&1), "with painted lines it is kept");
    }
    // Light preset definitions (PA). The entries are what the BGL's 0x59
    // records hold: kind 1 omni, 2 unidirectional, rgb, the direction across
    // and along the string (-90 / +90), the blink period.
    fn light(kind: u8, rgb: [u8; 3], across: f32, along: f32) -> PresetLight {
        PresetLight { kind, rgb, across, along, period: 0.0, height: 0.0 }
    }
    fn light_up(mut l: PresetLight, height: f32, period: f32) -> PresetLight {
        l.height = height;
        l.period = period;
        l
    }
    const RED: [u8; 3] = [255, 0, 0];
    const AMBER: [u8; 3] = [235, 110, 20];
    const GREEN: [u8; 3] = [21, 232, 121];
    const BLUE: [u8; 3] = [20, 20, 230];
    const WHITE: [u8; 3] = [255, 255, 255];

    fn coded(name: &str, def: &[PresetLight]) -> (u8, bool) {
        match light_code_for_definition(name, def) {
            Defined::Code(c) => (c.code, c.reverse),
            other => panic!("{name}: {other:?}"),
        }
    }

    #[test]
    fn a_definition_picks_the_code_from_colour_and_facing() {
        // Red lights are the stop-bar string whatever the name says (iniBuilds' hold bars, OMDB's ILS bars).
        assert_eq!(coded("ini-hold-short-bar", &[light(2, RED, -90.0, 0.0)]), (106, false));
        assert_eq!(coded("ILS", &[light(2, RED, -90.0, 0.0), light(2, RED, 90.0, 0.0)]), (106, false));
        // Blue is the edge string even when the name says centre (EDDF's Taxiway_center_X).
        assert_eq!(coded("EDDF_Taxiway_center_X", &[light(1, BLUE, 0.0, 1.0)]), (102, false));
        // Green both ways along the string is the centreline.
        assert_eq!(coded("c", &[light(2, GREEN, 0.0, 90.0), light(2, GREEN, 0.0, -90.0)]), (101, false));
        // Green one way and amber the other is the alternating string.
        assert_eq!(coded("c", &[light(2, GREEN, 0.0, -90.0), light(2, AMBER, 0.0, 90.0)]), (105, false));
        // An amber omni preset keeps the amber alternating string (X-Plane has no plain amber one).
        assert_eq!(coded("ESSA_TAXI_Centre_Orange", &[light(1, AMBER, 0.0, 1.0)]), (105, false));
        // Amber toward one side is a hold bar; green or amber toward one end a lead-off string.
        assert_eq!(coded("hold", &[light(2, AMBER, -90.0, 0.0)]), (103, false));
        assert_eq!(coded("ini-exit-orange REV", &[light(2, AMBER, 0.0, -90.0)]), (108, false));
        assert_eq!(coded("ini-exit-green REV", &[light(2, GREEN, 0.0, -90.0)]), (107, false));
        // The one-entry centre preset is a one-way string too.
        assert_eq!(coded("EDDF_Taxiway_center_dir1", &[light(2, GREEN, 0.0, -90.0)]), (107, false));
    }

    #[test]
    fn a_positive_direction_reverses_the_string_and_a_negative_one_keeps_it() {
        // Convention established from the packs: a negative direction lights the
        // right of the string (hold bars: the runway lies on the left) or toward
        // its first node (lead-off strings run away from the runway); X-Plane
        // lights 103/104 to the right and 107/108 the same way.
        assert_eq!(coded("hold", &[light(2, AMBER, 90.0, 0.0)]), (103, true));
        assert_eq!(coded("ini-exit-green", &[light(2, GREEN, 0.0, 90.0)]), (107, true));
        assert_eq!(coded("ini-exit-orange", &[light(2, AMBER, 0.0, 90.0)]), (108, true));
        // The filler 1 in the along slot of a hold bar does not turn it into an along light.
        assert_eq!(coded("hold", &[light(2, AMBER, 90.0, 1.0)]), (103, true));
        // Two-sided and omni lights never reverse.
        assert!(!coded("c", &[light(2, GREEN, 0.0, 90.0), light(2, GREEN, 0.0, -90.0)]).1);
    }

    #[test]
    fn the_direction_is_a_vector_whose_magnitude_does_not_matter() {
        // OMDB's "Center Lights": one unidirectional entry aimed along the string with
        // a unit vector (0, 0.2, 1); the +90 twin is a REV string. Both are one-way.
        assert_eq!(coded("Center Lights", &[light(2, GREEN, 0.0, 1.0)]), (107, true));
        assert_eq!(coded("Center Lights REV", &[light(2, GREEN, 0.0, -1.0)]), (107, false));
        assert_eq!(coded("x", &[light(2, GREEN, 0.0, 90.0)]), (107, true));
        // Across with a small vector is across too (amber: a hold bar).
        assert_eq!(coded("hold", &[light(2, AMBER, 1.0, 0.0)]), (103, true));
        // EDDL's two-sided centreline: entries (0, 0, -1) and (0, 0, +1) are both ways.
        assert_eq!(coded("Centerline_Green_Doubeside_EDDL", &[light(2, GREEN, 0.0, -1.0), light(2, GREEN, 0.0, 1.0)]), (101, false));
        // A unidirectional entry with no direction at all faces every way.
        assert_eq!(coded("x", &[light(2, GREEN, 0.0, 0.0)]), (101, false));
    }

    #[test]
    fn white_and_undecoded_definitions_fall_back_to_the_name() {
        let white = [light(2, WHITE, -90.0, 0.0), light(2, WHITE, 90.0, 0.0)];
        assert_eq!(light_code_for_definition("ini-ILS-hold-short", &white), Defined::NoCode);
        assert_eq!(light_code_for_definition("x", &[light(3, GREEN, 0.0, 0.0)]), Defined::Unknown);
        assert_eq!(light_code_for_definition("x", &[]), Defined::Unknown);
    }

    fn string_with(name: &str, def: Option<Vec<PresetLight>>) -> LightString {
        LightString {
            name: name.into(),
            points: vec![LatLon::new(25.0, 55.0), LatLon::new(25.0, 55.001)],
            preset: def,
            ..Default::default()
        }
    }

    #[test]
    fn a_string_with_a_definition_is_coded_from_it_and_reversed_when_needed() {
        let ap = Airport {
            datum: LatLon::new(25.0, 55.0),
            apron_edge_lights: vec![string_with("ini-hold-short-bar REV", Some(vec![light(2, RED, 90.0, 0.0)]))],
            ..Default::default()
        };
        let mut report = Report::default();
        let mut out = AptAirport::default();
        build(&ap, &Plane::new(ap.datum), &mut out, &mut report);
        assert_eq!(out.lines[0].nodes[0].light, 106, "the name rule says 103, the definition says red");
        assert_eq!(report.converted.get("light strings coded from the preset definition"), Some(&1));
        assert_eq!(report.converted.get("light strings coded from the preset name"), None);

        let ap = Airport {
            datum: LatLon::new(25.0, 55.0),
            apron_edge_lights: vec![string_with("ini-exit-green", Some(vec![light(2, GREEN, 0.0, 90.0)]))],
            ..Default::default()
        };
        let out = run(&ap);
        assert_eq!(out.lines[0].nodes[0].light, 107);
        assert!(out.lines[0].nodes[0].lon > out.lines[0].nodes[1].lon, "positive direction: the nodes run the other way");
        let ap = Airport {
            datum: LatLon::new(25.0, 55.0),
            apron_edge_lights: vec![string_with("ini-exit-green REV", Some(vec![light(2, GREEN, 0.0, -90.0)]))],
            ..Default::default()
        };
        let out = run(&ap);
        assert!(out.lines[0].nodes[0].lon < out.lines[0].nodes[1].lon, "negative direction: the order is kept");
    }

    #[test]
    fn a_string_without_a_definition_takes_the_name_rule() {
        let ap = Airport {
            datum: LatLon::new(25.0, 55.0),
            apron_edge_lights: vec![string_with("ini-hold-short-bar REV", None)],
            ..Default::default()
        };
        let mut report = Report::default();
        let mut out = AptAirport::default();
        build(&ap, &Plane::new(ap.datum), &mut out, &mut report);
        assert_eq!(out.lines[0].nodes[0].light, 103);
        assert!(out.lines[0].nodes[0].lon < out.lines[0].nodes[1].lon, "no definition, no reversal");
        assert_eq!(report.converted.get("light strings coded from the preset name"), Some(&1));
    }

    #[test]
    fn a_guard_string_is_drawn_only_when_its_definition_says_steady_red() {
        let guard = |def| Airport {
            datum: LatLon::new(25.0, 55.0),
            apron_edge_lights: vec![string_with("EDDF_RWY_guard_emb", def)],
            ..Default::default()
        };
        assert_eq!(run(&guard(Some(vec![light(2, RED, 90.0, 0.0)]))).lines[0].nodes[0].light, 106);
        assert!(run(&guard(Some(vec![light(2, AMBER, 90.0, 0.0)]))).lines.is_empty(), "amber guard lights stay dropped");
        assert!(run(&guard(None)).lines.is_empty(), "without a definition the name rule drops it");
    }

    #[test]
    fn a_guard_string_that_blinks_stays_dropped() {
        let guard = |period| Airport {
            datum: LatLon::new(25.0, 55.0),
            apron_edge_lights: vec![string_with(
                "EDDF_RWY_guard_emb",
                Some(vec![light_up(light(2, RED, 90.0, 0.0), 0.0, period)]),
            )],
            ..Default::default()
        };
        assert_eq!(run(&guard(0.0)).lines[0].nodes[0].light, 106, "steady red is drawn");
        assert!(run(&guard(3.0)).lines.is_empty(), "a red guard light with a period of 3 s is a wig-wag, not drawn");
    }

    #[test]
    fn a_string_whose_lights_are_all_high_up_is_dropped_as_an_obstruction_light() {
        // Warsaw's building lights sit 67-234 m up; the lights of every taxiway,
        // edge and bridge preset sit at 7.8 m or less.
        let high = |h| Airport {
            datum: LatLon::new(25.0, 55.0),
            apron_edge_lights: vec![string_with("Varsflash1", Some(vec![light_up(light(1, RED, 0.0, 0.0), h, 2.5)]))],
            ..Default::default()
        };
        let mut report = Report::default();
        let mut out = AptAirport::default();
        build(&high(96.0), &Plane::new(LatLon::new(25.0, 55.0)), &mut out, &mut report);
        assert!(out.lines.is_empty(), "a red omni definition at 96 m is dropped");
        assert_eq!(report.dropped.get("approach or obstruction light strings"), Some(&1));
        assert_eq!(run(&high(7.8)).lines[0].nodes[0].light, 106, "a bridge-height light is a string");
        // One light at ground level keeps the string.
        let mixed = Airport {
            datum: LatLon::new(25.0, 55.0),
            apron_edge_lights: vec![string_with(
                "x",
                Some(vec![light_up(light(1, BLUE, 0.0, 0.0), 40.0, 0.0), light(1, BLUE, 0.0, 0.0)]),
            )],
            ..Default::default()
        };
        assert_eq!(run(&mixed).lines[0].nodes[0].light, 102);
    }

    #[test]
    fn obstruction_and_approach_names_stay_out_whatever_the_definition_says() {
        let ap = Airport {
            datum: LatLon::new(25.0, 55.0),
            apron_edge_lights: vec![
                string_with("EDDF_Obst_TWR_flash_red", Some(vec![light(1, RED, 0.0, 1.0)])),
                string_with("Approach_ILS_EDDL", Some(vec![light(2, AMBER, 0.0, 0.0)])),
            ],
            ..Default::default()
        };
        assert!(run(&ap).lines.is_empty());
    }

    #[test]
    fn a_white_definition_keeps_the_names_code_and_is_counted() {
        let ap = Airport {
            datum: LatLon::new(25.0, 55.0),
            apron_edge_lights: vec![string_with(
                "ini-ILS-hold-short",
                Some(vec![light(2, WHITE, -90.0, 0.0), light(2, WHITE, 90.0, 0.0)]),
            )],
            ..Default::default()
        };
        let mut report = Report::default();
        let mut out = AptAirport::default();
        build(&ap, &Plane::new(ap.datum), &mut out, &mut report);
        assert_eq!(out.lines[0].nodes[0].light, 103);
        assert_eq!(
            report.converted.get("light strings whose preset colour has no apt.dat code (named instead)"),
            Some(&1)
        );
    }

    // Flush stop bars (task L): an MSFS stop bar whose preset lights lie
    // flush in the pavement is written as inset light objects, not as the
    // code 106 string X-Plane draws as elevated units beside it.
    const FLUSH: f32 = 0.01;

    fn flush(mut l: PresetLight) -> PresetLight {
        l.height = FLUSH;
        l
    }

    /// A string from (25.0, 55.0) a few metres north, with `spacing` metres between lights.
    fn north_bar(name: &str, def: Option<Vec<PresetLight>>, spacing: f32) -> LightString {
        LightString { spacing, ..string_with_points(name, def, [(25.0, 55.0), (25.0003, 55.0)]) }
    }

    fn string_with_points(name: &str, def: Option<Vec<PresetLight>>, pts: [(f64, f64); 2]) -> LightString {
        LightString {
            name: name.into(),
            points: pts.iter().map(|&(lat, lon)| LatLon::new(lat, lon)).collect(),
            preset: def,
            ..Default::default()
        }
    }

    fn airport_of(strings: Vec<LightString>) -> Airport {
        Airport { datum: LatLon::new(25.0, 55.0), apron_edge_lights: strings, ..Default::default() }
    }

    fn lit(out: &AptAirport) -> Vec<u8> {
        // A node's code lights the segment that starts there; the last node of an open string starts none.
        out.lines.iter().filter_map(|f| f.nodes[..f.nodes.len() - 1].iter().map(|n| n.light).find(|&l| l != 0)).collect()
    }

    fn built(ap: &Airport, inset: bool) -> (AptAirport, Report) {
        let (mut out, mut report) = (AptAirport::default(), Report::default());
        build_with(ap, &Plane::new(ap.datum), &mut out, &mut report, inset, false);
        (out, report)
    }

    fn stripe_line(strip: Option<crate::texture::linestrip::LineStrip>, lit: bool, pts: Vec<LatLon>) -> PaintedLine {
        PaintedLine { kind: PaintedLineKind::HoldShortBackward, lit, vertices: pts, strip, ..Default::default() }
    }

    fn stripes_airport() -> Airport {
        use crate::texture::linestrip::LineStrip::WhiteRedWhite;
        let open = vec![LatLon::new(25.0, 55.0), LatLon::new(25.001, 55.0)];
        let ring = vec![LatLon::new(25.0, 55.1), LatLon::new(25.001, 55.1), LatLon::new(25.001, 55.101), LatLon::new(25.0, 55.1)];
        Airport {
            datum: LatLon::new(25.0, 55.0),
            painted_lines: vec![
                stripe_line(Some(WhiteRedWhite), false, open.clone()),
                stripe_line(Some(WhiteRedWhite), false, ring),
                stripe_line(None, false, vec![LatLon::new(25.0, 55.2), LatLon::new(25.001, 55.2)]),
                stripe_line(Some(WhiteRedWhite), true, vec![LatLon::new(25.0, 55.3), LatLon::new(25.001, 55.3)]),
            ],
            ..Default::default()
        }
    }

    #[test]
    fn all_msfs_painted_lines_are_dsf_lines_and_no_120_row_only_when_asked() {
        let ap = stripes_airport();
        let dsf = dsf_lines(&ap);
        assert_eq!(dsf.len(), 4, "every valid MSFS painted line is routed");
        assert_eq!((dsf[0].closed, dsf[0].points.len()), (false, 2));
        assert_eq!((dsf[1].closed, dsf[1].points.len()), (true, 3), "the repeated closing point is dropped");
        let (mut out, mut report) = (AptAirport::default(), Report::default());
        build_with(&ap, &Plane::new(ap.datum), &mut out, &mut report, false, true);
        assert_eq!(out.lines.len(), 1, "only the lit line keeps a row: {:?}", out.lines);
        assert_eq!(report.converted.get("MSFS painted lines left out of apt.dat (written as custom DSF lines)"), Some(&3));
        let lit_row = out.lines.iter().find(|f| f.nodes.iter().any(|n| n.light != 0)).expect("the lit row stays");
        assert!(lit_row.nodes.iter().all(|n| n.line == 0), "its row is line code 0 with the lights");
        // Without the DSF (no objects, or a merge) every line stays an apt.dat row.
        let (off, _) = built(&ap, false);
        assert_eq!(off.lines.len(), 4);
    }

    #[test]
    fn a_lit_strip_line_darkened_off_the_taxiways_is_routed_and_its_row_goes() {
        // The OMDB path: lit, then left unlit (no taxiway beside it), then routed.
        let mut ap = r1_ap(PathKind::Vehicle);
        let mut line = r1_line(PaintedLineKind::HoldShortBackward, 15.0);
        line.strip = Some(crate::texture::linestrip::LineStrip::WhiteRedWhite);
        ap.painted_lines = vec![line];
        assert_eq!(dsf_lines(&ap).len(), 1);
        let (mut out, mut report) = (AptAirport::default(), Report::default());
        build_with(&ap, &Plane::new(ap.datum), &mut out, &mut report, true, true);
        assert_eq!(report.dropped.get(NO_TAXIWAY), Some(&1), "it was darkened");
        assert!(out.lines.is_empty(), "no light, so no row: {:?}", out.lines);
        let (out, _) = built(&ap, true);
        assert_eq!(out.lines.len(), 1, "without the DSF the row stays");
    }

    #[test]
    fn a_dsf_line_merges_points_under_a_centimetre_and_needs_two_distinct_points() {
        let p = |lat: f64, lon: f64| LatLon::new(lat, lon);
        let line = |v: Vec<LatLon>| PaintedLine { vertices: v, ..Default::default() };
        let l = dsf_line(&line(vec![p(25.0, 55.0), p(25.0 + 1e-9, 55.0), p(25.001, 55.0)])).unwrap();
        assert_eq!(l.points.len(), 2, "the point 0.1 mm on is merged");
        assert!(dsf_line(&line(vec![p(25.0, 55.0), p(25.0 + 1e-9, 55.0)])).is_none());
        assert!(dsf_line(&line(vec![p(25.0, 55.0)])).is_none());
    }

    fn stop_red(across: f32) -> Vec<PresetLight> {
        vec![flush(light(2, RED, across, 0.0))]
    }

    #[test]
    fn a_flush_red_string_gives_inset_lights_at_the_spacing_and_no_106_row() {
        let ap = airport_of(vec![north_bar("Stop Bar Lights", Some(stop_red(-90.0)), 3.0)]);
        let (out, report) = built(&ap, true);
        assert!(lit(&out).is_empty(), "no light string is written: {:?}", lit(&out));
        assert_eq!(report.converted.get("flush stop bars written as inset light objects"), Some(&1));
        let plane = Plane::new(ap.datum);
        let lights = stop_bar_lights(&ap, &plane);
        let length = plane.to_xy(ap.apron_edge_lights[0].points[1]).1;
        let want = (length / 3.0).floor() as usize + 1;
        assert_eq!(lights.len(), want, "one light every 3 m from the first node, over {length:.2} m");
        for (k, l) in lights.iter().enumerate() {
            let (x, y) = plane.to_xy(LatLon::new(l.lat, l.lon));
            assert!(x.abs() < 0.01 && (y - 3.0 * k as f64).abs() < 0.01, "light {k} at ({x:.3}, {y:.3})");
        }
        // Going north with a negative direction across: lit to the right, east; +Z turned east is heading 270.
        assert!(lights.iter().all(|l| (l.heading - 270.0).abs() < 1e-6), "{lights:?}");
    }

    #[test]
    fn the_inset_lights_turn_toward_the_lit_side() {
        let heading = |def: Vec<PresetLight>, pts: [(f64, f64); 2]| {
            let ap = airport_of(vec![LightString {
                spacing: 5.0,
                ..string_with_points("Stop Bar Lights", Some(def), pts)
            }]);
            let lights = stop_bar_lights(&ap, &Plane::new(ap.datum));
            assert!(!lights.is_empty());
            lights[0].heading
        };
        let north = [(25.0, 55.0), (25.0003, 55.0)];
        let east = [(25.0, 55.0), (25.0, 55.0003)];
        let across = |a: f32| vec![flush(light(2, RED, a, 0.0))];
        let along = |a: f32| vec![flush(light(2, RED, 0.0, a))];
        // The lit side on each side of a string running north: right is east, left west.
        assert!((heading(across(-90.0), north) - 270.0).abs() < 1e-6, "right of a northbound string");
        assert!((heading(across(90.0), north) - 90.0).abs() < 1e-6, "left of a northbound string");
        // Running east: right is south, left north.
        assert!(heading(across(-90.0), east).abs() < 1e-6, "right of an eastbound string");
        assert!((heading(across(90.0), east) - 180.0).abs() < 1e-6, "left of an eastbound string");
        // Along: a negative direction lights toward the first node, a positive one toward the last.
        assert!(heading(along(-90.0), north).abs() < 1e-6, "toward the first node, south");
        assert!((heading(along(90.0), north) - 180.0).abs() < 1e-6, "toward the last node, north");
        // An omnidirectional light is lit to the right, as X-Plane lights its strings.
        assert!((heading(vec![flush(light(1, RED, 0.0, 0.0))], north) - 270.0).abs() < 1e-6);
    }

    #[test]
    fn an_elevated_red_string_keeps_code_106() {
        let elevated = vec![light_up(light(2, RED, -90.0, 0.0), 0.7, 0.0)];
        let ap = airport_of(vec![north_bar("Stop Bar Lights", Some(elevated), 3.0)]);
        let (out, _) = built(&ap, true);
        assert_eq!(lit(&out), vec![106]);
        assert!(stop_bar_lights(&ap, &Plane::new(ap.datum)).is_empty());
    }

    #[test]
    fn a_flush_blue_string_keeps_its_code() {
        let ap = airport_of(vec![north_bar("Edge", Some(vec![flush(light(1, BLUE, 0.0, 1.0))]), 3.0)]);
        let (out, _) = built(&ap, true);
        assert_eq!(lit(&out), vec![102], "there is no blue inset kind");
        assert!(stop_bar_lights(&ap, &Plane::new(ap.datum)).is_empty());
    }

    #[test]
    fn a_flush_stop_bar_is_kept_with_objects_off_and_with_no_spacing() {
        let ap = airport_of(vec![north_bar("Stop Bar Lights", Some(stop_red(-90.0)), 3.0)]);
        assert_eq!(lit(&built(&ap, false).0), vec![106], "inset lights are off: the row stays");
        let mut out = AptAirport::default();
        build(&ap, &Plane::new(ap.datum), &mut out, &mut Report::default());
        assert_eq!(lit(&out), vec![106], "build() keeps the row");
        let unspaced = airport_of(vec![north_bar("Stop Bar Lights", Some(stop_red(-90.0)), 0.0)]);
        assert_eq!(lit(&built(&unspaced, true).0), vec![106], "a bar with no spacing cannot be placed");
        assert!(stop_bar_lights(&unspaced, &Plane::new(unspaced.datum)).is_empty());
        // No definition at all: the height is unknown, so it is not flush.
        let named = airport_of(vec![north_bar("Stop Bar Lights", None, 3.0)]);
        assert_eq!(lit(&built(&named, true).0), vec![106]);
    }

    #[test]
    fn a_hold_string_on_a_flush_stop_bar_stays_dark() {
        let hold = north_bar("hold", Some(vec![light(2, AMBER, -90.0, 0.0)]), 3.0);
        let ap = airport_of(vec![hold.clone(), north_bar("Stop Bar Lights", Some(stop_red(-90.0)), 3.0)]);
        // Without the inset lights the 106 row wins the stacking pass over the 103.
        let (before, _) = built(&ap, false);
        assert_eq!(lit(&before), vec![106]);
        let (after, report) = built(&ap, true);
        assert!(lit(&after).is_empty(), "the hold string is dark under the flush bar: {:?}", lit(&after));
        assert_eq!(after.lines.len(), 1, "the dark hold string is still a feature, the bar is gone");
        assert_eq!(after.lines[0].nodes[0].light, 0);
        assert_eq!(report.dropped.get("light segments lying on another light string"), Some(&1));
        // Written first or last, the same.
        let ap = airport_of(vec![north_bar("Stop Bar Lights", Some(stop_red(-90.0)), 3.0), hold]);
        assert!(lit(&built(&ap, true).0).is_empty());
    }

    #[test]
    fn two_stop_bars_on_each_other_get_one_row_of_inset_lights() {
        let one = north_bar("Stop Bar Lights", Some(stop_red(-90.0)), 3.0);
        let plane = Plane::new(LatLon::new(25.0, 55.0));
        let alone = stop_bar_lights(&airport_of(vec![one.clone()]), &plane);
        let twice = stop_bar_lights(&airport_of(vec![one.clone(), one]), &plane);
        assert_eq!(twice, alone, "the coincident copy is dark");
    }

    // ---- Tarmac look 3, R1: lit painted lines light only taxi and runway geometry ----

    /// A 200 m path of `kind` along latitude 25 (30 m wide, half width 15 m), and a
    /// Taxi path 1 km north so the airport has taxi geometry to judge against.
    fn r1_ap(kind: PathKind) -> Airport {
        let node = |index, lat, lon| TaxiNode {
            index,
            pos: LatLon::new(lat, lon),
            ..Default::default()
        };
        let path = |start, end, kind| TaxiPath {
            start,
            end,
            kind,
            width_m: 30.0,
            ..Default::default()
        };
        Airport {
            datum: LatLon::new(25.0, 55.0),
            taxi_nodes: vec![
                node(0, 25.0, 55.0),
                node(1, 25.0, 55.002),
                node(2, 25.01, 55.0),
                node(3, 25.01, 55.002),
            ],
            taxi_paths: vec![path(0, 1, kind), path(2, 3, PathKind::Taxi)],
            ..Default::default()
        }
    }

    /// A lit line parallel to the r1_ap path, `off_m` metres north of it.
    fn r1_line(kind: PaintedLineKind, off_m: f64) -> PaintedLine {
        let lat = 25.0 + off_m / 111_320.0;
        PaintedLine {
            kind,
            lit: true,
            vertices: vec![LatLon::new(lat, 55.0003), LatLon::new(lat, 55.0015)],
            ..Default::default()
        }
    }

    fn r1_light(ap: &Airport, report: &mut Report) -> u8 {
        let mut out = AptAirport::default();
        build(ap, &Plane::new(ap.datum), &mut out, report);
        out.lines[0].nodes[0].light
    }

    #[test]
    fn r1_a_lit_edge_line_on_a_vehicle_path_gets_no_light() {
        let mut ap = r1_ap(PathKind::Vehicle);
        ap.painted_lines = vec![r1_line(PaintedLineKind::EdgeSolid, 15.0)];
        let mut report = Report::default();
        assert_eq!(r1_light(&ap, &mut report), 0);
        assert_eq!(report.dropped.get(NO_TAXIWAY), Some(&1));
        assert!(report.dropped.get(NO_TAXIWAY_M).is_some_and(|&m| (100..140).contains(&m)));
    }

    #[test]
    fn r1_a_path_kind_taxiway_counts_as_taxi_geometry() {
        let mut ap = r1_ap(PathKind::Path);
        ap.painted_lines = vec![r1_line(PaintedLineKind::EdgeSolid, 15.0)];
        assert_eq!(r1_light(&ap, &mut Report::default()), 102);
        ap.painted_lines = vec![r1_line(PaintedLineKind::EdgeSolid, 30.0)];
        assert_eq!(r1_light(&ap, &mut Report::default()), 0, "two half widths off");
    }

    #[test]
    fn r1_a_material_that_names_a_centreline_sets_the_role() {
        let mut ap = r1_ap(PathKind::Path);
        let mut hold = r1_line(PaintedLineKind::HoldShortForward, 0.5);
        hold.material_name = Some("INI_LINES_CENTERLINEC".into());
        ap.painted_lines = vec![hold];
        let mut out = AptAirport::default();
        build(&ap, &Plane::new(ap.datum), &mut out, &mut Report::default());
        assert_eq!(out.lines[0].nodes[0].line, 1, "the paint is a centre line");
        assert_eq!(out.lines[0].nodes[0].light, 101, "the light is a centre light");
        // Without the material the kind decides: a hold line along the path is a steady hold light.
        ap.painted_lines[0].material_name = None;
        assert_eq!(r1_light(&ap, &mut Report::default()), 103);
    }

    #[test]
    fn r1_a_string_across_a_line_does_not_take_its_lights() {
        let mut ap = r1_ap(PathKind::Taxi);
        ap.painted_lines = vec![r1_line(PaintedLineKind::EdgeSolid, 15.0)];
        // A zigzag of steep teeth: every point of the line is within 2.5 m of it, none is along it.
        let teeth: Vec<LatLon> = (0..=120)
            .map(|k| {
                let off = if k % 2 == 0 { 14.0 } else { 17.0 };
                LatLon::new(25.0 + off / 111_320.0, 55.0003 + k as f64 * 0.00001)
            })
            .collect();
        ap.apron_edge_lights = vec![LightString {
            name: "ini-blue-edge".into(),
            points: teeth,
            ..Default::default()
        }];
        let mut report = Report::default();
        let mut out = AptAirport::default();
        build(&ap, &Plane::new(ap.datum), &mut out, &mut report);
        assert_eq!(out.lines.len(), 2, "the string is written");
        assert_eq!(out.lines[1].nodes[0].light, 102, "and lit");
        assert_eq!(out.lines[0].nodes[0].light, 102, "a crossing string is no duplicate");
        assert_eq!(report.dropped.get(HANDED_TO_STRING), None);
    }

    #[test]
    fn r1_a_duplicate_off_geometry_counts_as_handed_not_as_off_geometry() {
        let mut ap = r1_ap(PathKind::Vehicle);
        ap.painted_lines = vec![r1_line(PaintedLineKind::EdgeSolid, 15.0)];
        let lat = 25.0 + 15.5 / 111_320.0;
        ap.apron_edge_lights = vec![LightString {
            name: "ini-blue-edge".into(),
            points: vec![LatLon::new(lat, 55.0003), LatLon::new(lat, 55.0015)],
            ..Default::default()
        }];
        let mut report = Report::default();
        let mut out = AptAirport::default();
        build(&ap, &Plane::new(ap.datum), &mut out, &mut report);
        assert_eq!(out.lines[0].nodes[0].light, 0);
        assert_eq!(report.dropped.get(HANDED_TO_STRING), Some(&1));
        assert_eq!(report.dropped.get(NO_TAXIWAY), None);
    }

    #[test]
    fn r1_the_same_line_beside_a_taxi_path_gets_the_edge_light() {
        let mut ap = r1_ap(PathKind::Taxi);
        ap.painted_lines = vec![r1_line(PaintedLineKind::EdgeSolid, 15.0)];
        assert_eq!(r1_light(&ap, &mut Report::default()), 102);
        // 1.05 half widths from the centreline stays lit.
        ap.painted_lines = vec![r1_line(PaintedLineKind::EdgeSolid, 15.75)];
        assert_eq!(r1_light(&ap, &mut Report::default()), 102);
        // 2 half widths does not.
        ap.painted_lines = vec![r1_line(PaintedLineKind::EdgeSolid, 30.0)];
        assert_eq!(r1_light(&ap, &mut Report::default()), 0);
    }

    #[test]
    fn r1_the_code_comes_from_the_line_kind_not_the_material() {
        let mut ap = r1_ap(PathKind::Taxi);
        let mut white = r1_line(PaintedLineKind::EdgeSolid, 15.0);
        white.material_name = Some("INI_White_Lines".into());
        ap.painted_lines = vec![white];
        let mut out = AptAirport::default();
        build(&ap, &Plane::new(ap.datum), &mut out, &mut Report::default());
        assert_eq!(out.lines[0].nodes[0].line, 20, "the paint keeps the material's white line");
        assert_eq!(out.lines[0].nodes[0].light, 102, "the light follows the kind: an edge");
    }

    #[test]
    fn r1_hold_styles_and_bars_beside_a_taxi_path() {
        let mut ap = r1_ap(PathKind::Taxi);
        ap.painted_lines = vec![r1_line(PaintedLineKind::HoldShortTaxiway, 10.0)];
        assert_eq!(r1_light(&ap, &mut Report::default()), 103);
        // A runway hold bar across the path: 22 m long, pulsating.
        ap.painted_lines = vec![PaintedLine {
            kind: PaintedLineKind::HoldShortForward,
            lit: true,
            vertices: vec![LatLon::new(24.9999, 55.001), LatLon::new(25.0001, 55.001)],
            ..Default::default()
        }];
        assert_eq!(r1_light(&ap, &mut Report::default()), 104);
    }

    #[test]
    fn r1_a_lit_line_beside_a_runway_path_is_a_centre_light() {
        let mut ap = r1_ap(PathKind::Runway);
        ap.painted_lines = vec![r1_line(PaintedLineKind::Default, 2.0)];
        assert_eq!(r1_light(&ap, &mut Report::default()), 101);
    }

    #[test]
    fn r1_blue_edge_lights_are_never_kept_on_runway_geometry() {
        let mut ap = r1_ap(PathKind::Runway);
        ap.painted_lines = vec![r1_line(PaintedLineKind::EdgeSolid, 15.0)];
        assert_eq!(r1_light(&ap, &mut Report::default()), 0,
            "blue taxiway-edge light code 102 must not be used along a runway");

        // The runway record itself must also suppress blue edge lights when
        // the taxi-path network has no PathKind::Runway segment.
        let mut ap = r1_ap(PathKind::Vehicle);
        ap.runways = vec![crate::model::Runway {
            centre: LatLon::new(25.0, 55.001),
            heading_true: 90.0,
            length_m: 180.0,
            width_m: 30.0,
            ..Default::default()
        }];
        ap.painted_lines = vec![r1_line(PaintedLineKind::EdgeSolid, 15.0)];
        assert_eq!(r1_light(&ap, &mut Report::default()), 0,
            "a runway record must block blue edge lights without a runway taxi-path edge");
    }

    #[test]
    fn blue_light_strings_on_runways_are_dropped_but_taxiway_blue_is_kept() {
        let mut ap = r1_ap(PathKind::Vehicle);
        ap.runways = vec![crate::model::Runway {
            centre: LatLon::new(25.0, 55.001),
            heading_true: 90.0,
            length_m: 180.0,
            width_m: 30.0,
            ..Default::default()
        }];
        ap.apron_edge_lights = vec![LightString {
            name: "ini-blue-edge".into(),
            points: vec![LatLon::new(25.0, 55.0003), LatLon::new(25.0, 55.0017)],
            ..Default::default()
        }];
        let mut out = AptAirport::default();
        let mut report = Report::default();
        build(&ap, &Plane::new(ap.datum), &mut out, &mut report);
        assert!(!out.lines.iter().any(|line| line.nodes.iter().any(|node| node.light == 102)),
            "an explicitly blue preset string on the runway must not render as a blue runway light");
        assert_eq!(report.dropped.get("blue taxiway-edge light strings on runway"), Some(&1));

        let mut outside = ap.clone();
        outside.apron_edge_lights[0].points = vec![
            LatLon::new(25.0 + 25.0 / 111_320.0, 55.0003),
            LatLon::new(25.0 + 25.0 / 111_320.0, 55.0017),
        ];
        let mut out = AptAirport::default();
        build(&outside, &Plane::new(outside.datum), &mut out, &mut Report::default());
        assert!(out.lines.iter().any(|line| line.nodes.iter().any(|node| node.light == 102)),
            "blue taxiway-edge lighting outside the runway footprint must remain blue");
    }

    #[test]
    fn blue_runway_lights_are_removed_from_final_features_but_taxiway_blue_is_kept() {
        let plane = Plane::new(LatLon::new(25.0, 55.0));
        let runways = vec![crate::model::Runway {
            centre: LatLon::new(25.0, 55.001),
            heading_true: 90.0,
            length_m: 180.0,
            width_m: 30.0,
            ..Default::default()
        }];
        // This is a path-generated (not apron-string) blue edge row on the
        // runway shoulder. The final pass must catch every output source.
        let mut lines = vec![feature("path edge", &[
            LatLon::new(25.0, 55.0003), LatLon::new(25.0, 55.0017),
        ], 0, code::LIGHT_EDGE).unwrap()];
        assert_eq!(suppress_blue_lights_on_runways(&mut lines, &runways, &plane), 1);
        assert!(lines[0].nodes.iter().all(|node| node.light == 0));

        let mut taxiway = vec![feature("taxi edge", &[
            LatLon::new(25.0005, 55.0003), LatLon::new(25.0005, 55.0017),
        ], 0, code::LIGHT_EDGE).unwrap()];
        assert_eq!(suppress_blue_lights_on_runways(&mut taxiway, &runways, &plane), 0);
        assert!(taxiway[0].nodes.iter().all(|node| node.light == code::LIGHT_EDGE));
    }

    #[test]
    fn r1_along_a_parking_path_only_a_centre_kind_line_keeps_its_light() {
        let mut ap = r1_ap(PathKind::Parking);
        ap.painted_lines = vec![r1_line(PaintedLineKind::Default, 1.0)];
        assert_eq!(r1_light(&ap, &mut Report::default()), 101, "a lead-in line");
        ap.painted_lines = vec![r1_line(PaintedLineKind::EdgeSolid, 14.0)];
        assert_eq!(r1_light(&ap, &mut Report::default()), 0, "a stand box edge");
        ap.painted_lines = vec![r1_line(PaintedLineKind::HoldShortTaxiway, 10.0)];
        assert_eq!(r1_light(&ap, &mut Report::default()), 0, "a stand box hold line");
    }

    #[test]
    fn r1_an_airport_without_taxi_or_runway_paths_keeps_the_old_rule() {
        let mut ap = r1_ap(PathKind::Vehicle);
        ap.taxi_paths.truncate(1);
        ap.painted_lines = vec![r1_line(PaintedLineKind::EdgeSolid, 15.0)];
        assert_eq!(r1_light(&ap, &mut Report::default()), 102);
        let mut none = r1_ap(PathKind::Parking);
        none.taxi_paths.truncate(1);
        none.painted_lines = vec![r1_line(PaintedLineKind::EdgeSolid, 15.0)];
        assert_eq!(r1_light(&none, &mut Report::default()), 102);
    }

    #[test]
    fn paintedline_path_type_exports_its_marking_centreline() {
        let mut ap = r1_ap(PathKind::PaintedLine);
        ap.taxi_paths[0].centre_line = true;
        ap.taxi_paths[1].centre_line = false;

        let mut out = AptAirport::default();
        build(&ap, &Plane::new(ap.datum), &mut out, &mut Report::default());
        assert_eq!(out.lines.len(), 1);
        assert_eq!(out.lines[0].nodes[0].line, code::CENTRE);
    }

    #[test]
    fn closed_vehicle_and_road_path_markings_are_not_discarded() {
        for (kind, expected_style) in [
            (PathKind::Closed, code::CENTRE),
            (PathKind::Vehicle, code::WHITE_BROKEN),
            (PathKind::Road, code::WHITE_BROKEN),
        ] {
            let mut ap = r1_ap(kind);
            ap.taxi_paths[0].centre_line = true;
            ap.taxi_paths[1].centre_line = false;
            let mut out = AptAirport::default();
            build(&ap, &Plane::new(ap.datum), &mut out, &mut Report::default());
            assert_eq!(out.lines.len(), 1, "{kind:?} path centreline should be emitted");
            assert_eq!(out.lines[0].nodes[0].line, expected_style);
        }
    }

    #[test]
    fn parking_path_uses_the_taxi_parking_node_as_its_line_endpoint() {
        let mut ap = r1_ap(PathKind::Parking);
        ap.taxi_nodes.push(TaxiNode {
            index: 4,
            pos: LatLon::new(25.0001, 55.001),
            kind: NodeKind::Parking,
            ..Default::default()
        });
        ap.taxi_paths[0].end = 4;
        ap.taxi_paths[0].centre_line = true;
        ap.taxi_paths[1].centre_line = false;

        let mut out = AptAirport::default();
        build(&ap, &Plane::new(ap.datum), &mut out, &mut Report::default());
        assert_eq!(out.lines.len(), 1, "parking lead-in centreline should be retained");
        assert!((out.lines[0].nodes[1].lat - 25.0001).abs() < 1e-8);
        assert!((out.lines[0].nodes[1].lon - 55.001).abs() < 1e-8);
    }

    #[test]
    fn taxi_path_flags_restore_only_markings_not_covered_by_painted_lines() {
        let mut ap = r1_ap(PathKind::Taxi);
        ap.taxi_paths[0].centre_line = true;
        ap.taxi_paths[0].left_edge = EdgeLine::Solid;
        ap.taxi_paths[0].right_edge = EdgeLine::Dashed;

        // The explicit painted edge covers the full left edge of the first
        // path. The centreline and right dashed edge have no painted records.
        let edge_lat = 25.0 + 15.0 / 111_320.0;
        let mut painted_edge = r1_line(PaintedLineKind::EdgeSolid, 15.0);
        painted_edge.vertices = vec![LatLon::new(edge_lat, 55.0), LatLon::new(edge_lat, 55.002)];
        ap.painted_lines = vec![painted_edge];

        let mut out = AptAirport::default();
        build(&ap, &Plane::new(ap.datum), &mut out, &mut Report::default());
        let count = |style| out.lines.iter().filter(|f| f.nodes.first().is_some_and(|n| n.line == style)).count();
        assert_eq!(count(code::EDGE), 1, "the explicit painted edge remains; no duplicate path edge");
        assert_eq!(count(code::CENTRE), 1, "the unrepresented taxi-path centreline is restored");
        assert_eq!(count(code::BOUNDARY), 1, "the unrepresented dashed taxi-path edge is restored");
    }

    #[test]
    fn taxi_path_solid_dashed_edge_uses_a_broken_solid_pair_with_inward_solid_side() {
        let mut ap = r1_ap(PathKind::Taxi);
        ap.taxi_paths[0].right_edge = EdgeLine::SolidDashed;
        let mut out = AptAirport::default();
        build(&ap, &Plane::new(ap.datum), &mut out, &mut Report::default());
        let pair = out.lines.iter().find(|f| f.nodes.first().is_some_and(|n| n.line == code::OTHER_HOLD))
            .expect("solid-dashed taxi edge should produce the matching line style");
        assert!(pair.nodes[0].lon > pair.nodes[1].lon, "right-edge pair is reversed so the solid stripe faces the taxiway");
    }

    #[test]
    fn r1_a_lit_line_that_a_string_duplicates_hands_its_lights_to_the_string() {
        let mut ap = r1_ap(PathKind::Taxi);
        ap.painted_lines = vec![r1_line(PaintedLineKind::EdgeSolid, 15.0)];
        let lat = 25.0 + 15.5 / 111_320.0;
        ap.apron_edge_lights = vec![LightString {
            name: "ini-blue-edge".into(),
            points: vec![LatLon::new(lat, 55.0003), LatLon::new(lat, 55.0015)],
            ..Default::default()
        }];
        let mut report = Report::default();
        let mut out = AptAirport::default();
        build(&ap, &Plane::new(ap.datum), &mut out, &mut report);
        assert_eq!(out.lines.len(), 2);
        assert_eq!(out.lines[0].nodes[0].light, 0, "the painted line is dark");
        assert_eq!(out.lines[1].nodes[0].light, 102, "the string keeps its code");
        assert_eq!(report.dropped.get(HANDED_TO_STRING), Some(&1));
        assert_eq!(report.dropped.get(NO_TAXIWAY), None);
    }

    #[test]
    fn r1_path_flags_follow_the_lines_that_lost_or_changed_their_lights() {
        // An edge-kind line with a white material (a legacy centre light) along a Parking path
        // with a lit centre flag: the line is not a centre line now, so the flag is no longer
        // already lit.
        let mut ap = r1_ap(PathKind::Parking);
        ap.taxi_paths[0].centre_line_lit = true;
        let mut whole = r1_line(PaintedLineKind::EdgeSolid, 0.5);
        whole.material_name = Some("INI_White_Lines".into());
        whole.vertices = vec![LatLon::new(25.000004, 55.0), LatLon::new(25.000004, 55.002)];
        ap.painted_lines = vec![whole];
        let mut report = Report::default();
        let mut out = AptAirport::default();
        build(&ap, &Plane::new(ap.datum), &mut out, &mut report);
        assert_eq!(out.lines[0].nodes[0].light, 0);
        assert_eq!(out.lines[1].nodes[0].light, 101, "the flag carries the light now");
        assert_eq!(report.converted.get(FLAG_NOW_LIT), Some(&1));
        assert_eq!(report.dropped.get(ALREADY_LIT), None);

        // A white edge line (material INI_White_Lines) used to be a centre light and did not
        // cover the edge flags; as a blue edge light it does.
        let mut ap = r1_ap(PathKind::Taxi);
        ap.taxi_paths[0].left_edge_lit = true;
        ap.taxi_paths[0].right_edge_lit = true;
        let line = |off| {
            let mut l = r1_line(PaintedLineKind::EdgeSolid, off);
            l.vertices = l.vertices.iter().map(|p| LatLon::new(p.lat, if p.lon < 55.001 { 55.0 } else { 55.002 })).collect();
            l.material_name = Some("INI_White_Lines".into());
            l
        };
        ap.painted_lines = vec![line(15.0), line(-15.0)];
        let mut report = Report::default();
        let mut out = AptAirport::default();
        build(&ap, &Plane::new(ap.datum), &mut out, &mut report);
        assert_eq!(report.dropped.get(ALREADY_LIT), Some(&2));
        assert_eq!(report.dropped.get(FLAG_NOW_COVERED), Some(&2));
    }
    #[test]
    fn default_msfs_painted_lines_get_bezier_handles_at_gentle_curves() {
        let plane = Plane::new(LatLon::new(25.0, 55.0));
        let line = PaintedLine {
            kind: PaintedLineKind::Default,
            true_angle: 0,
            vertices: vec![
                LatLon::new(25.0000, 55.0000),
                LatLon::new(25.0005, 55.0005),
                LatLon::new(25.0010, 55.0015),
            ],
            ..Default::default()
        };
        let controls = painted_controls(&line, &line.vertices, false, &plane);
        assert!(controls[1].is_some(), "gentle multi-point bend should become a Bezier node");
        let feature = painted_feature("curve", &line, &line.vertices, code::CENTRE, 0, &plane).unwrap();
        assert!(feature.nodes[1].control.is_some());
    }

    #[test]
    fn true_angle_and_hold_short_lines_remain_exact() {
        let plane = Plane::new(LatLon::new(25.0, 55.0));
        let pts = vec![
            LatLon::new(25.0000, 55.0000),
            LatLon::new(25.0005, 55.0005),
            LatLon::new(25.0010, 55.0015),
        ];
        for (kind, true_angle) in [
            (PaintedLineKind::Default, 4),
            (PaintedLineKind::HoldShortForward, 0),
            (PaintedLineKind::HoldShortBackward, 0),
            (PaintedLineKind::IlsHoldShort, 0),
        ] {
            let line = PaintedLine { kind, true_angle, vertices: pts.clone(), ..Default::default() };
            assert!(painted_controls(&line, &pts, false, &plane).iter().all(Option::is_none));
        }
    }

    #[test]
    fn near_right_angle_turns_are_not_smoothed() {
        let plane = Plane::new(LatLon::new(25.0, 55.0));
        let pts = vec![
            LatLon::new(25.0000, 55.0000),
            LatLon::new(25.0000, 55.0010),
            LatLon::new(25.0010, 55.0010),
        ];
        let line = PaintedLine { vertices: pts.clone(), ..Default::default() };
        assert!(painted_controls(&line, &pts, false, &plane).iter().all(Option::is_none));
    }

    #[test]
    fn begin_and_end_true_angle_keep_the_join_vertices_exact() {
        let plane = Plane::new(LatLon::new(25.0, 55.0));
        let pts = vec![
            LatLon::new(25.0000, 55.0000),
            LatLon::new(25.0005, 55.0005),
            LatLon::new(25.0010, 55.0015),
            LatLon::new(25.0015, 55.0030),
        ];
        let begin = PaintedLine { true_angle: 1, vertices: pts.clone(), ..Default::default() };
        let end = PaintedLine { true_angle: 2, vertices: pts.clone(), ..Default::default() };
        let both = PaintedLine { true_angle: 3, vertices: pts.clone(), ..Default::default() };
        assert!(painted_controls(&begin, &pts, false, &plane)[1].is_none());
        assert!(painted_controls(&end, &pts, false, &plane)[2].is_none());
        let controls = painted_controls(&both, &pts, false, &plane);
        assert!(controls[1].is_none() && controls[2].is_none());
    }

}
