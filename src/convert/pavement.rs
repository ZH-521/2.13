//! Pavement: aprons and drawn taxiway surfaces.
//!
//! Aprons: MSFS 2024 airports supply thousands of overlapping pieces (O'Hare:
//! 18 623), each painted over the last. An unbounded union of them produced a
//! few giant polygons (one with 72 000 nodes and 4 200 holes) that X-Plane
//! silently fails to draw, leaving most of the airfield as grass. So pieces are
//! merged only where it is safe and bounded: the same surface at the same MSFS
//! draw priority, and only with pieces whose centre falls in the same 200 m
//! tile. The groups are written in X-Plane's order, top-down: the highest MSFS
//! priority first (a signed value, so -1 goes after 0), groups of equal priority
//! with the later record first, as MSFS draws the later record on top. A piece of
//! opacity below 255 (soft) is never merged with an opaque one and its groups
//! form a class of their own, written after the opaque groups and after the
//! path rows (below).
//!
//! Drawn taxiway surfaces, which the converter builds itself from clean
//! rectangles and polygonal junction joins, are still unioned into outlines
//! and written after the aprons. X-Plane draws the pavement of the apt.dat in file order, top-down
//! (the first row is on top, the last piece "will be rendered underneath any
//! others with which it overlaps"), and MSFS draws an apron over a taxi path
//! beneath it, so the path rows come after the opaque aprons and lie under them;
//! the soft apron rows come after the path rows, so X-Plane shows the paths and
//! the opaque rows through them, as MSFS shows them through a see-through piece
//! (no row is dropped: where nothing lies beneath, the soft row still shows, and
//! WED and the physics keep it). Within the
//! taxiway block the rows are written concrete first and soft ground last,
//! so X-Plane draws concrete on top of soft ground where those pieces overlap
//! (see `draw_rank`).

use std::collections::{BTreeMap, HashMap};

use crate::geo::poly::{self, Ring, Shape};
use crate::geo::Plane;
use crate::model::{Airport, PathKind};
use crate::xplane::apt::{self, surface, AptAirport, Node};

use super::tables::{apron_code, shaded_surface_code};
use super::{Options, Report};

/// File order of the taxiway surfaces: concrete first, then asphalt, snow, and
/// soft ground last. X-Plane draws the first row of the file on top, so where the
/// converter's own pieces overlap, concrete lies on top of asphalt and soft
/// ground lies underneath, as a hard surface does in MSFS.
fn draw_rank(code: u8) -> u8 {
    match code {
        surface::CONCRETE | 50..=57 => 0,
        surface::ASPHALT | 20..=38 => 1,
        surface::SNOW_ICE => 2,
        surface::GRASS | surface::DIRT | surface::GRAVEL | surface::DRY_LAKEBED => 3,
        _ => 4,
    }
}

fn surface_name(code: u8) -> &'static str {
    match code {
        surface::ASPHALT | 20..=38 => "Asphalt",
        surface::CONCRETE | 50..=57 => "Concrete",
        surface::GRASS => "Grass",
        surface::DIRT => "Dirt",
        surface::GRAVEL => "Gravel",
        surface::SNOW_ICE => "Snow",
        _ => "Pavement",
    }
}

fn ring_to_nodes(plane: &Plane, ring: &Ring) -> Vec<Node> {
    ring.iter()
        .map(|&(x, y)| {
            let p = plane.to_latlon(x, y);
            Node::at(p.lat, p.lon)
        })
        .collect()
}

/// X-Plane expects outer boundaries counter-clockwise and holes clockwise.
fn oriented(mut ring: Ring, ccw: bool) -> Ring {
    if (poly::signed_area(&ring) > 0.0) != ccw {
        ring.reverse();
    }
    ring
}

fn push_shape(out: &mut AptAirport, plane: &Plane, code: u8, heading: f32, name: String, shape: Shape) {
    let mut rings = vec![ring_to_nodes(plane, &oriented(shape.outer, true))];
    rings.extend(shape.holes.into_iter().map(|h| ring_to_nodes(plane, &oriented(h, false))));
    out.pavements.push(apt::Pavement {
        surface: code,
        smoothness: 0.25,
        heading: if heading.is_finite() { heading.rem_euclid(360.0) } else { 0.0 },
        name,
        rings,
    });
}

/// Fill the outside of a two-segment taxiway bend with a mitered triangle.
/// Segment quads already cover the inside of the bend; directions point away
/// from the shared node and widths are the corresponding full segment widths.
fn mitered_join_wedge(
    centre: (f64, f64),
    a: (f64, f64, f64),
    b: (f64, f64, f64),
) -> Option<Ring> {
    let cross = a.0 * b.1 - a.1 * b.0;
    if !cross.is_finite() || cross.abs() < 1.0e-5 {
        return None;
    }
    let side = -cross.signum();
    let ha = a.2.max(0.0) * 0.5;
    let hb = b.2.max(0.0) * 0.5;
    let pa = (centre.0 - a.1 * side * ha, centre.1 + a.0 * side * ha);
    let pb = (centre.0 + b.1 * side * hb, centre.1 - b.0 * side * hb);
    let q = (pb.0 - pa.0, pb.1 - pa.1);
    let t = (q.0 * b.1 - q.1 * b.0) / cross;
    let miter = (pa.0 + a.0 * t, pa.1 + a.1 * t);
    let max_miter = a.2.max(b.2).max(0.0) * 3.0;
    if !miter.0.is_finite() || !miter.1.is_finite()
        || (miter.0 - centre.0).hypot(miter.1 - centre.1) > max_miter.max(0.05)
    {
        return None;
    }
    let triangle = vec![pa, miter, pb];
    (poly::signed_area(&triangle).abs() > 1.0e-6).then_some(triangle)
}

pub fn build(ap: &Airport, plane: &Plane, opts: &Options, out: &mut AptAirport, report: &mut Report) {
    // Drawn taxiway surfaces: a rectangle per segment and a mitered triangle
    // at a genuine two-way bend. Multiway arms meet at the shared node without
    // an extra square/diamond patch.
    // Taxiway pavement texture grain follows each path segment instead of
    // defaulting every generated surface to north. Quantise to 5-degree bins
    // so gently curving paths can still be unioned without visibly changing
    // the texture orientation at every source node.
    const TAXI_HEADING_BIN_DEG: f64 = 5.0;
    let mut taxiways: BTreeMap<(u8, i16), Vec<Ring>> = BTreeMap::new();
    let nodes: HashMap<usize, (f64, f64)> = ap.taxi_nodes.iter().map(|n| (n.index, plane.to_xy(n.pos))).collect();
    // Ordered by node, so required two-arm bend joins come out the same every run.
    // Multiway arm quads already overlap at their common endpoint; adding a
    // separate convex hull there creates a redundant square/diamond pavement.
    let mut degree: BTreeMap<usize, (usize, u8, Vec<(f64, f64, f64)>)> = BTreeMap::new();
    // At an airport whose ground is carried by projected meshes (the records,
    // whether or not their models are on this PC: in MSFS the ground there is
    // hard either way), X-Plane needs a hard surface for undrawn taxi paths
    // that lie outside a drawn apron. Parking radii are not converted into
    // invented stand pads: their circular footprints are not source geometry.
    let mesh_airport = !ap.projected_meshes.is_empty();
    let drawn_rings: Vec<((f64, f64, f64, f64), Ring)> = ap
        .aprons
        .iter()
        .filter(|a| a.is_drawn())
        .map(|a| {
            let ring: Ring = a.vertices.iter().map(|v| plane.to_xy(*v)).collect();
            let b = ring.iter().fold((f64::MAX, f64::MAX, f64::MIN, f64::MIN), |b, p| (b.0.min(p.0), b.1.min(p.1), b.2.max(p.0), b.3.max(p.1)));
            (b, ring)
        })
        .collect();
    let on_drawn_apron = |p: (f64, f64)| -> bool {
        drawn_rings.iter().any(|(b, ring)| p.0 >= b.0 && p.0 <= b.2 && p.1 >= b.1 && p.1 <= b.3 && poly::contains(ring, p))
    };
    for p in &ap.taxi_paths {
        let kind_paints = !matches!(p.kind, PathKind::Runway | PathKind::PaintedLine | PathKind::Unknown);
        let under_mesh = mesh_airport
            && !p.draw_surface
            && matches!(p.kind, PathKind::Taxi | PathKind::Path | PathKind::Parking)
            && match (nodes.get(&p.start), nodes.get(&p.end)) {
                (Some(&a), Some(&b)) => !on_drawn_apron(((a.0 + b.0) / 2.0, (a.1 + b.1) / 2.0)),
                _ => false,
            };
        let paints = (p.draw_surface && kind_paints) || under_mesh;
        if !paints || p.width_m <= 0.0 {
            continue;
        }
        let mut code = shaded_surface_code(&p.surface, p.brightness);
        if code == surface::TRANSPARENT {
            if !under_mesh {
                continue;
            }
            // Under a mesh the look comes from the mesh; the path is painted
            // for the physics, so a transparent surface becomes asphalt.
            code = surface::ASPHALT;
        }
        let (Some(&a), Some(&b)) = (nodes.get(&p.start), nodes.get(&p.end)) else {
            report.dropped("taxiway surfaces with missing nodes", 1);
            continue;
        };
        let quad = poly::segment_quad(a, b, p.width_m as f64);
        if quad.is_empty() {
            continue;
        }
        let heading = (b.0 - a.0).atan2(b.1 - a.1).to_degrees().rem_euclid(180.0);
        let heading_bin = (heading / TAXI_HEADING_BIN_DEG).round() as i16 % 36;
        taxiways.entry((code, heading_bin)).or_default().push(quad);
        if under_mesh {
            report.converted("undrawn paths painted under projected meshes", 1);
        }
        let direction_at_start = (b.0 - a.0, b.1 - a.1);
        let direction_at_end = (a.0 - b.0, a.1 - b.1);
        for (n, direction) in [(p.start, direction_at_start), (p.end, direction_at_end)] {
            let length = direction.0.hypot(direction.1).max(1.0e-9);
            let e = degree.entry(n).or_insert((0, code, Vec::new()));
            e.0 += 1;
            e.2.push((direction.0 / length, direction.1 / length, f64::from(p.width_m)));
        }
    }
    for (n, (deg, code, directions)) in degree {
        // Segment quads share the actual endpoint and already cover the centre
        // of a multiway node. Do not add a standalone hull there: at a T this
        // is exactly the conspicuous square patch WED shows on top of the arms.
        if deg != 2 { continue; }
        let Some(&centre) = nodes.get(&n) else { continue };
        if let [a, b] = directions.as_slice() {
            let dot = a.0 * b.0 + a.1 * b.1;
            let changes_direction = dot > -0.984_807_753; // >10° from a straight continuation
            if changes_direction {
                if let Some(join) = mitered_join_wedge(centre, *a, *b) {
                    taxiways.entry((code, 0)).or_default().push(join);
                }
            }
        }
    }
    // Do not synthesise circular pads around parking positions outside drawn
    // aprons. Their radius is an aircraft-size hint, not a source pavement
    // outline; turning it into a 16-sided polygon created conspicuous phantom
    // circles at large numbers of stands. Real taxiway lead-in quads remain
    // above, and source apron geometry remains authoritative for stand areas.
    // Aprons: (soft, priority, surface) groups, each split into tiles by piece
    // centre. A soft piece is one of opacity below 255 (MSFS draws it see-through;
    // a feather-only piece of opacity 255 is opaque).
    const TILE: f64 = 200.0;
    struct Group {
        first: usize,
        soft: bool,
        priority: i32,
        code: u8,
        heading: f32,
        tiles: BTreeMap<(i64, i64), Vec<Ring>>,
    }
    let mut groups: Vec<Group> = Vec::new();
    // Keep distinct source or inferred texture headings in separate pavement groups.
    // A zero MSFS rotation is common in exported aprons, so use the pavement's
    // long axis as a deterministic fallback instead of writing zero everywhere.
    let mut group_of: HashMap<(bool, i32, u8, i32), usize> = HashMap::new();
    for (i, a) in ap.aprons.iter().enumerate() {
        let code = apron_code(a);
        // An apron of opacity 0 draws nothing in MSFS (authors use it to exclude
        // grass); it is written nowhere.
        if a.draw && a.opacity() == 0 {
            report.dropped("aprons of opacity 0 (not drawn)", 1);
            continue;
        }
        if !a.draw || code == surface::TRANSPARENT || code == surface::WATER {
            report.dropped("decals, invisible and water aprons", 1);
            continue;
        }
        let ring = poly::dedup(&a.vertices.iter().map(|v| plane.to_xy(*v)).collect::<Vec<_>>());
        if ring.len() < 3 || poly::signed_area(&ring).abs() < 0.5 {
            report.dropped("degenerate aprons", 1);
            continue;
        }
        // MSFS stores the priority as a u32 holding a signed value.
        let priority = a.priority as i32;
        let soft = a.opacity() < 255;
        let heading = a.uv_heading_degrees.unwrap_or_else(|| {
            crate::decals::effective_apron_texture_heading(
                &a.vertices, a.tiling_frame.as_deref(), a.uv_rotation,
            )
        });
        tracing::info!(
            "{} apron {}: effective pavement texture heading {:.2} deg (model rotation {:.3} deg; {} outline vertices)",
            ap.icao,
            i + 1,
            heading,
            a.uv_rotation.to_degrees(),
            ring.len(),
        );
        // Quantize only the grouping key; retain the unrounded angle for output.
        let heading_key = (heading * 1000.0).round() as i32;
        let g = *group_of.entry((soft, priority, code, heading_key)).or_insert_with(|| {
            groups.push(Group {
                first: i,
                soft,
                priority,
                code,
                heading,
                tiles: BTreeMap::new(),
            });
            groups.len() - 1
        });
        let n = ring.len() as f64;
        let (cx, cy) = ring.iter().fold((0.0, 0.0), |acc, p| (acc.0 + p.0 / n, acc.1 + p.1 / n));
        let tile = ((cx / TILE).floor() as i64, (cy / TILE).floor() as i64);
        groups[g].tiles.entry(tile).or_default().push(ring);
        report.converted("apron pieces", 1);
    }
    // X-Plane draws the first row on top, MSFS the higher priority and, among equal
    // priorities, the later record: so within a class the highest signed priority
    // comes first, and of equal priorities the group that starts later.
    groups.sort_by_key(|g| (g.soft, std::cmp::Reverse(g.priority), std::cmp::Reverse(g.first)));
    let (soft_groups, opaque_groups): (Vec<Group>, Vec<Group>) = groups.into_iter().partition(|g| g.soft);
    let mut counts: HashMap<u8, usize> = HashMap::new();
    fn write_groups(airport_id: &str, groups: Vec<Group>, plane: &Plane, opts: &Options, out: &mut AptAirport, report: &mut Report, counts: &mut HashMap<u8, usize>) {
        for g in groups {
            let name = surface_name(g.code);
            for (_, rings) in g.tiles {
                let pieces = |rings: Vec<Ring>| -> Vec<Shape> { rings.into_iter().map(|outer| Shape { outer, holes: vec![] }).collect() };
                let shapes = if opts.union && rings.len() > 1 {
                    poly::union(rings.clone()).unwrap_or_else(|e| {
                        report.warn(format!("{name} apron union failed ({e}); writing pieces"));
                        pieces(rings)
                    })
                } else {
                    pieces(rings)
                };
                for shape in shapes {
                    let n = counts.entry(g.code).or_default();
                    *n += 1;
                    let pavement_name = format!("{name} {n}");
                    tracing::info!(
                        "{}: apt.dat row 110 '{}' texture heading {:.2}° (WED field 4)",
                        airport_id, pavement_name, g.heading,
                    );
                    push_shape(out, plane, g.code, g.heading, pavement_name, shape);
                    report.converted("apron polygons", 1);
                }
            }
        }
    }
    write_groups(&ap.icao, opaque_groups, plane, opts, out, report, &mut counts);

    // The converter's own taxi-path rows go after every opaque apron row:
    // X-Plane draws the first pavement of the file on top, and MSFS draws an apron
    // over a taxi path beneath it (at Dubai 99 % of the painted path area lies under
    // a drawn apron), so the path must lie under the apron, not over it. The soft
    // apron rows (below) come after the paths, see the end of this function.
    let mut taxiway_groups: Vec<(u8, i16)> = taxiways.keys().copied().collect();
    taxiway_groups.sort_by_key(|&(code, heading_bin)| (draw_rank(code), code, heading_bin));
    for (code, heading_bin) in taxiway_groups {
        let rings = taxiways.remove(&(code, heading_bin)).unwrap_or_default();
        let heading = f32::from(heading_bin) * TAXI_HEADING_BIN_DEG as f32;
        let name = surface_name(code);
        report.converted("taxiway surface pieces", rings.len());
        let shapes: Vec<Shape> = if opts.union {
            match poly::union(rings.clone()) {
                Ok(s) => s,
                Err(e) => {
                    report.warn(format!("{name} taxiway union failed ({e}); writing pieces"));
                    rings.into_iter().map(|outer| Shape { outer, holes: vec![] }).collect()
                }
            }
        } else {
            rings.into_iter().map(|outer| Shape { outer, holes: vec![] }).collect()
        };
        for (i, shape) in shapes.into_iter().enumerate() {
            push_shape(out, plane, code, heading, format!("{name} taxiway {}", i + 1), shape);
            report.converted("taxiway surface polygons", 1);
        }
    }

    // The soft apron rows go last of all: a soft piece (opacity below 255) has its
    // translucent drape above everything, and its row is only the pavement WED shows
    // and the physics use where nothing else lies. X-Plane draws the first row on
    // top, so a soft row written last is hidden wherever any opaque row or path row
    // lies, as MSFS shows the piece beneath through the soft one. No row is dropped.
    write_groups(&ap.icao, soft_groups, plane, opts, out, report, &mut counts);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geo::LatLon;
    use crate::model::*;

    fn square(lat: f64, lon: f64, d: f64, s: Surface) -> Apron {
        Apron {
            surface: s,
            draw: true,
            vertices: vec![
                LatLon::new(lat, lon),
                LatLon::new(lat + d, lon),
                LatLon::new(lat + d, lon + d),
                LatLon::new(lat, lon + d),
            ],
            ..Default::default()
        }
    }

    fn run(ap: &Airport, union: bool) -> (AptAirport, Report) {
        let plane = Plane::new(ap.datum);
        let mut out = AptAirport::default();
        let mut report = Report::default();
        let opts = Options {
            union,
            ..Default::default()
        };
        build(ap, &plane, &opts, &mut out, &mut report);
        (out, report)
    }

    #[test]
    fn apron_uv_rotation_becomes_pavement_texture_heading() {
        let mut a = square(25.250, 55.360, 0.001, Surface::Asphalt);
        a.uv_rotation = std::f32::consts::FRAC_PI_3;
        let ap = Airport {
            datum: LatLon::new(25.25, 55.36),
            aprons: vec![a],
            ..Default::default()
        };
        let (out, _) = run(&ap, false);
        assert_eq!(out.pavements.len(), 1);
        assert!((out.pavements[0].heading - 60.0).abs() < 0.01,
            "MSFS BGL stores the pavement texture heading clockwise from true north");
    }

    #[test]
    fn aprons_with_different_texture_headings_are_not_unioned() {
        let mut a = square(25.250, 55.360, 0.001, Surface::Asphalt);
        a.uv_rotation = 0.0;
        let mut b = square(25.250, 55.360, 0.001, Surface::Asphalt);
        b.uv_rotation = std::f32::consts::FRAC_PI_2;
        let ap = Airport {
            datum: LatLon::new(25.25, 55.36),
            aprons: vec![a, b],
            ..Default::default()
        };
        let (out, _) = run(&ap, true);
        assert_eq!(out.pavements.len(), 2,
            "overlapping aprons with different texture headings must remain separate");
        assert!(out.pavements.iter().any(|p| (p.heading - 0.0).abs() < 0.01));
        assert!(out.pavements.iter().any(|p| (p.heading - 90.0).abs() < 0.01));
    }

    #[test]
    fn zero_msfs_rotation_infers_heading_from_elongated_apron_axis() {
        let datum = LatLon::new(25.25, 55.36);
        let plane = Plane::new(datum);
        let heading = 32.0f64.to_radians();
        let along = (heading.sin(), heading.cos());
        let across = (heading.cos(), -heading.sin());
        let centre = (0.0, 0.0);
        let mut a = square(25.250, 55.360, 0.001, Surface::Asphalt);
        a.uv_rotation = 0.0;
        a.vertices = [(-35.0, -9.0), (35.0, -9.0), (35.0, 9.0), (-35.0, 9.0)]
            .into_iter()
            .map(|(x, y)| {
                let east = centre.0 + along.0 * x + across.0 * y;
                let north = centre.1 + along.1 * x + across.1 * y;
                plane.to_latlon(east, north)
            })
            .collect();
        let ap = Airport { datum, aprons: vec![a], ..Default::default() };
        let (out, _) = run(&ap, false);
        assert_eq!(out.pavements.len(), 1);
        assert!((out.pavements[0].heading - 32.0).abs() < 1.0,
            "zero source rotation should fall back to the elongated pavement's major axis: {}", out.pavements[0].heading);
    }

    #[test]
    fn split_apron_uses_parent_tiling_frame_for_texture_heading() {
        let datum = LatLon::new(22.31610842, 113.91379014);
        let plane = Plane::new(datum);
        let angle = 79.64f64.to_radians();
        let along = (angle.sin(), angle.cos());
        let across = (angle.cos(), -angle.sin());
        let frame = [(-300.0, -70.0), (300.0, -70.0), (300.0, 70.0), (-300.0, 70.0)]
            .into_iter()
            .map(|(x, y)| plane.to_latlon(
                along.0 * x + across.0 * y,
                along.1 * x + across.1 * y,
            ))
            .collect::<Vec<_>>();
        let mut piece = square(datum.lat, datum.lon, 0.00015, Surface::Asphalt);
        piece.uv_rotation = 0.0;
        piece.tiling_frame = Some(frame);
        let ap = Airport { datum, aprons: vec![piece], ..Default::default() };
        let (out, _) = run(&ap, false);
        assert_eq!(out.pavements.len(), 1);
        assert!((out.pavements[0].heading - 79.64).abs() < 0.1,
            "split pieces must inherit the parent's non-zero heading, got {:.2}°", out.pavements[0].heading);
    }

    #[test]
    fn msfs_d0_apron_parser_preserves_geometry_for_zero_rotation_heading_inference() {
        use crate::bgl::file::RecordSlice;
        use crate::bgl::records::apron::parse_apron;
        use crate::bgl::records::geoscan::Near;
        use crate::bgl::records::ids::AP_APRON_FIRST_MSFS_NEW;
        use crate::bgl::testutil::{record, Bytes};

        let datum = LatLon::new(22.31610842, 113.91379014);
        let plane = Plane::new(datum);
        let heading = 79.64f64.to_radians();
        let along = (heading.sin(), heading.cos());
        let across = (heading.cos(), -heading.sin());
        let vertices = [(-300.0, -70.0), (300.0, -70.0), (300.0, 70.0), (-300.0, 70.0)]
            .into_iter()
            .map(|(x, y)| plane.to_latlon(along.0 * x + across.0 * y, along.1 * x + across.1 * y))
            .collect::<Vec<_>>();
        let mut body = Bytes::new()
            .u8(3).u8(255).raw(&[0, 0, 0, 0])
            .zeros(16)
            .f32(25.0).f32(0.0).f32(0.0)
            .u32(1).u32(0)
            .u16(4).u16(2);
        for point in &vertices {
            body = body.pos2(point.lat, point.lon);
        }
        let body = body.u16(0).u16(1).u16(2).u16(0).u16(2).u16(3).done();
        let bytes = record(AP_APRON_FIRST_MSFS_NEW, &body);
        let rec = RecordSlice { id: AP_APRON_FIRST_MSFS_NEW, offset: 0, data: &bytes };
        let parsed = parse_apron(&rec, &Near::new(datum.lat, datum.lon), &mut Vec::new()).unwrap();
        assert_eq!(parsed.vertices.len(), 4, "the D0 triangle boundary must survive parsing");
        assert_eq!(parsed.uv_rotation, 0.0, "this fixture exercises geometry fallback, not an explicit BGL rotation");
        let parsed_vertices = parsed.vertices.iter()
            .map(|&(lat, lon)| LatLon::new(lat, lon))
            .collect::<Vec<_>>();
        let inferred = crate::decals::effective_apron_texture_heading(
            &parsed_vertices, None, parsed.uv_rotation,
        );
        assert!((inferred - 79.64).abs() < 0.1,
            "the parsed D0 outline must supply a non-zero texture heading, got {inferred:.2}°");

        let apron = Apron {
            surface: Surface::Asphalt,
            draw: true,
            vertices: parsed.vertices.iter().map(|&(lat, lon)| LatLon::new(lat, lon)).collect(),
            uv_rotation: parsed.uv_rotation,
            ..Default::default()
        };
        let airport = Airport { datum, aprons: vec![apron], ..Default::default() };
        let (out, _) = run(&airport, false);
        assert_eq!(out.pavements.len(), 1);
        assert!((out.pavements[0].heading - 79.64).abs() < 0.1,
            "the parsed heading must reach the apt.dat pavement model, got {:.2}°", out.pavements[0].heading);
        let apt_text = crate::xplane::write(&crate::xplane::Apt { airports: vec![out], ..Default::default() });
        let row = apt_text.lines().find(|line| line.starts_with("110 "))
            .expect("the parsed apron must be emitted as an apt.dat pavement row");
        assert_eq!(row.split_whitespace().nth(3), Some("79.64"),
            "the inferred heading must survive the final apt.dat writer, got {row}");
    }

    #[test]
    fn vhhh_zero_rotation_apron_outlines_infer_their_distinct_texture_axes() {
        // Geometry measurements from the ten 0xD0 apron outlines in the
        // user's VHHH.bgl. Their BGL uv_rotation values are all exactly zero,
        // but each outline has a clear principal axis (minimum axis ratio 1.59).
        let measured = [
            (79.64f64, 12.805f64),
            (65.23, 3.413),
            (72.28, 6.528),
            (161.74, 77.399),
            (168.03, 13.752),
            (109.49, 1.598),
            (156.25, 12.252),
            (160.65, 2.984),
            (160.81, 18.584),
            (96.08, 2.362),
        ];
        let datum = LatLon::new(22.31610842, 113.91379014);
        let plane = Plane::new(datum);
        let mut aprons = Vec::new();
        for (index, (expected, axis_ratio)) in measured.iter().copied().enumerate() {
            let angle = expected.to_radians();
            let along = (angle.sin(), angle.cos());
            let across = (angle.cos(), -angle.sin());
            let length = axis_ratio.sqrt() * 100.0;
            let width = 100.0;
            let vertices = [
                (-length * 0.5, -width * 0.5),
                ( length * 0.5, -width * 0.5),
                ( length * 0.5,  width * 0.5),
                (-length * 0.5,  width * 0.5),
            ].into_iter().map(|(x, y)| {
                let east = along.0 * x + across.0 * y;
                let north = along.1 * x + across.1 * y;
                plane.to_latlon(east, north)
            }).collect::<Vec<_>>();
            let inferred = crate::decals::effective_apron_texture_heading(&vertices, None, 0.0);
            assert!((inferred - expected as f32).abs() < 0.05,
                "VHHH apron {} should infer {:.2}°, got {:.2}°", index + 1, expected, inferred);
            assert!(inferred > 1.0, "VHHH apron {} must not retain the default zero heading", index + 1);
            aprons.push(Apron { surface: Surface::Asphalt, draw: true, vertices, ..Default::default() });
        }
        let ap = Airport { datum, aprons, ..Default::default() };
        let (out, _) = run(&ap, false);
        assert_eq!(out.pavements.len(), measured.len(),
            "all ten VHHH-style apron headings must survive the apt.dat pavement grouping");
        for (expected, _) in measured {
            assert!(out.pavements.iter().any(|p| (p.heading - expected as f32).abs() < 0.05),
                "the apt.dat pavements must preserve the inferred {:.2}° heading", expected);
        }
    }

    #[test]
    fn generated_taxiway_pavement_heading_follows_path_direction() {
        let ap = Airport {
            datum: LatLon::new(25.25, 55.36),
            taxi_nodes: vec![
                TaxiNode { index: 1, pos: LatLon::new(25.25, 55.36), ..Default::default() },
                TaxiNode { index: 2, pos: LatLon::new(25.251, 55.36), ..Default::default() },
            ],
            taxi_paths: vec![TaxiPath {
                start: 1, end: 2, kind: PathKind::Taxi, width_m: 24.0,
                draw_surface: true, surface: Surface::Asphalt, ..Default::default()
            }],
            ..Default::default()
        };
        let (out, _) = run(&ap, false);
        let generated = out.pavements.iter().find(|p| p.name.contains("taxiway"))
            .expect("a drawn taxi path must create a pavement row");
        assert!((generated.heading - 0.0).abs() < 2.6 || (generated.heading - 180.0).abs() < 2.6,
            "a north/south taxiway's texture grain should follow its axis: {}", generated.heading);
    }

    #[test]
    fn east_west_taxiway_pavement_heading_is_not_forced_to_zero() {
        let datum = LatLon::new(25.25, 55.36);
        let ap = Airport {
            datum,
            taxi_nodes: vec![
                TaxiNode { index: 1, pos: LatLon::new(25.25, 55.36), ..Default::default() },
                TaxiNode { index: 2, pos: LatLon::new(25.25, 55.361), ..Default::default() },
            ],
            taxi_paths: vec![TaxiPath {
                start: 1, end: 2, kind: PathKind::Taxi, width_m: 24.0,
                draw_surface: true, surface: Surface::Asphalt, ..Default::default()
            }],
            ..Default::default()
        };
        let (out, _) = run(&ap, false);
        let generated = out.pavements.iter().find(|p| p.name.contains("taxiway"))
            .expect("an east/west taxi path must create a pavement row");
        assert!((generated.heading - 90.0).abs() < 2.6 || (generated.heading - 270.0).abs() < 2.6,
            "an east/west taxiway's texture grain should follow its axis: {}", generated.heading);
    }

    #[test]
    fn same_surface_aprons_merge_in_priority_order() {
        let mut first = square(25.250, 55.360, 0.001, Surface::Asphalt);
        first.priority = 5;
        let mut below = square(25.2505, 55.3605, 0.001, Surface::Concrete);
        below.priority = u32::MAX; // -1: painted under priority 0 and up
        let mut overlap = square(25.2505, 55.3605, 0.001, Surface::Asphalt);
        overlap.priority = 5;
        let ap = Airport {
            datum: LatLon::new(25.25, 55.36),
            aprons: vec![first, below, overlap],
            ..Default::default()
        };
        let (out, report) = run(&ap, true);
        assert_eq!(out.pavements.len(), 2, "the two asphalt pieces merge");
        assert_eq!(out.pavements[0].surface, surface::ASPHALT, "the higher priority goes first: X-Plane draws the first row on top");
        assert_eq!(out.pavements[1].surface, surface::CONCRETE, "priority -1 goes last, under everything");
        assert_eq!(report.converted.get("apron pieces"), Some(&3));
        let (raw, _) = run(&ap, false);
        assert_eq!(raw.pavements.len(), 3, "without union every piece stands");
    }

    #[test]
    fn an_apron_row_is_shaded_by_its_tint_colour() {
        // Tint (28,28,29) is colour (94,94,95), luma 94, which X-Plane's row
        // curve shows from an albedo of 60: the asphalt rung from 55 to 75,
        // code 31.
        let mut a = square(25.250, 55.360, 0.001, Surface::Asphalt);
        a.tint = [28, 28, 29, 255];
        let ap = Airport {
            datum: LatLon::new(25.25, 55.36),
            aprons: vec![a],
            ..Default::default()
        };
        let (out, _) = run(&ap, false);
        assert_eq!(out.pavements.len(), 1);
        assert_eq!(out.pavements[0].surface, 31);
    }

    #[test]
    fn aprons_of_one_class_but_two_colours_are_two_surfaces() {
        let mut dark = square(25.250, 55.360, 0.001, Surface::Asphalt);
        dark.tint = [28, 28, 29, 255];
        let mut light = square(25.2505, 55.3605, 0.001, Surface::Asphalt);
        light.tint = [89, 89, 89, 255]; // colour 159, row albedo 110 -> 24
        let ap = Airport {
            datum: LatLon::new(25.25, 55.36),
            aprons: vec![dark, light],
            ..Default::default()
        };
        let (out, _) = run(&ap, true);
        let codes: Vec<u8> = out.pavements.iter().map(|p| p.surface).collect();
        assert_eq!(codes.len(), 2, "different shades do not merge");
        assert!(codes.contains(&31) && codes.contains(&24), "{codes:?}");
    }

    #[test]
    fn distant_pieces_are_not_merged_across_tiles() {
        let ap = Airport {
            datum: LatLon::new(25.25, 55.36),
            aprons: vec![
                square(25.250, 55.360, 0.0005, Surface::Asphalt),
                square(25.260, 55.370, 0.0005, Surface::Asphalt),
            ],
            ..Default::default()
        };
        let (out, _) = run(&ap, true);
        assert_eq!(out.pavements.len(), 2);
    }

    #[test]
    fn aprons_of_equal_priority_are_written_later_record_first() {
        let ap = Airport {
            datum: LatLon::new(25.25, 55.36),
            aprons: vec![
                square(25.260, 55.370, 0.001, Surface::Concrete),
                square(25.250, 55.360, 0.001, Surface::Asphalt),
                square(25.2505, 55.3605, 0.001, Surface::Asphalt),
                square(25.255, 55.365, 0.001, Surface::Grass),
            ],
            ..Default::default()
        };
        let (out, report) = run(&ap, false);
        assert_eq!(out.pavements.len(), 4, "without union, one polygon per apron");
        let order: Vec<u8> = out.pavements.iter().map(|p| p.surface).collect();
        assert_eq!(order, vec![surface::GRASS, surface::ASPHALT, surface::ASPHALT, surface::CONCRETE], "equal priority: the later record is drawn on top, so it comes first");
        assert!(out.pavements.iter().all(|p| p.rings.len() == 1), "no holes");
        assert_eq!(report.converted.get("apron polygons"), Some(&4));
        let (merged, _) = run(&ap, true);
        assert_eq!(merged.pavements.len(), 3, "the overlapping asphalt pair merges");
    }

    #[test]
    fn soft_aprons_are_also_written_higher_priority_first() {
        let mut low = soft(square(25.250, 55.360, 0.001, Surface::Concrete));
        low.priority = 1;
        let mut high = soft(square(25.260, 55.370, 0.001, Surface::Asphalt));
        high.priority = 5;
        let ap = Airport {
            datum: LatLon::new(25.25, 55.36),
            aprons: vec![low, high],
            ..Default::default()
        };
        let (out, _) = run(&ap, false);
        assert_eq!(out.pavements[0].surface, surface::ASPHALT, "the soft class is ordered the same way");
        assert_eq!(out.pavements[1].surface, surface::CONCRETE);
    }

    #[test]
    fn taxiway_rows_are_written_concrete_first_and_soft_ground_last() {
        let n = |index, lat| TaxiNode {
            index,
            pos: LatLon::new(lat, 55.36),
            ..Default::default()
        };
        let path = |start, end, s: Surface| TaxiPath {
            start,
            end,
            kind: PathKind::Taxi,
            width_m: 23.0,
            surface: s,
            draw_surface: true,
            ..Default::default()
        };
        let ap = Airport {
            datum: LatLon::new(25.25, 55.36),
            taxi_nodes: vec![n(0, 25.250), n(1, 25.252), n(2, 25.260), n(3, 25.262), n(4, 25.270), n(5, 25.272)],
            taxi_paths: vec![path(0, 1, Surface::Grass), path(2, 3, Surface::Asphalt), path(4, 5, Surface::Concrete)],
            ..Default::default()
        };
        let (out, _) = run(&ap, true);
        let order: Vec<u8> = out.pavements.iter().map(|p| p.surface).collect();
        assert_eq!(order, vec![surface::CONCRETE, surface::ASPHALT, surface::GRASS], "{:?}", out.pavements.iter().map(|p| p.name.clone()).collect::<Vec<_>>());
    }

    #[test]
    fn outer_rings_are_counter_clockwise() {
        let mut clockwise = square(25.250, 55.360, 0.001, Surface::Asphalt);
        clockwise.vertices.reverse();
        let ap = Airport {
            datum: LatLon::new(25.25, 55.36),
            aprons: vec![clockwise],
            ..Default::default()
        };
        let (out, _) = run(&ap, true);
        let plane = Plane::new(ap.datum);
        let ring: Ring = out.pavements[0].rings[0]
            .iter()
            .map(|n| plane.to_xy(LatLon::new(n.lat, n.lon)))
            .collect();
        assert!(poly::signed_area(&ring) > 0.0);
    }

    #[test]
    fn invisible_and_degenerate_aprons_are_dropped() {
        let mut hidden = square(25.25, 55.36, 0.001, Surface::Asphalt);
        hidden.draw = false;
        let sliver = Apron {
            surface: Surface::Asphalt,
            draw: true,
            vertices: vec![LatLon::new(25.25, 55.36), LatLon::new(25.2501, 55.36)],
            ..Default::default()
        };
        let ap = Airport {
            datum: LatLon::new(25.25, 55.36),
            aprons: vec![hidden, sliver, square(25.25, 55.36, 0.001, Surface::Transparent)],
            ..Default::default()
        };
        let (out, report) = run(&ap, true);
        assert!(out.pavements.is_empty());
        assert_eq!(report.dropped.values().sum::<usize>(), 3);
    }

    /// X-Plane draws apt.dat pavement top-down in file order, so the rows written
    /// first are drawn on top: every path row must come after every apron
    /// row (MSFS draws the apron over a path beneath it).
    fn assert_taxiway_rows_after_the_aprons(out: &AptAirport) {
        let is_taxiway = |p: &apt::Pavement| p.name.contains("taxiway");
        let first_taxiway = out.pavements.iter().position(is_taxiway).expect("a taxiway row");
        let last_apron = out.pavements.iter().rposition(|p| !is_taxiway(p)).expect("an apron row");
        assert!(last_apron < first_taxiway, "an apron row at {last_apron} comes after the taxiway row at {first_taxiway}: {:?}", out.pavements.iter().map(|p| p.name.clone()).collect::<Vec<_>>());
    }

    #[test]
    fn drawn_taxiways_are_unioned_and_go_after_the_aprons() {
        let n = |index, lat| TaxiNode {
            index,
            pos: LatLon::new(lat, 55.36),
            ..Default::default()
        };
        let path = |start, end| TaxiPath {
            start,
            end,
            kind: PathKind::Taxi,
            width_m: 23.0,
            surface: Surface::Asphalt,
            draw_surface: true,
            ..Default::default()
        };
        let ap = Airport {
            datum: LatLon::new(25.25, 55.36),
            taxi_nodes: vec![n(0, 25.250), n(1, 25.252), n(2, 25.254)],
            taxi_paths: vec![path(0, 1), path(1, 2)],
            aprons: vec![square(25.251, 55.3601, 0.0005, Surface::Concrete)],
            ..Default::default()
        };
        let (out, _) = run(&ap, true);
        assert_eq!(out.pavements.len(), 2, "one merged taxiway surface and one apron");
        assert_eq!(out.pavements[0].surface, surface::CONCRETE, "the apron is written first, X-Plane draws it on top");
        assert!(out.pavements[0].name.starts_with("Concrete ") && !out.pavements[0].name.contains("taxiway"));
        assert!(out.pavements[1].name.contains("taxiway"), "the path rows come after the apron");
        assert_taxiway_rows_after_the_aprons(&out);
        let (raw, _) = run(&ap, false);
        assert_eq!(raw.pavements.len(), 3, "without union: two straight quads and the apron; no redundant junction disc");
        assert_taxiway_rows_after_the_aprons(&raw);
        assert!(!raw.pavements[0].name.contains("taxiway"), "the first row of the file is the apron");
    }

    #[test]
    fn a_bent_taxiway_uses_a_miter_join_but_a_straight_split_does_not() {
        let datum = LatLon::new(59.65, 17.92);
        let n = |index, lat, lon| TaxiNode { index, pos: LatLon::new(lat, lon), ..Default::default() };
        let path = |start, end| TaxiPath {
            start, end, kind: PathKind::Taxi, width_m: 18.0,
            surface: Surface::Asphalt, draw_surface: true, ..Default::default()
        };
        let straight = Airport {
            datum,
            taxi_nodes: vec![n(0, 59.6500, 17.9200), n(1, 59.6510, 17.9200), n(2, 59.6520, 17.9200)],
            taxi_paths: vec![path(0, 1), path(1, 2)],
            ..Default::default()
        };
        let (straight_out, _) = run(&straight, false);
        assert_eq!(straight_out.pavements.len(), 2,
            "two collinear quads need no extra circular pavement at their shared node");

        let bent = Airport {
            datum,
            taxi_nodes: vec![n(0, 59.6500, 17.9200), n(1, 59.6510, 17.9200), n(2, 59.6510, 17.9210)],
            taxi_paths: vec![path(0, 1), path(1, 2)],
            ..Default::default()
        };
        let (bent_out, _) = run(&bent, false);
        assert_eq!(bent_out.pavements.len(), 3,
            "a right-angle bend needs one join polygon to avoid a notch");
        assert!(bent_out.pavements.iter().filter(|p| p.name.contains("taxiway"))
            .any(|p| p.rings.first().is_some_and(|ring| ring.len() == 3)),
            "the bend should use a miter triangle, not a circular pavement disc");
    }

    #[test]
    fn multiway_taxiway_junction_does_not_create_a_redundant_square_patch() {
        let datum = LatLon::new(25.25, 55.36);
        let node = |index, lat, lon| TaxiNode { index, pos: LatLon::new(lat, lon), ..Default::default() };
        let path = |start, end| TaxiPath {
            start, end, kind: PathKind::Taxi, width_m: 18.0,
            surface: Surface::Asphalt, draw_surface: true, ..Default::default()
        };
        let ap = Airport {
            datum,
            taxi_nodes: vec![
                node(0, 25.2500, 55.3600),
                node(1, 25.2510, 55.3600),
                node(2, 25.2500, 55.3610),
                node(3, 25.2490, 55.3600),
            ],
            taxi_paths: vec![path(0, 1), path(0, 2), path(0, 3)],
            ..Default::default()
        };
        let (out, _) = run(&ap, false);
        let taxiway_rings: Vec<&Vec<Node>> = out.pavements.iter()
            .filter(|p| p.name.contains("taxiway"))
            .flat_map(|p| p.rings.iter())
            .collect();
        assert_eq!(taxiway_rings.len(), 3,
            "the three actual taxiway arms are sufficient; no extra centre hull should be emitted");
        assert!(taxiway_rings.iter().all(|ring| ring.len() == 4),
            "only the source arm quads should remain, not a separate square join: {:?}",
            taxiway_rings.iter().map(|ring| ring.len()).collect::<Vec<_>>());
    }

    #[test]
    fn under_mesh_paths_remain_but_stands_do_not_create_synthetic_circle_pads() {
        let mut on_apron = square(59.6500, 17.9200, 0.002, Surface::Asphalt);
        on_apron.priority = 0;
        let mut later = square(59.6700, 17.9300, 0.001, Surface::Concrete);
        later.priority = 7;
        let ap = Airport {
            datum: LatLon::new(59.65, 17.92),
            taxi_nodes: vec![node(0, 0.01, 0.0), node(1, 0.011, 0.001)],
            taxi_paths: vec![undrawn_path(0, 1, PathKind::Taxi)],
            parkings: vec![Parking { index: 10, pos: LatLon::new(59.64, 17.92), radius_m: 20.0, ..Default::default() }],
            aprons: vec![on_apron, later],
            projected_meshes: vec![mesh()],
            ..Default::default()
        };
        for union in [false, true] {
            let (out, report) = run(&ap, union);
            assert_eq!(report.converted.get(PATHS_COUNT), Some(&1), "the under-mesh path was painted");
            assert_eq!(report.converted.get(STANDS_COUNT), None,
                "a parking radius is not a source pavement and must not create a circular pad");
            let taxiway_rows = out.pavements.iter().filter(|p| p.name.contains("taxiway")).collect::<Vec<_>>();
            assert_eq!(taxiway_rows.len(), 1, "only the real taxi-path quad should be written");
            assert_eq!(out.pavements.iter().filter(|p| !p.name.contains("taxiway")).count(), 2, "both aprons are written");
            assert_taxiway_rows_after_the_aprons(&out);
        }
    }

    fn mesh() -> ProjectedMesh {
        use crate::bgl::records::scenery::RawPlacement;
        ProjectedMesh {
            placement: RawPlacement {
                lat: 59.65,
                lon: 17.92,
                alt_m: 0.0,
                agl: true,
                pitch: 0.0,
                bank: 0.0,
                heading: 0.0,
                scale: 1.0,
                guid: crate::bgl::guid::Guid([0; 16]),
            },
            layer: 1,
        }
    }

    fn node(i: usize, dlat: f64, dlon: f64) -> TaxiNode {
        TaxiNode {
            index: i,
            pos: LatLon::new(59.65 + dlat, 17.92 + dlon),
            ..Default::default()
        }
    }

    fn undrawn_path(a: usize, b: usize, kind: PathKind) -> TaxiPath {
        TaxiPath {
            start: a,
            end: b,
            kind,
            width_m: 23.0,
            surface: Surface::Asphalt,
            draw_surface: false,
            ..Default::default()
        }
    }

    const PATHS_COUNT: &str = "undrawn paths painted under projected meshes";
    const STANDS_COUNT: &str = "stands painted under projected meshes";

    #[test]
    fn at_a_mesh_airport_only_undrawn_paths_off_any_apron_are_painted() {
        let mut on_apron = square(59.6500, 17.9200, 0.002, Surface::Asphalt); // covers the first path's midpoint
        on_apron.priority = 0;
        let ap = Airport {
            datum: LatLon::new(59.65, 17.92),
            taxi_nodes: vec![node(0, 0.0, 0.0), node(1, 0.001, 0.001), node(2, 0.01, 0.0), node(3, 0.011, 0.001), node(4, 0.02, 0.0), node(5, 0.021, 0.001)],
            taxi_paths: vec![
                undrawn_path(0, 1, PathKind::Taxi),
                undrawn_path(2, 3, PathKind::Taxi),
                undrawn_path(4, 5, PathKind::Vehicle),
            ],
            parkings: vec![
                Parking { index: 10, pos: LatLon::new(59.66, 17.92), radius_m: 20.0, ..Default::default() },
                Parking { index: 11, pos: LatLon::new(59.6505, 17.9205), radius_m: 20.0, ..Default::default() },
            ],
            aprons: vec![on_apron],
            projected_meshes: vec![mesh()],
            ..Default::default()
        };
        let (out, report) = run(&ap, false);
        assert_eq!(report.converted.get(PATHS_COUNT), Some(&1), "the path off the apron; not the one on it, not the vehicle path");
        assert_eq!(report.converted.get(STANDS_COUNT), None,
            "parking radii must not produce synthetic circular pavement pads");
        // The painted taxi-path quad and the one source apron.
        assert_eq!(out.pavements.len(), 2);
        assert_eq!(out.pavements.iter().filter(|p| p.surface == surface::ASPHALT).count(), 2);
        let no_mesh = Airport { projected_meshes: Vec::new(), ..ap };
        let (out, report) = run(&no_mesh, false);
        assert_eq!(report.converted.get(PATHS_COUNT), None);
        assert_eq!(report.converted.get(STANDS_COUNT), None);
        assert_eq!(out.pavements.len(), 1, "without records only the apron is written");
    }

    #[test]
    fn a_transparent_path_under_a_mesh_is_painted_as_asphalt_and_counted() {
        let mut under = undrawn_path(0, 1, PathKind::Path);
        under.surface = Surface::Transparent;
        let mut drawn = undrawn_path(2, 3, PathKind::Path);
        drawn.surface = Surface::Transparent;
        drawn.draw_surface = true;
        let ap = Airport {
            datum: LatLon::new(59.65, 17.92),
            taxi_nodes: vec![node(0, 0.0, 0.0), node(1, 0.001, 0.001), node(2, 0.01, 0.0), node(3, 0.011, 0.001)],
            taxi_paths: vec![under, drawn],
            projected_meshes: vec![mesh()],
            ..Default::default()
        };
        let (out, report) = run(&ap, false);
        assert_eq!(report.converted.get(PATHS_COUNT), Some(&1), "the drawn transparent path stays skipped");
        assert_eq!(out.pavements.len(), 1);
        assert_eq!(out.pavements[0].surface, surface::ASPHALT);
    }

    #[test]
    fn the_counts_equal_the_rings_painted() {
        let mut zero_width = undrawn_path(2, 3, PathKind::Taxi);
        zero_width.width_m = 0.0;
        let ap = Airport {
            datum: LatLon::new(59.65, 17.92),
            taxi_nodes: vec![node(0, 0.0, 0.0), node(1, 0.001, 0.001), node(2, 0.01, 0.0), node(3, 0.011, 0.001), node(4, 0.02, 0.0)],
            taxi_paths: vec![
                undrawn_path(0, 1, PathKind::Taxi),
                zero_width,
                undrawn_path(4, 4, PathKind::Taxi), // both ends one node: no quad
            ],
            parkings: vec![
                Parking { index: 10, pos: LatLon::new(59.66, 17.92), radius_m: 20.0, ..Default::default() },
                Parking { index: 11, pos: LatLon::new(59.67, 17.92), radius_m: 0.0, ..Default::default() },
                Parking { index: 12, pos: LatLon::new(f64::NAN, 17.92), radius_m: 20.0, ..Default::default() },
            ],
            projected_meshes: vec![mesh()],
            ..Default::default()
        };
        let (out, report) = run(&ap, false);
        assert_eq!(report.converted.get(PATHS_COUNT), Some(&1), "the zero-width and the empty-quad paths are not counted");
        assert_eq!(report.converted.get(STANDS_COUNT), None,
            "stand radius is metadata, not pavement geometry");
        assert_eq!(report.converted.get("taxiway surface pieces"), Some(&1), "only the valid path quad is pushed");
        assert_eq!(out.pavements.len(), 1);
    }

    #[test]
    fn a_drawn_apron_of_opacity_zero_is_written_nowhere_and_counted() {
        let mut clear = square(25.250, 55.360, 0.001, Surface::Asphalt);
        clear.clear = 255; // opacity 0
        let mut faint = square(25.252, 55.362, 0.001, Surface::Asphalt);
        faint.clear = 254; // opacity 1: still drawn
        let ap = Airport {
            datum: LatLon::new(25.25, 55.36),
            aprons: vec![clear, faint],
            ..Default::default()
        };
        let (out, report) = run(&ap, false);
        assert_eq!(out.pavements.len(), 1, "only the opacity-1 piece is a row");
        assert_eq!(report.dropped.get("aprons of opacity 0 (not drawn)"), Some(&1));
        assert_eq!(report.converted.get("apron pieces"), Some(&1));
    }

    #[test]
    fn an_under_mesh_path_over_an_apron_of_opacity_zero_is_painted() {
        // The same path as in the apron test above: its midpoint lies on the
        // apron, which hides it when the apron draws and not when it is clear.
        let path_over = |clear: u8| {
            let mut on_apron = square(59.6500, 17.9200, 0.002, Surface::Asphalt);
            on_apron.clear = clear;
            Airport {
                datum: LatLon::new(59.65, 17.92),
                taxi_nodes: vec![node(0, 0.0, 0.0), node(1, 0.001, 0.001)],
                taxi_paths: vec![undrawn_path(0, 1, PathKind::Taxi)],
                parkings: vec![Parking { index: 10, pos: LatLon::new(59.6505, 17.9205), radius_m: 20.0, ..Default::default() }],
                aprons: vec![on_apron],
                projected_meshes: vec![mesh()],
                ..Default::default()
            }
        };
        let (_, hidden) = run(&path_over(0), false);
        assert_eq!(hidden.converted.get(PATHS_COUNT), None, "a drawn apron hides the path");
        assert_eq!(hidden.converted.get(STANDS_COUNT), None);
        let (out, shown) = run(&path_over(255), false);
        assert_eq!(shown.converted.get(PATHS_COUNT), Some(&1), "an apron of opacity 0 does not");
        assert_eq!(shown.converted.get(STANDS_COUNT), None);
        assert_eq!(out.pavements.len(), 1, "only the path quad; the clear apron has no row");
    }

    /// A soft piece: opacity 100 (clear = 155).
    fn soft(mut a: Apron) -> Apron {
        a.clear = 155;
        a
    }

    /// The row kinds in file order: 'o' an opaque apron row (Concrete), 's' a
    /// soft apron row (Asphalt), 't' a taxi-path row.
    fn kinds(out: &AptAirport) -> String {
        out.pavements
            .iter()
            .map(|p| if p.name.contains("taxiway") { 't' } else if p.name.starts_with("Concrete ") { 'o' } else { 's' })
            .collect()
    }

    #[test]
    fn a_soft_piece_is_written_after_every_opaque_piece_whatever_the_priority() {
        // Soft high-priority over opaque low-priority: after it (as before).
        let mut low = square(25.250, 55.360, 0.001, Surface::Concrete);
        low.priority = 1;
        let mut high_soft = soft(square(25.2505, 55.3605, 0.001, Surface::Asphalt));
        high_soft.priority = 5;
        // Soft low-priority beside an opaque high-priority piece: still after it.
        let mut low_soft = soft(square(25.260, 55.370, 0.001, Surface::Asphalt));
        low_soft.priority = 0;
        let mut high = square(25.265, 55.375, 0.001, Surface::Concrete);
        high.priority = 9;
        let ap = Airport {
            datum: LatLon::new(25.25, 55.36),
            aprons: vec![low_soft, low, high_soft, high],
            ..Default::default()
        };
        for union in [false, true] {
            let (out, _) = run(&ap, union);
            assert_eq!(kinds(&out), "ooss", "union {union}: {:?}", out.pavements.iter().map(|p| p.name.clone()).collect::<Vec<_>>());
        }
    }

    #[test]
    fn a_soft_piece_of_the_same_priority_and_code_is_not_unioned_with_an_opaque_one() {
        let opaque = square(25.250, 55.360, 0.001, Surface::Concrete);
        let faint = soft(square(25.2505, 55.3605, 0.001, Surface::Concrete));
        let ap = Airport {
            datum: LatLon::new(25.25, 55.36),
            aprons: vec![faint, opaque],
            ..Default::default()
        };
        let (out, _) = run(&ap, true);
        assert_eq!(out.pavements.len(), 2, "two rows, not one union");
        assert_eq!(out.pavements.iter().filter(|p| p.surface == surface::CONCRETE).count(), 2);
        // The first row is the opaque piece (a lone square of four corners), the
        // second the soft one: tell them apart by the corner they start from.
        let area = |p: &apt::Pavement| p.rings[0].len();
        assert_eq!(area(&out.pavements[0]), 4);
        assert_eq!(area(&out.pavements[1]), 4);
        let plane = Plane::new(ap.datum);
        let min_lat = |p: &apt::Pavement| p.rings[0].iter().map(|n| plane.to_xy(LatLon::new(n.lat, n.lon)).1).fold(f64::MAX, f64::min);
        assert!(min_lat(&out.pavements[0]) < min_lat(&out.pavements[1]), "the opaque square (the southern one) is first");
    }

    #[test]
    fn the_taxiway_rows_come_after_every_opaque_row_and_before_every_soft_row() {
        let n = |index, lat| TaxiNode {
            index,
            pos: LatLon::new(lat, 55.36),
            ..Default::default()
        };
        let path = |start, end| TaxiPath {
            start,
            end,
            kind: PathKind::Taxi,
            width_m: 23.0,
            surface: Surface::Asphalt,
            draw_surface: true,
            ..Default::default()
        };
        let mut stain = soft(square(25.251, 55.3601, 0.0005, Surface::Asphalt));
        stain.priority = 9;
        let ap = Airport {
            datum: LatLon::new(25.25, 55.36),
            taxi_nodes: vec![n(0, 25.250), n(1, 25.252), n(2, 25.254)],
            taxi_paths: vec![path(0, 1), path(1, 2)],
            aprons: vec![stain, square(25.253, 55.3601, 0.0005, Surface::Concrete)],
            ..Default::default()
        };
        let (out, _) = run(&ap, true);
        assert_eq!(kinds(&out), "ots", "{:?}", out.pavements.iter().map(|p| p.name.clone()).collect::<Vec<_>>());
        let (raw, _) = run(&ap, false);
        let k = kinds(&raw);
        assert!(k.len() > 3 && k.starts_with('o') && k.ends_with('s'), "{k}");
        assert!(k[1..k.len() - 1].chars().all(|c| c == 't'), "only path rows between the opaque and the soft row: {k}");
    }

    #[test]
    fn under_mesh_taxi_paths_stay_between_opaque_and_soft_aprons_without_stand_discs() {
        let mut on_apron = square(59.6500, 17.9200, 0.002, Surface::Concrete);
        on_apron.priority = 0;
        let mut stain = soft(square(59.6700, 17.9300, 0.001, Surface::Asphalt));
        stain.priority = 7;
        let ap = Airport {
            datum: LatLon::new(59.65, 17.92),
            taxi_nodes: vec![node(0, 0.01, 0.0), node(1, 0.011, 0.001)],
            taxi_paths: vec![undrawn_path(0, 1, PathKind::Taxi)],
            parkings: vec![Parking { index: 10, pos: LatLon::new(59.64, 17.92), radius_m: 20.0, ..Default::default() }],
            aprons: vec![stain, on_apron],
            projected_meshes: vec![mesh()],
            ..Default::default()
        };
        for union in [false, true] {
            let (out, _) = run(&ap, union);
            let k = kinds(&out);
            assert!(k.starts_with('o') && k.ends_with('s') && k.matches('t').count() == 1, "union {union}: {k}");
            assert_eq!(k.matches('o').count() + k.matches('s').count(), 2);
            let first_t = k.find('t').unwrap();
            let last_t = k.rfind('t').unwrap();
            assert!(k[first_t..=last_t].chars().all(|c| c == 't'), "the path rows are contiguous: {k}");
        }
    }

    #[test]
    fn a_feather_only_piece_is_opaque_and_keeps_its_place_among_the_opaque_rows() {
        // Opacity 255 with a falloff of 20 m is opaque (soft means opacity below 255).
        let mut feather = square(25.250, 55.360, 0.001, Surface::Concrete);
        feather.falloff_m = 20.0;
        feather.priority = 9;
        let mut faint = soft(square(25.260, 55.370, 0.001, Surface::Asphalt));
        faint.priority = 0;
        let ap = Airport {
            datum: LatLon::new(25.25, 55.36),
            aprons: vec![faint, feather],
            ..Default::default()
        };
        let (out, _) = run(&ap, false);
        assert_eq!(kinds(&out), "os");
    }

    #[test]
    fn straight_taxiway_junctions_do_not_create_join_discs_and_order_is_stable() {
        // A chain of drawn taxi paths: every inner node is a straight continuation,
        // so only the segment quads are written. Output order must be deterministic.
        let node = |i: usize| TaxiNode { index: i, pos: LatLon::new(25.25 + 0.0005 * i as f64, 55.36), ..Default::default() };
        let path = |start, end| TaxiPath {
            start,
            end,
            kind: PathKind::Taxi,
            width_m: 23.0,
            surface: Surface::Asphalt,
            draw_surface: true,
            ..Default::default()
        };
        let ap = Airport {
            datum: LatLon::new(25.25, 55.36),
            taxi_nodes: (0..60).map(node).collect(),
            taxi_paths: (0..59).map(|i| path(i, i + 1)).collect(),
            ..Default::default()
        };
        let first = run(&ap, false).0;
        assert_eq!(first.pavements.len(), 59, "59 quads and no unnecessary junction discs");
        for _ in 0..20 {
            assert_eq!(run(&ap, false).0.pavements, first.pavements);
        }
    }
}
