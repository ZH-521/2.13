//! Ramp starts (1300/1301) and X-Plane's native animated jetways (1500).
//!
//! MSFS jetways are 3D models animated by the simulator. X-Plane 12 has its own
//! jetways that dock to the aircraft door, driven by one apt.dat row each. Using
//! those means every stand with a jetway in MSFS gets a working, docking jetway
//! in X-Plane without converting the MSFS animation.

use std::collections::HashMap;

use crate::geo::{destination, inverse, LatLon, Plane};
use crate::model::{Airport, ParkingKind};
use crate::xplane::apt::{AptAirport, Jetway, RampStart};

use super::tables::width_class_from_span;
use super::Report;

fn location(k: ParkingKind) -> &'static str {
    if k.is_gate() {
        "gate"
    } else if k.is_cargo() || k.is_military() {
        "misc"
    } else {
        "tie_down"
    }
}

fn operations(k: ParkingKind) -> &'static str {
    if k.is_gate() {
        "airline"
    } else if k.is_military() {
        "military"
    } else if k.is_cargo() {
        "cargo"
    } else {
        "general_aviation"
    }
}

/// Which X-Plane traffic may use a stand, from its radius.
fn aircraft(k: ParkingKind, radius_m: f32) -> Vec<String> {
    let list: &[&str] = if k == ParkingKind::RampMilCombat {
        &["fighters"]
    } else if k == ParkingKind::DockGa {
        &["props"]
    } else if radius_m >= 26.0 {
        &["heavy", "jets"]
    } else if radius_m >= 16.0 {
        &["jets", "turboprops"]
    } else if radius_m >= 9.0 {
        &["turboprops", "props"]
    } else {
        &["props", "helos"]
    };
    list.iter().map(|s| s.to_string()).collect()
}

/// Reach of X-Plane's jetway tunnels by size code, shortest and longest, in
/// metres (the ranges Laminar's jetway facades assign to each tunnel object).
const TUNNEL_REACH: [(f32, f32); 4] = [(11.0, 23.0), (14.0, 29.0), (17.0, 38.0), (20.0, 47.0)];

/// The X-Plane tunnel whose reach best covers the MSFS jetway's, from parked
/// to fully extended; ties go to the shorter tunnel.
pub(crate) fn tunnel_size(parked: f32, longest: f32) -> u8 {
    let (a, b) = (parked.min(longest), longest.max(parked));
    let mut best = (0u8, -1.0f32);
    for (i, &(lo, hi)) in TUNNEL_REACH.iter().enumerate() {
        let overlap = (b.min(hi) - a.max(lo)).max(0.0);
        if overlap > best.1 {
            best = (i as u8, overlap);
        }
    }
    best.0
}

/// The (shortest, longest) tunnel length of the size code [`tunnel_size`]
/// picks for a jetway parked at `parked` reaching `longest`: the range its
/// `1500` row lets the sim use, and where a custom jetway's extension keys
/// sit, as Laminar's own sit at their size's ends.
pub(crate) fn tunnel_range(parked: f32, longest: f32) -> (f32, f32) {
    TUNNEL_REACH[tunnel_size(parked, longest) as usize]
}

/// X-Plane jetway style: 0 and 1 are the first cab design, solid and glass;
/// 2 and 3 the second (the `#cabin` codes of Laminar's jetway facades).
fn style_code(glass: bool, second_design: bool) -> u8 {
    u8::from(second_design) * 2 + u8::from(glass)
}

/// Where a jetway's rotunda stands: `rotunda`, its place (x, z) in the
/// model's own axes (+Z forward, +X left), from the placement point
/// `placed` of a model placed at `heading`. A custom jetway's object has its
/// origin there.
pub(crate) fn rotunda_position(placed: LatLon, heading: f32, [x, z]: [f32; 2]) -> LatLon {
    let h = f64::from(heading).to_radians();
    let (x, z) = (f64::from(x), f64::from(z));
    // Forward is the heading, left a quarter turn anticlockwise of it.
    let east = z * h.sin() - x * h.cos();
    let north = z * h.cos() + x * h.sin();
    destination(placed, east.atan2(north).to_degrees(), east.hypot(north))
}

/// How far behind the stand's circle edge the nose wheel sits, in metres.
///
/// The MSFS TaxiwayParking point is the centre of the parking circle (the SDK
/// measures its tee offsets "from the center of the parking spot"); X-Plane's
/// `1300` point is the aircraft's nose wheel (WorldEditor draws the ramp
/// position icon there). Half the fuselage is about the radius (span and
/// length are alike for airliners) and the nose gear sits 4-6 m behind the
/// nose, so the nose wheel lies `radius - 5` m straight ahead of the centre.
///
/// Calibrated one-to-one by stand name against Laminar's hand-placed Gateway
/// starts; the median of (distance ahead - (radius - 5)) in metres, measured
/// before the nose-length shift of `NOSE_TIP_TO_NOSE_GEAR_M` (which adds 4.1 m
/// to every start): ESSA +4.9,
/// EGLL +0.1, EDDF +0.5, EGKK -0.2, OMDB -1.4, OMAA +0.4, HAAB -2.0, with no
/// sideways offset. Misc stands follow the same offset.
const NOSE_GEAR_SETBACK_M: f64 = 5.0;

/// How far the nose wheel sits behind the aircraft reference point, in metres.
///
/// X-Plane puts the aircraft's reference point (the nose tip) on the `1300`
/// point, not the nose wheel; the painted stop mark is where the nose wheel
/// stops. So the start sits one nose length beyond the mark. Measured on the
/// two 737-800 `.acf` files (Laminar's and the 738 Ultimate): the nose gear is
/// 13.58 ft = 4.14 m aft of the reference point. It fits the Arlanda looks
/// (F39L right, every other stand's nose wheel short of its marks), and
/// Laminar's own Arlanda starts lie 1.7-5.9 m beyond the foremost painted mark.
/// Kept apart from [`NOSE_GEAR_SETBACK_M`], which places the mark itself.
const NOSE_TIP_TO_NOSE_GEAR_M: f64 = 4.1;

/// Where a stand's `1300` row goes: `radius - 5 + 4.1` m ahead of the MSFS
/// point along the heading (the stop mark, then one nose length beyond it; a
/// small stand's mark is the point itself).
pub(crate) fn start_position(pos: LatLon, heading: f32, radius_m: f32) -> LatLon {
    let shift = (f64::from(radius_m) - NOSE_GEAR_SETBACK_M + NOSE_TIP_TO_NOSE_GEAR_M).max(0.0);
    destination(pos, f64::from(heading).rem_euclid(360.0), shift)
}
/// How far short of a painted lead-in line's forward tip the start sits, in
/// metres. An empirical fit to Laminar's hand-placed starts at Frankfurt
/// (start = the forward-most tip of the stand's lead-in line minus 1.5 m along
/// the heading; 127 of 168 stands had a tip, r = +0.91, sd 3.5 m). Laminar's
/// starts are already on the aircraft-reference (nose tip) datum, so this
/// replaces the radius rule whole instead of adding to it.
const LEAD_IN_TIP_BACK_M: f64 = 1.5;
/// A lead-in tip may lie this far across the axis through the stand's point.
const LEAD_IN_ACROSS_M: f64 = 2.5;
/// A lead-in tip may lie this far beyond the stand's radius.
const LEAD_IN_BEYOND_RADIUS_M: f64 = 5.0;
/// A lead-in tip may lie at most this far short of the stand's radius: a line
/// that ends nearer the point is a stub or another stand's paint, and taking it
/// would put the start back on the MSFS point of a big stand (OMAA Gate 635L,
/// radius 50, a tip 1.6 m ahead, started 37 m behind Laminar's). At Frankfurt
/// every accepted tip lies at least radius - 13.2 m ahead.
const LEAD_IN_SHORT_OF_RADIUS_M: f64 = 15.0;
/// The line's last segment must run within this many degrees of the heading.
const LEAD_IN_ANGLE_DEG: f64 = 15.0;

/// One end of a painted line: the end vertex and the vertex before it.
#[derive(Clone, Copy)]
pub(crate) struct LineEnd {
    end: LatLon,
    before: LatLon,
}

/// The ends of every open painted line (a closed loop has none).
pub(crate) fn line_ends(lines: &[crate::model::PaintedLine]) -> Vec<LineEnd> {
    let mut out = Vec::new();
    for l in lines {
        let v = &l.vertices;
        if v.len() < 2 || inverse(v[0], v[v.len() - 1]).0 < 0.5 {
            continue;
        }
        // The segment before an end: skip vertices that sit on the end.
        let last = v[v.len() - 1];
        if let Some(b) = v.iter().rev().skip(1).find(|p| inverse(**p, last).0 >= 0.1) {
            out.push(LineEnd { end: last, before: *b });
        }
        if let Some(b) = v.iter().skip(1).find(|p| inverse(**p, v[0]).0 >= 0.1) {
            out.push(LineEnd { end: v[0], before: *b });
        }
    }
    out
}

/// How far ahead of the stand's point (along its heading) the forward tip of
/// its painted lead-in line lies, if it has one: an end of an open line that
/// lies ahead of the point, within the radius plus 5 m and no more than 15 m short of it, within 2.5 m across
/// the axis, reached by a last segment within 15 degrees of the heading. The
/// end nearest the axis wins.
pub(crate) fn lead_in_tip(pos: LatLon, heading: f32, radius_m: f32, ends: &[LineEnd]) -> Option<f64> {
    let h = f64::from(heading).rem_euclid(360.0);
    let reach = f64::from(radius_m.max(0.0)) + LEAD_IN_BEYOND_RADIUS_M;
    let least = f64::from(radius_m.max(0.0)) - LEAD_IN_SHORT_OF_RADIUS_M;
    // A cheap box test first: the reach in degrees of latitude and longitude.
    let dlat = (reach + 1.0) / 110_000.0;
    let dlon = dlat / pos.lat.to_radians().cos().max(0.01);
    let mut best: Option<(f64, f64)> = None;
    for e in ends {
        if (e.end.lat - pos.lat).abs() > dlat || (e.end.lon - pos.lon).abs() > dlon {
            continue;
        }
        let (d, b) = inverse(pos, e.end);
        let a = (b - h).to_radians();
        let (along, across) = (d * a.cos(), d * a.sin());
        if along <= 0.0 || along < least || along > reach || across.abs() > LEAD_IN_ACROSS_M {
            continue;
        }
        let run = inverse(e.before, e.end).1;
        let diff = ((run - h + 180.0).rem_euclid(360.0) - 180.0).abs();
        if diff > LEAD_IN_ANGLE_DEG {
            continue;
        }
        if best.is_none_or(|b| across.abs() < b.1) {
            best = Some((along, across.abs()));
        }
    }
    best.map(|b| b.0)
}


/// A companion of the same base name (see [`stand_stem`]) within this distance of its gate's MSFS point is the
/// same stand's second record and keeps the gate's type.
const COMPANION_REACH_M: f64 = 20.0;

/// A stand name without its suffix letter: the number and prefix that the two
/// records of one stand share (`F39` for `F39L` and `F39R`, `Parking 7` for
/// `Parking 7B`). A letter only counts as a suffix after a digit.
fn stand_stem(name: &str) -> &str {
    let b = name.as_bytes();
    if b.len() >= 2 && b[b.len() - 1].is_ascii_uppercase() && b[b.len() - 2].is_ascii_digit() {
        &name[..name.len() - 1]
    } else {
        name
    }
}

pub fn build(ap: &Airport, _plane: &Plane, out: &mut AptAirport, report: &mut Report) {
    let mut names: HashMap<String, usize> = HashMap::new();
    // Per written stand: its base name, its MSFS point, its index in `out`.
    let mut written: Vec<(String, LatLon, usize)> = Vec::new();
    let ends = line_ends(&ap.painted_lines);
    let (mut from_tips, mut from_radius) = (0usize, 0usize);
    for p in &ap.parkings {
        if !p.kind.is_aircraft_stand() {
            report.dropped("fuel and vehicle stands", 1);
            continue;
        }
        if !p.pos.is_valid() {
            report.dropped("stands with an invalid position", 1);
            continue;
        }
        // X-Plane and WorldEditor both need stand names to be unique.
        let base = if p.name.is_empty() {
            "Stand".to_string()
        } else {
            p.name.clone()
        };
        let n = names.entry(base.clone()).or_default();
        *n += 1;
        let name = if *n == 1 { base.clone() } else { format!("{base}-{n}") };

        let start = match lead_in_tip(p.pos, p.heading, p.radius_m, &ends) {
            Some(a) => {
                from_tips += 1;
                destination(p.pos, f64::from(p.heading).rem_euclid(360.0), (a - LEAD_IN_TIP_BACK_M).max(0.0))
            }
            None => {
                from_radius += 1;
                start_position(p.pos, p.heading, p.radius_m)
            }
        };
        written.push((base.clone(), p.pos, out.ramp_starts.len()));
        out.ramp_starts.push(RampStart {
            lat: start.lat,
            lon: start.lon,
            heading: p.heading,
            location: location(p.kind).into(),
            aircraft: aircraft(p.kind, p.radius_m),
            name,
            width: width_class_from_span(p.radius_m * 2.0),
            operations: operations(p.kind).into(),
            airlines: p.airlines.clone(),
        });
        report.converted("ramp starts", 1);

        // The stand's rows, each with how far forward along the stand its
        // cab parks (none for a jetway far from every stand) and where.
        let mut rows: Vec<(Jetway, Option<f64>, LatLon)> = Vec::new();
        for j in &p.jetways {
            let Some((base, placed_heading)) = j.base else {
                report.dropped("jetways without a recorded position", 1);
                continue;
            };
            let (dist, bearing) = inverse(base, p.pos);
            let (heading, parked, longest, style, fixed_bridge) = match &j.spec {
                // The MSFS model's parked pose: its tunnel points `angle_deg`
                // from the model's forward axis towards its left, and the
                // placement heading turns forward to that bearing.
                Some(s) => (
                    placed_heading - s.angle_deg,
                    s.rest_m,
                    s.reach_m.1,
                    style_code(s.glass, s.second_design),
                    s.fixed_bridge,
                ),
                // A model that could not be measured: Asobo's template parks
                // the tunnel along the model's left (+X), which fits 182 of
                // O'Hare's 190 placements; if that points away from the stand,
                // point at the stand. Parked at a typical length, able to
                // reach the stand.
                None => {
                    let template = (placed_heading - 90.0).rem_euclid(360.0);
                    let off = ((template - bearing as f32).rem_euclid(360.0) - 180.0).abs();
                    let heading = if off >= 90.0 { template } else { bearing as f32 };
                    (heading, 16.0, (dist as f32).max(26.0), 0, false)
                }
            };
            let heading = heading.rem_euclid(360.0);
            let size = tunnel_size(parked, longest);
            let (shortest, longest) = tunnel_range(parked, longest);
            // The airport's own art, when the object pass wrote it: one
            // object (its texture sets on one atlas), named by a `1501` row
            // under the record's one `1500` row, which stands at the
            // rotunda, the object's origin. X-Plane draws one `1501` object
            // per `1500` row and docks each `1500` row on its own (seen at
            // Heathrow 2026-10-03).
            let custom: Vec<String> = j.art.as_ref().map(|a| a.objects.clone()).unwrap_or_default();
            let base = match &j.art {
                Some(a) if !custom.is_empty() => rotunda_position(base, placed_heading, a.rotunda),
                _ => base,
            };
            // A fixed bridge's own object bends by the sim's length, from the
            // size code's shortest (see `JetwaySpec::fixed_bridge`), so its row
            // parks it there: it stands unbent until it first docks, and the
            // rigid bridge shows no difference in length. X-Plane's own jetway
            // in its place does not bend, and parks where MSFS does.
            let length = match fixed_bridge && !custom.is_empty() {
                true => shortest,
                false => parked.clamp(shortest, longest),
            };
            let cab = destination(base, f64::from(heading), f64::from(length));
            let forward = (!j.off_stand).then(|| {
                let (d, bearing) = inverse(p.pos, cab);
                d * (bearing - f64::from(p.heading)).to_radians().cos()
            });
            rows.push((
                Jetway {
                    lat: base.lat,
                    lon: base.lon,
                    install_heading: heading,
                    style,
                    size,
                    parked_tunnel_heading: heading,
                    parked_tunnel_length: length,
                    // MSFS parks the cab in line with the tunnel.
                    parked_cab_heading: heading,
                    custom,
                },
                forward,
                cab,
            ));
            report.converted("jetways", 1);
        }
        // Doors, at a stand with two or more jetways and a model of its own:
        // the cab parked furthest forward docks to door 1; of the others, the
        // one parked furthest forward with its cab within reach of door 1's
        // docks to door 2 (an aircraft has two boarding doors); the rest
        // keep the plain code.
        let on_stand: Vec<(usize, f64)> = rows.iter().enumerate().filter_map(|(i, r)| Some((i, r.1?))).collect();
        if on_stand.len() >= 2 && p.jetways.iter().any(|j| j.art.is_some() && !j.off_stand) {
            let first = on_stand.iter().fold(on_stand[0], |best, &c| if c.1 > best.1 { c } else { best }).0;
            let door_1 = rows[first].2;
            let second = on_stand
                .iter()
                .filter(|c| c.0 != first && inverse(door_1, rows[c.0].2).0 < DOOR_2_REACH_M)
                .fold(None, |best: Option<(usize, f64)>, &c| match best {
                    Some(b) if b.1 >= c.1 => Some(b),
                    _ => Some(c),
                });
            if let Some((i, _)) = second {
                rows[i].0.size += DOOR_2;
            }
        }
        out.jetways.extend(rows.into_iter().map(|r| r.0));
    }
    // A stand whose name and place match a written gate is that gate's second
    // record (a gate and its ramp-class twin): it keeps the gate's location
    // and operations, whichever record comes first. A row that is already a
    // gate never changes; only gates (by their own type) are sources.
    let mut companions = 0usize;
    let gates: Vec<bool> = written.iter().map(|e| out.ramp_starts[e.2].location == "gate").collect();
    for i in 0..written.len() {
        if gates[i] {
            continue;
        }
        let found = written
            .iter()
            .enumerate()
            .find(|(k, e)| gates[*k] && stand_stem(&e.0) == stand_stem(&written[i].0) && inverse(e.1, written[i].1).0 <= COMPANION_REACH_M)
            .map(|(_, e)| e.2);
        if let Some(j) = found {
            let (location, operations) = (out.ramp_starts[j].location.clone(), out.ramp_starts[j].operations.clone());
            let row = &mut out.ramp_starts[written[i].2];
            row.location = location;
            row.operations = operations;
            companions += 1;
        }
    }
    tracing::info!("{}: starts: {from_tips} from painted lead-in tips, {from_radius} from the stand radius", ap.icao);
    tracing::debug!("{}: {} ramp starts, {companions} took the type of a same-name gate beside them", ap.icao, written.len());
}

/// Added to a `1500` row's size code, the same tunnel docks to the aircraft's
/// second door only; the plain code docks to door 1 only (Laminar's
/// WorldEditor: `AptIO.cpp:1155-1163` reads, `:1659` writes; the apt.dat
/// 12.00 spec does not say). Laminar's own two-jetway stands are door 1 and
/// door 2, the door-1 cab parked forward (1315 of 1331, report G2).
const DOOR_2: u8 = 10;

/// How far a door-2 jetway's parked cab may be from the door-1 cab. WorldEditor
/// wants every door-2 jetway's parked cab under 18 m from a door-1 jetway's
/// and allows one door-2 jetway per stand; otherwise it reports an error and
/// will not export the airport (`WED_Validate.cpp:2794-2824`,
/// `WED_AptIE.cpp:493`). It measures on a flat earth of 1852 m a minute of
/// latitude (`GISUtils.cpp:260-266`), up to 0.5 % off the ellipsoid, so the
/// limit here keeps 0.5 m of room: enough for jetways up to 100 m apart.
const DOOR_2_REACH_M: f64 = 17.5;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geo::LatLon;
    use crate::model::*;

    fn stand(name: &str, kind: ParkingKind, radius: f32) -> Parking {
        Parking {
            pos: LatLon::new(25.25, 55.36),
            heading: 180.0,
            radius_m: radius,
            kind,
            name: name.into(),
            airlines: vec!["UAE".into()],
            ..Default::default()
        }
    }

    fn run(parkings: Vec<Parking>) -> (AptAirport, Report) {
        let ap = Airport {
            datum: LatLon::new(25.25, 55.36),
            parkings,
            ..Default::default()
        };
        let mut out = AptAirport::default();
        let mut report = Report::default();
        build(&ap, &Plane::new(ap.datum), &mut out, &mut report);
        (out, report)
    }

    #[test]
    fn heavy_gate_maps_to_an_airline_gate() {
        let (out, _) = run(vec![stand("A12", ParkingKind::GateHeavy, 35.0)]);
        let r = &out.ramp_starts[0];
        assert_eq!(r.location, "gate");
        assert_eq!(r.operations, "airline");
        assert_eq!(r.aircraft, vec!["heavy", "jets"]);
        assert_eq!(r.width, 'F');
    }

    #[test]
    fn fuel_stands_are_dropped_and_names_made_unique() {
        let (out, report) = run(vec![
            stand("P1", ParkingKind::RampGa, 8.0),
            stand("P1", ParkingKind::RampGa, 8.0),
            stand("F", ParkingKind::Fuel, 8.0),
        ]);
        assert_eq!(out.ramp_starts.len(), 2);
        assert_eq!(out.ramp_starts[1].name, "P1-2");
        assert_eq!(out.ramp_starts[0].location, "tie_down");
        assert_eq!(report.dropped.get("fuel and vehicle stands"), Some(&1));
    }


    /// Starts of one radius-30 stand heading 180 (south) with painted lines
    /// `lines`, each given as (along, across) points from the MSFS point.
    fn start_with_lines(lines: &[&[(f64, f64)]]) -> f64 {
        start_with_lines_r(lines, 30.0)
    }

    fn start_with_lines_r(lines: &[&[(f64, f64)]], radius: f32) -> f64 {
        let s = stand("A1", ParkingKind::GateHeavy, radius);
        let at = |(along, across): (f64, f64)| {
            let p = crate::geo::destination(s.pos, 180.0, along);
            // Across to the stand's right (heading south: west).
            crate::geo::destination(p, 270.0, across)
        };
        let painted_lines = lines
            .iter()
            .map(|l| PaintedLine { vertices: l.iter().map(|&p| at(p)).collect(), ..Default::default() })
            .collect();
        let ap = Airport { datum: s.pos, parkings: vec![s.clone()], painted_lines, ..Default::default() };
        let mut out = AptAirport::default();
        build(&ap, &Plane::new(ap.datum), &mut out, &mut Report::default());
        let r = &out.ramp_starts[0];
        inverse(s.pos, LatLon::new(r.lat, r.lon)).0
    }

    #[test]
    fn a_painted_lead_in_tip_sets_the_start_1_5_m_short_of_it() {
        let d = start_with_lines(&[&[(8.0, 0.5), (20.0, 0.5), (27.0, 0.5)]]);
        assert!((d - 25.5).abs() < 0.1, "{d}");
    }

    #[test]
    fn without_a_tip_the_radius_rule_stands() {
        // 30 - 5 + 4.1
        assert!((start_with_lines(&[]) - 29.1).abs() < 0.1);
        // A line passing through the tip's place: its ends lie elsewhere.
        let d = start_with_lines(&[&[(8.0, 0.0), (27.0, 0.0), (45.0, 0.0)]]);
        assert!((d - 29.1).abs() < 0.1, "{d}");
    }

    #[test]
    fn a_tip_too_far_across_or_behind_or_crossways_is_ignored_and_vertex_order_is_not_a_guard() {
        assert!((start_with_lines(&[&[(8.0, 3.5), (27.0, 3.5)]]) - 29.1).abs() < 0.1);
        assert!((start_with_lines(&[&[(-20.0, 0.0), (-5.0, 0.0)]]) - 29.1).abs() < 0.1);
        // The last segment runs across the heading (a cross bar's end).
        assert!((start_with_lines(&[&[(27.0, -8.0), (27.0, 0.5)]]) - 29.1).abs() < 0.1);
        // The order of a line's vertices does not matter: its tip is still found.
        assert!((start_with_lines(&[&[(27.0, 0.5), (8.0, 0.5)]]) - 25.5).abs() < 0.1);
    }

    #[test]
    fn a_tip_far_short_of_the_radius_is_ignored() {
        // Radius 50, a line ending only 2 m ahead: not the stand's lead-in; radius rule 50 - 5 + 4.1.
        let d = start_with_lines_r(&[&[(-6.0, 0.5), (2.0, 0.5)]], 50.0);
        assert!((d - 49.1).abs() < 0.1, "{d}");
        // 15 m short of the radius still counts (35 ahead on radius 50, minus 1.5).
        let d = start_with_lines_r(&[&[(20.0, 0.5), (36.0, 0.5)]], 50.0);
        assert!((d - 34.5).abs() < 0.1, "{d}");
    }

    #[test]
    fn of_two_tips_the_one_nearer_the_axis_wins() {
        let d = start_with_lines(&[&[(5.0, 2.0), (20.0, 2.0)], &[(8.0, 0.4), (28.0, 0.4)]]);
        assert!((d - 26.5).abs() < 0.1, "{d}");
    }

    #[test]
    fn a_measured_jetway_keeps_its_parked_pose() {
        let mut s = stand("B18", ParkingKind::GateHeavy, 30.0);
        s.jetways.push(StandJetway {
            base: Some((crate::geo::destination(s.pos, 90.0, 40.0), 180.0)),
            spec: Some(JetwaySpec {
                rest_m: 16.5,
                reach_m: (14.6, 32.5),
                angle_deg: 90.0,
                glass: true,
                second_design: false,
                fixed_bridge: false,
            }),
            ..Default::default()
        });
        let (out, _) = run(vec![s]);
        let j = &out.jetways[0];
        assert_eq!(j.install_heading, 90.0, "heading 180 turns the model's +X to bearing 90");
        assert_eq!(j.parked_tunnel_heading, 90.0);
        assert_eq!(j.parked_cab_heading, 90.0, "cab in line with the tunnel");
        assert_eq!(j.size, 2, "a 16.5-32.5 m reach fits the 17-38 m tunnel best");
        assert_eq!(j.style, 1, "glass, first cab design");
        assert_eq!(j.parked_tunnel_length, 17.0, "kept inside the tunnel's range");
    }

    #[test]
    fn a_fixed_bridge_parks_at_its_size_codes_shortest_length() {
        // A fixed bridge's custom object bends by the sim's length, from
        // the size code's shortest, so its row parks it there; a swinging
        // jetway, and a fixed bridge without art of its own (X-Plane's
        // jetway, which does not bend), keep the length MSFS parks it at.
        let mut s = stand("501", ParkingKind::GateHeavy, 30.0);
        let base = crate::geo::destination(s.pos, 90.0, 40.0);
        let spec = |fixed_bridge| JetwaySpec { fixed_bridge, rest_m: 18.5, reach_m: (18.0, 25.0), ..measured() };
        for (fixed_bridge, art, length) in [(true, true, 14.0), (false, true, 18.5), (true, false, 18.5), (false, false, 18.5)] {
            let mut j = with_art(base, 180.0, [0.0, 0.0], &["objects/jw.obj"]);
            j.spec = Some(spec(fixed_bridge));
            if !art {
                j.art = None;
            }
            s.jetways = vec![j];
            let (out, _) = run(vec![s.clone()]);
            let row = &out.jetways[0];
            assert_eq!(row.size, 1, "18.5 to 25 m fits the 14-29 m tunnel best");
            assert_eq!(row.parked_tunnel_length, length, "fixed {fixed_bridge}, art {art}");
        }
    }

    #[test]
    fn every_jetway_of_a_stand_is_written() {
        let mut s = stand("M17", ParkingKind::GateHeavy, 35.0);
        // Two unmeasured jetways 30 m east: placed at heading 0 the template's
        // +X points west, at the stand; placed at heading 180 it would point
        // away, so the stand's bearing is used instead.
        for heading in [0.0, 180.0] {
            s.jetways.push(StandJetway {
                base: Some((crate::geo::destination(s.pos, 90.0, 30.0), heading)),
                ..Default::default()
            });
        }
        let (out, report) = run(vec![s]);
        assert_eq!(out.jetways.len(), 2);
        assert_eq!(report.converted.get("jetways"), Some(&2));
        for j in &out.jetways {
            assert!((j.install_heading - 270.0).abs() < 0.5, "points west, at the stand: {}", j.install_heading);
            assert_eq!(j.size, 1);
        }
    }

    #[test]
    fn tunnel_sizes_follow_the_msfs_reach() {
        assert_eq!(tunnel_size(12.3, 29.4), 1, "O'Hare's short jetway");
        assert_eq!(tunnel_size(16.5, 32.5), 2, "O'Hare's standard jetway");
        assert_eq!(tunnel_size(20.1, 38.6), 3, "O'Hare's second design");
        assert_eq!(tunnel_size(8.0, 10.0), 0);
        assert_eq!(style_code(false, false), 0);
        assert_eq!(style_code(true, true), 3);
    }

    fn measured() -> JetwaySpec {
        JetwaySpec {
            rest_m: 16.5,
            reach_m: (14.6, 32.5),
            angle_deg: 90.0,
            glass: false,
            second_design: false,
            fixed_bridge: false,
        }
    }

    fn with_art(base: LatLon, heading: f32, rotunda: [f32; 2], objects: &[&str]) -> StandJetway {
        StandJetway {
            base: Some((base, heading)),
            spec: Some(measured()),
            art: Some(JetwayArt {
                folder: "model.A".into(),
                rotunda,
                objects: objects.iter().map(|o| o.to_string()).collect(),
            }),
            ..Default::default()
        }
    }

    #[test]
    fn a_jetway_with_its_own_object_is_one_1500_row_and_one_1501_row() {
        // X-Plane draws one 1501 object per 1500 row and docks each 1500 row
        // on its own (Heathrow, 2026-10-03), so a record with art is one
        // docking jetway naming its one object.
        let mut s = stand("501", ParkingKind::GateHeavy, 30.0);
        let base = crate::geo::destination(s.pos, 90.0, 40.0);
        s.jetways.push(with_art(base, 180.0, [0.0, 0.0], &["objects/jw.obj"]));
        // The same jetway without art, at a stand of its own (two at one
        // stand would take two doors).
        let mut s2 = stand("502", ParkingKind::GateHeavy, 30.0);
        s2.jetways.push(StandJetway { base: Some((base, 180.0)), spec: Some(measured()), ..Default::default() });
        let (out, report) = run(vec![s, s2]);
        assert_eq!(out.jetways.len(), 2, "one row per record");
        let custom: Vec<&Vec<String>> = out.jetways.iter().map(|j| &j.custom).collect();
        assert_eq!(custom, [&vec!["objects/jw.obj".to_string()], &vec![]]);
        assert_eq!(report.converted.get("jetways"), Some(&2));
        let row = |j: &Jetway| (j.lat, j.lon, j.install_heading, j.style, j.size, j.parked_tunnel_length, j.parked_cab_heading);
        assert_eq!(row(&out.jetways[0]), row(&out.jetways[1]), "same place, style, size, length and headings as today");
        assert_eq!((out.jetways[0].lat, out.jetways[0].lon), (base.lat, base.lon), "a rotunda on the origin keeps the row");
        let text = crate::xplane::write(&crate::xplane::Apt { airports: vec![out] });
        let rows: Vec<&str> = text.lines().filter(|l| l.starts_with("1500 ") || l.starts_with("1501 ")).collect();
        let r1500 = rows[rows.len() - 1]; // the jetway without art
        assert_eq!(
            rows,
            [r1500, "1501 objects/jw.obj", r1500],
            "the 1501 row directly under its 1500 row; the jetway without art has none"
        );
    }

    #[test]
    fn a_record_naming_several_objects_is_still_one_1500_row() {
        // Every object stays under the record's one row.
        let mut s = stand("501", ParkingKind::GateHeavy, 30.0);
        let base = crate::geo::destination(s.pos, 90.0, 40.0);
        s.jetways.push(with_art(base, 180.0, [0.0, 0.0], &["objects/a.obj", "objects/b.obj"]));
        let (out, _) = run(vec![s]);
        assert_eq!(out.jetways.len(), 1);
        assert_eq!(out.jetways[0].custom, ["objects/a.obj", "objects/b.obj"]);
    }

    #[test]
    fn a_jetway_whose_objects_were_not_written_keeps_todays_row() {
        let mut s = stand("501", ParkingKind::GateHeavy, 30.0);
        let base = crate::geo::destination(s.pos, 90.0, 40.0);
        s.jetways.push(with_art(base, 180.0, [5.0, 3.0], &[]));
        let (out, _) = run(vec![s]);
        assert!(out.jetways[0].custom.is_empty());
        assert_eq!((out.jetways[0].lat, out.jetways[0].lon), (base.lat, base.lon));
    }

    /// A stand facing north with jetways of its own art 30 m east, placed so
    /// their tunnels park west towards it (placed at heading 0, the model's
    /// +X is west), each `north` metres north of the stand's east line.
    fn stand_with(norths: &[f64], art: bool) -> Parking {
        let mut s = stand("501", ParkingKind::GateHeavy, 30.0);
        s.heading = 0.0;
        for &n in norths {
            let base = crate::geo::destination(crate::geo::destination(s.pos, 90.0, 30.0), 0.0, n);
            let mut j = with_art(base, 0.0, [0.0, 0.0], &["objects/jw.obj"]);
            if !art {
                j.art = None;
            }
            s.jetways.push(j);
        }
        s
    }

    #[test]
    fn at_a_stand_with_several_jetways_the_forward_parked_cab_is_door_1_and_the_next_door_2() {
        // Laminar's WorldEditor reads size codes 10-13 as the sizes 0-3
        // docking to door 2 only (AptIO.cpp:1155-1163); in Laminar's own
        // data the door-1 cab parks forward of the door-2 cab (1315 of 1331
        // stands). WorldEditor allows one door-2 jetway per stand, its
        // parked cab under 18 m from a door-1 cab (WED_Validate.cpp:
        // 2794-2824): of the others, the one parked furthest forward within
        // reach is door 2 and the rest stay plain.
        let (out, _) = run(vec![stand_with(&[0.0, 10.0, -8.0], true)]);
        let sizes: Vec<u8> = out.jetways.iter().map(|j| j.size).collect();
        assert_eq!(sizes, [12, 2, 2], "record order does not matter, the parked cab does");
        for j in &out.jetways {
            assert_eq!((j.parked_tunnel_length, j.custom.len()), (17.0, 1), "range and art from the plain size 2");
        }
        let (out, _) = run(vec![stand_with(&[3.0, -4.0], true)]);
        assert_eq!(out.jetways.iter().map(|j| j.size).collect::<Vec<_>>(), [2, 12]);
        // Two in reach: the one parked further forward takes door 2.
        let (out, _) = run(vec![stand_with(&[-5.0, 10.0, 2.0], true)]);
        assert_eq!(out.jetways.iter().map(|j| j.size).collect::<Vec<_>>(), [2, 2, 12]);
    }

    #[test]
    fn a_jetway_whose_cab_parks_18_m_or_more_from_door_1_stays_plain() {
        // WorldEditor flags such a door-2 jetway as unmatched and will not
        // export the airport (WED_Validate.cpp:2803-2817, WED_AptIE.cpp:493).
        for gap in [18.0, 20.0, 31.9] {
            let (out, _) = run(vec![stand_with(&[0.0, gap], true)]);
            assert_eq!(out.jetways.iter().map(|j| j.size).collect::<Vec<_>>(), [2, 2], "cabs {gap} m apart");
        }
        let (out, _) = run(vec![stand_with(&[0.0, 17.0], true)]);
        assert_eq!(out.jetways.iter().map(|j| j.size).collect::<Vec<_>>(), [12, 2], "cabs 17 m apart");
    }

    /// WorldEditor's door-2 checks (WED_Validate.cpp:2691-2701, 2794-2824)
    /// on written rows, with its flat-earth distance (GISUtils.cpp:260-266,
    /// 1852 m a minute of latitude): every door-2 cab has a door-1 cab under
    /// 18 m away and no other door-2 cab that close.
    fn wed_door_errors(jetways: &[Jetway]) -> usize {
        let deg_to_m = 1852.0 * 60.0;
        let cab = |j: &Jetway| {
            let h = f64::from(j.install_heading).to_radians();
            let len = f64::from(j.parked_tunnel_length) / deg_to_m;
            (j.lat + h.cos() * len, j.lon + h.sin() * len / j.lat.to_radians().cos())
        };
        let dist = |a: (f64, f64), b: (f64, f64)| {
            let dy = (a.0 - b.0) * deg_to_m;
            let dx = (a.1 - b.1) * deg_to_m * ((a.0 + b.0) / 2.0).to_radians().cos();
            dx.hypot(dy)
        };
        let mut errors = 0;
        for (i, a) in jetways.iter().enumerate().filter(|(_, j)| j.size >= DOOR_2) {
            let near: Vec<&Jetway> =
                jetways.iter().enumerate().filter(|&(k, b)| k != i && dist(cab(a), cab(b)) < 18.0).map(|(_, b)| b).collect();
            errors += usize::from(!near.iter().any(|b| b.size < DOOR_2));
            errors += near.iter().filter(|b| b.size >= DOOR_2).count();
        }
        errors
    }

    #[test]
    fn the_doors_written_pass_worldeditors_checks() {
        for norths in [&[0.0, 10.0, -8.0][..], &[3.0, -4.0], &[-5.0, 10.0, 2.0], &[0.0, 17.8], &[0.0, 18.2], &[0.0, 25.0, 12.0]] {
            let (out, _) = run(vec![stand_with(norths, true)]);
            assert_eq!(wed_door_errors(&out.jetways), 0, "{norths:?}: {:?}", out.jetways.iter().map(|j| j.size).collect::<Vec<_>>());
        }
    }

    #[test]
    fn a_stand_without_a_model_of_its_own_keeps_its_rows() {
        let (out, _) = run(vec![stand_with(&[0.0, 10.0], false)]);
        assert_eq!(out.jetways.iter().map(|j| j.size).collect::<Vec<_>>(), [2, 2], "as today");
    }

    #[test]
    fn a_jetway_far_from_every_stand_stays_door_1_and_out_of_the_order() {
        let mut s = stand_with(&[0.0, 10.0], true);
        s.jetways[1].off_stand = true;
        let (out, _) = run(vec![s]);
        assert_eq!(out.jetways.iter().map(|j| j.size).collect::<Vec<_>>(), [2, 2]);
    }

    #[test]
    fn a_far_jetway_riding_on_a_stand_does_not_give_its_stock_records_doors() {
        // Two stock records and a jetway of the airport's own far from every
        // stand, riding on this one only to be written: the stand still has
        // no model of its own.
        let mut s = stand_with(&[0.0, 10.0], false);
        let mut far = with_art(crate::geo::destination(s.pos, 0.0, 300.0), 0.0, [0.0, 0.0], &["objects/jw.obj"]);
        far.off_stand = true;
        s.jetways.push(far);
        let (out, _) = run(vec![s]);
        assert_eq!(out.jetways.iter().map(|j| j.size).collect::<Vec<_>>(), [2, 2, 2]);
    }

    #[test]
    fn the_row_of_a_jetway_with_its_own_objects_stands_at_its_rotunda() {
        let mut s = stand("501", ParkingKind::GateHeavy, 30.0);
        let base = crate::geo::destination(s.pos, 90.0, 40.0);
        // 10 m forward of a model placed at heading 180 is 10 m south; 10 m
        // to the left of one placed at heading 0 is 10 m west.
        s.jetways.push(with_art(base, 180.0, [0.0, 10.0], &["objects/jw_0.obj"]));
        s.jetways.push(with_art(base, 0.0, [10.0, 0.0], &["objects/jw_0.obj"]));
        let (out, _) = run(vec![s]);
        for (j, bearing) in out.jetways.iter().zip([180.0, 270.0]) {
            let (dist, b) = crate::geo::inverse(base, LatLon::new(j.lat, j.lon));
            assert!((dist - 10.0).abs() < 0.01, "{dist}");
            assert!((b.rem_euclid(360.0) - bearing).abs() < 0.1, "{b} not {bearing}");
        }
    }

    fn at(p: &RampStart) -> LatLon {
        LatLon::new(p.lat, p.lon)
    }

    #[test]
    fn the_row_sits_radius_minus_5_plus_a_nose_length_ahead() {
        let mut s = stand("A1", ParkingKind::GateHeavy, 32.0);
        s.heading = 90.0;
        let (out, _) = run(vec![s.clone()]);
        let (d, b) = inverse(s.pos, at(&out.ramp_starts[0]));
        assert!((d - 31.1).abs() < 0.05, "{d}");
        assert!((b.rem_euclid(360.0) - 90.0).abs() < 0.2, "{b}");
        // A heading outside 0..360 is normalised.
        s.heading = -270.0;
        let (out, _) = run(vec![s.clone()]);
        let (d, b) = inverse(s.pos, at(&out.ramp_starts[0]));
        assert!((d - 31.1).abs() < 0.05 && (b.rem_euclid(360.0) - 90.0).abs() < 0.2, "{d} {b}");
    }

    #[test]
    fn the_start_moves_by_exactly_a_nose_length_along_the_heading() {
        // The nose tip, not the nose wheel, sits on the 1300 point: the start
        // is NOSE_TIP_TO_NOSE_GEAR_M (4.1 m) beyond the radius - 5 mark.
        for heading in [0.0f32, 90.0, 215.0] {
            let mut s = stand("A1", ParkingKind::GateHeavy, 32.0);
            s.heading = heading;
            let mark = destination(s.pos, f64::from(heading), 27.0);
            let (out, _) = run(vec![s.clone()]);
            let (d, b) = inverse(mark, at(&out.ramp_starts[0]));
            assert!((d - 4.1).abs() < 0.01, "{heading}: {d}");
            assert!((b.rem_euclid(360.0) - f64::from(heading)).abs() < 0.2, "{heading}: {b}");
        }
    }

    #[test]
    fn a_small_stand_starts_one_nose_length_less_its_radius_ahead() {
        // Radius 3: 3 - 5 + 4.1 = 2.1 m; a radius of 0.9 m or less stays on the point.
        let s = stand("P1", ParkingKind::RampGa, 3.0);
        let (out, _) = run(vec![s.clone()]);
        let (d, _) = inverse(s.pos, at(&out.ramp_starts[0]));
        assert!((d - 2.1).abs() < 0.01, "{d}");
        let s = stand("P2", ParkingKind::RampGa, 0.5);
        let (out, _) = run(vec![s.clone()]);
        assert!(inverse(s.pos, at(&out.ramp_starts[0])).0 < 0.01);
    }

    #[test]
    fn a_cargo_stand_moves_too() {
        let s = stand("C1", ParkingKind::RampCargo, 30.0);
        let (out, _) = run(vec![s.clone()]);
        assert_eq!(out.ramp_starts[0].location, "misc");
        let (d, _) = inverse(s.pos, at(&out.ramp_starts[0]));
        assert!((d - 29.1).abs() < 0.05, "{d}");
    }

    #[test]
    fn the_nose_wheel_shift_leaves_the_jetway_rows_alone() {
        let build_with = |radius| {
            let mut s = stand("501", ParkingKind::GateHeavy, radius);
            let base = crate::geo::destination(s.pos, 90.0, 40.0);
            s.jetways.push(with_art(base, 180.0, [0.0, 0.0], &["objects/jw.obj"]));
            let (out, _) = run(vec![s]);
            out
        };
        let (big, small) = (build_with(32.0), build_with(3.0));
        assert_ne!((big.ramp_starts[0].lat, big.ramp_starts[0].lon), (small.ramp_starts[0].lat, small.ramp_starts[0].lon));
        let row = |j: &Jetway| (j.lat, j.lon, j.install_heading, j.style, j.size, j.parked_tunnel_length, j.parked_cab_heading);
        assert_eq!(big.jetways.len(), 1);
        assert_eq!(row(&big.jetways[0]), row(&small.jetways[0]));
    }

    #[test]
    fn a_same_name_ramp_record_beside_a_gate_keeps_the_gates_type() {
        let gate = stand("F39", ParkingKind::GateHeavy, 11.0);
        let mut twin = stand("F39", ParkingKind::RampGaLarge, 11.0);
        // 15 m to the right of a south-facing stand is west.
        twin.pos = crate::geo::destination(gate.pos, 270.0, 15.0);
        let (out, _) = run(vec![gate, twin]);
        let r = &out.ramp_starts[1];
        assert_eq!((r.name.as_str(), r.location.as_str(), r.operations.as_str()), ("F39-2", "gate", "airline"));
    }

    #[test]
    fn same_name_stands_far_apart_keep_their_own_type() {
        let a = stand("Parking 9", ParkingKind::RampGa, 8.0);
        let mut b = stand("Parking 9", ParkingKind::RampGa, 8.0);
        b.pos = crate::geo::destination(a.pos, 90.0, 45.0);
        let (out, _) = run(vec![a, b]);
        assert_eq!(out.ramp_starts[1].location, "tie_down");
        // Far from a gate of the same name: stays what it is.
        let gate = stand("Parking 9", ParkingKind::GateHeavy, 30.0);
        let mut ga = stand("Parking 9", ParkingKind::RampGa, 8.0);
        ga.pos = crate::geo::destination(gate.pos, 90.0, 45.0);
        let (out, _) = run(vec![gate, ga]);
        assert_eq!((out.ramp_starts[1].location.as_str(), out.ramp_starts[1].operations.as_str()), ("tie_down", "general_aviation"));
    }

    #[test]
    fn a_companion_of_a_tie_down_stays_tie_down() {
        let a = stand("T1", ParkingKind::RampGa, 8.0);
        let mut b = stand("T1", ParkingKind::RampGaLarge, 8.0);
        b.pos = crate::geo::destination(a.pos, 90.0, 15.0);
        let (out, _) = run(vec![a, b]);
        assert_eq!((out.ramp_starts[1].location.as_str(), out.ramp_starts[1].operations.as_str()), ("tie_down", "general_aviation"));
    }

    #[test]
    fn a_ramp_record_listed_before_its_gate_takes_the_gates_type() {
        let ramp = stand("F39", ParkingKind::RampGaLarge, 11.0);
        let mut gate = stand("F39", ParkingKind::GateHeavy, 11.0);
        gate.pos = crate::geo::destination(ramp.pos, 270.0, 15.0);
        let (out, _) = run(vec![ramp, gate]);
        let t = |i: usize| (out.ramp_starts[i].location.clone(), out.ramp_starts[i].operations.clone());
        assert_eq!(t(0), ("gate".to_string(), "airline".to_string()));
        assert_eq!(t(1), ("gate".to_string(), "airline".to_string()));
    }

    #[test]
    fn a_cargo_stand_beside_a_tie_down_of_the_same_name_stays_cargo() {
        let a = stand("C1", ParkingKind::RampGa, 8.0);
        let mut b = stand("C1", ParkingKind::RampCargo, 8.0);
        b.pos = crate::geo::destination(a.pos, 90.0, 15.0);
        let (out, _) = run(vec![a, b]);
        assert_eq!(out.ramp_starts[1].location, "misc");
        assert_eq!(out.ramp_starts[1].operations, "cargo");
    }

    #[test]
    fn a_gate_and_its_ramp_twin_with_suffixes_are_both_gates() {
        let gate = stand("F39L", ParkingKind::GateHeavy, 11.0);
        let mut twin = stand("F39R", ParkingKind::RampGaLarge, 11.0);
        twin.pos = crate::geo::destination(gate.pos, 270.0, 11.0);
        let (out, _) = run(vec![gate.clone(), twin.clone()]);
        let r = |i: usize| (out.ramp_starts[i].name.clone(), out.ramp_starts[i].location.clone(), out.ramp_starts[i].operations.clone());
        assert_eq!(r(0), ("F39L".into(), "gate".into(), "airline".into()));
        assert_eq!(r(1), ("F39R".into(), "gate".into(), "airline".into()));
        // Listed the other way round: the same result.
        let (out, _) = run(vec![twin, gate]);
        assert_eq!((out.ramp_starts[0].name.as_str(), out.ramp_starts[0].location.as_str()), ("F39R", "gate"));
    }

    #[test]
    fn different_stand_numbers_are_not_companions() {
        let gate = stand("F39L", ParkingKind::GateHeavy, 11.0);
        let mut near = stand("F3R", ParkingKind::RampGaLarge, 11.0);
        near.pos = crate::geo::destination(gate.pos, 270.0, 11.0);
        let (out, _) = run(vec![gate, near]);
        assert_eq!(out.ramp_starts[1].location, "tie_down");
    }
}
