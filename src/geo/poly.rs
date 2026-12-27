//! Planar polygon helpers: quads, discs, polyline offsets and boolean union.
//!
//! Taxiway surfaces in MSFS are a network of overlapping rectangles, one per
//! segment. Emitting them as-is gives X-Plane thousands of overlapping polygons
//! that z-fight. Unioning them per surface type produces the single outline a
//! human would have drawn.

use geo::{BooleanOps, Coord, LineString, MultiPolygon, Polygon};

/// A closed ring of planar points, metres, counter-clockwise.
pub type Ring = Vec<(f64, f64)>;

/// One polygon with an outer ring and any holes.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Shape {
    pub outer: Ring,
    pub holes: Vec<Ring>,
}

/// The four corners of a rectangle of `width` centred on the segment `a`-`b`.
pub fn segment_quad(a: (f64, f64), b: (f64, f64), width: f64) -> Ring {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let len = (dx * dx + dy * dy).sqrt();
    if len < 1e-9 || !width.is_finite() || width <= 0.0 {
        return Vec::new();
    }
    let (nx, ny) = (-dy / len * width / 2.0, dx / len * width / 2.0);
    vec![
        (a.0 + nx, a.1 + ny),
        (b.0 + nx, b.1 + ny),
        (b.0 - nx, b.1 - ny),
        (a.0 - nx, a.1 - ny),
    ]
}

/// An `n`-sided approximation of a circle, used to round off taxiway junctions.
pub fn disc(centre: (f64, f64), radius: f64, n: usize) -> Ring {
    let n = n.max(3);
    if !radius.is_finite() || radius <= 0.0 {
        return Vec::new();
    }
    (0..n)
        .map(|i| {
            let t = std::f64::consts::TAU * i as f64 / n as f64;
            (centre.0 + radius * t.cos(), centre.1 + radius * t.sin())
        })
        .collect()
}

/// Whether `p` lies inside `ring` by the even-odd rule: a ray from the point
/// towards +x crosses the ring's edges, the ring closing from its last point
/// back to its first. A ring of fewer than three points encloses nothing.
pub fn contains(ring: &Ring, p: (f64, f64)) -> bool {
    if ring.len() < 3 {
        return false;
    }
    let mut inside = false;
    let mut j = ring.len() - 1;
    for i in 0..ring.len() {
        let (a, b) = (ring[i], ring[j]);
        if (a.1 > p.1) != (b.1 > p.1) && p.0 < (b.0 - a.0) * (p.1 - a.1) / (b.1 - a.1) + a.0 {
            inside = !inside;
        }
        j = i;
    }
    inside
}

/// Offset a polyline sideways by `offset` metres (positive is to the left).
///
/// Corners are mitred, with the miter clamped so that a hairpin bend cannot
/// throw a vertex far away from the original line.
pub fn offset_polyline(points: &[(f64, f64)], offset: f64) -> Vec<(f64, f64)> {
    let pts = dedup(points);
    if pts.len() < 2 || !offset.is_finite() {
        return Vec::new();
    }
    let normal = |i: usize| {
        let (a, b) = (pts[i], pts[i + 1]);
        let (dx, dy) = (b.0 - a.0, b.1 - a.1);
        let len = (dx * dx + dy * dy).sqrt();
        (-dy / len, dx / len)
    };
    let miter_limit = offset.abs() * 4.0;
    let mut out = Vec::with_capacity(pts.len());
    for i in 0..pts.len() {
        let (nx, ny) = if i == 0 {
            normal(0)
        } else if i == pts.len() - 1 {
            normal(pts.len() - 2)
        } else {
            let (ax, ay) = normal(i - 1);
            let (bx, by) = normal(i);
            let (mx, my) = (ax + bx, ay + by);
            let m = (mx * mx + my * my).sqrt();
            if m < 1e-9 {
                normal(i) // a perfect reversal; fall back to one side
            } else {
                // Scale the mitre so the offset distance is preserved.
                let scale = (2.0 / (m * m)).min(4.0);
                (mx * scale, my * scale)
            }
        };
        let (px, py) = (pts[i].0 + nx * offset, pts[i].1 + ny * offset);
        let (dx, dy) = (px - pts[i].0, py - pts[i].1);
        let d = (dx * dx + dy * dy).sqrt();
        if d > miter_limit && d > 1e-9 {
            let k = miter_limit / d;
            out.push((pts[i].0 + dx * k, pts[i].1 + dy * k));
        } else {
            out.push((px, py));
        }
    }
    out
}

/// A closed ring pushed outwards by `w` metres: one vertex out for each vertex
/// in, so the edge from vertex `i` to `i + 1` of the result lies `w` outside the
/// same edge of the ring.
///
/// The ring is read as closed (a closing repeat of the first vertex and
/// consecutive repeats are dropped, as [`dedup`] does) and is turned
/// counter-clockwise first, so "outwards" is the same whichever way it runs;
/// the result is counter-clockwise and starts at the vertex the
/// counter-clockwise ring starts at. Corners are mitred (the offset lines
/// meet), at a reflex corner as well, with the mitre clamped so that no vertex
/// lies farther than `4 w` from the vertex it comes from, as
/// [`offset_polyline`] does. Empty for fewer than three distinct vertices, a
/// ring of no area, or a width that is not a positive number.
///
/// An offset ring can cross itself where the ring has a notch narrower than
/// `2 w`; the caller tests the edges it uses.
pub fn outset_ring(ring: &[(f64, f64)], w: f64) -> Ring {
    if !w.is_finite() || w <= 0.0 {
        return Vec::new();
    }
    let mut pts = dedup(ring);
    if pts.len() > 1 && pts[0] == pts[pts.len() - 1] {
        pts.pop();
    }
    let area = signed_area(&pts);
    if pts.len() < 3 || area == 0.0 {
        return Vec::new();
    }
    if area < 0.0 {
        pts.reverse();
    }
    let n = pts.len();
    // The unit normal of the edge from `a` to `b`, to the right of its direction: with the
    // ring counter-clockwise, the outside.
    let outward = |a: (f64, f64), b: (f64, f64)| {
        let (dx, dy) = (b.0 - a.0, b.1 - a.1);
        let len = dx.hypot(dy);
        (dy / len, -dx / len)
    };
    (0..n)
        .map(|i| {
            let (prev, here, next) = (pts[(i + n - 1) % n], pts[i], pts[(i + 1) % n]);
            let (n0, n1) = (outward(prev, here), outward(here, next));
            let denom = 1.0 + n0.0 * n1.0 + n0.1 * n1.1;
            // The mitre is (n0 + n1) / (1 + n0 . n1); a perfect reversal has none.
            let (vx, vy) = if denom < 1e-9 { n1 } else { ((n0.0 + n1.0) / denom, (n0.1 + n1.1) / denom) };
            let len = vx.hypot(vy);
            let k = if len > 4.0 { 4.0 / len } else { 1.0 };
            (here.0 + vx * k * w, here.1 + vy * k * w)
        })
        .collect()
}

/// Drop consecutive duplicate points, which otherwise produce zero-length
/// segments and NaN normals.
pub fn dedup(points: &[(f64, f64)]) -> Vec<(f64, f64)> {
    let mut out: Vec<(f64, f64)> = Vec::with_capacity(points.len());
    for &p in points {
        if !p.0.is_finite() || !p.1.is_finite() {
            continue;
        }
        match out.last() {
            Some(&q) if (q.0 - p.0).abs() < 1e-6 && (q.1 - p.1).abs() < 1e-6 => {}
            _ => out.push(p),
        }
    }
    out
}

/// Signed area; positive means counter-clockwise.
pub fn signed_area(ring: &[(f64, f64)]) -> f64 {
    if ring.len() < 3 {
        return 0.0;
    }
    let mut sum = 0.0;
    for i in 0..ring.len() {
        let a = ring[i];
        let b = ring[(i + 1) % ring.len()];
        sum += a.0 * b.1 - b.0 * a.1;
    }
    sum / 2.0
}

fn to_geo(ring: &Ring) -> Polygon<f64> {
    let coords: Vec<Coord<f64>> = ring.iter().map(|&(x, y)| Coord { x, y }).collect();
    Polygon::new(LineString::from(coords), vec![])
}

fn from_geo(mp: MultiPolygon<f64>) -> Vec<Shape> {
    mp.0.into_iter()
        .filter_map(|poly| {
            let (exterior, interiors) = poly.into_inner();
            let outer = ring_from_linestring(&exterior);
            if outer.len() < 3 {
                return None;
            }
            let holes = interiors
                .iter()
                .map(ring_from_linestring)
                .filter(|h| h.len() >= 3)
                .collect();
            Some(Shape { outer, holes })
        })
        .collect()
}

fn ring_from_linestring(ls: &LineString<f64>) -> Ring {
    let mut pts: Vec<(f64, f64)> = ls.coords().map(|c| (c.x, c.y)).collect();
    // geo closes rings by repeating the first point; apt.dat does not.
    if pts.len() > 1 && pts.first() == pts.last() {
        pts.pop();
    }
    dedup(&pts)
}

/// Union a set of rings into as few polygons as possible.
///
/// Returns an error rather than panicking if the geometry library rejects the
/// input, so the caller can fall back to emitting the rings untouched.
pub fn union(rings: Vec<Ring>) -> Result<Vec<Shape>, String> {
    let usable: Vec<&Ring> = rings.iter().filter(|r| r.len() >= 3).collect();
    if usable.is_empty() {
        return Ok(Vec::new());
    }
    // One batched union is far faster than folding polygons in one at a time,
    // which matters when an airport has tens of thousands of apron pieces.
    // Every input is made counter-clockwise first: the batched union takes the
    // winding of the first ring as "outer" and would treat the rest as holes.
    let polygons: Vec<Polygon<f64>> = usable
        .iter()
        .map(|r| {
            let mut r = (*r).clone();
            if signed_area(&r) < 0.0 {
                r.reverse();
            }
            to_geo(&r)
        })
        .collect();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| geo::unary_union(&polygons)));
    match result {
        Ok(mp) => Ok(from_geo(mp)),
        Err(_) => Err("polygon union failed on degenerate geometry".to_string()),
    }
}

/// A point within this many metres of a line counts as on it, so a vertex
/// that merely touches another side is not a crossing.
const TOUCH_M: f64 = 1e-6;

/// The ring without a repeat of its first point at the end, consecutive
/// repeats removed.
fn open_ring(ring: &Ring) -> Ring {
    let mut pts = dedup(ring);
    if pts.len() > 1 {
        let (a, b) = (pts[0], pts[pts.len() - 1]);
        if (a.0 - b.0).abs() < 1e-6 && (a.1 - b.1).abs() < 1e-6 {
            pts.pop();
        }
    }
    pts
}

/// The signed distance from `p` to the line through `a` and `b`, positive on
/// the left of `a` to `b`.
fn side_distance(a: (f64, f64), b: (f64, f64), p: (f64, f64)) -> f64 {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let len = (dx * dx + dy * dy).sqrt();
    if len < 1e-12 {
        return 0.0;
    }
    (dx * (p.1 - a.1) - dy * (p.0 - a.0)) / len
}

/// Whether `c` and `d` lie strictly on opposite sides of the line `a`-`b`,
/// each more than [`TOUCH_M`] from it.
fn straddles(a: (f64, f64), b: (f64, f64), c: (f64, f64), d: (f64, f64)) -> bool {
    let (dc, dd) = (side_distance(a, b, c), side_distance(a, b, d));
    dc.abs() > TOUCH_M && dd.abs() > TOUCH_M && (dc > 0.0) != (dd > 0.0)
}

/// Whether two non-adjacent sides of the ring cross each other.
///
/// The ring is taken after [`dedup`] and without a closing repeat. Two sides
/// cross when each has both ends of the other more than 1e-6 m, as a signed
/// distance, off its line and on opposite sides of it. A vertex on another
/// side, a vertex repeated away from its neighbours and sides running over
/// each other on one line only touch, which is how authors cut a hole through
/// a slit: they are not crossings.
pub fn proper_crossing(ring: &Ring) -> bool {
    let p = open_ring(ring);
    let n = p.len();
    if n < 4 {
        return false;
    }
    for i in 0..n {
        let (a, b) = (p[i], p[(i + 1) % n]);
        for j in (i + 2)..n {
            if i == 0 && j == n - 1 {
                continue; // adjacent through the closing side
            }
            let (c, d) = (p[j], p[(j + 1) % n]);
            if a.0.max(b.0) < c.0.min(d.0)
                || c.0.max(d.0) < a.0.min(b.0)
                || a.1.max(b.1) < c.1.min(d.1)
                || c.1.max(d.1) < a.1.min(b.1)
            {
                continue; // the boxes do not meet
            }
            if straddles(a, b, c, d) && straddles(c, d, a, b) {
                return true;
            }
        }
    }
    false
}

/// The even-odd normalisation of one self-crossing ring: the shapes that
/// remain when every point is filled by the parity of the ring's winding
/// around it. A bow-tie gives its two triangles; a loop inside the ring comes
/// back as a hole. `None` when the geometry library panics on the ring or
/// nothing is left of it. Callers test [`proper_crossing`] first.
pub fn split_crossing(ring: &Ring) -> Option<Vec<Shape>> {
    let pts = open_ring(ring);
    if pts.len() < 3 {
        return None;
    }
    let polygon = to_geo(&pts);
    let nothing = MultiPolygon::<f64>::new(Vec::new());
    // A union with nothing fills by the even-odd rule and drops the
    // degeneracies; the guard is the one `union` uses.
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| polygon.union(&nothing)));
    let shapes = from_geo(result.ok()?);
    if shapes.is_empty() {
        None
    } else {
        Some(shapes)
    }
}

/// sin of one degree: how far past a right angle a vertex may still count as
/// folding the ring back on itself.
const FOLD_SIN: f64 = 0.017_452_406_437_283_51;

/// Whether `b`, between `a` and `c`, is the tip of a zero-width spike: the ring
/// folds back at `b` (the angle `a`-`b`-`c` is at most a degree past a right
/// angle) and the far end of the shorter side lies within `tol_m` of the line
/// of the longer one, so the two sides run over each other.
fn is_spike_tip(a: (f64, f64), b: (f64, f64), c: (f64, f64), tol_m: f64) -> bool {
    let (u, v) = ((a.0 - b.0, a.1 - b.1), (c.0 - b.0, c.1 - b.1));
    let (lu, lv) = (u.0.hypot(u.1), v.0.hypot(v.1));
    if lu < 1e-9 || lv < 1e-9 {
        return false;
    }
    if u.0 * v.0 + u.1 * v.1 < -lu * lv * FOLD_SIN {
        return false;
    }
    let (short, long, long_len) = if lu <= lv { (u, v, lv) } else { (v, u, lu) };
    (long.0 * short.1 - long.1 * short.0).abs() / long_len < tol_m
}

/// The distance from `p` to the segment `a`-`b`.
fn segment_distance(p: (f64, f64), a: (f64, f64), b: (f64, f64)) -> f64 {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let len2 = dx * dx + dy * dy;
    let t = if len2 < 1e-18 { 0.0 } else { (((p.0 - a.0) * dx + (p.1 - a.1) * dy) / len2).clamp(0.0, 1.0) };
    (p.0 - (a.0 + t * dx)).hypot(p.1 - (a.1 + t * dy))
}

/// Cut the zero-width spikes out of a ring.
///
/// A spike is a stretch of outline that goes out along a line and comes back
/// along it, within `tol_m` (a few millimetres): it encloses no area, but a
/// polygon fill, or the rounding of a written coordinate, can turn it into a
/// crossing. The tip vertex is dropped, again and again until no tip is left,
/// each drop moving the outline by at most `tol_m`. A spike a millimetre wide
/// has a tip pair: the first drop takes one tip vertex, the next the other.
/// The two base vertices a dropped spike leaves less than `tol_m` apart, when
/// both lie within `tol_m` of the line between their neighbours (the spike
/// stood on a straight side), are dropped with it. A corner, or a notch wider
/// than the tolerance, is never touched. The ring comes back open and without
/// consecutive repeats; one that is all spike comes back with under three
/// points, which the caller drops.
pub fn drop_spikes(ring: &Ring, tol_m: f64) -> Ring {
    let mut p = open_ring(ring);
    while p.len() >= 3 {
        let n = p.len();
        let Some(i) = (0..n).find(|&i| is_spike_tip(p[(i + n - 1) % n], p[i], p[(i + 1) % n], tol_m)) else {
            break;
        };
        p.remove(i);
        let n = p.len();
        if n >= 4 {
            // After the drop `i % n` is the vertex that followed the tip and
            // the one before it is the vertex that preceded the tip.
            let (ia, ic) = ((i + n - 1) % n, i % n);
            let (before, after) = (p[(ia + n - 1) % n], p[(ic + 1) % n]);
            if (p[ia].0 - p[ic].0).hypot(p[ia].1 - p[ic].1) < tol_m
                && segment_distance(p[ia], before, after) < tol_m
                && segment_distance(p[ic], before, after) < tol_m
            {
                let (hi, lo) = (ia.max(ic), ia.min(ic));
                p.remove(hi);
                p.remove(lo);
            }
        }
        p = open_ring(&p);
    }
    p
}

#[cfg(test)]
mod tests {
    use super::*;

    fn approx(a: f64, b: f64, tol: f64) -> bool {
        (a - b).abs() < tol
    }

    #[test]
    fn quad_has_the_requested_width_and_length() {
        let q = segment_quad((0.0, 0.0), (100.0, 0.0), 20.0);
        assert_eq!(q.len(), 4);
        assert!(approx(signed_area(&q).abs(), 2000.0, 1e-6));
        // Corners sit half a width either side of the centreline.
        assert!(q.iter().all(|p| approx(p.1.abs(), 10.0, 1e-9)));
    }

    /// A ring's points in a fixed order, for comparing rings that start at different vertices.
    fn sorted(ring: &[(f64, f64)]) -> Vec<(f64, f64)> {
        let mut v = ring.to_vec();
        v.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.total_cmp(&b.1)));
        v
    }

    #[test]
    fn the_outset_of_a_ccw_square_is_a_wider_square_with_the_same_centre_and_a_cw_input_gives_the_same_ring() {
        let ccw = vec![(0.0, 0.0), (10.0, 0.0), (10.0, 10.0), (0.0, 10.0)];
        let out = outset_ring(&ccw, 1.0);
        assert_eq!(out.len(), 4);
        for (got, want) in sorted(&out).iter().zip([(-1.0, -1.0), (-1.0, 11.0), (11.0, -1.0), (11.0, 11.0)]) {
            assert!(approx(got.0, want.0, 1e-9) && approx(got.1, want.1, 1e-9), "{out:?}");
        }
        assert!(approx(signed_area(&out), 144.0, 1e-9), "a 12 m square, counter-clockwise");
        let mut cw = ccw.clone();
        cw.reverse();
        let same = outset_ring(&cw, 1.0);
        assert!(approx(signed_area(&same), 144.0, 1e-9), "the result is counter-clockwise whichever way the input runs");
        for (a, b) in sorted(&same).iter().zip(sorted(&out)) {
            assert!(approx(a.0, b.0, 1e-9) && approx(a.1, b.1, 1e-9));
        }
    }

    #[test]
    fn the_outset_of_a_concave_l_keeps_its_vertices_mitres_the_reflex_corner_and_stays_near() {
        // An L: a 10 m square with its top-right quarter cut away; the reflex corner is (5, 5).
        let l = vec![(0.0, 0.0), (10.0, 0.0), (10.0, 5.0), (5.0, 5.0), (5.0, 10.0), (0.0, 10.0)];
        let out = outset_ring(&l, 1.0);
        assert_eq!(out.len(), l.len(), "one vertex out for each in");
        let want = [(-1.0, -1.0), (11.0, -1.0), (11.0, 6.0), (6.0, 6.0), (6.0, 11.0), (-1.0, 11.0)];
        for (got, want) in out.iter().zip(want) {
            assert!(approx(got.0, want.0, 1e-9) && approx(got.1, want.1, 1e-9), "{out:?}");
        }
        // Even a very sharp corner is held to 4 w from the outline.
        let spike = vec![(0.0, 0.0), (20.0, 1.0), (0.0, 2.0), (-10.0, 1.0)];
        let sharp = outset_ring(&spike, 1.0);
        assert_eq!(sharp.len(), 4);
        for (p, o) in spike.iter().zip(&sharp) {
            assert!((o.0 - p.0).hypot(o.1 - p.1) <= 4.0 + 1e-9, "{o:?} from {p:?}");
        }
    }

    #[test]
    fn nothing_comes_of_a_degenerate_ring_or_width() {
        let tri = vec![(0.0, 0.0), (4.0, 0.0), (0.0, 4.0)];
        assert_eq!(outset_ring(&tri, 1.0).len(), 3);
        assert!(outset_ring(&tri[..2], 1.0).is_empty());
        assert!(outset_ring(&tri, 0.0).is_empty());
        assert!(outset_ring(&tri, -1.0).is_empty());
        assert!(outset_ring(&tri, f64::NAN).is_empty());
        // A closing repeat and a repeated vertex change nothing.
        let mut closed = tri.clone();
        closed.push(tri[0]);
        closed.insert(1, tri[0]);
        assert_eq!(outset_ring(&closed, 1.0), outset_ring(&tri, 1.0));
    }

    #[test]
    fn degenerate_quads_are_empty() {
        assert!(segment_quad((5.0, 5.0), (5.0, 5.0), 20.0).is_empty());
        assert!(segment_quad((0.0, 0.0), (10.0, 0.0), 0.0).is_empty());
        assert!(segment_quad((0.0, 0.0), (10.0, 0.0), f64::NAN).is_empty());
    }

    #[test]
    fn disc_area_approaches_a_circle() {
        let d = disc((0.0, 0.0), 10.0, 64);
        assert!(approx(signed_area(&d).abs(), std::f64::consts::PI * 100.0, 1.0));
        assert!(disc((0.0, 0.0), -1.0, 16).is_empty());
    }

    #[test]
    fn offset_moves_a_straight_line_sideways() {
        let line = [(0.0, 0.0), (100.0, 0.0)];
        let left = offset_polyline(&line, 5.0);
        let right = offset_polyline(&line, -5.0);
        assert_eq!(left.len(), 2);
        assert!(left.iter().all(|p| approx(p.1, 5.0, 1e-9)));
        assert!(right.iter().all(|p| approx(p.1, -5.0, 1e-9)));
    }

    #[test]
    fn offset_mitres_a_corner() {
        let line = [(0.0, 0.0), (100.0, 0.0), (100.0, 100.0)];
        let off = offset_polyline(&line, 10.0);
        assert_eq!(off.len(), 3);
        // The inside corner moves diagonally, staying near the offset distance.
        let corner = off[1];
        assert!(corner.0 < 100.0 && corner.1 > 0.0, "corner was {corner:?}");
        let dist = ((corner.0 - 100.0).powi(2) + corner.1.powi(2)).sqrt();
        assert!(dist < 40.0, "mitre ran away: {dist}");
    }

    #[test]
    fn offset_ignores_repeated_points() {
        let line = [(0.0, 0.0), (0.0, 0.0), (50.0, 0.0)];
        let off = offset_polyline(&line, 3.0);
        assert_eq!(off.len(), 2);
        assert!(off.iter().all(|p| p.1.is_finite()));
    }

    #[test]
    fn union_merges_two_overlapping_quads() {
        let a = segment_quad((0.0, 0.0), (100.0, 0.0), 20.0);
        let b = segment_quad((50.0, 0.0), (150.0, 0.0), 20.0);
        let shapes = union(vec![a, b]).unwrap();
        assert_eq!(shapes.len(), 1, "overlapping quads should merge");
        assert!(approx(signed_area(&shapes[0].outer).abs(), 3000.0, 1.0));
    }

    #[test]
    fn union_keeps_disjoint_quads_apart() {
        let a = segment_quad((0.0, 0.0), (10.0, 0.0), 5.0);
        let b = segment_quad((500.0, 500.0), (510.0, 500.0), 5.0);
        assert_eq!(union(vec![a, b]).unwrap().len(), 2);
    }

    #[test]
    fn union_produces_a_hole_for_a_ring_of_quads() {
        // Four segments around a square leave an untouched centre.
        let w = 10.0;
        let quads = vec![
            segment_quad((0.0, 0.0), (100.0, 0.0), w),
            segment_quad((100.0, 0.0), (100.0, 100.0), w),
            segment_quad((100.0, 100.0), (0.0, 100.0), w),
            segment_quad((0.0, 100.0), (0.0, 0.0), w),
        ];
        let shapes = union(quads).unwrap();
        assert_eq!(shapes.len(), 1);
        assert_eq!(shapes[0].holes.len(), 1, "the enclosed centre should be a hole");
    }

    #[test]
    fn union_of_nothing_is_nothing() {
        assert!(union(vec![]).unwrap().is_empty());
        assert!(union(vec![vec![(0.0, 0.0), (1.0, 1.0)]]).unwrap().is_empty());
    }

    #[test]
    fn dedup_drops_repeats_and_non_finite() {
        let pts = [(0.0, 0.0), (0.0, 0.0), (1.0, 1.0), (f64::NAN, 2.0), (1.0, 1.0)];
        assert_eq!(dedup(&pts), vec![(0.0, 0.0), (1.0, 1.0)]);
    }

    #[test]
    fn contains_uses_the_even_odd_rule_on_convex_and_concave_rings() {
        let square: Ring = vec![(0.0, 0.0), (10.0, 0.0), (10.0, 10.0), (0.0, 10.0)];
        assert!(contains(&square, (5.0, 5.0)));
        assert!(!contains(&square, (15.0, 5.0)));
        assert!(!contains(&square, (5.0, -1.0)));
        // An L: the square 0..10 with the corner 5..10 x 5..10 cut away.
        let l: Ring = vec![(0.0, 0.0), (10.0, 0.0), (10.0, 5.0), (5.0, 5.0), (5.0, 10.0), (0.0, 10.0)];
        assert!(contains(&l, (2.0, 8.0)), "the upright of the L");
        assert!(contains(&l, (8.0, 2.0)), "the foot of the L");
        assert!(!contains(&l, (8.0, 8.0)), "the notch");
        // A ring that repeats its first point as the last is the same ring.
        let closed: Ring = vec![(0.0, 0.0), (10.0, 0.0), (10.0, 10.0), (0.0, 10.0), (0.0, 0.0)];
        assert!(contains(&closed, (5.0, 5.0)));
        assert!(!contains(&closed, (11.0, 5.0)));
        assert!(!contains(&Vec::new(), (0.0, 0.0)));
        assert!(!contains(&vec![(0.0, 0.0), (1.0, 1.0)], (0.5, 0.5)), "a segment encloses nothing");
    }

    fn area_of(s: &Shape) -> f64 {
        signed_area(&s.outer).abs()
    }

    #[test]
    fn a_bow_tie_splits_into_its_two_triangles_in_both_orientations() {
        let bow: Ring = vec![(0.0, 0.0), (10.0, 10.0), (10.0, 0.0), (0.0, 10.0)];
        let mut reversed = bow.clone();
        reversed.reverse();
        for ring in [bow, reversed] {
            assert!(proper_crossing(&ring));
            let shapes = split_crossing(&ring).expect("the bow-tie splits");
            assert_eq!(shapes.len(), 2, "{shapes:?}");
            for s in &shapes {
                assert!(approx(area_of(s), 25.0, 1e-6), "area {}", area_of(s));
                assert!(s.holes.is_empty());
            }
        }
    }

    #[test]
    fn a_square_and_a_closing_repeat_have_no_proper_crossing() {
        let square: Ring = vec![(0.0, 0.0), (10.0, 0.0), (10.0, 10.0), (0.0, 10.0)];
        assert!(!proper_crossing(&square));
        let closed: Ring = vec![(0.0, 0.0), (10.0, 0.0), (10.0, 10.0), (0.0, 10.0), (0.0, 0.0)];
        assert!(!proper_crossing(&closed), "a closing repeat is not a crossing");
        assert!(!proper_crossing(&vec![(0.0, 0.0), (1.0, 1.0)]), "a segment has no crossing");
        assert!(!proper_crossing(&Vec::new()));
    }

    #[test]
    fn a_figure_8_sharing_one_vertex_only_touches() {
        let eight: Ring = vec![(0.0, 0.0), (10.0, -5.0), (10.0, 5.0), (0.0, 0.0), (-10.0, 5.0), (-10.0, -5.0)];
        assert!(!proper_crossing(&eight));
    }

    #[test]
    fn a_vertex_on_another_side_and_a_collinear_overlap_are_touching() {
        // Vertex (5, 0) lies on side 0 (a T, not a cross).
        let tee: Ring = vec![(0.0, 0.0), (10.0, 0.0), (10.0, 10.0), (5.0, 10.0), (5.0, 0.0), (0.0, 0.0), (0.0, 0.0)];
        assert!(!proper_crossing(&tee));
        // Two sides running over each other on the same line.
        let over: Ring = vec![(0.0, 0.0), (10.0, 0.0), (10.0, 5.0), (3.0, 0.0), (3.0, -5.0), (0.0, -5.0)];
        assert!(!proper_crossing(&over), "collinear overlap counts as touching");
    }

    #[test]
    fn a_crossing_a_hair_from_a_vertex_is_still_a_crossing() {
        // Side 3 crosses side 0 a thousandth of a metre from its end: proper.
        let ring: Ring = vec![(0.0, 0.0), (10.0, 0.0), (10.0, 10.0), (5.0, 5.0 + 1e-3), (5.0, -1e-3), (0.0, 10.0)];
        assert!(proper_crossing(&ring));
    }

    #[test]
    fn a_pinched_nested_ring_splits_into_one_outer_ring_with_no_hole() {
        // The loop (5,10) (5,15) (15,15) (15,10) is pinched against the outline at
        // the crossing (10, 6.67): geo's even-odd result is one outer ring that
        // visits the crossing twice (the loop stays unfilled as an inlet), and no
        // hole. Measured: area 266.67 = 400 - 66.67 (the notch under the crossing)
        // - 66.67 (the loop).
        let ring: Ring =
            vec![(20.0, 0.0), (20.0, 20.0), (0.0, 20.0), (0.0, 0.0), (15.0, 10.0), (15.0, 15.0), (5.0, 15.0), (5.0, 10.0)];
        assert!(proper_crossing(&ring));
        let shapes = split_crossing(&ring).expect("the pinched ring splits");
        assert_eq!(shapes.len(), 1, "{shapes:?}");
        assert!(shapes[0].holes.is_empty(), "{shapes:?}");
        assert!(approx(area_of(&shapes[0]), 800.0 / 3.0, 1e-3), "area {}", area_of(&shapes[0]));
        // The outline touches itself at the crossing (a repeated vertex), which is
        // a touch, not a second crossing.
        assert!(!proper_crossing(&shapes[0].outer));
    }

    #[test]
    fn a_doubled_slit_ring_with_a_crossing_splits_to_outer_rings_and_one_hole() {
        // A 10 m square cut out through a doubled slit (0,10)-(5,10), plus a bow-tie
        // kink on the bottom side crossing at (10, -2). Measured: the main outline
        // (area 404: the 20 m square plus the 4 m2 bulge below the kink) with the
        // square as its one hole (-100), and the kink's lower triangle (area 4) as
        // a second shape. The slit itself is not a crossing.
        let ring: Ring = vec![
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
        assert!(proper_crossing(&ring));
        let shapes = split_crossing(&ring).expect("the doubled-slit ring splits");
        assert_eq!(shapes.len(), 2, "{shapes:?}");
        let mut areas: Vec<f64> = shapes.iter().map(area_of).collect();
        areas.sort_by(|a, b| a.partial_cmp(b).unwrap());
        assert!(approx(areas[0], 4.0, 1e-6) && approx(areas[1], 404.0, 1e-6), "{areas:?}");
        let holes: Vec<f64> = shapes.iter().flat_map(|s| s.holes.iter().map(|h| signed_area(h).abs())).collect();
        assert_eq!(holes.len(), 1, "{shapes:?}");
        assert!(approx(holes[0], 100.0, 1e-6));
        // Neither piece crosses itself any more.
        assert!(shapes.iter().all(|s| !proper_crossing(&s.outer)));
    }

    #[test]
    fn a_ring_with_nothing_to_fill_does_not_split() {
        // Three collinear points enclose nothing.
        assert!(split_crossing(&vec![(0.0, 0.0), (5.0, 0.0), (10.0, 0.0)]).is_none());
        assert!(split_crossing(&Vec::new()).is_none());
    }

    /// The 10 m square, counter-clockwise from the south-west corner.
    fn square() -> Ring {
        vec![(0.0, 0.0), (10.0, 0.0), (10.0, 10.0), (0.0, 10.0)]
    }

    #[test]
    fn a_millimetre_wide_spike_with_a_tip_pair_is_cut_off_the_square() {
        // Out 0.5 m along x = 4 and back along x = 4.001: a rectangle 1 mm wide.
        let ring: Ring =
            vec![(0.0, 0.0), (4.0, 0.0), (4.0, -0.5), (4.001, -0.5), (4.001, 0.0), (10.0, 0.0), (10.0, 10.0), (0.0, 10.0)];
        assert_eq!(drop_spikes(&ring, 0.002), square());
    }

    #[test]
    fn a_needle_spike_with_a_single_tip_is_cut_off_the_square() {
        let ring: Ring = vec![(0.0, 0.0), (4.0, 0.0), (4.0, -0.5), (4.001, 0.0), (10.0, 0.0), (10.0, 10.0), (0.0, 10.0)];
        assert_eq!(drop_spikes(&ring, 0.002), square());
    }

    #[test]
    fn a_tip_pair_slanted_either_way_is_still_a_spike() {
        // The side across the tip leans forward (31 beyond 30) or back; the
        // angle at one of the two tip vertices is then obtuse.
        for (a, b) in [((4.0, -0.5), (4.0012, -0.5003)), ((4.0, -0.5), (4.0003, -0.4988)), ((4.0, -0.4988), (4.001, -0.5))] {
            let ring: Ring = vec![(0.0, 0.0), (4.0, 0.0), a, b, (4.001, 0.0), (10.0, 0.0), (10.0, 10.0), (0.0, 10.0)];
            assert_eq!(drop_spikes(&ring, 0.002), square(), "tip pair {a:?} {b:?}");
        }
    }

    #[test]
    fn a_spike_over_the_start_of_the_ring_is_found_across_the_seam() {
        let ring: Ring =
            vec![(4.001, 0.0), (10.0, 0.0), (10.0, 10.0), (0.0, 10.0), (0.0, 0.0), (4.0, 0.0), (4.0, -0.5), (4.001, -0.5)];
        let out = drop_spikes(&ring, 0.002);
        assert_eq!(out.len(), 4, "{out:?}");
        assert!(approx(signed_area(&out).abs(), 100.0, 1e-9));
        assert!(out.iter().all(|p| p.1 >= 0.0), "{out:?}");
    }

    #[test]
    fn a_ring_closed_by_a_repeat_comes_back_open() {
        let mut ring = square();
        ring.push(ring[0]);
        assert_eq!(drop_spikes(&ring, 0.002), square());
    }

    #[test]
    fn a_real_notch_a_metre_wide_is_not_a_spike() {
        // A slot 1 m wide and 6 m deep cut into the top side.
        let ring: Ring = vec![
            (0.0, 0.0),
            (10.0, 0.0),
            (10.0, 10.0),
            (6.0, 10.0),
            (6.0, 4.0),
            (5.0, 4.0),
            (5.0, 10.0),
            (0.0, 10.0),
        ];
        assert_eq!(drop_spikes(&ring, 0.002), ring);
        assert_eq!(drop_spikes(&square(), 0.002), square());
    }

    #[test]
    fn a_spike_wider_than_the_tolerance_stays() {
        let ring: Ring =
            vec![(0.0, 0.0), (4.0, 0.0), (4.0, -0.5), (4.003, -0.5), (4.003, 0.0), (10.0, 0.0), (10.0, 10.0), (0.0, 10.0)];
        assert_eq!(drop_spikes(&ring, 0.002), ring);
    }

    #[test]
    fn a_ring_that_is_all_spike_collapses_to_under_three_points() {
        // A rectangle 1 m by 1 mm encloses nothing a polygon fill could show.
        let sliver: Ring = vec![(0.0, 0.0), (1.0, 0.0), (1.0, 0.001), (0.0, 0.001)];
        assert!(drop_spikes(&sliver, 0.002).len() < 3);
        assert!(drop_spikes(&Vec::new(), 0.002).is_empty());
    }
}
