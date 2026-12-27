//! Runways, water runways, helipads and glideslope indicators.

use crate::geo::overlap::{intersection_area, runway_footprint, Footprint, RectCover};
use crate::geo::{destination, LatLon, Plane};
use crate::model::{Airport, Runway, Side, Surface, Vasi};
use crate::xplane::apt::{self, AptAirport};

use super::tables::{als_code, apron_code, edge_light_code, marking_code, shaded_surface_code, surface_code, vasi_code};
use super::Report;

/// Both runway end positions, primary first.
///
/// MSFS stores the centre, true heading and length; X-Plane wants the two ends.
/// The primary end is the one the heading points away from.
pub fn runway_end_positions(r: &Runway) -> (LatLon, LatLon) {
    let half = r.length_m as f64 / 2.0;
    let h = r.heading_true as f64;
    (destination(r.centre, h + 180.0, half), destination(r.centre, h, half))
}

/// How far a glideslope row (the centre of the light bar) stands outward of the
/// record's point, which is the bar's inner unit: a four-light PAPI has its
/// units 8 m apart, so 12 m; a two-light one 4 m; the single-bar kinds 0.
fn bar_offset_m(code: u8) -> f64 {
    match code {
        2 | 3 => 12.0,
        7 | 8 => 4.0,
        _ => 0.0,
    }
}

/// Where a glideslope unit stands, for the end that lands along
/// `landing_heading`.
///
/// MSFS puts the position in the record. The SDK (Runway Definition
/// Properties): `biasZ` is the distance along the runway from the runway
/// centre point to the reference point, `biasX` the distance from the centre
/// line across the runway; the displaced threshold plays no part. In all 113
/// records of the 23 airports measured on 2026-10-21 both are unsigned:
/// `biasZ` runs from the centre toward this end's own threshold, `biasX`
/// outward from the centre line on the side the record names (left or right of
/// a pilot landing on this end). The reference point is the bar's inner unit
/// (`biasX` minus half the width has a median of 14.1 m, the 15 m ICAO leaves
/// between the runway edge and the inner unit). X-Plane's row is the centre of
/// the bar, so `bar_offset_m` moves it outward; Laminar's own pins for the same
/// PAPIs sit a median 14 m beyond the MSFS point, which this matches.
///
/// A record with both biases 0 has no position (none of the 113 is like that);
/// the unit then stands where the converter always put it, 300 m past the
/// displaced threshold and half the width plus 15 m out.
fn vasi_position(r: &Runway, threshold: LatLon, landing_heading: f64, v: &Vasi, bar_offset_m: f64) -> LatLon {
    let bearing = match v.side {
        Side::Left => landing_heading - 90.0,
        Side::Right => landing_heading + 90.0,
    };
    if v.bias_x > 0.0 || v.bias_z > 0.0 {
        let along = destination(r.centre, landing_heading + 180.0, v.bias_z as f64);
        destination(along, bearing, v.bias_x as f64 + bar_offset_m)
    } else {
        let along = destination(threshold, landing_heading, 300.0);
        destination(along, bearing, r.width_m as f64 / 2.0 + 15.0)
    }
}

/// The share of the runway rectangle the pieces of one apt.dat code must
/// cover together for that code to be the runway's.
const COVER_SHARE: f64 = 0.5;

/// What each apt.dat code covers of a runway rectangle: the share (0..=1) of
/// the rectangle covered by the union of the drawn, fully opaque (opacity 255)
/// apron pieces of that
/// [`apron_code`], and the piece of the code drawn last, as (priority read as
/// the signed number it is, record position).
///
/// The union, not the sum of the pieces' areas: MSFS stacks pieces (the edge
/// strips of OMDB's runways, 26 on the same 2 m, add up to 87 % of the
/// rectangle's area on paper and cover 3 % of it).
pub fn cover_shares(ap: &Airport, r: &Runway) -> std::collections::BTreeMap<u8, (f64, (i32, usize))> {
    let plane = Plane::new(ap.datum);
    let rect = runway_footprint(r, &plane, 0.0, 0.0);
    let mut by_code: std::collections::BTreeMap<u8, (RectCover, (i32, usize))> = std::collections::BTreeMap::new();
    for (order, a) in ap.aprons.iter().enumerate().filter(|(_, a)| a.is_drawn() && a.opacity() == 255 && a.vertices.len() >= 3) {
        let piece = Footprint::new(a.vertices.iter().map(|&v| plane.to_xy(v)).collect());
        if intersection_area(&piece, &rect) <= 0.0 {
            continue;
        }
        let e = by_code.entry(apron_code(a)).or_insert_with(|| (RectCover::new(&rect), (i32::MIN, 0)));
        e.0.add(&piece);
        e.1 = e.1.max((a.priority as i32, order));
    }
    by_code.into_iter().map(|(code, (cover, drawn))| (code, (cover.share(), drawn))).collect()
}

/// The apt.dat surface code of the drawn apron pieces that cover the runway
/// rectangle, or `None` when no code covers it.
///
/// MSFS shows the pack's own asphalt piece over a runway, not the runway
/// record's material (often a stock one with no tint), so the apt.dat row
/// takes the shade of what is drawn on top. A code qualifies when its pieces
/// together cover at least half the rectangle ([`cover_shares`]); when several
/// qualify, the code drawn last wins (priority, then record order).
fn covering_code(ap: &Airport, r: &Runway) -> Option<u8> {
    cover_shares(ap, r)
        .into_iter()
        .filter(|(_, (share, _))| *share >= COVER_SHARE)
        .max_by_key(|(_, (_, drawn))| *drawn)
        .map(|(code, _)| code)
}

pub fn build(ap: &Airport, out: &mut AptAirport, report: &mut Report) {
    for r in &ap.runways {
        if !(r.length_m > 1.0 && r.width_m > 0.0 && r.centre.is_valid()) {
            report.dropped("runways with no length or width", 1);
            continue;
        }
        let (p, s) = runway_end_positions(r);
        let names = [r.ends[0].name.clone(), r.ends[1].name.clone()];

        if r.surface == Surface::Water {
            out.water_runways.push(apt::WaterRunway {
                width_m: r.width_m,
                buoys: true,
                ends: [(names[0].clone(), p.lat, p.lon), (names[1].clone(), s.lat, s.lon)],
            });
            report.converted("water runways", 1);
            continue;
        }

        let marking = marking_code(&r.markings);
        let make_end = |i: usize, pos: LatLon| {
            let e = &r.ends[i];
            let al = e.approach_lights.unwrap_or_default();
            apt::RunwayEnd {
                name: e.name.clone(),
                lat: pos.lat,
                lon: pos.lon,
                displaced_m: e.displaced_m.min(r.length_m * 0.9),
                // X-Plane has one "blast pad" length; MSFS splits it from overrun.
                blast_pad_m: e.blast_pad_m.max(e.overrun_m),
                markings: if e.closed { 0 } else { marking },
                approach_lights: als_code(al.system),
                touchdown_lights: al.touchdown,
                reil: u8::from(al.reil),
            }
        };
        let shoulder = if r.markings.edge_pavement {
            if surface_code(&r.surface) == apt::surface::CONCRETE {
                2
            } else {
                1
            }
        } else {
            0
        };
        out.runways.push(apt::Runway {
            width_m: r.width_m,
            // What MSFS draws on top of the record decides the shade (W1).
            surface: covering_code(ap, r).unwrap_or_else(|| shaded_surface_code(&r.surface, r.brightness)),
            shoulder,
            smoothness: 0.25,
            centre_lights: r.centre_lights.is_on(),
            edge_lights: edge_light_code(r.edge_lights),
            distance_signs: false,
            ends: [make_end(0, p), make_end(1, s)],
        });
        report.converted("runways", 1);

        // Glideslope indicators, one per unit per end.
        for (i, (end_pos, landing_heading)) in [(p, r.heading_true as f64), (s, r.heading_true as f64 + 180.0)]
            .into_iter()
            .enumerate()
        {
            let e = &r.ends[i];
            let threshold = destination(end_pos, landing_heading, e.displaced_m as f64);
            for v in &e.vasi {
                let Some(kind) = vasi_code(v.kind, v.side) else {
                    continue;
                };
                let at = vasi_position(r, threshold, landing_heading, v, bar_offset_m(kind));
                out.light_objects.push(apt::LightObject {
                    lat: at.lat,
                    lon: at.lon,
                    kind,
                    heading: (landing_heading % 360.0) as f32,
                    angle: v.angle,
                    runway: e.name.clone(),
                    description: format!("{:?} {}", v.kind, e.name),
                });
                report.converted("glideslope indicators", 1);
            }
        }
    }

    for (i, h) in ap.helipads.iter().enumerate() {
        if !(h.length_m > 0.0 && h.width_m > 0.0 && h.pos.is_valid()) {
            report.dropped("helipads with no size", 1);
            continue;
        }
        out.helipads.push(apt::Helipad {
            name: format!("H{}", i + 1),
            lat: h.pos.lat,
            lon: h.pos.lon,
            heading: h.heading,
            length_m: h.length_m,
            width_m: h.width_m,
            surface: if h.transparent {
                apt::surface::TRANSPARENT
            } else {
                surface_code(&h.surface)
            },
            markings: 0,
            shoulder: 0,
            smoothness: 0.25,
            edge_lights: 0,
        });
        report.converted("helipads", 1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geo::inverse;
    use crate::model::*;
    use crate::convert::tables::apron_code;

    fn runway() -> Runway {
        Runway {
            centre: LatLon::new(25.2528, 55.3644),
            heading_true: 120.0,
            length_m: 4000.0,
            width_m: 60.0,
            surface: Surface::Asphalt,
            ends: [
                RunwayEnd {
                    name: "12L".into(),
                    displaced_m: 300.0,
                    vasi: vec![Vasi {
                        kind: VasiKind::Papi4,
                        side: Side::Left,
                        angle: 3.0,
                        bias_x: 0.0,
                        bias_z: 0.0,
                        spacing: 0.0,
                    }],
                    approach_lights: Some(ApproachLights {
                        system: AlsSystem::Alsf2,
                        touchdown: true,
                        reil: false,
                        end_lights: true,
                    }),
                    ..Default::default()
                },
                RunwayEnd {
                    name: "30R".into(),
                    closed: true,
                    ..Default::default()
                },
            ],
            markings: RunwayMarkings {
                precision: true,
                ..Default::default()
            },
            ..Default::default()
        }
    }

    #[test]
    fn ends_are_the_runway_length_apart_on_the_heading() {
        let (p, s) = runway_end_positions(&runway());
        let (len, brg) = inverse(p, s);
        assert!((len - 4000.0).abs() < 0.05, "{len}");
        assert!(
            (brg - 120.0).abs() < 0.01,
            "primary end must be behind the heading: {brg}"
        );
    }

    #[test]
    fn builds_the_row_with_per_end_details() {
        let ap = Airport {
            runways: vec![runway()],
            ..Default::default()
        };
        let mut out = AptAirport::default();
        let mut report = Report::default();
        build(&ap, &mut out, &mut report);
        let r = &out.runways[0];
        assert_eq!(r.ends[0].markings, 3);
        assert_eq!(r.ends[1].markings, 0, "a closed end loses its markings");
        assert_eq!(r.ends[0].approach_lights, 2);
        assert!(r.ends[0].touchdown_lights);
        assert_eq!(r.ends[0].displaced_m, 300.0);
        assert_eq!(out.light_objects.len(), 1);
        let papi = &out.light_objects[0];
        assert_eq!(papi.kind, 2);
        assert_eq!(papi.heading, 120.0);
        // Left of the runway, on the approach side of the far end.
        let (p, _) = runway_end_positions(&runway());
        let (d, _) = inverse(p, LatLon::new(papi.lat, papi.lon));
        assert!(d > 550.0 && d < 700.0, "PAPI distance from the end {d}");
    }

    #[test]
    fn alternate_precision_runway_flags_write_xplane_international_markings() {
        let mut r = runway();
        r.markings.precision = true;
        r.markings.alternate = true;
        let ap = Airport { runways: vec![r], ..Default::default() };
        let mut out = AptAirport::default();
        build(&ap, &mut out, &mut Report::default());
        assert_eq!(out.runways[0].ends[0].markings, 7, "X-Plane code 7 is international/alternate precision");
    }

    #[test]
    fn water_runways_use_their_own_row() {
        let mut r = runway();
        r.surface = Surface::Water;
        let ap = Airport {
            runways: vec![r],
            ..Default::default()
        };
        let mut out = AptAirport::default();
        build(&ap, &mut out, &mut Report::default());
        assert!(out.runways.is_empty());
        assert_eq!(out.water_runways.len(), 1);
    }

    #[test]
    fn degenerate_runways_are_dropped_and_counted() {
        let mut r = runway();
        r.length_m = 0.0;
        let ap = Airport {
            runways: vec![r],
            ..Default::default()
        };
        let mut out = AptAirport::default();
        let mut report = Report::default();
        build(&ap, &mut out, &mut report);
        assert!(out.runways.is_empty());
        assert_eq!(report.dropped.values().sum::<usize>(), 1);
    }

    // ----- glideslope indicator rows from the record's own position -----

    /// Along (toward `heading`) and lateral (positive to the right of
    /// `heading`) metres of `p` from `origin`, measured with `inverse`.
    fn along_lat(origin: LatLon, heading: f64, p: LatLon) -> (f64, f64) {
        let (d, brg) = inverse(origin, p);
        let a = (brg - heading).to_radians();
        (d * a.cos(), d * a.sin())
    }

    fn unit(kind: VasiKind, side: Side, bias_x: f32, bias_z: f32) -> Vasi {
        Vasi {
            kind,
            side,
            angle: 3.0,
            bias_x,
            bias_z,
            spacing: 10.0,
        }
    }

    fn rwy(centre: LatLon, heading: f32, length: f32, width: f32, a: Vec<Vasi>, b: Vec<Vasi>) -> Runway {
        Runway {
            centre,
            heading_true: heading,
            length_m: length,
            width_m: width,
            surface: Surface::Asphalt,
            ends: [
                RunwayEnd {
                    name: "09".into(),
                    vasi: a,
                    ..Default::default()
                },
                RunwayEnd {
                    name: "27".into(),
                    vasi: b,
                    ..Default::default()
                },
            ],
            ..Default::default()
        }
    }

    fn rows(r: Runway) -> Vec<apt::LightObject> {
        let ap = Airport {
            runways: vec![r],
            ..Default::default()
        };
        let mut out = AptAirport::default();
        build(&ap, &mut out, &mut Report::default());
        out.light_objects
    }

    fn centre() -> LatLon {
        LatLon::new(50.0, 10.0)
    }

    #[test]
    fn papi_stands_bias_z_toward_its_end_and_bias_x_plus_12_out_on_its_side() {
        // Heading 090: the primary end (landing east) is west of the centre,
        // its left is north; the secondary end (landing west) is east of the
        // centre, its right is north too.
        let r = rwy(
            centre(),
            90.0,
            3000.0,
            45.0,
            vec![unit(VasiKind::Papi4, Side::Left, 30.0, 400.0)],
            vec![unit(VasiKind::Papi4, Side::Right, 30.0, 400.0)],
        );
        let rows = rows(r);
        assert_eq!(rows.len(), 2);
        let (a, l) = along_lat(centre(), 90.0, LatLon::new(rows[0].lat, rows[0].lon));
        assert!((a + 400.0).abs() < 0.5, "primary along {a}");
        assert!((l + 42.0).abs() < 0.5, "primary left lateral {l}");
        assert_eq!((rows[0].kind, rows[0].heading), (2, 90.0));
        let (a, l) = along_lat(centre(), 270.0, LatLon::new(rows[1].lat, rows[1].lon));
        assert!((a + 400.0).abs() < 0.5, "secondary along {a}");
        assert!((l - 42.0).abs() < 0.5, "secondary right lateral {l}");
        assert_eq!((rows[1].kind, rows[1].heading), (3, 270.0));
    }

    #[test]
    fn the_side_flips_the_lateral_sign_and_the_secondary_end_mirrors() {
        let r = rwy(
            centre(),
            90.0,
            3000.0,
            45.0,
            vec![unit(VasiKind::Papi4, Side::Right, 30.0, 400.0)],
            vec![unit(VasiKind::Papi4, Side::Left, 30.0, 400.0)],
        );
        let rows = rows(r);
        let (_, l) = along_lat(centre(), 90.0, LatLon::new(rows[0].lat, rows[0].lon));
        assert!((l - 42.0).abs() < 0.5, "primary right lateral {l}");
        assert_eq!(rows[0].kind, 3);
        let (_, l) = along_lat(centre(), 270.0, LatLon::new(rows[1].lat, rows[1].lon));
        assert!((l + 42.0).abs() < 0.5, "secondary left lateral {l}");
        assert_eq!(rows[1].kind, 2);
    }

    #[test]
    fn two_light_papi_adds_4_vasi_adds_nothing() {
        let r = rwy(
            centre(),
            90.0,
            3000.0,
            45.0,
            vec![
                unit(VasiKind::Apap, Side::Left, 30.0, 400.0),
                unit(VasiKind::Papi2, Side::Right, 30.0, 400.0),
            ],
            vec![unit(VasiKind::Vasi, Side::Left, 30.0, 400.0)],
        );
        let rows = rows(r);
        assert_eq!(rows.len(), 3);
        let (_, l) = along_lat(centre(), 90.0, LatLon::new(rows[0].lat, rows[0].lon));
        assert!((l + 34.0).abs() < 0.5, "APAPI lateral {l}");
        assert_eq!(rows[0].kind, 7);
        let (_, l) = along_lat(centre(), 90.0, LatLon::new(rows[1].lat, rows[1].lon));
        assert!((l - 34.0).abs() < 0.5, "two-light PAPI lateral {l}");
        assert_eq!(rows[1].kind, 8);
        let (a, l) = along_lat(centre(), 270.0, LatLon::new(rows[2].lat, rows[2].lon));
        assert!((l + 30.0).abs() < 0.5 && (a + 400.0).abs() < 0.5, "VASI {a} {l}");
        assert_eq!(rows[2].kind, 1);
    }

    #[test]
    fn a_displaced_threshold_plays_no_part() {
        let mut r = rwy(
            centre(),
            90.0,
            3000.0,
            45.0,
            vec![unit(VasiKind::Papi4, Side::Left, 30.0, 400.0)],
            vec![],
        );
        r.ends[0].displaced_m = 500.0;
        let rows = rows(r);
        let (a, l) = along_lat(centre(), 90.0, LatLon::new(rows[0].lat, rows[0].lon));
        assert!((a + 400.0).abs() < 0.5 && (l + 42.0).abs() < 0.5, "{a} {l}");
    }

    #[test]
    fn a_record_with_no_position_falls_back_to_the_old_point() {
        // Both biases 0: 300 m past the displaced threshold, half the width
        // plus 15 m out.
        let mut r = rwy(
            centre(),
            90.0,
            3000.0,
            45.0,
            vec![unit(VasiKind::Papi4, Side::Left, 0.0, 0.0)],
            vec![],
        );
        r.ends[0].displaced_m = 200.0;
        let (p, _) = runway_end_positions(&r);
        let rows = rows(r);
        let (a, l) = along_lat(p, 90.0, LatLon::new(rows[0].lat, rows[0].lon));
        assert!((a - 500.0).abs() < 0.5 && (l + 37.5).abs() < 0.5, "{a} {l}");
    }

    #[test]
    fn arlanda_papis_land_on_the_airports_own_points() {
        // (centre, heading, length, [(bias_x, bias_z, side) per end], expected
        // along from each threshold). Record values: the census of
        // 2026-10-21; the unit stands 12 m outward of the record's inner unit.
        let l = Side::Left;
        let rr = Side::Right;
        type Case = (LatLon, f32, f32, [(f32, f32, Side); 2], [f64; 2]);
        let cases: [Case; 3] = [
            (
                LatLon::new(59.65182155, 17.91849509),
                10.37,
                3301.0,
                [(37.56, 1298.5, l), (38.06, 1288.5, l)],
                [352.0, 362.0],
            ),
            (
                LatLon::new(59.63741776, 17.95477822),
                10.3881,
                2499.36,
                [(37.56, 863.0, rr), (37.56, 932.0, l)],
                [386.68, 317.68],
            ),
            (
                LatLon::new(59.66116805, 17.95778945),
                75.8579,
                2520.25,
                [(40.56, 939.0, l), (35.56, 854.0, l)],
                [321.125, 406.125],
            ),
        ];
        for (centre, heading, length, ends, along) in cases {
            let r = rwy(
                centre,
                heading,
                length,
                45.11,
                vec![unit(VasiKind::Papi4, ends[0].2, ends[0].0, ends[0].1)],
                vec![unit(VasiKind::Papi4, ends[1].2, ends[1].0, ends[1].1)],
            );
            let (p, s) = runway_end_positions(&r);
            let rows = rows(r);
            assert_eq!(rows.len(), 2);
            for (i, (thr, lh)) in [(p, heading as f64), (s, heading as f64 + 180.0)]
                .into_iter()
                .enumerate()
            {
                let (a, lat) = along_lat(thr, lh, LatLon::new(rows[i].lat, rows[i].lon));
                let want_lat = (ends[i].0 + 12.0) as f64 * if ends[i].2 == Side::Left { -1.0 } else { 1.0 };
                assert!(
                    (a - along[i]).abs() < 0.5,
                    "{centre:?} end {i}: along {a}, want {}",
                    along[i]
                );
                assert!(
                    (lat - want_lat).abs() < 0.5,
                    "{centre:?} end {i}: lateral {lat}, want {want_lat}"
                );
            }
        }
    }

    // ----- the row's shade from the apron piece drawn over the runway -----

    /// A piece laid on the runway rectangle: `s0..s1` along (from the centre)
    /// by `t0..t1` across, in metres, tinted and with a priority.
    fn piece_on(ap: &Airport, s: (f64, f64), t: (f64, f64), tint: [u8; 4], priority: u32) -> Apron {
        let r = &ap.runways[0];
        let plane = Plane::new(ap.datum);
        let (cx, cy) = plane.to_xy(r.centre);
        let h = (r.heading_true as f64).to_radians();
        let at = |a: f64, c: f64| plane.to_latlon(cx + a * h.sin() + c * h.cos(), cy + a * h.cos() - c * h.sin());
        Apron {
            surface: crate::materials::surface_from_tint(tint).unwrap_or(Surface::Asphalt),
            draw: true,
            tint,
            priority,
            vertices: vec![at(s.0, t.0), at(s.1, t.0), at(s.1, t.1), at(s.0, t.1)],
            ..Default::default()
        }
    }

    fn covered(aprons: impl FnOnce(&Airport) -> Vec<Apron>) -> u8 {
        let mut ap = Airport { runways: vec![runway()], ..Default::default() };
        ap.datum = ap.runways[0].centre;
        ap.aprons = aprons(&ap);
        let mut out = AptAirport::default();
        build(&ap, &mut out, &mut Report::default());
        out.runways[0].surface
    }

    const DARK: [u8; 4] = [63, 60, 60, 255];
    const NEAR_BLACK: [u8; 4] = [28, 28, 29, 255];

    #[test]
    fn a_covering_piece_gives_the_row_its_code() {
        assert_eq!(apron_code(&Apron { tint: DARK, surface: Surface::Asphalt, ..Default::default() }), 27, "the tint's code");
        assert_eq!(covered(|ap| vec![piece_on(ap, (-2000.0, 2000.0), (-30.0, 30.0), DARK, 0)]), 27);
        assert_eq!(covered(|_| vec![]), 1, "no piece: the plain asphalt code");
    }

    #[test]
    fn a_piece_over_30_percent_does_not_change_the_code() {
        assert_eq!(covered(|ap| vec![piece_on(ap, (-2000.0, -800.0), (-30.0, 30.0), DARK, 0)]), 1);
    }

    #[test]
    fn two_pieces_of_one_code_add_up() {
        let two = |ap: &Airport| {
            vec![
                piece_on(ap, (-2000.0, -800.0), (-30.0, 30.0), DARK, 0),
                piece_on(ap, (800.0, 2000.0), (-30.0, 30.0), DARK, 0),
            ]
        };
        assert_eq!(covered(two), 27, "30 % + 30 % of one code");
    }

    #[test]
    fn two_qualifying_codes_take_the_later_drawn() {
        let both = |first_prio: u32, second_prio: u32| {
            move |ap: &Airport| {
                vec![
                    piece_on(ap, (-2000.0, 2000.0), (-30.0, 30.0), DARK, first_prio),
                    piece_on(ap, (-2000.0, 2000.0), (-30.0, 30.0), NEAR_BLACK, second_prio),
                ]
            }
        };
        assert_eq!(covered(both(1, 2)), 31, "the higher priority");
        assert_eq!(covered(both(2, 1)), 27);
        assert_eq!(covered(both(5, 5)), 31, "equal priority: the later record");
        // -1 is stored 4294967295 and is the lowest.
        assert_eq!(covered(both(u32::MAX, 0)), 31);
        assert_eq!(covered(both(0, u32::MAX)), 27);
    }

    #[test]
    fn an_undrawn_piece_is_ignored() {
        assert_eq!(
            covered(|ap| {
                let mut a = piece_on(ap, (-2000.0, 2000.0), (-30.0, 30.0), DARK, 0);
                a.draw = false;
                vec![a]
            }),
            1
        );
    }

    #[test]
    fn a_piece_of_opacity_zero_does_not_count_for_the_cover() {
        // A clear dark piece over the whole runway, drawn above the asphalt one.
        let with_clear = |opacity: u8| {
            covered(move |ap| {
                let mut clear = piece_on(ap, (-2000.0, 2000.0), (-30.0, 30.0), NEAR_BLACK, 5);
                clear.clear = 255 - opacity;
                vec![piece_on(ap, (-2000.0, 2000.0), (-30.0, 30.0), DARK, 0), clear]
            })
        };
        assert_eq!(with_clear(0), 27, "opacity 0 draws nothing: the asphalt piece decides");
        assert_eq!(with_clear(255), 31, "the same piece at full opacity decides");
    }

    #[test]
    fn a_soft_piece_does_not_decide_the_code() {
        // Asphalt (27) under a darker piece (31) drawn above it; the dark piece's opacity varies.
        let with_dark = |opacity: u8| {
            covered(move |ap| {
                let mut dark = piece_on(ap, (-2000.0, 2000.0), (-30.0, 30.0), NEAR_BLACK, 5);
                dark.clear = 255 - opacity;
                vec![piece_on(ap, (-2000.0, 2000.0), (-30.0, 30.0), DARK, 0), dark]
            })
        };
        assert_eq!(with_dark(255), 31, "opaque: the dark piece decides");
        assert_eq!(with_dark(254), 27, "254 is soft: the threshold is exact");
        assert_eq!(with_dark(138), 27, "a soft band leaves the opaque asphalt's code");
    }

    #[test]
    fn a_runway_covered_only_by_soft_pieces_keeps_its_own_surface() {
        let soft = |ap: &Airport| {
            let mut p = piece_on(ap, (-2000.0, 2000.0), (-30.0, 30.0), NEAR_BLACK, 5);
            p.clear = 255 - 138;
            vec![p]
        };
        assert_eq!(covered(soft), 1);
    }

    #[test]
    fn stacked_pieces_count_their_union_not_their_sum() {
        // Edge strips of one dark code stacked on the same 2 m (26 of them: a summed area of
        // 87 % of the rectangle, a union of 3 %), drawn above the one full-width asphalt piece.
        let ap = |ap: &Airport| {
            let mut v = vec![piece_on(ap, (-2000.0, 2000.0), (-30.0, 30.0), DARK, 0)];
            for _ in 0..26 {
                v.push(piece_on(ap, (-2000.0, 2000.0), (-30.0, -28.0), NEAR_BLACK, 100));
            }
            v
        };
        assert_eq!(covered(ap), 27);
        // Two copies of a 40 % piece cover 40 %, not 80 %.
        let twice = |ap: &Airport| {
            vec![
                piece_on(ap, (-2000.0, -400.0), (-30.0, 30.0), NEAR_BLACK, 5),
                piece_on(ap, (-2000.0, -400.0), (-30.0, 30.0), NEAR_BLACK, 5),
            ]
        };
        assert_eq!(covered(twice), 1, "the union is 40 %, under half");
    }
}
