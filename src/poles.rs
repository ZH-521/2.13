//! Pole lights: helper lights shine from the pole's lamp.
//!
//! Pack authors light aprons with helper lights: a model that holds one light
//! and nothing drawn above its ground, hung in open air over the apron. The
//! apron masts carry no ground light of their own; their lamp housings are
//! faces that glow at night. Placed where MSFS has them, the helper lights leave the masts dark
//! and lay pools of light with no visible source, so each one is moved to the
//! lamp of the pole it belongs to.
//!
//! A lamp head is found in a model's own space (glTF axes, ground at y 0), on
//! the model cut into [`CUBE`] cubes: a column of slender sections that starts
//! near the ground and carries a head no wider than a lamp frame is a pole
//! when nothing else stands near its top part, and its lamp is the glowing
//! faces near its top. Measured over the 36 pack folders on this PC, the
//! rules find 1,950 lamp heads, 1,648 of them right by eye, and all 30 apron
//! masts at Mombasa and Yerevan; glowing signs on posts, lit sails and lit
//! antenna tops are taken for lamps too, and lamps that do not glow are not
//! found.
//!
//! A helper light (see [`is_helper_model`]) moves to the nearest lamp head in
//! reach when it hangs in open air at about the lamp's height (see
//! [`pole_lights`]); the gates keep lights off signs, sails and antennas in
//! every pack tested. A lamp head gets one light, however many helper lights
//! it takes: stacked, Mombasa's masts would put 211 to 314 lux at their foot.
//!
//! Everything here works on plain data: the caller loads models, decodes
//! textures and places the result.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::hash::BuildHasherDefault;

use crate::model3d::flood;
use crate::model3d::glb::{FxHasher, FxMap, LightPoint, Model};

type FxSet<K> = HashSet<K, BuildHasherDefault<FxHasher>>;

/// A cube by its index along x, y and z.
type Key = (i32, i32, i32);

/// Edge of a cube, in metres. In these cubes the masts measure 1.0 to 1.5 m
/// across their shaft and 4.5 to 7 m across their lamp frame.
const CUBE: f32 = 0.5;
/// Cubes lower than this, in metres, are left out: ground planes, cars and
/// people.
const FLOOR: f32 = 1.0;
/// Occupied cells of one layer this many cubes apart or closer (1 m) form one
/// section, so a lamp housing belongs to its frame.
const GAP: i32 = 2;
/// A pole's sections are at most this wide, in metres; the masts' are 1.0 to
/// 1.5 m.
const POLE_WIDTH: f32 = 2.0;
/// A pole starts at most this high, in metres; the masts start in their first
/// cube above [`FLOOR`], at 1.5 m.
const POLE_START: f32 = 2.0;
/// A pole's top is at least this high, in metres: the shortest lamp posts
/// judged right in the packs are Warsaw's 5 m road lamps.
const POLE_TOP: f32 = 5.0;
/// A slender part shorter than this, in metres, is not looked at, as in the
/// dry run that measured these rules.
const MIN_SLENDER: f32 = 2.0;
/// What a pole carries is at most this wide, in metres: the masts' heads are
/// 4.5 to 7 m. Wider is a roof or a building.
const HEAD_WIDTH: f32 = 8.0;
/// The head point is the centre of the head's layers at least this share as
/// wide as its widest.
const HEAD_WIDEST: f32 = 0.7;
/// A head climbs at most this many layers (2 km).
const MAX_CLIMB: usize = 4000;
/// A pole stands free when nothing else is within this distance of it, in
/// model metres, on [`FREE_SHARE`] of the layers of its top [`FREE_TOP`]:
/// with these, 1,648 of the 1,950 lamp heads found are right by eye, and
/// Queenstown's twin lamps 2 to 3 m apart are missed.
const FREE_RADIUS: f32 = 4.0;
const FREE_SHARE: f32 = 0.9;
/// Against the top 50%, the top 40% and [`OWN_SKIP`] found 1,734 instead of
/// 1,647 of 2,051 placed lamp poles by shape alone.
const FREE_TOP: f32 = 0.4;
/// Against other placements, this much around the column's own section, in
/// model metres, is not looked at.
const OWN_SKIP: f32 = 1.0;
/// The lamp is looked for in the top max([`ZONE_MIN`], [`ZONE_SHARE`] of the
/// height): the masts' housings are up to 5.2 m under their top, which is
/// 25.5 m up.
const ZONE_MIN: f32 = 3.0;
const ZONE_SHARE: f32 = 0.25;
/// Glowing faces make a lamp in groups of at least this area, in m2: the
/// masts glow over 0.63 to 4.9 m2, and the red bulbs on Mombasa's masts
/// (0.008 to 0.025 m2 each) do not count.
const LAMP_AREA: f32 = 0.05;
/// A textured triangle glows when at least this share of its 4 sampled texels
/// are lit.
const LIT_SHARE: f32 = 0.5;
/// Columns whose tops are closer than these, in metres up and sideways, are
/// one: the legs of a tower climb to one head.
const TWIN_TOP: f32 = 0.25;
const TWIN_APART: f32 = 1.5;

/// The occupied cubes of one model at or above [`FLOOR`], in model space.
pub struct Cubes {
    /// Per occupied cube: whether a glowing triangle falls in it.
    glows: FxMap<Key, bool>,
    /// Glowing face area per glowing cube, in m2.
    lit_area: FxMap<Key, f32>,
}

impl Cubes {
    /// Whether the cube holding model-space point `p` is occupied.
    pub fn contains(&self, p: [f32; 3]) -> bool {
        self.glows.contains_key(&key(p))
    }

    pub fn is_empty(&self) -> bool {
        self.glows.is_empty()
    }

    fn glows(&self, k: Key) -> bool {
        self.glows.get(&k).copied().unwrap_or(false)
    }
}

/// A free-standing pole of one model, in model space.
#[derive(Debug, Clone, PartialEq)]
pub struct Column {
    /// Top of the column, metres up.
    pub top: f32,
    /// Centre of the head's widest layers; without a head wider than the
    /// pole, the centre of its top metre, at the top.
    pub head_point: [f32; 3],
    /// The lamp: the area-weighted centroid of the glowing faces in the top
    /// zone, when they hold at least [`LAMP_AREA`]. Not the top: on Mombasa's
    /// terminal masts the top (a rod with red lights) is 4.25 m above it.
    pub lamp_point: Option<[f32; 3]>,
    /// Glowing face area of the lamp, in m2.
    pub lit_area: f32,
    /// The column's section in each layer of its top [`FREE_TOP`], for the
    /// free-standing test against other placements.
    pub sections: Vec<Section>,
}

/// The column's section in one layer.
#[derive(Debug, Clone, PartialEq)]
pub struct Section {
    /// Middle of the layer, metres up.
    pub y: f32,
    /// Extent along x and along z, in metres.
    pub x: [f32; 2],
    pub z: [f32; 2],
    /// Nothing else of its own model within [`FREE_RADIUS`].
    pub clear: bool,
}

fn key(p: [f32; 3]) -> Key {
    let at = |v: f32| (v / CUBE).floor() as i32;
    (at(p[0]), at(p[1]), at(p[2]))
}

/// The cubes of `model`. A triangle occupies the cubes its sample points (a
/// quarter cube apart) fall in, and glows when at least [`LIT_SHARE`] of it
/// glows (see [`glow`]); a glowing cube holds the glowing area that fell in
/// it. `lit(material, uv)` says whether the texel at `uv` (as the vertices
/// carry it, tiling applied) of that material's emissive texture is lit at
/// night: brighter than the converter's night floor.
pub fn cubes(model: &Model, lit: &dyn Fn(usize, [f32; 2]) -> bool) -> Cubes {
    let mut glows: FxMap<Key, bool> = FxMap::default();
    let mut lit_area: FxMap<Key, f32> = FxMap::default();
    let mut keys: Vec<Key> = Vec::new();
    for mesh in &model.meshes {
        let at = |i: u32| mesh.vertices.get(i as usize);
        for t in mesh.indices.chunks_exact(3) {
            let (Some(a), Some(b), Some(c)) = (at(t[0]), at(t[1]), at(t[2])) else {
                continue;
            };
            let p = [a.pos, b.pos, c.pos];
            let top = p.iter().map(|q| q[1]).fold(f32::MIN, f32::max);
            if top < FLOOR || !p.iter().flatten().all(|v| v.is_finite()) {
                continue;
            }
            let share = glow(model, mesh.material, [a.uv, b.uv, c.uv], lit);
            let glowing = share >= LIT_SHARE;
            keys.clear();
            let n = sample(&p, CUBE * 0.5, |q| {
                if q[1] >= FLOOR {
                    keys.push(key(q));
                }
            });
            // Each sample point stands for an equal share of the area.
            let per = if glowing {
                area(&p) * share / n.max(1) as f32
            } else {
                0.0
            };
            for &k in &keys {
                *glows.entry(k).or_insert(false) |= glowing;
                if glowing {
                    *lit_area.entry(k).or_insert(0.0) += per;
                }
            }
        }
    }
    Cubes { glows, lit_area }
}

/// The share of a triangle that glows at night as the converter draws it: all
/// of it for a material with an emissive factor above 0 and no emissive
/// texture; with a texture, the share of 4 texels (at the centroid, and at
/// the corners pulled a third of the way to it) that `lit` says glow; none
/// with factor 0, which the converter gives no lit texture.
fn glow(model: &Model, material: usize, uv: [[f32; 2]; 3], lit: &dyn Fn(usize, [f32; 2]) -> bool) -> f32 {
    let Some(m) = model.materials.get(material) else {
        return 0.0;
    };
    if m.emissive_strength <= 0.0 {
        return 0.0;
    }
    if m.emissive.is_none() {
        return 1.0;
    }
    let c = [
        (uv[0][0] + uv[1][0] + uv[2][0]) / 3.0,
        (uv[0][1] + uv[1][1] + uv[2][1]) / 3.0,
    ];
    let pull = |q: [f32; 2]| [q[0] + (c[0] - q[0]) / 3.0, q[1] + (c[1] - q[1]) / 3.0];
    let texels = [c, pull(uv[0]), pull(uv[1]), pull(uv[2])];
    texels.into_iter().filter(|&q| lit(material, q)).count() as f32 / 4.0
}

/// Points over a triangle about `s` apart, given to `f`: a grid along the two
/// edges from the corner that gives the fewest points, and points along the
/// third edge. Returns how many.
fn sample(p: &[[f32; 3]; 3], s: f32, mut f: impl FnMut([f32; 3])) -> usize {
    let mut best = (usize::MAX, 0usize, 1usize, 1usize);
    for a in 0..3 {
        let (b, c) = ((a + 1) % 3, (a + 2) % 3);
        let n1 = (dist(p[a], p[b]) / s).ceil().max(1.0) as usize;
        let n2 = (dist(p[a], p[c]) / s).ceil().max(1.0) as usize;
        if n1.saturating_mul(n2) < best.0 {
            best = (n1 * n2, a, n1, n2);
        }
    }
    let (n, a, mut n1, mut n2) = best;
    // A huge triangle (a ground plane) is sampled more coarsely.
    if n > 2_000_000 {
        let k = (n as f64 / 2_000_000.0).sqrt();
        n1 = ((n1 as f64 / k).ceil() as usize).max(1);
        n2 = ((n2 as f64 / k).ceil() as usize).max(1);
    }
    let (b, c) = ((a + 1) % 3, (a + 2) % 3);
    let (pa, pb, pc) = (p[a], p[b], p[c]);
    let mut count = 0;
    for i in 0..=n1 {
        let u = i as f32 / n1 as f32;
        for j in 0..=n2 {
            let v = j as f32 / n2 as f32;
            if u + v > 1.0 + 1e-6 {
                break;
            }
            f([0, 1, 2].map(|k| pa[k] + u * (pb[k] - pa[k]) + v * (pc[k] - pa[k])));
            count += 1;
        }
    }
    let n3 = ((dist(pb, pc) / s).ceil().max(1.0) as usize).min(4000);
    for i in 0..=n3 {
        let t = i as f32 / n3 as f32;
        f([0, 1, 2].map(|k| pb[k] + t * (pc[k] - pb[k])));
        count += 1;
    }
    count
}

fn dist(a: [f32; 3], b: [f32; 3]) -> f32 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt()
}

fn area(p: &[[f32; 3]; 3]) -> f32 {
    let u = [p[1][0] - p[0][0], p[1][1] - p[0][1], p[1][2] - p[0][2]];
    let v = [p[2][0] - p[0][0], p[2][1] - p[0][1], p[2][2] - p[0][2]];
    let c = [
        u[1] * v[2] - u[2] * v[1],
        u[2] * v[0] - u[0] * v[2],
        u[0] * v[1] - u[1] * v[0],
    ];
    0.5 * (c[0] * c[0] + c[1] * c[1] + c[2] * c[2]).sqrt()
}

/// The occupied cells of one layer within [`GAP`] cubes of each other.
struct Piece {
    j: i32,
    cells: Vec<(i32, i32)>,
    /// First and last cell along x, then along z.
    bb: [i32; 4],
}

impl Piece {
    fn width(&self) -> f32 {
        (self.bb[1] - self.bb[0] + 1).max(self.bb[3] - self.bb[2] + 1) as f32 * CUBE
    }
}

/// Every layer's pieces, and the piece each occupied cube is in.
struct Pieces {
    all: Vec<Piece>,
    of: FxMap<Key, u32>,
}

impl Pieces {
    fn get(&self, c: u32) -> &Piece {
        &self.all[c as usize]
    }
}

fn pieces(cubes: &Cubes) -> Pieces {
    let mut by_layer: BTreeMap<i32, Vec<(i32, i32)>> = BTreeMap::new();
    for k in cubes.glows.keys() {
        by_layer.entry(k.1).or_default().push((k.0, k.2));
    }
    let mut all = Vec::new();
    let mut of: FxMap<Key, u32> = FxMap::default();
    for (j, mut cells) in by_layer {
        cells.sort_unstable();
        let set: FxSet<(i32, i32)> = cells.iter().copied().collect();
        for &c in &cells {
            if of.contains_key(&(c.0, j, c.1)) {
                continue;
            }
            let id = all.len() as u32;
            let mut piece = Piece {
                j,
                cells: Vec::new(),
                bb: [c.0, c.0, c.1, c.1],
            };
            let mut stack = vec![c];
            of.insert((c.0, j, c.1), id);
            while let Some(q) = stack.pop() {
                piece.cells.push(q);
                let b = piece.bb;
                piece.bb = [b[0].min(q.0), b[1].max(q.0), b[2].min(q.1), b[3].max(q.1)];
                for di in -GAP..=GAP {
                    for dk in -GAP..=GAP {
                        let r = (q.0 + di, q.1 + dk);
                        if set.contains(&r) && !of.contains_key(&(r.0, j, r.1)) {
                            of.insert((r.0, j, r.1), id);
                            stack.push(r);
                        }
                    }
                }
            }
            all.push(piece);
        }
    }
    Pieces { all, of }
}

/// The pieces of each pole body, lowest first: slender pieces (at most
/// [`POLE_WIDTH`]) chained to a slender piece of the next or next-but-one
/// layer whose cells they touch, one cell sideways allowed.
fn bodies(p: &Pieces) -> Vec<Vec<u32>> {
    let n = p.all.len();
    let slender: Vec<bool> = p.all.iter().map(|q| q.width() <= POLE_WIDTH).collect();
    let mut joined: Vec<u32> = (0..n as u32).collect();
    for (c, piece) in p.all.iter().enumerate() {
        if !slender[c] {
            continue;
        }
        for dj in 1..=2 {
            for &(i, k) in &piece.cells {
                for di in -1..=1 {
                    for dk in -1..=1 {
                        let Some(&d) = p.of.get(&(i + di, piece.j + dj, k + dk)) else {
                            continue;
                        };
                        if slender[d as usize] {
                            let (a, b) = (root(&mut joined, c as u32), root(&mut joined, d));
                            if a != b {
                                joined[a as usize] = b;
                            }
                        }
                    }
                }
            }
        }
    }
    let mut bodies: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
    for c in 0..n as u32 {
        if slender[c as usize] {
            let r = root(&mut joined, c);
            bodies.entry(r).or_default().push(c);
        }
    }
    bodies
        .into_values()
        .map(|mut body| {
            body.sort_by_key(|&c| p.get(c).j);
            body
        })
        .collect()
}

/// The piece a chain of joined pieces ends at.
fn root(joined: &mut [u32], mut x: u32) -> u32 {
    while joined[x as usize] != x {
        joined[x as usize] = joined[joined[x as usize] as usize];
        x = joined[x as usize];
    }
    x
}

/// Every free-standing pole of a model, in model space: a body of slender
/// sections (each at most [`POLE_WIDTH`] across) starting at most
/// [`POLE_START`] up, with what it carries above (a head at most
/// [`HEAD_WIDTH`] across), its top at least [`POLE_TOP`] up, and nothing else
/// of its own model within [`FREE_RADIUS`] on [`FREE_SHARE`] of the layers of
/// its top [`FREE_TOP`].
pub fn columns(cubes: &Cubes) -> Vec<Column> {
    let pieces = pieces(cubes);
    let mut out: Vec<(Column, [f32; 2])> = Vec::new();
    for body in bodies(&pieces) {
        let Some((column, top)) = column(cubes, &pieces, &body) else {
            continue;
        };
        let twin = out.iter().any(|(c, t)| {
            (c.top - column.top).abs() < TWIN_TOP
                && ((t[0] - top[0]).powi(2) + (t[1] - top[1]).powi(2)).sqrt() < TWIN_APART
        });
        if !twin {
            out.push((column, top));
        }
    }
    out.into_iter().map(|(c, _)| c).collect()
}

/// The column a body makes, with the centre (x, z) of its top metre; `None`
/// when it is no free-standing pole.
fn column(cubes: &Cubes, p: &Pieces, body: &[u32]) -> Option<(Column, [f32; 2])> {
    let j0 = p.get(body[0]).j;
    let j1 = p.get(*body.last()?).j;
    let bottom = j0 as f32 * CUBE;
    if (j1 + 1) as f32 * CUBE - bottom < MIN_SLENDER || bottom > POLE_START {
        return None;
    }
    // Climb the head: layer by layer, what touches what was climbed before.
    let in_body: FxSet<u32> = body.iter().copied().collect();
    let mut climbed: Vec<u32> = body.iter().copied().filter(|&c| p.get(c).j == j1).collect();
    let mut head: Vec<u32> = Vec::new();
    let (mut j, mut head_width) = (j1, 0.0f32);
    for _ in 0..MAX_CLIMB {
        let mut next: Vec<u32> = Vec::new();
        let mut step = 0;
        for dj in 1..=2 {
            for &c in &climbed {
                for &(i, k) in &p.get(c).cells {
                    for di in -1..=1 {
                        for dk in -1..=1 {
                            if let Some(&d) = p.of.get(&(i + di, j + dj, k + dk)) {
                                if !next.contains(&d) && !in_body.contains(&d) {
                                    next.push(d);
                                }
                            }
                        }
                    }
                }
            }
            if !next.is_empty() {
                step = dj;
                break;
            }
        }
        if next.is_empty() {
            break;
        }
        let wide = next.iter().map(|&d| p.get(d).width()).fold(0.0, f32::max);
        if wide > HEAD_WIDTH {
            return None;
        }
        head_width = head_width.max(wide);
        j += step;
        head.extend(next.iter().copied());
        climbed = next;
    }
    let jt = j;
    let top = (jt + 1) as f32 * CUBE;
    if top < POLE_TOP {
        return None;
    }
    let mut per_layer: BTreeMap<i32, Vec<u32>> = BTreeMap::new();
    for &c in body.iter().chain(&head) {
        per_layer.entry(p.get(c).j).or_default().push(c);
    }
    // Free-standing in its own model, over the layers of its top part.
    let from = jt - ((jt - j0) as f32 * FREE_TOP).floor() as i32;
    let r = (FREE_RADIUS / CUBE).ceil() as i32;
    let mut sections = Vec::new();
    for (&lj, own) in per_layer.range(from..=jt) {
        let mut bb = [i32::MAX, i32::MIN, i32::MAX, i32::MIN];
        for &c in own {
            let b = p.get(c).bb;
            bb = [bb[0].min(b[0]), bb[1].max(b[1]), bb[2].min(b[2]), bb[3].max(b[3])];
        }
        let crowded = (bb[0] - r..=bb[1] + r)
            .any(|i| (bb[2] - r..=bb[3] + r).any(|k| p.of.get(&(i, lj, k)).is_some_and(|d| !own.contains(d))));
        sections.push(Section {
            y: (lj as f32 + 0.5) * CUBE,
            x: [bb[0] as f32 * CUBE, (bb[1] + 1) as f32 * CUBE],
            z: [bb[2] as f32 * CUBE, (bb[3] + 1) as f32 * CUBE],
            clear: !crowded,
        });
    }
    if sections.is_empty() || (sections.iter().filter(|s| s.clear).count() as f32 / sections.len() as f32) < FREE_SHARE
    {
        return None;
    }
    // The centre of its top metre, the head point and the glowing cubes of
    // the top zone.
    let sec_width = body.iter().map(|&c| p.get(c).width()).fold(0.0, f32::max);
    let head_set: FxSet<u32> = head.iter().copied().collect();
    let top_from = jt - (1.0 / CUBE) as i32 + 1;
    let zone = ZONE_MIN.max(ZONE_SHARE * top);
    let zone_j = ((top - zone) / CUBE).floor() as i32;
    let (mut t, mut tn) = ([0.0f64; 2], 0usize);
    let (mut h, mut hn) = ([0.0f64; 3], 0usize);
    let mut lit: Vec<Key> = Vec::new();
    for (&lj, own) in &per_layer {
        for &c in own {
            let piece = p.get(c);
            let wide = head_set.contains(&c) && head_width > sec_width && piece.width() >= HEAD_WIDEST * head_width;
            for &(i, k) in &piece.cells {
                let centre = [i, lj, k].map(|v| (v as f64 + 0.5) * CUBE as f64);
                if lj >= top_from {
                    t[0] += centre[0];
                    t[1] += centre[2];
                    tn += 1;
                }
                if wide {
                    for (s, v) in h.iter_mut().zip(centre) {
                        *s += v;
                    }
                    hn += 1;
                }
                if lj >= zone_j && cubes.glows((i, lj, k)) {
                    lit.push((i, lj, k));
                }
            }
        }
    }
    let top_centre = [(t[0] / tn.max(1) as f64) as f32, (t[1] / tn.max(1) as f64) as f32];
    let head_point = if hn > 0 {
        h.map(|v| (v / hn as f64) as f32)
    } else {
        [top_centre[0], top, top_centre[1]]
    };
    let (mut lit_area, mut sum) = (0.0f32, [0.0f32; 3]);
    for (centre, a) in clusters(&lit, &cubes.lit_area) {
        if a >= LAMP_AREA {
            lit_area += a;
            for (s, v) in sum.iter_mut().zip(centre) {
                *s += v * a;
            }
        }
    }
    let lamp_point = (lit_area > 0.0).then(|| sum.map(|v| v / lit_area));
    let column = Column {
        top,
        head_point,
        lamp_point,
        lit_area,
        sections,
    };
    Some((column, top_centre))
}

/// The 26-connected groups of `cubes`: the centre of each and the glowing
/// area it holds.
fn clusters(cubes: &[Key], area: &FxMap<Key, f32>) -> Vec<([f32; 3], f32)> {
    let set: FxSet<Key> = cubes.iter().copied().collect();
    let mut seen: FxSet<Key> = FxSet::default();
    let mut out = Vec::new();
    for &s in cubes {
        if !seen.insert(s) {
            continue;
        }
        let mut stack = vec![s];
        let mut members = Vec::new();
        while let Some(q) = stack.pop() {
            members.push(q);
            for a in -1..=1 {
                for b in -1..=1 {
                    for c in -1..=1 {
                        let r = (q.0 + a, q.1 + b, q.2 + c);
                        if set.contains(&r) && seen.insert(r) {
                            stack.push(r);
                        }
                    }
                }
            }
        }
        let n = members.len() as f32;
        let mut centre = [0.0f32; 3];
        let mut held = 0.0;
        for m in &members {
            held += area.get(m).copied().unwrap_or(0.0);
            for (s, v) in centre.iter_mut().zip([m.0, m.1, m.2]) {
                *s += (v as f32 + 0.5) * CUBE / n;
            }
        }
        out.push((centre, held));
    }
    out
}

/// Whether `column` stands free of other placed models too: on at least
/// [`FREE_SHARE`] of its top layers, no cube of another model within
/// [`FREE_RADIUS`] of its section (the [`OWN_SKIP`] around the section left
/// out). `others(p)` says whether another placed model occupies the cube at
/// point `p`, given in the column's model space.
pub fn stands_free(column: &Column, others: &dyn Fn([f32; 3]) -> bool) -> bool {
    if column.sections.is_empty() {
        return false;
    }
    let clear = column
        .sections
        .iter()
        .filter(|s| s.clear && !crowded(s, others))
        .count();
    clear as f32 / column.sections.len() as f32 >= FREE_SHARE
}

/// Whether another model occupies a cube within [`FREE_RADIUS`] of a section.
fn crowded(s: &Section, others: &dyn Fn([f32; 3]) -> bool) -> bool {
    let mut x = s.x[0] - FREE_RADIUS;
    while x <= s.x[1] + FREE_RADIUS {
        let mut z = s.z[0] - FREE_RADIUS;
        while z <= s.z[1] + FREE_RADIUS {
            let own = (s.x[0] - OWN_SKIP..=s.x[1] + OWN_SKIP).contains(&x)
                && (s.z[0] - OWN_SKIP..=s.z[1] + OWN_SKIP).contains(&z);
            if !own && others([x, s.y, z]) {
                return true;
            }
            z += CUBE;
        }
        x += CUBE;
    }
    false
}

/// A helper light stays where it is when a placed surface of another model is
/// within this, in metres: a helper on a wall or under a roof is a lamp of
/// that building. At 1 m Wellington moved 114 lights, 12 of them under roofs
/// or inside the terminal; at 4 m none is, and the closest of Mombasa's and
/// Yerevan's is 4.41 m away.
const OPEN_AIR: f32 = 4.0;
/// A helper light at most this high, in metres, stays where it is (Warsaw has
/// 63 there).
const ABOVE_GROUND: f64 = 1.0;
/// A lamp head is in reach at most this many lamp heights away, horizontally:
/// Mombasa's helpers are 0.8 to 6.0 heights from their masts, the far row
/// that the user asked for 5.8 to 6.0.
const REACH_HEIGHTS: f64 = 6.0;
/// And at most this far, in metres, so a small lamp does not pull lights from
/// far away (Wellington).
const REACH_MAX: f64 = 150.0;
/// The lamp point is within this of the helper light's height, in metres:
/// Mombasa's lights are 0.2 to 1.2 m from it and Yerevan's 18 low ones 0.1 to
/// 3.5 m, while its 62 high ones are 30 to 118 m above the nearest lamp head.
const HANG: f64 = 4.0;
/// A lamp is lit already when a helper light that stays hangs within this of
/// its lamp point in plan, in metres, and within [`HANG`] of its height:
/// Wellington's fire mast and terminal post carry their author's own helper
/// 0.37 and 0.63 m from it, and a hangar post 0.12 m from it in plan and
/// 3.08 m above it.
const LIT_BESIDE: f64 = 1.0;

/// A helper light of a placement, in the scenery's frame.
#[derive(Debug, Clone, PartialEq)]
pub struct Helper {
    pub placement: usize,
    /// Where it hangs: east, north, up, in metres.
    pub pos: [f64; 3],
    /// Where its axis meets the ground, east and north (see [`ground_point`]).
    pub ground: [f64; 2],
    /// The light as its model holds it.
    pub light: LightPoint,
    /// Distance to the nearest placed surface of another model, in metres;
    /// any value over [`OPEN_AIR`] when there is none that near.
    pub clear: f32,
}

/// A lamp head of a placement, in the scenery's frame.
#[derive(Debug, Clone, PartialEq)]
pub struct Lamp {
    pub placement: usize,
    /// Which column of that placement's model.
    pub head: usize,
    /// The lamp point: east, north, up, in metres.
    pub pos: [f64; 3],
}

/// The light to write at a lamp head, in place of the helper lights it takes.
#[derive(Debug, Clone, PartialEq)]
pub struct PoleLight {
    /// Index into the lamps given.
    pub lamp: usize,
    /// Indices into the helpers given, in order.
    pub helpers: Vec<usize>,
    /// The colour, cone and intensity of the strongest of `helpers`, pointing
    /// straight down (model axes), lighting the ground and asking for its
    /// glare: the lamp now glows where the bulb is. Its position is the
    /// caller's to set: the lamp point in the pole model's space.
    pub light: LightPoint,
}

/// Whether a model is a helper light: it holds exactly one light, that light
/// lights the ground by the brightness rule, and it has no lamp body
/// (`lamp_body` false: nothing of it is drawn above its ground, see
/// [`flood::has_lamp_body`]). A model with moving parts never is: its light
/// belongs to its own moving node.
pub fn is_helper_model(model: &Model, lamp_body: bool) -> bool {
    !lamp_body && model.parts.is_empty() && model.lights.len() == 1 && flood::lights_ground(&model.lights[0])
}

/// Where a light at `pos` (east, north, up) with the axis `dir` (east, north,
/// up) meets the ground: along its axis when that points at least
/// [`flood::GROUND_AIM`] below level, otherwise (and for a light shining
/// every way) straight under it.
pub fn ground_point(pos: [f64; 3], dir: [f64; 3], cone_deg: f32) -> [f64; 2] {
    let under = [pos[0], pos[1]];
    let len = (dir[0] * dir[0] + dir[1] * dir[1] + dir[2] * dir[2]).sqrt();
    if cone_deg >= 360.0 || len.is_nan() || len <= 1e-9 || pos[2] <= 0.0 {
        return under;
    }
    let d = dir.map(|c| c / len);
    if d[2] > -(flood::GROUND_AIM as f64).to_radians().sin() {
        return under;
    }
    let t = pos[2] / -d[2];
    [pos[0] + d[0] * t, pos[1] + d[1] * t]
}

/// The lights to write at lamp heads for the helper lights that move.
///
/// A helper light moves when it hangs in open air ([`OPEN_AIR`]) more than
/// [`ABOVE_GROUND`] up, to the nearest lamp head at most [`REACH_HEIGHTS`]
/// lamp heights and [`REACH_MAX`] away whose lamp point is within [`HANG`]
/// of its height (on a tie, the lamp of the lower placement), when its own
/// cone, pointed straight down from that lamp, holds the spot it lights (see
/// [`lights_from`]), and when that lamp is not lit already by a helper light
/// that stays within [`LIT_BESIDE`] of it in plan and [`HANG`] of its
/// height. A lamp head gets one light, from its strongest helper (the first
/// placed on a tie), pointing straight down. Helpers that do not move are in
/// no light.
pub fn pole_lights(helpers: &[Helper], lamps: &[Lamp]) -> Vec<PoleLight> {
    let to: Vec<Option<usize>> = helpers.iter().map(|h| lamp_of(h, lamps)).collect();
    // A lamp with the author's own light beside it would be lit twice, and the
    // pool of the helper moved there would go dark.
    let lit: BTreeSet<usize> = (0..lamps.len())
        .filter(|&k| {
            let p = lamps[k].pos;
            helpers.iter().zip(&to).any(|(h, to)| {
                let plan = (h.pos[0] - p[0]).hypot(h.pos[1] - p[1]);
                to.is_none() && plan <= LIT_BESIDE && (h.pos[2] - p[2]).abs() <= HANG
            })
        })
        .collect();
    let mut by_lamp: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for (i, k) in to.into_iter().enumerate() {
        if let Some(k) = k.filter(|k| !lit.contains(k)) {
            by_lamp.entry(k).or_default().push(i);
        }
    }
    by_lamp
        .into_iter()
        .map(|(k, taken)| {
            // The strongest, the first placed on a tie.
            let strongest = taken
                .iter()
                .copied()
                .min_by(|&a, &b| {
                    let (a, b) = (&helpers[a], &helpers[b]);
                    b.light
                        .intensity
                        .total_cmp(&a.light.intensity)
                        .then(a.placement.cmp(&b.placement))
                })
                .expect("a lamp in the map took a helper");
            PoleLight {
                lamp: k,
                light: moved(&helpers[strongest].light),
                helpers: taken,
            }
        })
        .collect()
}

/// The lamp a helper light moves to, if any: the nearest in reach, and only
/// if the helper's light, shining from it, lights the helper's spot.
fn lamp_of(h: &Helper, lamps: &[Lamp]) -> Option<usize> {
    let open = h.clear > OPEN_AIR && h.pos[2] > ABOVE_GROUND;
    if !open {
        return None;
    }
    let nearest = lamps
        .iter()
        .enumerate()
        .filter_map(|(k, l)| {
            let d = ((l.pos[0] - h.pos[0]).powi(2) + (l.pos[1] - h.pos[1]).powi(2)).sqrt();
            let height = l.pos[2];
            let fits = d <= REACH_HEIGHTS * height && d <= REACH_MAX && (height - h.pos[2]).abs() <= HANG;
            fits.then_some((d, l.placement, l.head, k))
        })
        .min_by(|a, b| a.0.total_cmp(&b.0).then((a.1, a.2, a.3).cmp(&(b.1, b.2, b.3))))
        .map(|(.., k)| k)?;
    // A lamp that does not light the spot does not count, and the helper does
    // not go on to a farther one.
    lights_from(&lamps[nearest], h).then_some(nearest)
}

/// Whether a helper's light, pointed straight down from a lamp, holds the
/// helper's spot (its ground point). A helper whose light never reached the
/// pole's foot is not modelling that pole's lamp: without this test,
/// Wellington's facade floods of hangars (cones of 110 to 119 degrees) were
/// pulled 21 to 41 m onto yard posts. A 180 degree cone, as every helper at
/// Mombasa and Yerevan has, holds every spot below the lamp.
fn lights_from(lamp: &Lamp, h: &Helper) -> bool {
    let out = ((h.ground[0] - lamp.pos[0]).powi(2) + (h.ground[1] - lamp.pos[1]).powi(2)).sqrt();
    h.light.cone_deg >= 360.0 || out.atan2(lamp.pos[2]) <= (h.light.cone_deg as f64 / 2.0).to_radians()
}

/// A helper's light as it is written at the lamp.
fn moved(l: &LightPoint) -> LightPoint {
    LightPoint {
        pos: [0.0; 3],
        dir: [0.0, -1.0, 0.0],
        spill: true,
        flashing: false,
        blink: None,
        turn: None,
        flare: Some(true),
        ..l.clone()
    }
}

/// Models are looked at this far from a helper light, in metres: a lamp in
/// reach ([`REACH_MAX`]) and what stands in the free-standing ring around it,
/// which reaches 8 m of model space from the pole (20 m at a scale of 2.5).
const NEAR_HELPER: f64 = REACH_MAX + 20.0;
/// Surfaces are looked for this far from a helper light, in metres; a helper
/// with none that near is given this as its `clear`.
const SURFACE_LOOK: f32 = 5.0;
/// Cell of the neighbour grid, in metres.
const NEIGHBOUR_CELL: f64 = 50.0;
/// A circle wider than this, in metres, is tried for every point instead of
/// being filed into the grid: a model with a stray vertex 100 km out would
/// fill 16 million cells.
const BIG_CIRCLE: f64 = 2_000.0;
/// Cell of a model's face grid, in model metres.
const FACE_CELL: f32 = 2.0;
/// A face spanning more cells than this (a ground plane) is tried for every
/// point instead of being filed.
const BIG_FACE: i64 = 4096;
/// A search spanning more cells than this tries every face.
const MAX_SEARCH: i64 = 200_000;

/// Where a placed model stands, as its object is drawn: in the scenery's
/// frame (east, north and up, in metres from one origin), turned by its
/// heading, scaled and lifted by its height offset. Model space is glTF's:
/// +X west and +Z north at heading 0, +Y up.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Frame {
    pub east: f64,
    pub north: f64,
    pub up: f64,
    pub scale: f64,
    cos: f64,
    sin: f64,
}

impl Frame {
    /// A model placed at `east`, `north`, lifted `up`, at `scale`, turned
    /// `heading_deg` clockwise from north.
    pub fn new(east: f64, north: f64, up: f64, scale: f64, heading_deg: f64) -> Frame {
        let h = heading_deg.to_radians();
        let scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
        Frame {
            east,
            north,
            up,
            scale,
            cos: h.cos(),
            sin: h.sin(),
        }
    }

    /// A model-space point in the scenery's frame.
    pub fn to_world(&self, p: [f32; 3]) -> [f64; 3] {
        let [e, n] = self.turn(-p[0] as f64 * self.scale, p[2] as f64 * self.scale);
        [self.east + e, self.north + n, self.up + p[1] as f64 * self.scale]
    }

    /// A point of the scenery's frame in model space.
    pub fn to_model(&self, w: [f64; 3]) -> [f32; 3] {
        let [e, n] = self.unturn(w[0] - self.east, w[1] - self.north);
        [
            (-e / self.scale) as f32,
            ((w[2] - self.up) / self.scale) as f32,
            (n / self.scale) as f32,
        ]
    }

    /// A model-space direction in the scenery's frame.
    pub fn dir_to_world(&self, d: [f32; 3]) -> [f64; 3] {
        let [e, n] = self.turn(-d[0] as f64, d[2] as f64);
        [e, n, d[1] as f64]
    }

    /// East and north at heading 0, turned to the heading.
    fn turn(&self, e: f64, n: f64) -> [f64; 2] {
        [e * self.cos + n * self.sin, -e * self.sin + n * self.cos]
    }

    fn unturn(&self, e: f64, n: f64) -> [f64; 2] {
        [e * self.cos - n * self.sin, e * self.sin + n * self.cos]
    }
}

/// Placements by the circle (centre east and north, radius) their model
/// covers, for finding those near a point.
pub struct Neighbours {
    circles: Vec<([f64; 2], f64)>,
    cells: FxMap<(i64, i64), Vec<usize>>,
    /// Circles wider than [`BIG_CIRCLE`], tried for every point.
    big: Vec<usize>,
}

impl Neighbours {
    pub fn new(circles: Vec<([f64; 2], f64)>) -> Neighbours {
        let mut cells: FxMap<(i64, i64), Vec<usize>> = FxMap::default();
        let mut big = Vec::new();
        for (i, &(c, r)) in circles.iter().enumerate() {
            if !(c[0].is_finite() && c[1].is_finite() && r.is_finite()) {
                continue;
            }
            if r > BIG_CIRCLE {
                big.push(i);
                continue;
            }
            for cell in cells_of(c, r) {
                cells.entry(cell).or_default().push(i);
            }
        }
        Neighbours { circles, cells, big }
    }

    /// The placements whose circle comes within `r` of `p`, in order.
    pub fn within(&self, p: [f64; 2], r: f64) -> Vec<usize> {
        let mut out: Vec<usize> = cells_of(p, r)
            .filter_map(|cell| self.cells.get(&cell))
            .flatten()
            .chain(&self.big)
            .copied()
            .filter(|&i| {
                let (c, cr) = self.circles[i];
                ((c[0] - p[0]).powi(2) + (c[1] - p[1]).powi(2)).sqrt() <= cr + r
            })
            .collect();
        out.sort_unstable();
        out.dedup();
        out
    }
}

/// The neighbour grid's cells a circle's square touches.
fn cells_of(c: [f64; 2], r: f64) -> impl Iterator<Item = (i64, i64)> {
    let at = |v: f64| (v / NEIGHBOUR_CELL).floor() as i64;
    let (x0, x1, y0, y1) = (at(c[0] - r), at(c[0] + r), at(c[1] - r), at(c[1] + r));
    (x0..=x1).flat_map(move |x| (y0..=y1).map(move |y| (x, y)))
}

/// The triangles of a model in a grid of cells, for the exact distance from a
/// point to the nearest of them.
pub struct Faces {
    tris: Vec<[[f32; 3]; 3]>,
    cells: FxMap<(i32, i32, i32), Vec<u32>>,
    /// Faces spanning too many cells, tried for every point.
    big: Vec<u32>,
}

impl Faces {
    /// Every triangle of `model`, in model space.
    pub fn new(model: &Model) -> Faces {
        let mut tris = Vec::new();
        for mesh in &model.meshes {
            let at = |i: u32| mesh.vertices.get(i as usize).map(|v| v.pos);
            for t in mesh.indices.chunks_exact(3) {
                if let (Some(a), Some(b), Some(c)) = (at(t[0]), at(t[1]), at(t[2])) {
                    tris.push([a, b, c]);
                }
            }
        }
        let cell = |v: f32| (v / FACE_CELL).floor() as i32;
        let mut cells: FxMap<(i32, i32, i32), Vec<u32>> = FxMap::default();
        let mut big = Vec::new();
        for (i, t) in tris.iter().enumerate() {
            if !t.iter().flatten().all(|v| v.is_finite()) {
                continue;
            }
            let lo = [0, 1, 2].map(|k| cell(t[0][k].min(t[1][k]).min(t[2][k])));
            let hi = [0, 1, 2].map(|k| cell(t[0][k].max(t[1][k]).max(t[2][k])));
            let n: i64 = (0..3).map(|k| (hi[k] - lo[k] + 1) as i64).product();
            if n > BIG_FACE {
                big.push(i as u32);
                continue;
            }
            for x in lo[0]..=hi[0] {
                for y in lo[1]..=hi[1] {
                    for z in lo[2]..=hi[2] {
                        cells.entry((x, y, z)).or_default().push(i as u32);
                    }
                }
            }
        }
        Faces { tris, cells, big }
    }

    /// The distance from `p` to the nearest triangle when it is at most `r`,
    /// in model metres.
    pub fn nearest(&self, p: [f32; 3], r: f32) -> Option<f32> {
        if !p.iter().all(|v| v.is_finite()) {
            return None;
        }
        let pd = p.map(f64::from);
        let mut best = f64::INFINITY;
        let mut test = |i: u32| best = best.min(to_triangle(pd, &self.tris[i as usize]));
        let cell = |v: f32| (v / FACE_CELL).floor() as i32;
        let (lo, hi) = (p.map(|v| cell(v - r)), p.map(|v| cell(v + r)));
        let n: i64 = (0..3).map(|k| (hi[k] - lo[k] + 1) as i64).product();
        if n > MAX_SEARCH {
            (0..self.tris.len() as u32).for_each(&mut test);
        } else {
            for x in lo[0]..=hi[0] {
                for y in lo[1]..=hi[1] {
                    for z in lo[2]..=hi[2] {
                        if let Some(list) = self.cells.get(&(x, y, z)) {
                            list.iter().copied().for_each(&mut test);
                        }
                    }
                }
            }
            self.big.iter().copied().for_each(&mut test);
        }
        (best <= r as f64).then_some(best as f32)
    }
}

/// The distance from `p` to a triangle: to its closest point (Ericson,
/// Real-Time Collision Detection 5.1.5).
fn to_triangle(p: [f64; 3], t: &[[f32; 3]; 3]) -> f64 {
    let sub = |a: [f64; 3], b: [f64; 3]| [a[0] - b[0], a[1] - b[1], a[2] - b[2]];
    let dot = |a: [f64; 3], b: [f64; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
    let along = |a: [f64; 3], d: [f64; 3], s: f64| [a[0] + d[0] * s, a[1] + d[1] * s, a[2] + d[2] * s];
    let [a, b, c] = t.map(|q| q.map(f64::from));
    let (ab, ac, ap) = (sub(b, a), sub(c, a), sub(p, a));
    let (d1, d2) = (dot(ab, ap), dot(ac, ap));
    let q = if d1 <= 0.0 && d2 <= 0.0 {
        a
    } else {
        let bp = sub(p, b);
        let (d3, d4) = (dot(ab, bp), dot(ac, bp));
        if d3 >= 0.0 && d4 <= d3 {
            b
        } else {
            let vc = d1 * d4 - d3 * d2;
            if vc <= 0.0 && d1 >= 0.0 && d3 <= 0.0 {
                along(a, ab, d1 / (d1 - d3))
            } else {
                let cp = sub(p, c);
                let (d5, d6) = (dot(ab, cp), dot(ac, cp));
                if d6 >= 0.0 && d5 <= d6 {
                    c
                } else {
                    let vb = d5 * d2 - d1 * d6;
                    if vb <= 0.0 && d2 >= 0.0 && d6 <= 0.0 {
                        along(a, ac, d2 / (d2 - d6))
                    } else {
                        let va = d3 * d6 - d5 * d4;
                        if va <= 0.0 && (d4 - d3) >= 0.0 && (d5 - d6) >= 0.0 {
                            along(b, sub(c, b), (d4 - d3) / ((d4 - d3) + (d5 - d6)))
                        } else {
                            let den = va + vb + vc;
                            if den.abs() < 1e-300 {
                                a
                            } else {
                                along(along(a, ab, vb / den), ac, vc / den)
                            }
                        }
                    }
                }
            }
        }
    };
    let d = sub(p, q);
    dot(d, d).sqrt()
}

/// How far a model reaches sideways from its origin, in model metres: its
/// farthest vertex or light.
pub fn reach(model: &Model) -> f32 {
    let side = |p: [f32; 3]| (p[0] * p[0] + p[2] * p[2]).sqrt();
    let vertices = model.meshes.iter().flat_map(|m| &m.vertices).map(|v| side(v.pos));
    let lights = model.lights.iter().map(|l| side(l.pos));
    vertices.chain(lights).filter(|d| d.is_finite()).fold(0.0, f32::max)
}

/// A placement the converter draws.
#[derive(Debug, Clone)]
pub struct Placed {
    pub frame: Frame,
    /// Index into the variants given with it.
    pub variant: usize,
}

/// What the scene knows of a converted variant without its model: how far it
/// reaches sideways, in metres at its scale (see [`reach`]), and its light
/// when it is a helper light (see [`is_helper_model`]).
#[derive(Debug, Clone)]
pub struct Variant {
    pub reach: f64,
    pub helper: Option<LightPoint>,
}

/// What the scene needs of a model near a helper light.
pub struct Shape {
    pub cubes: Cubes,
    pub columns: Vec<Column>,
    pub faces: Faces,
}

/// The cubes, free-standing columns and faces of a model (see [`cubes`]).
pub fn shape(model: &Model, lit: &dyn Fn(usize, [f32; 2]) -> bool) -> Shape {
    let cubes = cubes(model, lit);
    let columns = columns(&cubes);
    Shape {
        cubes,
        columns,
        faces: Faces::new(model),
    }
}

/// The variants whose models the scene needs: those placed within
/// [`NEAR_HELPER`] of a helper light. None when there is no helper light.
pub fn needed(placed: &[Placed], variants: &[Variant]) -> BTreeSet<usize> {
    let mut out = BTreeSet::new();
    let helpers: Vec<[f64; 3]> = placed
        .iter()
        .filter_map(|p| Some(p.frame.to_world(variants[p.variant].helper.as_ref()?.pos)))
        .collect();
    if helpers.is_empty() {
        return out;
    }
    let near = neighbours(placed, variants);
    for h in helpers {
        for i in near.within([h[0], h[1]], NEAR_HELPER) {
            let v = placed[i].variant;
            if variants[v].helper.is_none() {
                out.insert(v);
            }
        }
    }
    out
}

fn neighbours(placed: &[Placed], variants: &[Variant]) -> Neighbours {
    Neighbours::new(
        placed
            .iter()
            .map(|p| ([p.frame.east, p.frame.north], variants[p.variant].reach))
            .collect(),
    )
}

/// What the scene pass found: the helper lights, the lamp heads in reach of
/// one, and the lights to write.
#[derive(Debug)]
pub struct Scene {
    /// Every helper light; `placement` indexes the placements given.
    pub helpers: Vec<Helper>,
    /// The free-standing lamp heads within [`REACH_MAX`] of a helper light;
    /// `placement` indexes the placements given.
    pub lamps: Vec<Lamp>,
    /// Each lamp's point in its model's space.
    pub lamp_points: Vec<[f32; 3]>,
    /// See [`pole_lights`].
    pub lights: Vec<PoleLight>,
}

/// The pole lights of a scene of placed models. `shapes` holds, per variant,
/// the shape of its model when [`needed`] asked for it. Other geometry is
/// what the placements given draw: a model the converter does not place
/// stands in no light's way.
pub fn scene(placed: &[Placed], variants: &[Variant], shapes: &[Option<Shape>]) -> Scene {
    let near = neighbours(placed, variants);
    let shape_of = |i: usize| shapes.get(placed[i].variant).and_then(Option::as_ref);
    // Helper lights, with the nearest surface of any other placement.
    let mut helpers = Vec::new();
    for (i, p) in placed.iter().enumerate() {
        let Some(l) = &variants[p.variant].helper else { continue };
        let pos = p.frame.to_world(l.pos);
        let mut clear = SURFACE_LOOK;
        for j in near.within([pos[0], pos[1]], SURFACE_LOOK as f64) {
            let (Some(s), true) = (shape_of(j), j != i) else {
                continue;
            };
            let f = &placed[j].frame;
            if let Some(d) = s.faces.nearest(f.to_model(pos), (SURFACE_LOOK as f64 / f.scale) as f32) {
                clear = clear.min((d as f64 * f.scale) as f32);
            }
        }
        helpers.push(Helper {
            placement: i,
            pos,
            ground: ground_point(pos, p.frame.dir_to_world(l.dir), l.cone_deg),
            light: l.clone(),
            clear,
        });
    }
    // Lamp heads in reach of a helper light that stand free of every other
    // placement.
    let by_helper = Neighbours::new(helpers.iter().map(|h| ([h.pos[0], h.pos[1]], 0.0)).collect());
    let (mut lamps, mut lamp_points) = (Vec::new(), Vec::new());
    for (i, p) in placed.iter().enumerate() {
        let Some(s) = shape_of(i) else { continue };
        for (k, c) in s.columns.iter().enumerate() {
            let Some(point) = c.lamp_point else { continue };
            let pos = p.frame.to_world(point);
            if by_helper.within([pos[0], pos[1]], REACH_MAX).is_empty() {
                continue;
            }
            // Everything the free-standing test looks at lies within this of
            // the head point, in model metres.
            let hp = c.head_point;
            let span = c
                .sections
                .iter()
                .flat_map(|s| [s.x[0] - hp[0], s.x[1] - hp[0], s.z[0] - hp[2], s.z[1] - hp[2]])
                .fold(0.0f32, |a, v| a.max(v.abs()));
            let look = ((span * std::f32::consts::SQRT_2 + FREE_RADIUS + CUBE) as f64) * p.frame.scale;
            let centre = p.frame.to_world([hp[0], c.top, hp[2]]);
            let others: Vec<usize> = near
                .within([centre[0], centre[1]], look)
                .into_iter()
                .filter(|&j| j != i && shape_of(j).is_some())
                .collect();
            let free = stands_free(c, &|q| {
                let w = p.frame.to_world(q);
                others
                    .iter()
                    .any(|&j| shape_of(j).is_some_and(|s| s.cubes.contains(placed[j].frame.to_model(w))))
            });
            if free {
                lamps.push(Lamp {
                    placement: i,
                    head: k,
                    pos,
                });
                lamp_points.push(point);
            }
        }
    }
    let lights = pole_lights(&helpers, &lamps);
    Scene {
        helpers,
        lamps,
        lamp_points,
        lights,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model3d::glb::{Material, Mesh, Vertex};

    /// A box by its min and max corner, and whether it glows.
    type Part = ([f32; 3], [f32; 3], bool);

    /// A model of boxes. A glowing box has an emissive factor above 0 and no
    /// emissive texture; a box flat in one axis is a single face.
    fn boxes(parts: &[Part]) -> Model {
        let glowing = Material {
            emissive_factor: [1.0; 3],
            emissive_strength: 1.0,
            ..Default::default()
        };
        let mut m = Model {
            materials: vec![Material::default(), glowing],
            ..Default::default()
        };
        for &(lo, hi, glows) in parts {
            // Corner i takes the max corner along x, y, z where bits 0, 1, 2
            // of i are set.
            let corner = |i: usize| [0, 1, 2].map(|k| if i >> k & 1 == 0 { lo[k] } else { hi[k] });
            m.meshes.push(Mesh {
                material: usize::from(glows),
                vertices: (0..8)
                    .map(|i| Vertex {
                        pos: corner(i),
                        ..Default::default()
                    })
                    .collect(),
                indices: vec![
                    0, 1, 3, 0, 3, 2, 4, 6, 7, 4, 7, 5, 0, 4, 5, 0, 5, 1, 2, 3, 7, 2, 7, 6, 0, 2, 6, 0, 6, 4, 1, 5, 7,
                    1, 7, 3,
                ],
                ..Default::default()
            });
        }
        m
    }

    fn no_texture(_: usize, _: [f32; 2]) -> bool {
        false
    }

    fn found(parts: &[Part]) -> Vec<Column> {
        columns(&cubes(&boxes(parts), &no_texture))
    }

    const SHAFT: Part = ([-0.15, 0.0, -0.15], [0.15, 20.0, 0.15], false);
    const FRAME: Part = ([-2.0, 20.0, -0.15], [2.0, 21.0, 0.15], false);
    const ROD: Part = ([-0.05, 21.0, -0.05], [0.05, 25.0, 0.05], false);

    /// A 20 m shaft with a 4 m frame, four 0.4 m housings on its +z side at
    /// 20.5 m and a rod to 25 m.
    fn pole(glow: bool) -> Vec<Part> {
        let mut parts = vec![SHAFT, FRAME, ROD];
        parts.extend([-1.5, -0.5, 0.5, 1.5].map(|x| ([x - 0.2, 20.3, 0.2], [x + 0.2, 20.7, 0.2], glow)));
        parts
    }

    /// A wall 10 m long and 22 m high, `z` metres out on the housings' side.
    fn wall(z: f32) -> Part {
        ([-5.0, 0.0, z], [5.0, 22.0, z + 0.3], false)
    }

    #[test]
    fn a_pole_with_glowing_housings_is_a_lamp_head() {
        let cols = found(&pole(true));
        assert_eq!(cols.len(), 1, "{cols:?}");
        let c = &cols[0];
        assert!((c.top - 25.0).abs() <= CUBE, "top {}", c.top);
        let p = c.lamp_point.expect("a lamp point");
        // The housings' centre, not the rod's top.
        assert!((p[1] - 20.5).abs() <= 0.3, "{p:?}");
        assert!(p[0].abs() < 0.3 && p[2] > 0.0, "{p:?}");
        assert!(c.lit_area >= LAMP_AREA, "{}", c.lit_area);
    }

    #[test]
    fn a_pole_without_glow_has_no_lamp_point() {
        let cols = found(&pole(false));
        assert_eq!(cols.len(), 1, "{cols:?}");
        assert_eq!(cols[0].lamp_point, None);
    }

    #[test]
    fn a_column_under_a_roof_is_no_pole() {
        let roof = [
            ([-0.15, 0.0, -0.15], [0.15, 10.0, 0.15], false),
            ([-10.0, 10.0, -10.0], [10.0, 10.3, 10.0], false),
        ];
        assert!(found(&roof).is_empty());
    }

    #[test]
    fn a_short_post_is_no_pole() {
        let post = [
            ([-0.15, 0.0, -0.15], [0.15, 4.0, 0.15], false),
            ([-0.2, 3.3, 0.2], [0.2, 3.7, 0.2], true),
        ];
        assert!(found(&post).is_empty());
    }

    #[test]
    fn a_building_is_no_pole() {
        assert!(found(&[([-5.0, 0.0, -5.0], [5.0, 12.0, 5.0], true)]).is_empty());
    }

    #[test]
    fn a_pole_beside_a_wall_does_not_stand_free() {
        let mut parts = pole(true);
        parts.push(wall(2.2));
        assert!(found(&parts).is_empty(), "the wall is in the pole's own model");
        let cols = found(&pole(true));
        let near = cubes(&boxes(&[wall(2.2)]), &no_texture);
        assert!(
            !stands_free(&cols[0], &|p| near.contains(p)),
            "the wall is another placed model"
        );
        let far = cubes(&boxes(&[wall(6.2)]), &no_texture);
        assert!(stands_free(&cols[0], &|p| far.contains(p)));
        assert!(stands_free(&cols[0], &|_| false));
    }

    #[test]
    fn glowing_groups_smaller_than_a_lamp_make_no_lamp() {
        // Three square housings 1.5 m apart, each its own group of glowing
        // cubes (a flat box is two faces, so 2 x side^2 of glowing area).
        let housings = |side: f32| {
            let mut parts = vec![SHAFT, FRAME, ROD];
            let h = side / 2.0;
            parts.extend([-1.5, 0.0, 1.5].map(|x| ([x - h, 20.5 - h, 0.2], [x + h, 20.5 + h, 0.2], true)));
            found(&parts)
        };
        // Groups of 0.029 m2, 0.086 m2 in all: no lamp.
        let small = housings(0.12);
        assert_eq!(small.len(), 1, "{small:?}");
        assert_eq!(small[0].lamp_point, None);
        // Groups of 0.061 m2: a lamp.
        assert!(housings(0.175)[0].lamp_point.is_some());
    }

    #[test]
    fn glow_below_the_top_zone_does_not_count() {
        let parts = [
            ([-0.15, 0.0, -0.15], [0.15, 20.0, 0.15], false),
            ([-0.2, 4.8, 0.2], [0.2, 5.2, 0.2], true),
        ];
        let cols = found(&parts);
        assert_eq!(cols.len(), 1, "{cols:?}");
        assert_eq!(cols[0].lamp_point, None);
    }

    #[test]
    fn a_textured_face_glows_where_its_texels_are_lit_and_its_factor_is_above_zero() {
        // The housings take an emissive texture whose left half is lit.
        let mut m = boxes(&pole(true));
        m.materials[1].emissive = Some("lm.png".into());
        let left_half = |mat: usize, uv: [f32; 2]| mat == 1 && uv[0] < 0.5;
        let with_uv = |m: &Model, u: f32| {
            let mut m = m.clone();
            for mesh in m.meshes.iter_mut().filter(|mesh| mesh.material == 1) {
                mesh.vertices.iter_mut().for_each(|v| v.uv = [u, 0.5]);
            }
            m
        };
        let lamp = |m: &Model| columns(&cubes(m, &left_half)).first().and_then(|c| c.lamp_point);
        assert!(lamp(&with_uv(&m, 0.25)).is_some());
        assert!(lamp(&with_uv(&m, 0.75)).is_none());
        // With the factor at 0 the texture is not drawn at night.
        m.materials[1].emissive_factor = [0.0; 3];
        m.materials[1].emissive_strength = 0.0;
        assert!(lamp(&with_uv(&m, 0.25)).is_none());
    }

    /// A helper's light as Mombasa's: white, a 180 degree cone, 120 cd,
    /// pointing down.
    fn light(intensity: f32, cone_deg: f32) -> LightPoint {
        LightPoint {
            pos: [0.0, 0.0, 0.0],
            dir: [0.0, -1.0, 0.0],
            color: [1.0; 3],
            intensity,
            cone_deg,
            spill: true,
            flashing: false,
            blink: None,
            turn: None,
            flare: None,
            candela: false,
            part: None,
        }
    }

    /// A helper light at `pos` (east, north, up), pointing down, 5 m clear of
    /// any surface.
    fn helper(placement: usize, pos: [f64; 3]) -> Helper {
        Helper {
            placement,
            pos,
            ground: [pos[0], pos[1]],
            light: light(120.0, 180.0),
            clear: 5.0,
        }
    }

    fn lamp(placement: usize, pos: [f64; 3]) -> Lamp {
        Lamp {
            placement,
            head: 0,
            pos,
        }
    }

    /// The lamp each helper moves to, as (lamp, helpers) pairs.
    fn moves(helpers: &[Helper], lamps: &[Lamp]) -> Vec<(usize, Vec<usize>)> {
        pole_lights(helpers, lamps)
            .into_iter()
            .map(|p| (p.lamp, p.helpers))
            .collect()
    }

    #[test]
    fn a_helper_in_open_air_moves_to_the_nearest_lamp_in_reach() {
        let h = [helper(610, [0.0, 0.0, 21.0])];
        let near = lamp(604, [17.4, 0.0, 22.16]);
        let far = lamp(605, [43.7, 0.0, 22.16]);
        assert_eq!(moves(&h, &[near.clone(), far.clone()]), [(0, vec![0])]);
        assert_eq!(moves(&h, &[far, near]), [(1, vec![0])]);
    }

    #[test]
    fn a_helper_beyond_six_lamp_heights_or_150_m_stays() {
        let at = |d: f64, height: f64| moves(&[helper(623, [0.0, 0.0, height])], &[lamp(551, [d, 0.0, height])]);
        assert!(at(130.0, 21.25).is_empty(), "6.1 lamp heights");
        assert!(at(160.0, 30.0).is_empty(), "5.3 lamp heights, but beyond 150 m");
        assert_eq!(at(126.6, 21.25), [(0, vec![0])], "5.96 lamp heights");
    }

    #[test]
    fn a_helper_far_above_or_below_the_lamp_stays() {
        let mast = [lamp(583, [20.0, 0.0, 26.25])];
        assert!(moves(&[helper(300, [0.0, 0.0, 60.0])], &mast).is_empty());
        assert!(
            moves(&[helper(300, [0.0, 0.0, 22.0])], &mast).is_empty(),
            "4.25 m below"
        );
        assert_eq!(
            moves(&[helper(272, [0.0, 0.0, 29.7])], &mast),
            [(0, vec![0])],
            "3.45 m above"
        );
    }

    #[test]
    fn a_helper_near_a_surface_or_at_the_ground_stays() {
        let mast = [lamp(604, [17.4, 0.0, 21.0])];
        let clear = |clear: f32| {
            let h = Helper {
                clear,
                ..helper(610, [0.0, 0.0, 21.0])
            };
            moves(&[h], &mast)
        };
        assert!(clear(3.9).is_empty());
        assert!(clear(4.0).is_empty(), "within 4 m");
        assert_eq!(clear(4.41), [(0, vec![0])]);
        let post = [lamp(1, [10.0, 0.0, 4.5])];
        assert!(moves(&[helper(2, [0.0, 0.0, 0.8])], &post).is_empty());
        assert_eq!(moves(&[helper(2, [0.0, 0.0, 1.2])], &post), [(0, vec![0])]);
    }

    #[test]
    fn three_helpers_on_one_lamp_give_one_light() {
        let mast = [lamp(551, [0.0, 0.0, 21.19])];
        let mut h = [
            helper(618, [34.8, 0.0, 21.0]),
            helper(619, [0.0, 42.7, 21.0]),
            helper(621, [-116.1, 0.0, 21.0]),
        ];
        h[1].light.intensity = 300.0;
        let lights = pole_lights(&h, &mast);
        assert_eq!(lights.len(), 1, "{lights:?}");
        assert_eq!((lights[0].lamp, lights[0].helpers.clone()), (0, vec![0, 1, 2]));
        assert_eq!(lights[0].light.intensity, 300.0);
        assert_eq!(lights[0].light.dir, [0.0, -1.0, 0.0], "straight down");
    }

    #[test]
    fn the_first_placed_of_equally_strong_helpers_gives_the_light() {
        let mast = [lamp(551, [0.0, 0.0, 21.0])];
        let mut h = [helper(20, [10.0, 0.0, 21.0]), helper(10, [0.0, 10.0, 21.0])];
        h[0].light.color = [1.0, 0.4, 0.0];
        let lights = pole_lights(&h, &mast);
        assert_eq!(lights[0].light.color, [1.0; 3], "placement 10, not 20");
    }

    #[test]
    fn equally_near_lamps_go_to_the_lower_placement() {
        let h = [helper(1, [0.0, 0.0, 21.0])];
        let lamps = [lamp(7, [20.0, 0.0, 21.0]), lamp(3, [-20.0, 0.0, 21.0])];
        assert_eq!(moves(&h, &lamps), [(1, vec![0])]);
    }

    #[test]
    fn a_helper_whose_spot_the_lamps_cone_would_miss_stays() {
        // Its own 40 degree cone, pointed straight down from a lamp 20 m up,
        // holds the ground within 20 degrees of the mast's foot.
        let mast = [lamp(1, [0.0, 0.0, 20.0])];
        let narrow = |east: f64| Helper {
            light: light(120.0, 40.0),
            ..helper(2, [east, 0.0, 20.0])
        };
        assert!(moves(&[narrow(30.0)], &mast).is_empty(), "56 degrees off");
        // atan(5 / 20) = 14 degrees, inside the 20 degree half cone.
        assert_eq!(moves(&[narrow(5.0)], &mast), [(0, vec![0])]);
        assert_eq!(moves(&[narrow(5.0), narrow(30.0)], &mast), [(0, vec![0])]);
        // As Wellington's facade floods: a 110 degree cone tilted to a spot
        // 3 m out from the helper, 21.3 m from a 6.92 m post (74 degrees off
        // straight down from the post's lamp). With a 180 degree cone it
        // moves.
        let post = [lamp(3, [21.3, 0.0, 6.92])];
        let flood = |cone: f32| Helper {
            light: light(25.0, cone),
            ground: [-3.0, 0.0],
            ..helper(4, [0.0, 0.0, 6.75])
        };
        assert!(moves(&[flood(110.0)], &post).is_empty());
        assert_eq!(moves(&[flood(180.0)], &post), [(0, vec![0])]);
    }

    #[test]
    fn a_helper_the_nearest_lamp_cannot_reach_does_not_go_to_a_farther_one() {
        // The nearer lamp (8 m away, 16.5 m up) would light the spot 25.9
        // degrees off straight down, outside the helper's 20 degree half
        // cone; the farther one (8.5 m away, 23.9 m up), at 19.6 degrees,
        // would hold it. The helper stays.
        let h = Helper {
            light: light(120.0, 40.0),
            ..helper(2, [0.0, 0.0, 20.0])
        };
        let lamps = [lamp(1, [8.5, 0.0, 23.9]), lamp(3, [-8.0, 0.0, 16.5])];
        assert!(moves(std::slice::from_ref(&h), &lamps).is_empty());
        assert_eq!(
            moves(&[h], &lamps[..1]),
            [(0, vec![0])],
            "the farther lamp alone takes it"
        );
    }

    #[test]
    fn a_lamp_already_lit_by_a_helper_beside_it_takes_no_other() {
        // Wellington's fire mast: the author's own helper hangs 0.37 m from
        // the lamp point against the mast, so it stays, and the mast is lit.
        // A helper 112 m out would put a second light there and leave its own
        // spot dark.
        let mast = [lamp(16, [0.0, 0.0, 23.25])];
        let far = helper(888, [112.0, 0.0, 23.25]);
        let beside = |east: f64| Helper {
            clear: 0.31,
            ..helper(886, [east, 0.0, 23.1])
        };
        assert_eq!(
            moves(std::slice::from_ref(&far), &mast),
            [(0, vec![0])],
            "alone it moves"
        );
        assert!(moves(&[beside(0.34), far.clone()], &mast).is_empty());
        assert_eq!(
            moves(&[beside(1.2), far.clone()], &mast),
            [(0, vec![1])],
            "1.2 m from the lamp point"
        );
        // A helper beside the lamp that moves onto it lights it itself: the
        // two give one light.
        let open = helper(887, [0.5, 0.0, 23.25]);
        assert_eq!(moves(&[open, far.clone()], &mast), [(0, vec![0, 1])]);
        // Another lamp still takes its helpers.
        let post = lamp(20, [-200.0, 0.0, 7.0]);
        let near_post = helper(1285, [-204.0, 0.0, 7.0]);
        assert_eq!(
            moves(&[beside(0.34), far, near_post], &[mast[0].clone(), post]),
            [(1, vec![2])]
        );
    }

    #[test]
    fn a_lamp_is_lit_by_a_helper_over_it_within_the_hang() {
        // Wellington's hangar post: the author's own helper hangs 0.12 m from
        // the lamp point in plan and 3.08 m above it, so the post is lit, and
        // a helper 18.3 m out stays over its own spot.
        let post = [lamp(20, [0.0, 0.0, 6.92])];
        let far = helper(1276, [18.3, 0.0, 10.0]);
        let over = |east: f64, up: f64| Helper {
            clear: 0.5,
            ..helper(1277, [east, 0.0, up])
        };
        assert_eq!(
            moves(std::slice::from_ref(&far), &post),
            [(0, vec![0])],
            "alone it moves"
        );
        assert!(
            moves(&[over(0.12, 10.0), far.clone()], &post).is_empty(),
            "3.08 m above"
        );
        // Farther above or below than a helper may hang from a lamp, it lights
        // something else.
        assert_eq!(
            moves(&[over(0.5, 11.42), far.clone()], &post),
            [(0, vec![1])],
            "4.5 m above"
        );
        assert_eq!(moves(&[over(0.5, 2.42), far], &post), [(0, vec![1])], "4.5 m below");
    }

    #[test]
    fn a_moved_light_asks_for_its_glare() {
        let mut h = helper(259, [7.5, 0.0, 29.7]);
        h.light.flare = Some(false);
        h.light.color = [0.88, 0.88, 0.88];
        let lights = pole_lights(&[h], &[lamp(580, [0.0, 0.0, 26.25])]);
        assert_eq!(lights[0].light.flare, Some(true));
        assert_eq!(lights[0].light.color, [0.88, 0.88, 0.88]);
        assert_eq!(lights[0].light.cone_deg, 180.0);
    }

    /// [`is_helper_model`] with the lamp body measured as the converter
    /// measures it for a variant at `scale` lifted `offset_y`.
    fn helper_drawn(m: &Model, scale: f32, offset_y: f32) -> bool {
        is_helper_model(m, flood::has_lamp_body(m, scale, offset_y))
    }

    #[test]
    fn a_helper_model_has_one_ground_light_and_no_mesh() {
        let alone = |l: LightPoint| Model {
            lights: vec![l],
            ..Default::default()
        };
        assert!(helper_drawn(&alone(light(120.0, 180.0)), 1.0, 0.0));
        let mut meshed = alone(light(120.0, 180.0));
        meshed.meshes = boxes(&[SHAFT]).meshes;
        assert!(!helper_drawn(&meshed, 1.0, 0.0));
        let mut two = alone(light(120.0, 180.0));
        two.lights.push(light(120.0, 180.0));
        assert!(!helper_drawn(&two, 1.0, 0.0));
        let red = LightPoint {
            color: [1.0, 0.05, 0.05],
            ..light(120.0, 180.0)
        };
        assert!(!helper_drawn(&alone(red), 1.0, 0.0));
        let flashing = LightPoint {
            flashing: true,
            ..light(120.0, 180.0)
        };
        assert!(!helper_drawn(&alone(flashing), 1.0, 0.0));
        let r = 30f32.to_radians();
        let up = LightPoint {
            dir: [r.cos(), r.sin(), 0.0],
            ..light(120.0, 40.0)
        };
        assert!(!helper_drawn(&alone(up), 1.0, 0.0));
    }

    #[test]
    fn a_model_with_moving_parts_is_not_a_helper_light() {
        // Its light belongs to its own moving node: moved to a pole's lamp,
        // it would stop moving.
        let mut m = Model {
            lights: vec![light(120.0, 180.0)],
            ..Default::default()
        };
        assert!(helper_drawn(&m, 1.0, 0.0));
        m.parts.push(crate::model3d::MovingPart {
            parent: None,
            pivot: [0.0; 3],
            axis: [0.0, 1.0, 0.0],
            turn: vec![(0.0, 0.0), (4.0, 360.0)],
            slide: vec![],
            loop_s: 4.0,
            dataref: None,
            hidden: Vec::new(),
        });
        m.lights[0].part = Some(0);
        assert!(!helper_drawn(&m, 1.0, 0.0));
    }

    #[test]
    fn a_model_whose_mesh_lies_below_its_ground_is_a_helper() {
        // Wellington's helper floods each carry one flat sheet 28 to 114 m
        // under their light; nothing of it is drawn above the ground.
        let over = |y: f32| Model {
            lights: vec![light(30.0, 149.0)],
            ..boxes(&[([-76.0, y, -76.0], [76.0, y, 76.0], false)])
        };
        assert!(helper_drawn(&over(-28.69), 1.0, 0.0));
        assert!(!helper_drawn(&over(0.0), 1.0, 0.0), "a mesh at the ground");
        assert!(
            !helper_drawn(&over(-1.0), 1.0, 2.0),
            "a mesh under the origin, drawn above the ground"
        );
        // Warsaw's DD_DL, lowered 5.25 m by its placement.
        assert!(helper_drawn(&over(-0.642), 1.0, -5.25));
    }

    #[test]
    fn the_ground_point_is_where_the_axis_meets_the_ground() {
        let s = 45f64.to_radians().sin();
        assert_eq!(ground_point([1.0, 2.0, 20.0], [0.0, 0.0, -1.0], 180.0), [1.0, 2.0]);
        let g = ground_point([0.0, 0.0, 20.0], [s, 0.0, -s], 40.0);
        assert!((g[0] - 20.0).abs() < 1e-9 && g[1].abs() < 1e-9, "{g:?}");
        // Level, or a light shining every way: straight under it.
        assert_eq!(ground_point([1.0, 2.0, 20.0], [1.0, 0.0, 0.0], 40.0), [1.0, 2.0]);
        assert_eq!(ground_point([1.0, 2.0, 20.0], [s, 0.0, -s], 360.0), [1.0, 2.0]);
    }

    #[track_caller]
    fn close(a: &[f64], b: &[f64], tol: f64) {
        assert!(
            a.len() == b.len() && a.iter().zip(b).all(|(x, y)| (x - y).abs() <= tol),
            "{a:?} vs {b:?}"
        );
    }

    #[test]
    fn a_frame_places_model_points_as_the_object_is_drawn() {
        // The object's OBJ point is (-x s, y s + up, -z s), and the DSF turns
        // it by the heading: east = e + X cos h - Z sin h, north = n - X sin h
        // - Z cos h.
        let f = Frame::new(100.0, 50.0, 3.0, 2.0, 299.0);
        let p = [1.5f32, 20.0, -4.0];
        let (x, z) = (-1.5 * 2.0, 4.0 * 2.0);
        let h = 299f64.to_radians();
        let want = [
            100.0 + x * h.cos() - z * h.sin(),
            50.0 - x * h.sin() - z * h.cos(),
            43.0,
        ];
        close(&f.to_world(p), &want, 1e-9);
        let back = f.to_model(f.to_world(p));
        close(&back.map(f64::from), &p.map(f64::from), 1e-5);
    }

    #[test]
    fn a_pole_at_heading_299_has_its_lamp_where_the_dry_run_measured_it() {
        // HKMO_lampC at its placement #604 (heading 299): the dry run measured
        // its head point (0.17, 22.09, 0.05) at E -53.54 N -242.60 and its lamp
        // point (-0.05, 22.16, 0.20) at E -53.56 N -242.33.
        let f = Frame::new(0.0, 0.0, 0.0, 1.0, 299.0);
        let (head, lamp) = (f.to_world([0.17, 22.09, 0.05]), f.to_world([-0.05, 22.16, 0.20]));
        close(
            &[lamp[0] - head[0], lamp[1] - head[1]],
            &[-53.56 + 53.54, -242.33 + 242.60],
            0.01,
        );
    }

    #[test]
    fn directions_turn_with_the_frame_and_not_with_its_scale() {
        let f = Frame::new(100.0, 50.0, 3.0, 2.0, 299.0);
        // The model's +Z is north at heading 0, and the lampC's housings face
        // it: at heading 299 they face west-north-west.
        let h = 299f64.to_radians();
        close(&f.dir_to_world([0.0, 0.0, 1.0]), &[h.sin(), h.cos(), 0.0], 1e-6);
        close(&f.dir_to_world([0.0, -1.0, 0.0]), &[0.0, 0.0, -1.0], 1e-9);
        // The model's +X is west at heading 0.
        close(&f.dir_to_world([1.0, 0.0, 0.0]), &[-h.cos(), h.sin(), 0.0], 1e-6);
    }

    #[test]
    fn neighbours_are_the_placements_whose_circle_comes_near() {
        let n = Neighbours::new(vec![
            ([0.0, 0.0], 5.0),
            ([100.0, 0.0], 30.0),
            ([400.0, 400.0], 1.0),
            ([-60.0, 0.0], 1.0),
        ]);
        assert_eq!(n.within([60.0, 0.0], 15.0), [1]);
        assert_eq!(n.within([12.0, 0.0], 7.0), [0]);
        assert_eq!(n.within([0.0, 0.0], 61.0), [0, 3]);
        assert_eq!(n.within([0.0, 0.0], 71.0), [0, 1, 3]);
        assert!(n.within([250.0, 250.0], 20.0).is_empty());
    }

    #[test]
    fn a_model_reaching_100_km_is_found_without_being_filed_everywhere() {
        // Filed into the grid, a stray vertex 100 km out would fill
        // (200 km / 50 m)^2 = 16 million cells.
        let n = Neighbours::new(vec![([0.0, 0.0], 100_000.0), ([500.0, 0.0], 5.0)]);
        assert!(n.cells.len() < 10, "{} cells", n.cells.len());
        assert_eq!(n.within([90_000.0, 0.0], 1.0), [0]);
        assert_eq!(n.within([502.0, 0.0], 1.0), [0, 1]);
        assert!(n.within([150_000.0, 0.0], 1.0).is_empty());
    }

    const T: [[f32; 3]; 3] = [[0.0, 0.0, 0.0], [4.0, 0.0, 0.0], [0.0, 0.0, 4.0]];

    #[test]
    fn distances_to_a_triangle() {
        // Above the face, beyond a corner, beyond an edge, beyond the long
        // edge.
        assert!((to_triangle([1.0, 3.0, 1.0], &T) - 3.0).abs() < 1e-9);
        assert!((to_triangle([-3.0, 0.0, -4.0], &T) - 5.0).abs() < 1e-9);
        assert!((to_triangle([2.0, 0.0, -2.0], &T) - 2.0).abs() < 1e-9);
        assert!((to_triangle([3.0, 0.0, 3.0], &T) - 2f64.sqrt()).abs() < 1e-9);
    }

    #[test]
    fn the_faces_find_the_nearest_triangle_every_triangle_finds() {
        let mut seed = 7u32;
        let mut rnd = || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) as f32 / (1u32 << 24) as f32
        };
        let mut tris = Vec::new();
        for _ in 0..2000 {
            let c = [rnd() * 60.0 - 30.0, rnd() * 20.0, rnd() * 60.0 - 30.0];
            let mut k = || {
                [
                    c[0] + rnd() * 6.0 - 3.0,
                    c[1] + rnd() * 6.0 - 3.0,
                    c[2] + rnd() * 6.0 - 3.0,
                ]
            };
            tris.push([k(), k(), k()]);
        }
        // One huge ground triangle, tried for every point.
        tris.push([[-500.0, -1.0, -500.0], [500.0, -1.0, -500.0], [0.0, -1.0, 800.0]]);
        let model = Model {
            meshes: vec![Mesh {
                vertices: tris
                    .iter()
                    .flatten()
                    .map(|&pos| Vertex {
                        pos,
                        ..Default::default()
                    })
                    .collect(),
                indices: (0..tris.len() as u32 * 3).collect(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let faces = Faces::new(&model);
        let mut found = 0;
        for _ in 0..500 {
            let p = [rnd() * 70.0 - 35.0, rnd() * 24.0 - 2.0, rnd() * 70.0 - 35.0];
            let every = tris
                .iter()
                .map(|t| to_triangle(p.map(f64::from), t))
                .fold(f64::INFINITY, f64::min);
            let want = (every <= 3.0).then_some(every as f32);
            let got = faces.nearest(p, 3.0);
            match (want, got) {
                (Some(a), Some(b)) => assert!((a - b).abs() < 1e-5, "{p:?} {a} {b}"),
                (None, None) => {}
                _ => panic!("{p:?} {want:?} {got:?}"),
            }
            found += usize::from(got.is_some());
        }
        assert!(found > 100, "{found}");
    }

    #[test]
    fn reach_is_the_farthest_point_sideways() {
        let mut m = boxes(&[([-3.0, 0.0, -1.0], [2.0, 30.0, 4.0], false)]);
        assert!((reach(&m) - 5.0).abs() < 1e-6, "{}", reach(&m));
        m.lights.push(LightPoint {
            pos: [0.0, 5.0, -12.0],
            ..light(1.0, 180.0)
        });
        assert_eq!(reach(&m), 12.0);
    }

    /// The test pole placed at `frame`, a helper light 30 m east of its lamp
    /// at 21 m, and `more` other models (with their frames).
    fn site(frame: Frame, more: Vec<(Model, Frame)>) -> (Vec<Placed>, Vec<Variant>, Vec<Option<Shape>>, [f64; 3]) {
        let pole = boxes(&pole(true));
        let shaped = shape(&pole, &no_texture);
        let lamp = frame.to_world(shaped.columns[0].lamp_point.unwrap());
        let helper = Frame::new(lamp[0] + 30.0, lamp[1], 0.0, 1.0, 0.0);
        let light = LightPoint {
            pos: [0.0, 21.0, 0.0],
            ..light(120.0, 180.0)
        };
        let mut placed = vec![
            Placed { frame, variant: 0 },
            Placed {
                frame: helper,
                variant: 1,
            },
        ];
        let mut variants = vec![
            Variant {
                reach: reach(&pole) as f64,
                helper: None,
            },
            Variant {
                reach: 0.0,
                helper: Some(light),
            },
        ];
        let mut shapes = vec![Some(shaped), None];
        for (m, f) in more {
            placed.push(Placed {
                frame: f,
                variant: variants.len(),
            });
            variants.push(Variant {
                reach: reach(&m) as f64,
                helper: None,
            });
            shapes.push(Some(shape(&m, &no_texture)));
        }
        (placed, variants, shapes, lamp)
    }

    #[test]
    fn a_helper_moves_onto_the_lamp_of_the_pole_beside_it() {
        let (placed, variants, shapes, lamp) = site(Frame::new(100.0, 50.0, 0.0, 1.0, 299.0), Vec::new());
        assert_eq!(needed(&placed, &variants).into_iter().collect::<Vec<_>>(), [0]);
        let s = scene(&placed, &variants, &shapes);
        assert_eq!(s.lights.len(), 1, "{:?}", s.lights);
        let light = &s.lights[0];
        assert_eq!(light.helpers, [0]);
        assert_eq!((s.helpers[0].placement, s.helpers[0].clear), (1, SURFACE_LOOK));
        let to = &s.lamps[light.lamp];
        assert_eq!((to.placement, to.head), (0, 0));
        close(&to.pos, &lamp, 1e-9);
        close(
            &s.lamp_points[light.lamp].map(f64::from),
            &shapes[0].as_ref().unwrap().columns[0]
                .lamp_point
                .unwrap()
                .map(f64::from),
            0.0,
        );
    }

    #[test]
    fn a_wall_beside_the_pole_or_beside_the_helper_keeps_the_light_where_it_is() {
        // A wall 22 m high 2 m in front of the housings (heading 0: +Z north).
        let wall = boxes(&[([-5.0, 0.0, -0.15], [5.0, 22.0, 0.15], false)]);
        let pole_at = Frame::new(0.0, 0.0, 0.0, 1.0, 0.0);
        let (placed, variants, shapes, _) = site(pole_at, vec![(wall, Frame::new(0.0, 2.35, 0.0, 1.0, 0.0))]);
        let s = scene(&placed, &variants, &shapes);
        assert!(s.lamps.is_empty() && s.lights.is_empty(), "{:?}", s.lamps);
        // A post 3 m from the helper light.
        let post = boxes(&[([-0.15, 0.0, -0.15], [0.15, 25.0, 0.15], false)]);
        let (_, _, _, lamp) = site(pole_at, Vec::new());
        let (placed, variants, shapes, _) = site(
            pole_at,
            vec![(post, Frame::new(lamp[0] + 33.0, lamp[1], 0.0, 1.0, 0.0))],
        );
        let s = scene(&placed, &variants, &shapes);
        assert!((s.helpers[0].clear - 2.85).abs() < 0.01, "{}", s.helpers[0].clear);
        assert!(s.lights.is_empty());
    }

    #[test]
    fn only_models_near_a_helper_light_are_needed() {
        let far = boxes(&[([-0.15, 0.0, -0.15], [0.15, 25.0, 0.15], false)]);
        // The helper light is about 30 m east of the pole, the post 500 m.
        let (placed, variants, _, _) = site(
            Frame::new(0.0, 0.0, 0.0, 1.0, 0.0),
            vec![(far, Frame::new(500.0, 0.0, 0.0, 1.0, 0.0))],
        );
        assert_eq!(needed(&placed, &variants).into_iter().collect::<Vec<_>>(), [0]);
        let no_helper: Vec<Placed> = placed.into_iter().filter(|p| p.variant != 1).collect();
        assert!(needed(&no_helper, &variants).is_empty());
    }
}
