//! Apron outlines that cross themselves.
//!
//! An author who drags a vertex across the outline leaves a bow-tie: two sides
//! of one ring cross. X-Plane's polygon fill draws nothing of such a ring,
//! where MSFS paves it, so the converter cuts it into the simple pieces the
//! author meant, before anything reads the aprons. Rings that only touch
//! themselves (a vertex repeated away from its neighbours, sides running over
//! each other) are left alone: that is how an author cuts a hole through a
//! slit, and X-Plane draws it.

use super::{Airport, Apron};
use crate::geo::{poly, Plane};

/// How far a spike on a split piece may be from its own line and still be cut
/// off: 2 mm, a little over the 1 mm a written coordinate is rounded to.
const SPIKE_TOL_M: f64 = 0.002;

/// What [`split_crossing_aprons`] did to one airport.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct SplitStats {
    /// Aprons whose outline crossed itself and was replaced.
    pub split: usize,
    /// The aprons that replaced them.
    pub pieces: usize,
    /// Holes the even-odd fill found in those outlines, dropped.
    pub holes: usize,
    /// The area those holes enclosed, which is now paved, in square metres.
    pub hole_m2: f64,
}

/// Replace every drawn apron whose outline crosses itself by one apron per
/// outer ring of the outline's even-odd normalisation, in place at its own
/// index, every other field copied. Each piece carries the parent's vertices
/// as its `tiling_frame`. A hole the normalisation finds is dropped (the
/// enclosed area is paved, as MSFS does) and counted with its area. A zero-width
/// spike on a piece (a retrace within 2 mm) is cut off it ([`poly::drop_spikes`]),
/// because the 8-decimal rounding of a written row can turn one into a crossing;
/// a piece left with under three points is dropped. Decal aprons
/// (`draw == false`) are left as they are.
pub fn split_crossing_aprons(ap: &mut Airport) -> SplitStats {
    let mut stats = SplitStats::default();
    let aprons = std::mem::take(&mut ap.aprons);
    let mut out: Vec<Apron> = Vec::with_capacity(aprons.len());
    for a in aprons {
        let Some((shapes, plane)) = (if a.draw { split_one(&a) } else { None }) else {
            out.push(a);
            continue;
        };
        stats.split += 1;
        for shape in shapes {
            // A spike the fill left on the piece is cut off; a piece that was
            // nothing but spike is dropped and not counted.
            let outer = poly::drop_spikes(&shape.outer, SPIKE_TOL_M);
            if outer.len() < 3 {
                continue;
            }
            stats.pieces += 1;
            stats.holes += shape.holes.len();
            stats.hole_m2 += shape.holes.iter().map(|h| poly::signed_area(h).abs()).sum::<f64>();
            let mut piece = a.clone();
            piece.vertices = outer.iter().map(|&(x, y)| plane.to_latlon(x, y)).collect();
            piece.tiling_frame = Some(a.vertices.clone());
            out.push(piece);
        }
    }
    ap.aprons = out;
    stats
}

/// The even-odd pieces of one apron's outline when it crosses itself, with
/// the plane they are in (anchored at the apron's first vertex). `None` for an
/// outline that does not cross, and for one the geometry library cannot split.
fn split_one(a: &Apron) -> Option<(Vec<poly::Shape>, Plane)> {
    let origin = *a.vertices.first()?;
    if !origin.is_valid() {
        return None;
    }
    let plane = Plane::new(origin);
    let ring: poly::Ring = a.vertices.iter().map(|&v| plane.to_xy(v)).collect();
    if !poly::proper_crossing(&ring) {
        return None;
    }
    let shapes = poly::split_crossing(&ring)?;
    Some((shapes, plane))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bgl::guid::Guid;
    use crate::geo::LatLon;
    use crate::model::Surface;

    const ORIGIN: LatLon = LatLon { lat: 25.25, lon: 55.36 };

    /// An apron whose outline is `metres` (east, north) around ORIGIN.
    fn apron_of(metres: &[(f64, f64)], draw: bool) -> Apron {
        let plane = Plane::new(ORIGIN);
        Apron {
            surface: Surface::Concrete,
            draw,
            vertices: metres.iter().map(|&(x, y)| plane.to_latlon(x, y)).collect(),
            material_guid: Some(Guid::default()),
            material_name: Some("Stock_Asphalt".into()),
            tint: [97, 16, 16, 255],
            flags: 0x80,
            uv_scale: 12.5,
            uv_rotation: 0.75,
            priority: 7,
            decal_texture: Some("pave.png".into()),
            brightness: Some(60),
            ..Default::default()
        }
    }

    fn metres_of(a: &Apron) -> poly::Ring {
        let plane = Plane::new(ORIGIN);
        a.vertices.iter().map(|&v| plane.to_xy(v)).collect()
    }

    fn airport_of(aprons: Vec<Apron>) -> Airport {
        Airport { icao: "TEST".into(), aprons, ..Default::default() }
    }

    const BOW_TIE: [(f64, f64); 4] = [(0.0, 0.0), (10.0, 10.0), (10.0, 0.0), (0.0, 10.0)];
    const SQUARE: [(f64, f64); 4] = [(100.0, 0.0), (110.0, 0.0), (110.0, 10.0), (100.0, 10.0)];

    #[test]
    fn a_drawn_bow_tie_becomes_two_aprons_at_its_index_with_every_field_copied() {
        let first = apron_of(&SQUARE, true);
        let bow = apron_of(&BOW_TIE, true);
        let last = apron_of(&[(200.0, 0.0), (210.0, 0.0), (210.0, 10.0), (200.0, 10.0)], true);
        let mut ap = airport_of(vec![first.clone(), bow.clone(), last.clone()]);
        let st = split_crossing_aprons(&mut ap);
        assert_eq!(st, SplitStats { split: 1, pieces: 2, holes: 0, hole_m2: 0.0 });
        assert_eq!(ap.aprons.len(), 4);
        assert_eq!(ap.aprons[0], first, "the apron before is untouched");
        assert_eq!(ap.aprons[3], last, "the apron after keeps its place after the pieces");
        for piece in &ap.aprons[1..3] {
            assert_eq!(piece.surface, bow.surface);
            assert!(piece.draw);
            assert_eq!(piece.material_guid, bow.material_guid);
            assert_eq!(piece.material_name, bow.material_name);
            assert_eq!(piece.tint, bow.tint);
            assert_eq!(piece.flags, bow.flags);
            assert_eq!(piece.uv_scale, bow.uv_scale);
            assert_eq!(piece.uv_rotation, bow.uv_rotation);
            assert_eq!(piece.priority, bow.priority);
            assert_eq!(piece.decal_texture, bow.decal_texture);
            assert_eq!(piece.decal_texture_path, bow.decal_texture_path);
            assert_eq!(piece.brightness, bow.brightness);
            assert_eq!(piece.tiling_frame, Some(bow.vertices.clone()), "the parent's outline is the tiling frame");
            let ring = metres_of(piece);
            assert_eq!(ring.len(), 3, "a triangle: {ring:?}");
            assert!((poly::signed_area(&ring).abs() - 25.0).abs() < 1e-3, "area {}", poly::signed_area(&ring));
            assert!(!poly::proper_crossing(&ring));
        }
    }

    #[test]
    fn the_pieces_of_a_split_outline_carry_the_parents_opacity_and_falloff() {
        let bow = Apron { clear: 255 - 138, falloff_m: 20.0, ..apron_of(&BOW_TIE, true) };
        let mut ap = airport_of(vec![bow]);
        split_crossing_aprons(&mut ap);
        assert_eq!(ap.aprons.len(), 2);
        for piece in &ap.aprons {
            assert_eq!((piece.opacity(), piece.falloff_m), (138, 20.0));
        }
    }

    #[test]
    fn a_decal_apron_that_crosses_itself_is_left_alone() {
        let decal = apron_of(&BOW_TIE, false);
        let mut ap = airport_of(vec![decal.clone()]);
        let st = split_crossing_aprons(&mut ap);
        assert_eq!(st, SplitStats::default());
        assert_eq!(ap.aprons, vec![decal]);
    }

    #[test]
    fn rings_that_only_touch_themselves_or_do_not_cross_are_left_alone() {
        let eight = apron_of(&[(0.0, 0.0), (10.0, -5.0), (10.0, 5.0), (0.0, 0.0), (-10.0, 5.0), (-10.0, -5.0)], true);
        let square = apron_of(&SQUARE, true);
        let mut ap = airport_of(vec![eight.clone(), square.clone()]);
        let st = split_crossing_aprons(&mut ap);
        assert_eq!(st, SplitStats::default());
        assert_eq!(ap.aprons, vec![eight, square]);
        assert!(ap.aprons.iter().all(|a| a.tiling_frame.is_none()));
    }

    #[test]
    fn a_split_with_a_hole_pays_the_hole_and_counts_it() {
        // A doubled-slit ring with a kink on its bottom side: geo's even-odd
        // result is the outline with a 100 m2 hole plus a small triangle.
        let ring = [
            (0.0, 0.0),
            (8.0, 0.0),
            (12.0, -4.0),
            (8.0, -4.0),
            (12.0, 0.0),
            (20.0, 0.0),
            (20.0, 20.0),
            (0.0, 20.0),
            (0.0, 10.0),
            (5.0, 10.0),
            (5.0, 15.0),
            (15.0, 15.0),
            (15.0, 5.0),
            (5.0, 5.0),
            (5.0, 10.0),
            (0.0, 10.0),
        ];
        let mut ap = airport_of(vec![apron_of(&ring, true)]);
        let st = split_crossing_aprons(&mut ap);
        assert_eq!((st.split, st.pieces, st.holes), (1, 2, 1));
        assert!((st.hole_m2 - 100.0).abs() < 0.01, "hole area {}", st.hole_m2);
        assert_eq!(ap.aprons.len(), 2);
        let mut areas: Vec<f64> = ap.aprons.iter().map(|a| poly::signed_area(&metres_of(a)).abs()).collect();
        areas.sort_by(|a, b| a.partial_cmp(b).unwrap());
        assert!((areas[0] - 4.0).abs() < 0.01 && (areas[1] - 404.0).abs() < 0.01, "{areas:?}");
    }

    #[test]
    fn splitting_twice_changes_nothing_the_second_time() {
        let mut ap = airport_of(vec![apron_of(&BOW_TIE, true)]);
        split_crossing_aprons(&mut ap);
        let once = ap.clone();
        let st = split_crossing_aprons(&mut ap);
        assert_eq!(st, SplitStats::default());
        assert_eq!(ap, once);
    }

    #[test]
    fn a_millimetre_spike_on_a_split_piece_is_cut_off() {
        // The bow-tie's right-hand side with a spike 0.5 m long and 1 mm wide
        // standing out of it (the write-out rounds such a spike into a crossing).
        let spiked = [
            (0.0, 0.0),
            (10.0, 10.0),
            (10.0, 6.001),
            (10.5, 6.001),
            (10.5, 6.0),
            (10.0, 6.0),
            (10.0, 0.0),
            (0.0, 10.0),
        ];
        let mut ap = airport_of(vec![apron_of(&spiked, true)]);
        let st = split_crossing_aprons(&mut ap);
        assert_eq!((st.split, st.pieces, st.holes), (1, 2, 0));
        for piece in &ap.aprons {
            let ring = metres_of(piece);
            assert_eq!(ring.len(), 3, "a triangle without the spike: {ring:?}");
            assert!(ring.iter().all(|p| p.0 < 10.0 + 1e-6), "{ring:?}");
            assert!((poly::signed_area(&ring).abs() - 25.0).abs() < 1e-6, "area {}", poly::signed_area(&ring));
        }
    }
}
