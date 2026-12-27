//! Large projected meshes as tiles (see
//! the description below).
//!
//! A projected mesh (an MSFS flat ground model) larger than [`TILE_M`], or
//! reaching farther than half of it from its origin, is cut
//! into cells of that size in its own east/north frame (and along every
//! integer degree of latitude and longitude, so no tile straddles a DSF tile
//! line); every triangle is clipped to the cells it crosses, and each cell is
//! written as one draped object placed at its own centre, with its vertices
//! pre-scaled to X-Plane's frame there (see `geo::mesh_frame`).

use std::collections::{BTreeMap, HashMap};

use crate::geo::mesh_frame::{east_north, rotate, MeshFrame};
use crate::model3d::glb::{Mesh, Model, Vertex};

/// Tile side in metres: a model whose scaled footprint exceeds it in either
/// axis, or whose vertices reach farther than half of it from the model's
/// origin, is written as tiles.
pub const TILE_M: f64 = 400.0;

/// A clipped piece smaller than this (a square millimetre) is dropped: it
/// is a sliver left where a mesh edge lies on a cell line to within rounding.
const MIN_PIECE_M2: f64 = 1e-6;

/// A vertex in a mesh's east/north frame (metres from its origin, after the
/// heading): `y` is the scaled height, `normal` is (east, up, north) after
/// the heading.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CVert {
    pub e: f64,
    pub n: f64,
    pub y: f32,
    pub normal: [f32; 3],
    pub uv: [f32; 2],
}

/// One triangle.
pub type Tri = [CVert; 3];

/// The cells of a tiling: `Cells[(col, row)]` holds the clipped triangles of
/// the cell between `xs[col]..xs[col + 1]` east and `ys[row]..ys[row + 1]`
/// north.
pub type Cells = BTreeMap<(usize, usize), Vec<Tri>>;

/// One mesh's clipped triangles in a cell: (mesh index, triangles).
type MeshPieces = (usize, Vec<Tri>);

/// A vertex's bits, to share equal vertices of a tile's mesh.
type VertexKey = (u64, u64, u32, [u32; 3], [u32; 2]);

/// The cut positions along one axis: every multiple of [`TILE_M`] covering
/// `[lo, hi]` and the extra `cuts` inside it, ascending, without repeats.
pub fn breakpoints(lo: f64, hi: f64, cuts: &[f64]) -> Vec<f64> {
    let first = (lo / TILE_M).floor() as i64;
    let last = (hi / TILE_M).ceil() as i64;
    let mut out: Vec<f64> = (first..=last).map(|k| k as f64 * TILE_M).collect();
    out.extend(cuts.iter().copied().filter(|c| *c > lo && *c < hi));
    out.sort_by(f64::total_cmp);
    out.dedup();
    out
}

/// Which axis a cell line cuts.
#[derive(Clone, Copy)]
enum Axis {
    East,
    North,
}

impl CVert {
    fn along(&self, axis: Axis) -> f64 {
        match axis {
            Axis::East => self.e,
            Axis::North => self.n,
        }
    }

    /// The order the two ends of an edge are visited in when it is cut, so
    /// that two triangles sharing the edge cut it from the same end.
    fn before(&self, other: &CVert) -> bool {
        self.e
            .total_cmp(&other.e)
            .then(self.n.total_cmp(&other.n))
            .then(self.y.total_cmp(&other.y))
            .is_lt()
    }
}

/// The point where the edge `a`-`b` crosses the line `axis = c`, computed
/// from the endpoints in a fixed order (see [`CVert::before`]).
fn cut_edge(a: &CVert, b: &CVert, axis: Axis, c: f64) -> CVert {
    let (p, q) = if a.before(b) { (a, b) } else { (b, a) };
    let (pc, qc) = (p.along(axis), q.along(axis));
    let t = (c - pc) / (qc - pc);
    let lerp = |x: f64, y: f64| x + t * (y - x);
    let mix = |x: f32, y: f32| lerp(f64::from(x), f64::from(y)) as f32;
    let mut out = CVert {
        e: lerp(p.e, q.e),
        n: lerp(p.n, q.n),
        y: mix(p.y, q.y),
        normal: [
            mix(p.normal[0], q.normal[0]),
            mix(p.normal[1], q.normal[1]),
            mix(p.normal[2], q.normal[2]),
        ],
        uv: [mix(p.uv[0], q.uv[0]), mix(p.uv[1], q.uv[1])],
    };
    match axis {
        Axis::East => out.e = c,
        Axis::North => out.n = c,
    }
    out
}

/// Sutherland-Hodgman against one half-plane: keep `axis >= c` (`keep_above`)
/// or `axis <= c`. A vertex on the line is kept; a cut point is made only
/// where an edge runs from strictly one side to strictly the other.
fn clip_half(poly: &[CVert], axis: Axis, c: f64, keep_above: bool) -> Vec<CVert> {
    let d = |p: &CVert| {
        if keep_above {
            p.along(axis) - c
        } else {
            c - p.along(axis)
        }
    };
    let mut out = Vec::with_capacity(poly.len() + 1);
    for (i, cur) in poly.iter().enumerate() {
        let next = &poly[(i + 1) % poly.len()];
        let (dc, dn) = (d(cur), d(next));
        if dc >= 0.0 {
            out.push(*cur);
        }
        if (dc > 0.0 && dn < 0.0) || (dc < 0.0 && dn > 0.0) {
            out.push(cut_edge(cur, next, axis, c));
        }
    }
    out
}

/// The index of the cell of `breaks` holding `v`, clamped to the grid.
fn cell_of(breaks: &[f64], v: f64) -> usize {
    breaks
        .partition_point(|&x| x <= v)
        .saturating_sub(1)
        .min(breaks.len().saturating_sub(2))
}

fn tri_area(t: &Tri) -> f64 {
    0.5 * ((t[1].e - t[0].e) * (t[2].n - t[0].n) - (t[2].e - t[0].e) * (t[1].n - t[0].n))
}

/// Clip every triangle to the cells of the grid `xs` x `ys` (ascending
/// breakpoints covering every vertex). A triangle inside one cell is kept
/// as it is; one that crosses cell lines is cut (Sutherland-Hodgman against
/// each cell's edges) with position, normal and texture coordinates
/// interpolated linearly along each cut edge; pieces with no area are
/// dropped.
pub fn clip_triangles(tris: &[Tri], xs: &[f64], ys: &[f64]) -> Cells {
    let mut cells = Cells::new();
    if xs.len() < 2 || ys.len() < 2 {
        return cells;
    }
    for t in tris {
        let (e0, e1) = t
            .iter()
            .fold((f64::MAX, f64::MIN), |(a, b), p| (a.min(p.e), b.max(p.e)));
        let (n0, n1) = t
            .iter()
            .fold((f64::MAX, f64::MIN), |(a, b), p| (a.min(p.n), b.max(p.n)));
        let (c0, c1) = (cell_of(xs, e0), cell_of(xs, e1));
        let (r0, r1) = (cell_of(ys, n0), cell_of(ys, n1));
        if c0 == c1 && r0 == r1 {
            cells.entry((c0, r0)).or_default().push(*t);
            continue;
        }
        for col in c0..=c1 {
            let strip = clip_half(&clip_half(t, Axis::East, xs[col], true), Axis::East, xs[col + 1], false);
            if strip.len() < 3 {
                continue;
            }
            for row in r0..=r1 {
                let piece = clip_half(
                    &clip_half(&strip, Axis::North, ys[row], true),
                    Axis::North,
                    ys[row + 1],
                    false,
                );
                for k in 1..piece.len().saturating_sub(1) {
                    let tri = [piece[0], piece[k], piece[k + 1]];
                    if tri_area(&tri).abs() > MIN_PIECE_M2 {
                        cells.entry((col, row)).or_default().push(tri);
                    }
                }
            }
        }
    }
    cells
}

/// The east and north extent of a model's vertices at `scale`, in metres.
pub fn footprint(model: &Model, scale: f32) -> (f64, f64) {
    model.bounds().map_or((0.0, 0.0), |(lo, hi)| {
        let s = f64::from(scale);
        (f64::from(hi[0] - lo[0]) * s, f64::from(hi[2] - lo[2]) * s)
    })
}

/// Whether the model is to be tiled: its scaled footprint exceeds
/// [`TILE_M`] in either axis, or its vertices reach farther than half of it
/// from the model's own origin. The frame mismatch with MSFS grows with the
/// distance from the record's origin, so a small slab whose vertices lie a
/// kilometre away (a model authored far from its origin) drifts like a big
/// one and is tiled too.
pub fn is_big(model: &Model, scale: f32) -> bool {
    let (w, d) = footprint(model, scale);
    let reach = model.bounds().map_or(0.0, |(lo, hi)| {
        let s = f64::from(scale);
        [lo[0], hi[0], lo[2], hi[2]]
            .iter()
            .map(|v| f64::from(v.abs()) * s)
            .fold(0.0, f64::max)
    });
    w > TILE_M || d > TILE_M || reach > TILE_M / 2.0
}

/// One tile cut from a record's model: its cell and, per mesh of the model,
/// its clipped triangles.
#[derive(Debug, Clone)]
pub struct RawTile {
    /// The cell's index along the east and the north breakpoints.
    pub col: usize,
    pub row: usize,
    /// The cell's east and north bounds in metres from the mesh origin.
    pub e: (f64, f64),
    pub n: (f64, f64),
    /// `(mesh index, triangles)` for each mesh with a piece in the cell.
    pub meshes: Vec<MeshPieces>,
}

impl RawTile {
    /// The cell's centre `(east, north)`.
    pub fn centre(&self) -> (f64, f64) {
        ((self.e.0 + self.e.1) / 2.0, (self.n.0 + self.n.1) / 2.0)
    }
}

/// Cut the given meshes of a model, placed with `heading` degrees at
/// `frame`'s origin and drawn at `scale`, into tiles.
pub fn cut_tiles(model: &Model, mesh_ids: &[usize], scale: f32, heading: f64, frame: &MeshFrame) -> Vec<RawTile> {
    // Every used triangle in the mesh's east/north frame, per mesh.
    let mut per_mesh: Vec<(usize, Vec<Tri>)> = Vec::new();
    let (mut lo, mut hi) = ([f64::MAX; 2], [f64::MIN; 2]);
    for &mi in mesh_ids {
        let Some(mesh) = model.meshes.get(mi) else { continue };
        let vert = |i: u32| -> Option<CVert> {
            let v = mesh.vertices.get(i as usize)?;
            let (e0, n0) = east_north(v.pos[0], v.pos[2], scale);
            let (e, n) = rotate(e0, n0, heading);
            // Object-frame normal (east, north) before the heading: (-x, z).
            let (ne, nn) = rotate(-f64::from(v.normal[0]), f64::from(v.normal[2]), heading);
            Some(CVert {
                e,
                n,
                y: v.pos[1] * scale,
                normal: [ne as f32, v.normal[1], nn as f32],
                uv: v.uv,
            })
        };
        let mut tris = Vec::new();
        for t in mesh.indices.chunks_exact(3) {
            if let (Some(a), Some(b), Some(c)) = (vert(t[0]), vert(t[1]), vert(t[2])) {
                for p in [&a, &b, &c] {
                    lo = [lo[0].min(p.e), lo[1].min(p.n)];
                    hi = [hi[0].max(p.e), hi[1].max(p.n)];
                }
                tris.push([a, b, c]);
            }
        }
        per_mesh.push((mi, tris));
    }
    if lo[0] > hi[0] {
        return Vec::new();
    }
    let xs = breakpoints(lo[0], hi[0], &frame.lon_cuts(lo[0], hi[0]));
    let ys = breakpoints(lo[1], hi[1], &frame.lat_cuts(lo[1], hi[1]));
    let mut tiles: BTreeMap<(usize, usize), Vec<MeshPieces>> = BTreeMap::new();
    for (mi, tris) in per_mesh {
        for (cell, pieces) in clip_triangles(&tris, &xs, &ys) {
            tiles.entry(cell).or_default().push((mi, pieces));
        }
    }
    tiles
        .into_iter()
        .map(|((col, row), meshes)| RawTile {
            col,
            row,
            e: (xs[col], xs[col + 1]),
            n: (ys[row], ys[row + 1]),
            meshes,
        })
        .collect()
}

/// A tile's model: the same materials and mesh numbering as the source
/// (meshes with no piece here are empty), its vertices in X-Plane metres
/// relative to the centre `(ec, nc)` (metres from the mesh origin), scaled
/// by `s_e` east and `s_n` north, in the model axes the OBJ8 writer expects
/// at scale 1 (`x = -east`, `z = north`).
pub fn tile_model(source: &Model, tile: &RawTile, ec: f64, nc: f64, s_e: f64, s_n: f64) -> Model {
    let mut meshes: Vec<Mesh> = source
        .meshes
        .iter()
        .map(|m| Mesh {
            name: m.name.clone(),
            material: m.material,
            vertices: Vec::new(),
            indices: Vec::new(),
            part: None,
        })
        .collect();
    for (mi, tris) in &tile.meshes {
        let Some(mesh) = meshes.get_mut(*mi) else { continue };
        let mut seen: HashMap<VertexKey, u32> = HashMap::new();
        for t in tris {
            for p in t {
                let key = (
                    p.e.to_bits(),
                    p.n.to_bits(),
                    p.y.to_bits(),
                    p.normal.map(f32::to_bits),
                    p.uv.map(f32::to_bits),
                );
                let next = mesh.vertices.len() as u32;
                let index = *seen.entry(key).or_insert_with(|| {
                    mesh.vertices.push(Vertex {
                        pos: [(-(p.e - ec) * s_e) as f32, p.y, ((p.n - nc) * s_n) as f32],
                        normal: [-p.normal[0], p.normal[1], p.normal[2]],
                        uv: p.uv,
                    });
                    next
                });
                mesh.indices.push(index);
            }
        }
    }
    Model {
        meshes,
        materials: source.materials.clone(),
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(e: f64, n: f64) -> CVert {
        CVert {
            e,
            n,
            y: 0.0,
            normal: [0.0, 1.0, 0.0],
            uv: [(e / 100.0) as f32, (n / 100.0) as f32],
        }
    }

    fn area(t: &Tri) -> f64 {
        0.5 * ((t[1].e - t[0].e) * (t[2].n - t[0].n) - (t[2].e - t[0].e) * (t[1].n - t[0].n))
    }

    fn total(cells: &Cells) -> f64 {
        cells.values().flatten().map(|t| area(t).abs()).sum()
    }

    #[test]
    fn breakpoints_cover_the_extent_and_carry_the_cuts() {
        let b = breakpoints(-593.0, 779.0, &[100.0, -800.0]);
        assert_eq!(b, [-800.0, -400.0, 0.0, 100.0, 400.0, 800.0]);
        assert_eq!(breakpoints(10.0, 20.0, &[]), [0.0, 400.0]);
    }

    #[test]
    fn a_triangle_inside_one_cell_is_unchanged() {
        let t = [v(10.0, 10.0), v(50.0, 10.0), v(10.0, 90.0)];
        let cells = clip_triangles(&[t], &[0.0, 400.0], &[0.0, 400.0]);
        assert_eq!(cells.len(), 1);
        assert_eq!(cells[&(0, 0)], vec![t]);
    }

    #[test]
    fn a_triangle_across_two_cells_keeps_its_area_and_interpolates_its_uv() {
        let t = [v(300.0, 0.0), v(500.0, 0.0), v(300.0, 200.0)];
        let cells = clip_triangles(&[t], &[0.0, 400.0, 800.0], &[0.0, 400.0]);
        assert_eq!(cells.len(), 2);
        assert!(
            (total(&cells) - area(&t).abs()).abs() / area(&t).abs() < 1e-6,
            "{}",
            total(&cells)
        );
        // Every piece vertex on the cut line e = 400 has the uv the linear
        // interpolation gives: uv = position / 100 here.
        for piece in cells.values().flatten() {
            for p in piece {
                assert!(
                    (f64::from(p.uv[0]) - p.e / 100.0).abs() < 1e-5 && (f64::from(p.uv[1]) - p.n / 100.0).abs() < 1e-5,
                    "{p:?}"
                );
            }
        }
        let on_cut = cells.values().flatten().flatten().filter(|p| p.e == 400.0).count();
        assert!(on_cut >= 4, "{on_cut}");
    }

    #[test]
    fn two_triangles_sharing_a_cut_edge_cut_it_identically() {
        // The shared edge runs from (300, 0, y 0) to (500, 120, y 6), in
        // opposite directions in the two triangles.
        let mut a = v(300.0, 0.0);
        let mut b = v(500.0, 120.0);
        a.y = 0.0;
        b.y = 6.0;
        b.normal = [0.6, 0.8, 0.0];
        let t1 = [a, b, v(300.0, 200.0)];
        let t2 = [b, a, v(500.0, -50.0)];
        let on_edge = |cells: &Cells| -> Vec<CVert> {
            cells
                .values()
                .flatten()
                .flatten()
                .filter(|p| p.e == 400.0 && p.n > 0.0 && p.n < 120.0 && (p.n - 60.0).abs() < 1.0)
                .copied()
                .collect()
        };
        let c1 = clip_triangles(&[t1], &[0.0, 400.0, 800.0], &[-400.0, 0.0, 400.0]);
        let c2 = clip_triangles(&[t2], &[0.0, 400.0, 800.0], &[-400.0, 0.0, 400.0]);
        let (p, q) = (on_edge(&c1), on_edge(&c2));
        assert!(!p.is_empty() && !q.is_empty());
        let bits = |c: &CVert| {
            (
                c.e.to_bits(),
                c.n.to_bits(),
                c.y.to_bits(),
                c.normal.map(f32::to_bits),
                c.uv.map(f32::to_bits),
            )
        };
        assert_eq!(bits(&p[0]), bits(&q[0]));
        assert!(
            (p[0].n - 60.0).abs() < 1e-9 && (p[0].y - 3.0).abs() < 1e-6,
            "{:?}",
            p[0]
        );
    }

    #[test]
    fn a_triangle_touching_a_cell_line_leaves_no_empty_piece() {
        // One edge along the cell line e = 400: the neighbour gets nothing.
        let t = [v(400.0, 0.0), v(400.0, 100.0), v(300.0, 0.0)];
        let cells = clip_triangles(&[t], &[0.0, 400.0, 800.0], &[0.0, 400.0]);
        assert_eq!(cells.keys().collect::<Vec<_>>(), [&(0, 0)]);
        // A corner exactly on the line.
        let t = [v(400.0, 0.0), v(300.0, 50.0), v(300.0, 0.0)];
        let cells = clip_triangles(&[t], &[0.0, 400.0, 800.0], &[0.0, 400.0]);
        assert_eq!(cells.keys().collect::<Vec<_>>(), [&(0, 0)]);
        for piece in cells.values().flatten() {
            assert!(area(piece).abs() > 0.0);
        }
    }

    #[test]
    fn a_big_quad_makes_tiles_within_their_reach() {
        let model = quad_model(4000.0);
        assert!(is_big(&model, 1.0) && !is_big(&quad_model(300.0), 1.0));
        let frame = MeshFrame::new(59.6464, 17.9446);
        let tiles = cut_tiles(&model, &[0], 1.0, 0.0, &frame);
        assert_eq!(tiles.len(), 100, "10 x 10 cells of 400 m");
        let mut area_sum = 0.0;
        for t in &tiles {
            let (ec, nc) = t.centre();
            for (_, tris) in &t.meshes {
                for tri in tris {
                    area_sum += area(tri).abs();
                    for p in tri {
                        assert!(
                            ((p.e - ec).powi(2) + (p.n - nc).powi(2)).sqrt() <= 283.0 * 1.0025,
                            "{p:?} {ec} {nc}"
                        );
                    }
                }
            }
        }
        assert!((area_sum - 4000.0 * 4000.0).abs() / 1.6e7 < 1e-9, "{area_sum}");
        // A model under the trigger produces no tiles.
        assert!(!is_big(&quad_model(399.0), 1.0));
    }

    #[test]
    fn a_small_model_far_from_its_origin_is_big_by_reach() {
        // A 10 m slab whose vertices lie 1 km from the origin drifts with
        // that distance, so it is tiled; the same slab at the origin is not.
        let far = quad_model_at(10.0, 1000.0, 0.0);
        assert!(is_big(&far, 1.0));
        assert!(is_big(&quad_model_at(10.0, 0.0, -1000.0), 1.0));
        assert!(!is_big(&quad_model(10.0), 1.0));
        // The reach is scaled like the footprint: 150 m x 2 is 300 m out.
        let near = quad_model_at(10.0, 150.0, 0.0);
        assert!(!is_big(&near, 1.0) && is_big(&near, 2.0));
        // The slab is cut into the cells around its position, one or two.
        let frame = MeshFrame::new(59.6464, 17.9446);
        let tiles = cut_tiles(&far, &[0], 1.0, 0.0, &frame);
        assert!(!tiles.is_empty() && tiles.len() <= 4, "{}", tiles.len());
    }

    #[test]
    fn a_tile_model_is_relative_to_its_centre_in_the_writers_axes() {
        let model = quad_model(1000.0);
        let frame = MeshFrame::new(50.0, 8.0);
        let tiles = cut_tiles(&model, &[0], 1.0, 90.0, &frame);
        let t = &tiles[0];
        let (ec, nc) = t.centre();
        let tm = tile_model(&model, t, ec, nc, 1.0, 1.0);
        assert_eq!(tm.meshes.len(), model.meshes.len());
        assert_eq!(tm.materials.len(), model.materials.len());
        for vx in &tm.meshes[0].vertices {
            // model x = -east offset, model z = +north offset.
            assert!(
                vx.pos[0].abs() <= 200.0 + 1e-3 && vx.pos[2].abs() <= 200.0 + 1e-3,
                "{vx:?}"
            );
        }
    }

    fn quad_model(side: f32) -> Model {
        quad_model_at(side, 0.0, 0.0)
    }

    /// A square of `side` metres centred at `(cx, cz)` from the model origin.
    fn quad_model_at(side: f32, cx: f32, cz: f32) -> Model {
        let h = side / 2.0;
        let vert = |x: f32, z: f32| Vertex {
            pos: [x, 0.0, z],
            normal: [0.0, 1.0, 0.0],
            uv: [x / 100.0, z / 100.0],
        };
        let mesh = Mesh {
            name: "quad".into(),
            material: 0,
            vertices: vec![
                vert(cx - h, cz - h),
                vert(cx + h, cz - h),
                vert(cx + h, cz + h),
                vert(cx - h, cz + h),
            ],
            indices: vec![0, 1, 2, 0, 2, 3],
            part: None,
        };
        Model {
            meshes: vec![mesh],
            materials: vec![Default::default()],
            ..Default::default()
        }
    }
}
