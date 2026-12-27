//! How much two flat polygons overlap, cheaply enough for tens of thousands
//! of pairs.
//!
//! The decal tiering (`decals::tier_decals`) asks, for every pair of pieces
//! whose boxes meet, whether they really share paint: at least a given
//! fraction of the smaller piece's area. Most pieces are four-cornered, so two
//! convex quads are clipped exactly (Sutherland-Hodgman). Anything else is
//! sampled: the smaller piece, laid out on a grid of its own (a quad by its
//! own corners, so a thin diagonal strip is sampled along its length), is
//! tested against the other piece. A polygon with hundreds of vertices is
//! rasterised once into a bit mask, which the samples then read.

use std::cell::OnceCell;

/// A polygon of more vertices than this is tested through a raster mask.
const MASK_FROM_VERTICES: usize = 64;
/// The mask's longest side in cells, at most.
const MASK_SIDE: f64 = 2048.0;
/// The mask's finest cell, in metres.
const MASK_CELL_M: f64 = 0.5;
/// Sample spacing on the smaller piece, in metres, and the sample count per axis.
const SAMPLE_M: f64 = 0.25;
const SAMPLES_MIN: usize = 4;
const SAMPLES_MAX: usize = 48;
/// Samples wanted inside the smaller piece of a sampled (non-quad) test, and
/// the most samples one grid may hold.
const INSIDE_SAMPLES: f64 = 64.0;
const GRID_MAX: f64 = 40_000.0;

/// A polygon in metres with what the overlap test reuses: its box, its area,
/// whether it is a convex quad and, for a big outline, a raster mask.
#[derive(Debug)]
pub struct Footprint {
    xy: Vec<(f64, f64)>,
    bb: (f64, f64, f64, f64),
    area: f64,
    quad: bool,
    mask: OnceCell<Mask>,
}

#[derive(Debug)]
struct Mask {
    x0: f64,
    y0: f64,
    cell: f64,
    cols: usize,
    rows: usize,
    bits: Vec<u64>,
}

impl Footprint {
    /// The polygon `xy` (counter-clockwise or clockwise, not closed; a closing
    /// repeat of the first vertex is dropped).
    pub fn new(mut xy: Vec<(f64, f64)>) -> Self {
        if xy.len() > 1 && xy[0] == xy[xy.len() - 1] {
            xy.pop();
        }
        let bb = xy.iter().fold((f64::MAX, f64::MIN, f64::MAX, f64::MIN), |b, p| {
            (b.0.min(p.0), b.1.max(p.0), b.2.min(p.1), b.3.max(p.1))
        });
        let signed = signed_area(&xy);
        let quad = xy.len() == 4 && signed.abs() > 0.0 && convex(&xy, signed);
        Footprint { area: signed.abs(), xy, bb, quad, mask: OnceCell::new() }
    }

    /// The box as `(x min, x max, y min, y max)`.
    pub fn bounds(&self) -> (f64, f64, f64, f64) {
        self.bb
    }

    pub fn area(&self) -> f64 {
        self.area
    }

    /// Whether the boxes of two footprints share more than an edge.
    pub fn boxes_meet(&self, other: &Footprint) -> bool {
        self.bb.0.max(other.bb.0) < self.bb.1.min(other.bb.1) && self.bb.2.max(other.bb.2) < self.bb.3.min(other.bb.3)
    }

    /// Whether `p` lies inside (even-odd). A big outline reads its raster mask,
    /// which is exact to half a cell of its edge.
    pub fn contains(&self, p: (f64, f64)) -> bool {
        if p.0 < self.bb.0 || p.0 > self.bb.1 || p.1 < self.bb.2 || p.1 > self.bb.3 {
            return false;
        }
        if self.xy.len() > MASK_FROM_VERTICES {
            return self.mask.get_or_init(|| Mask::new(&self.xy, self.bb)).contains(p);
        }
        inside(p, &self.xy)
    }
}

impl Mask {
    fn new(xy: &[(f64, f64)], bb: (f64, f64, f64, f64)) -> Mask {
        let (w, h) = (bb.1 - bb.0, bb.3 - bb.2);
        let cell = MASK_CELL_M.max(w.max(h) / MASK_SIDE);
        let cols = (w / cell).ceil() as usize + 1;
        let rows = (h / cell).ceil() as usize + 1;
        let words = (cols * rows).div_ceil(64);
        let mut m = Mask { x0: bb.0, y0: bb.2, cell, cols, rows, bits: vec![0; words] };
        let mut xs: Vec<f64> = Vec::new();
        for r in 0..rows {
            let y = m.y0 + (r as f64 + 0.5) * cell;
            xs.clear();
            let mut j = xy.len() - 1;
            for i in 0..xy.len() {
                let (a, b) = (xy[i], xy[j]);
                if (a.1 > y) != (b.1 > y) {
                    xs.push((b.0 - a.0) * (y - a.1) / (b.1 - a.1) + a.0);
                }
                j = i;
            }
            xs.sort_by(|a, b| a.total_cmp(b));
            for pair in xs.chunks_exact(2) {
                // Cells whose centre lies in [pair.0, pair.1).
                let c0 = (((pair[0] - m.x0) / cell) - 0.5).ceil().max(0.0) as usize;
                let c1 = (((pair[1] - m.x0) / cell) - 0.5).ceil().max(0.0) as usize;
                for c in c0..c1.min(cols) {
                    let bit = r * cols + c;
                    m.bits[bit / 64] |= 1 << (bit % 64);
                }
            }
        }
        m
    }

    fn contains(&self, p: (f64, f64)) -> bool {
        let (c, r) = (((p.0 - self.x0) / self.cell).floor(), ((p.1 - self.y0) / self.cell).floor());
        if c < 0.0 || r < 0.0 || c >= self.cols as f64 || r >= self.rows as f64 {
            return false;
        }
        let bit = r as usize * self.cols + c as usize;
        self.bits[bit / 64] >> (bit % 64) & 1 == 1
    }
}

fn signed_area(p: &[(f64, f64)]) -> f64 {
    let n = p.len();
    (0..n)
        .map(|i| {
            let j = (i + 1) % n;
            p[i].0 * p[j].1 - p[j].0 * p[i].1
        })
        .sum::<f64>()
        / 2.0
}

/// Every turn of the ring goes the way of its area (collinear corners allowed).
fn convex(p: &[(f64, f64)], signed: f64) -> bool {
    let n = p.len();
    (0..n).all(|i| {
        let (a, b, c) = (p[i], p[(i + 1) % n], p[(i + 2) % n]);
        let cross = (b.0 - a.0) * (c.1 - b.1) - (b.1 - a.1) * (c.0 - b.0);
        cross * signed >= 0.0
    })
}

fn inside(p: (f64, f64), poly: &[(f64, f64)]) -> bool {
    let mut c = false;
    let mut j = poly.len() - 1;
    for i in 0..poly.len() {
        let (a, b) = (poly[i], poly[j]);
        if (a.1 > p.1) != (b.1 > p.1) && p.0 < (b.0 - a.0) * (p.1 - a.1) / (b.1 - a.1) + a.0 {
            c = !c;
        }
        j = i;
    }
    c
}

/// Area of the intersection of two convex polygons (Sutherland-Hodgman).
fn convex_overlap_area(a: &[(f64, f64)], b: &[(f64, f64)]) -> f64 {
    let ccw = |p: &[(f64, f64)]| -> Vec<(f64, f64)> {
        let mut v = p.to_vec();
        if signed_area(&v) < 0.0 {
            v.reverse();
        }
        v
    };
    let clip = ccw(b);
    let mut out = ccw(a);
    for i in 0..clip.len() {
        if out.is_empty() {
            break;
        }
        let (e0, e1) = (clip[i], clip[(i + 1) % clip.len()]);
        // Left of the edge is inside.
        let side = |p: (f64, f64)| (e1.0 - e0.0) * (p.1 - e0.1) - (e1.1 - e0.1) * (p.0 - e0.0);
        let input = std::mem::take(&mut out);
        for k in 0..input.len() {
            let (p, q) = (input[k], input[(k + 1) % input.len()]);
            let (sp, sq) = (side(p), side(q));
            if sp >= 0.0 {
                out.push(p);
            }
            if (sp >= 0.0) != (sq >= 0.0) {
                let t = sp / (sp - sq);
                out.push((p.0 + (q.0 - p.0) * t, p.1 + (q.1 - p.1) * t));
            }
        }
    }
    if out.len() < 3 {
        0.0
    } else {
        signed_area(&out).abs()
    }
}

/// The footprint of a runway's rectangle in the plane's metres: the record's
/// centre, true heading, length and width, grown by `grow_along_m` at each end
/// and `grow_across_m` at each side. (The displaced thresholds lie inside it,
/// the blast pads outside unless grown.)
pub fn runway_footprint(r: &crate::model::Runway, plane: &crate::geo::Plane, grow_along_m: f64, grow_across_m: f64) -> Footprint {
    let (cx, cy) = plane.to_xy(r.centre);
    let h = (r.heading_true as f64).to_radians();
    // Unit vectors along the runway and to its right, as (east, north).
    let (ux, uy) = (h.sin(), h.cos());
    let (vx, vy) = (h.cos(), -h.sin());
    let (a, w) = (r.length_m as f64 / 2.0 + grow_along_m, r.width_m as f64 / 2.0 + grow_across_m);
    let at = |s: f64, t: f64| (cx + s * ux + t * vx, cy + s * uy + t * vy);
    Footprint::new(vec![at(-a, -w), at(a, -w), at(a, w), at(-a, w)])
}

/// The area, in square metres, that `piece` shares with the convex `rect`
/// (a rectangle from [`runway_footprint`]). The piece may be concave: it is
/// clipped against each edge of the convex rectangle (Sutherland-Hodgman),
/// which keeps a concave subject's area exact, the bridging edges it can
/// leave along the clip edge enclosing none. No sampling.
pub fn intersection_area(piece: &Footprint, rect: &Footprint) -> f64 {
    if !piece.boxes_meet(rect) {
        return 0.0;
    }
    convex_overlap_area(&piece.xy, &rect.xy)
}

/// How much of a runway rectangle a set of pieces covers together: the
/// rectangle is laid out as a grid of its own (cells of at least half a metre)
/// and every piece marks the cells whose centre it contains. Pieces that
/// stack on one another count once, which a sum of [`intersection_area`]s
/// would not (26 edge strips on the same 2 m of edge are 87 % of the
/// rectangle's area summed and 3 % of it covered).
#[derive(Debug)]
pub struct RectCover {
    origin: (f64, f64),
    /// Unit vectors along the rectangle's first and last sides.
    u: (f64, f64),
    v: (f64, f64),
    cell: f64,
    cols: usize,
    rows: usize,
    bits: Vec<u64>,
}

/// The grid's most cells.
const COVER_CELLS: f64 = 2_000_000.0;
/// The grid's finest cell, in metres.
const COVER_CELL_M: f64 = 0.5;

impl RectCover {
    /// A grid over `rect`, which must come from [`runway_footprint`] (corners
    /// in the order of its sides).
    pub fn new(rect: &Footprint) -> Self {
        let (p0, p1, p3) = (rect.xy[0], rect.xy[1], rect.xy[3]);
        let (lu, lv) = ((p1.0 - p0.0).hypot(p1.1 - p0.1), (p3.0 - p0.0).hypot(p3.1 - p0.1));
        let cell = COVER_CELL_M.max((lu * lv / COVER_CELLS).sqrt());
        let (cols, rows) = (((lu / cell).ceil() as usize).max(1), ((lv / cell).ceil() as usize).max(1));
        RectCover {
            origin: p0,
            u: ((p1.0 - p0.0) / lu.max(1e-9), (p1.1 - p0.1) / lu.max(1e-9)),
            v: ((p3.0 - p0.0) / lv.max(1e-9), (p3.1 - p0.1) / lv.max(1e-9)),
            cell,
            cols,
            rows,
            bits: vec![0; (cols * rows).div_ceil(64)],
        }
    }

    /// Mark the cells `piece` contains.
    pub fn add(&mut self, piece: &Footprint) {
        let (mut s0, mut s1, mut t0, mut t1) = (f64::MAX, f64::MIN, f64::MAX, f64::MIN);
        for &p in &piece.xy {
            let (dx, dy) = (p.0 - self.origin.0, p.1 - self.origin.1);
            let (s, t) = (dx * self.u.0 + dy * self.u.1, dx * self.v.0 + dy * self.v.1);
            s0 = s0.min(s);
            s1 = s1.max(s);
            t0 = t0.min(t);
            t1 = t1.max(t);
        }
        let range = |lo: f64, hi: f64, n: usize| {
            let a = ((lo / self.cell).floor().max(0.0) as usize).min(n);
            let b = ((hi / self.cell).ceil().max(0.0) as usize).min(n);
            a..b
        };
        for r in range(t0, t1, self.rows) {
            let t = (r as f64 + 0.5) * self.cell;
            for c in range(s0, s1, self.cols) {
                let s = (c as f64 + 0.5) * self.cell;
                let at = (self.origin.0 + s * self.u.0 + t * self.v.0, self.origin.1 + s * self.u.1 + t * self.v.1);
                if piece.contains(at) {
                    let bit = r * self.cols + c;
                    self.bits[bit / 64] |= 1 << (bit % 64);
                }
            }
        }
    }

    /// The covered share of the rectangle, 0..=1.
    pub fn share(&self) -> f64 {
        let n: u32 = self.bits.iter().map(|w| w.count_ones()).sum();
        n as f64 / (self.cols * self.rows) as f64
    }
}

/// Whether the shared area of `a` and `b` is at least `fraction` of the
/// smaller one's area. Pieces that only touch share none.
pub fn overlaps(a: &Footprint, b: &Footprint, fraction: f64) -> bool {
    if !a.boxes_meet(b) {
        return false;
    }
    let (small, other) = if a.area <= b.area { (a, b) } else { (b, a) };
    if small.area <= 0.0 {
        return false;
    }
    if small.quad && other.quad {
        return convex_overlap_area(&small.xy, &other.xy) >= fraction * small.area;
    }
    if small.quad {
        return quad_sampled(small, other, fraction);
    }
    bbox_sampled(small, other, fraction)
}

fn count(len: f64) -> usize {
    ((len / SAMPLE_M).ceil() as usize).clamp(SAMPLES_MIN, SAMPLES_MAX)
}

/// The quad `small` laid out on a grid of its own corners, each sample tested
/// against `other`.
fn quad_sampled(small: &Footprint, other: &Footprint, fraction: f64) -> bool {
    let p = &small.xy;
    let len = |a: (f64, f64), b: (f64, f64)| (b.0 - a.0).hypot(b.1 - a.1);
    let nu = count(len(p[0], p[1]).max(len(p[3], p[2])));
    let nv = count(len(p[1], p[2]).max(len(p[0], p[3])));
    let total = nu * nv;
    let need = (fraction * total as f64).ceil() as usize;
    let mut hits = 0usize;
    for i in 0..nu {
        let u = (i as f64 + 0.5) / nu as f64;
        for j in 0..nv {
            let v = (j as f64 + 0.5) / nv as f64;
            let x = (1.0 - u) * (1.0 - v) * p[0].0 + u * (1.0 - v) * p[1].0 + u * v * p[2].0 + (1.0 - u) * v * p[3].0;
            let y = (1.0 - u) * (1.0 - v) * p[0].1 + u * (1.0 - v) * p[1].1 + u * v * p[2].1 + (1.0 - u) * v * p[3].1;
            if other.contains((x, y)) {
                hits += 1;
                if hits >= need.max(1) {
                    return true;
                }
            }
        }
    }
    false
}

/// A grid over `small`'s box: the share of the samples inside `small` that are
/// also inside `other`. The spacing comes from the piece's area, so that about
/// `INSIDE_SAMPLES` samples land inside it however thin or diagonal it is,
/// and the grid is capped at `GRID_MAX` samples in all.
fn bbox_sampled(small: &Footprint, other: &Footprint, fraction: f64) -> bool {
    let (x0, x1, y0, y1) = small.bb;
    let (w, h) = (x1 - x0, y1 - y0);
    let mut step = (small.area / INSIDE_SAMPLES).sqrt().max(0.05);
    let cells = (w / step).ceil().max(1.0) * (h / step).ceil().max(1.0);
    if cells > GRID_MAX {
        step *= (cells / GRID_MAX).sqrt();
    }
    let (nx, ny) = (((w / step).ceil() as usize).max(6), ((h / step).ceil() as usize).max(6));
    let (mut in_small, mut both) = (0usize, 0usize);
    for i in 0..nx {
        let x = x0 + (i as f64 + 0.5) / nx as f64 * (x1 - x0);
        for j in 0..ny {
            let y = y0 + (j as f64 + 0.5) / ny as f64 * (y1 - y0);
            if small.contains((x, y)) {
                in_small += 1;
                if other.contains((x, y)) {
                    both += 1;
                }
            }
        }
    }
    in_small > 0 && both as f64 >= fraction * in_small as f64 && both > 0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x0: f64, y0: f64, x1: f64, y1: f64) -> Footprint {
        Footprint::new(vec![(x0, y0), (x1, y0), (x1, y1), (x0, y1)])
    }

    #[test]
    fn overlap_of_half_two_percent_and_touching() {
        let a = rect(0.0, 0.0, 10.0, 10.0);
        assert!(overlaps(&a, &rect(5.0, 0.0, 15.0, 10.0), 0.05), "50 % shared");
        assert!(!overlaps(&a, &rect(9.8, 0.0, 19.8, 10.0), 0.05), "2 % shared");
        assert!(overlaps(&a, &rect(9.4, 0.0, 19.4, 10.0), 0.05), "6 % shared");
        assert!(!overlaps(&a, &rect(10.0, 0.0, 20.0, 10.0), 0.05), "touching edges");
        assert!(!overlaps(&a, &rect(30.0, 30.0, 40.0, 40.0), 0.05), "apart");
    }

    #[test]
    fn the_fraction_is_of_the_smaller_piece() {
        let big = rect(0.0, 0.0, 100.0, 100.0);
        let small = rect(10.0, 10.0, 12.0, 12.0);
        assert!(overlaps(&big, &small, 0.05) && overlaps(&small, &big, 0.05), "a piece inside a bigger one");
    }

    #[test]
    fn a_rotated_quad_clips_exactly() {
        // A diamond of half-diagonal 5 around (5, 5) over a 10 m square: all of it inside.
        let diamond = Footprint::new(vec![(5.0, 0.0), (10.0, 5.0), (5.0, 10.0), (0.0, 5.0)]);
        assert!(overlaps(&rect(0.0, 0.0, 10.0, 10.0), &diamond, 0.99));
        // The same diamond moved right by 9.5: only its left tip (a triangle of 0.25 m2 of 50) is inside.
        let moved = Footprint::new(vec![(14.5, 0.0), (19.5, 5.0), (14.5, 10.0), (9.5, 5.0)]);
        assert!(!overlaps(&rect(0.0, 0.0, 10.0, 10.0), &moved, 0.05));
        assert!(overlaps(&rect(0.0, 0.0, 10.0, 10.0), &moved, 0.004));
    }

    #[test]
    fn clockwise_and_closed_rings_work() {
        let mut ring = vec![(0.0, 0.0), (0.0, 10.0), (10.0, 10.0), (10.0, 0.0)];
        ring.push(ring[0]);
        assert!(overlaps(&Footprint::new(ring), &rect(5.0, 0.0, 15.0, 10.0), 0.05));
    }

    #[test]
    fn a_thin_diagonal_strip_over_an_l_shape_is_sampled_along_its_length() {
        // An L-shaped (non-quad) polygon, and a 0.4 m by 30 m strip lying on its long arm.
        let l = Footprint::new(vec![(0.0, 0.0), (40.0, 0.0), (40.0, 5.0), (5.0, 5.0), (5.0, 40.0), (0.0, 40.0)]);
        let strip_on = Footprint::new(vec![(1.0, 5.0), (1.0, 35.0), (1.4, 35.0), (1.4, 5.0)]);
        let strip_off = Footprint::new(vec![(10.0, 10.0), (10.0, 35.0), (10.4, 35.0), (10.4, 10.0)]);
        assert!(overlaps(&l, &strip_on, 0.05));
        assert!(!overlaps(&l, &strip_off, 0.05));
    }

    #[test]
    fn a_long_thin_diagonal_strip_of_five_or_more_vertices_is_sampled_by_its_own_area() {
        // 0.4 m wide, 42 m long along x = y, with a kink vertex on each side (6 vertices, so not a quad).
        let n = 0.14;
        let a = |t: f64, side: f64| (t - side * n, t + side * n);
        let strip = Footprint::new(vec![a(0.0, 1.0), a(10.0, 1.0), a(30.0, 1.0), a(30.0, -1.0), a(10.0, -1.0), a(0.0, -1.0)]);
        assert!(overlaps(&strip, &rect(12.0, 5.0, 22.0, 25.0), 0.05), "crosses the rectangle");
        assert!(overlaps(&rect(12.0, 5.0, 22.0, 25.0), &strip, 0.05), "either way round");
        assert!(!overlaps(&strip, &rect(20.0, 0.0, 28.0, 8.0), 0.05), "beside it, inside its box");
    }

    #[test]
    fn a_big_outline_reads_its_mask() {
        // A 200-vertex circle of radius 50 m.
        let circle = Footprint::new(
            (0..200).map(|i| {
                let a = i as f64 / 200.0 * std::f64::consts::TAU;
                (50.0 * a.cos(), 50.0 * a.sin())
            })
            .collect(),
        );
        assert!(circle.contains((0.0, 0.0)) && circle.contains((40.0, 10.0)));
        assert!(!circle.contains((49.0, 49.0)) && !circle.contains((60.0, 0.0)));
        assert!(overlaps(&circle, &rect(40.0, -3.0, 44.0, 3.0), 0.05), "inside");
        assert!(overlaps(&circle, &rect(48.0, -3.0, 58.0, 3.0), 0.05), "across the rim");
        assert!(!overlaps(&circle, &rect(55.0, -3.0, 59.0, 3.0), 0.05), "outside");
    }

    #[test]
    fn intersection_area_of_inside_half_outside_and_concave_pieces() {
        let r = rect(0.0, 0.0, 100.0, 20.0);
        let area = |p: &Footprint| intersection_area(p, &r);
        assert!((area(&rect(10.0, 5.0, 20.0, 10.0)) - 50.0).abs() < 1e-9, "fully inside");
        assert!((area(&rect(90.0, 0.0, 110.0, 20.0)) - 200.0).abs() < 1e-9, "half inside");
        assert_eq!(area(&rect(200.0, 0.0, 210.0, 20.0)), 0.0, "outside");
        // An L-shaped piece (concave, area 300 - 100 = 200): the 10 x 10 notch is cut from
        // the corner (10, 10) of a 20 x 15 block that reaches 5 m above the rectangle's top (y 20).
        // Block x 0..20, y 10..25 minus notch x 10..20, y 15..25 -> L of 20 x 5 + 10 x 10 = 200 m2.
        let l = Footprint::new(vec![(0.0, 10.0), (20.0, 10.0), (20.0, 15.0), (10.0, 15.0), (10.0, 25.0), (0.0, 25.0)]);
        assert!((l.area() - 200.0).abs() < 1e-9);
        // Inside y <= 20: x 0..20, y 10..15 (100) + x 0..10, y 15..20 (50) = 150.
        assert!((area(&l) - 150.0).abs() < 1e-9, "concave piece clipped exactly: {}", area(&l));
    }

    #[test]
    fn a_runway_footprint_is_the_record_rectangle() {
        let plane = crate::geo::Plane::new(crate::geo::LatLon::new(25.0, 55.0));
        let rw = crate::model::Runway {
            centre: crate::geo::LatLon::new(25.0, 55.0),
            heading_true: 90.0,
            length_m: 1000.0,
            width_m: 60.0,
            ..Default::default()
        };
        let fp = runway_footprint(&rw, &plane, 0.0, 0.0);
        assert!((fp.area() - 60_000.0).abs() < 1.0, "{}", fp.area());
        let (x0, x1, y0, y1) = fp.bounds();
        assert!((x0 + 500.0).abs() < 0.01 && (x1 - 500.0).abs() < 0.01 && (y0 + 30.0).abs() < 0.01 && (y1 - 30.0).abs() < 0.01);
        let grown = runway_footprint(&rw, &plane, 100.0, 3.0);
        assert!((grown.area() - 1200.0 * 66.0).abs() < 1.0);
    }

    #[test]
    fn rect_cover_counts_a_stack_once() {
        let plane = crate::geo::Plane::new(crate::geo::LatLon::new(25.0, 55.0));
        let rw = crate::model::Runway {
            centre: crate::geo::LatLon::new(25.0, 55.0),
            heading_true: 37.0,
            length_m: 400.0,
            width_m: 40.0,
            ..Default::default()
        };
        let rect = runway_footprint(&rw, &plane, 0.0, 0.0);
        let mut cover = RectCover::new(&rect);
        assert_eq!(cover.share(), 0.0);
        // A strip over the first quarter of the length, added three times: one quarter.
        let (a, b) = (rect.xy[0], rect.xy[1]);
        let (dx, dy) = ((b.0 - a.0) / 4.0, (b.1 - a.1) / 4.0);
        let d = (rect.xy[3].0 - a.0, rect.xy[3].1 - a.1);
        let quarter = Footprint::new(vec![a, (a.0 + dx, a.1 + dy), (a.0 + dx + d.0, a.1 + dy + d.1), (a.0 + d.0, a.1 + d.1)]);
        for _ in 0..3 {
            cover.add(&quarter);
        }
        assert!((cover.share() - 0.25).abs() < 0.01, "{}", cover.share());
        // A piece larger than the rectangle covers all of it.
        cover.add(&runway_footprint(&rw, &plane, 50.0, 5.0));
        assert!((cover.share() - 1.0).abs() < 1e-9);
    }
}
