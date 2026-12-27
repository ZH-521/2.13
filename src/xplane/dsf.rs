//! Writing X-Plane DSF files that place objects.
//!
//! A DSF is a tree of "atoms" (a 4-character id and a length), wrapped in a
//! `XPLNEDSF` header and closed by an MD5 of everything before it. For an
//! overlay that only places objects, four atoms matter:
//!
//! - `HEAD/PROP`: the tile bounds and flags, as name/value string pairs;
//! - `DEFN/OBJT`: the object file paths, indexed from zero;
//! - `GEOD/POOL` + `SCAL`: point pools of (longitude, latitude, heading),
//!   and of (longitude, latitude, heading, height) for objects drawn above
//!   the ground, stored as 16-bit integers with a per-plane scale and offset;
//! - `CMDS`: select a pool, select an object, place points.
//!
//! Precision is the subtle part. A 16-bit plane spanning a whole 1-degree tile
//! quantises latitude to about 1.7 m, which visibly misplaces buildings. Points
//! are therefore grouped into small cells, each with its own pool scaled to the
//! cell's extent, which brings the quantisation down to centimetres.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use md5::{Digest, Md5};

/// One object placement.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Placement {
    pub lat: f64,
    pub lon: f64,
    /// Degrees true, clockwise from north.
    pub heading: f64,
    /// Index into the object path list.
    pub object: usize,
    /// Metres above the ground to draw the object at, or `None` to stand it
    /// on the ground.
    pub height: Option<f64>,
}

/// Geographic coordinate used for DSF Bezier control points.
///
/// Named fields are intentional: DSF/.lin uses (longitude, latitude,
/// control longitude, control latitude), while `MeshFrame::latlon_of`
/// returns (latitude, longitude). Keeping the axes named prevents an easy
/// and visually dramatic tuple-order swap.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LonLat {
    pub longitude: f64,
    pub latitude: f64,
}

/// A textured polygon draped on the ground, with explicit texture coordinates.
#[derive(Debug, Clone, PartialEq)]
pub struct DrapedPolygon {
    /// Index into the DSF polygon/line definition list (.pol or .lin).
    pub def: usize,
    /// `(lon, lat, s, t)` per vertex, counter-clockwise, not closed.
    pub points: Vec<(f64, f64, f64, f64)>,
    /// `Some(closed)` makes this a DSF line primitive (a library `.lin` definition):
    /// two or more points, parameter 0 (open) or 1 (closed, the closing point not
    /// repeated). Straight paths use `(lon, lat)` in two planes; paths with
    /// `line_controls` use the four-plane Bezier representation. `None` is a
    /// textured polygon.
    pub line: Option<bool>,
    /// One outgoing Bezier handle per encoded vertex for curved DSF `.lin`
    /// chains. Named longitude/latitude fields enforce the DSF plane order:
    /// lon, lat, control lon, control lat. Open ends use WED's two-record
    /// coincident-anchor notation; split nodes use three records. The fitted
    /// incoming C2 handle at the final node is reflected through that node
    /// before storage; X-Plane mirrors the stored handle to reconstruct the
    /// incoming side. `None` retains the compact straight format.
    pub line_controls: Option<Vec<LonLat>>,
    /// Polygons that share a group are written in one pool of one tile: the
    /// cell and the tile are those of the group's first polygon, and a pool
    /// never splits the group. A soft ring's quads share the vertices of the
    /// piece they surround, and two pools quantise one vertex to different
    /// values (up to a few centimetres), which would show as a hairline along
    /// the outline.
    pub group: Option<u32>,
}

/// Distance between geographic coordinates in local metres. This is used
/// only for endpoint coincidence tests over very short airport-scale spans.
fn lon_lat_distance_m(a: LonLat, b: LonLat) -> f64 {
    let mean_lat = (a.latitude + b.latitude) * 0.5;
    let east = (a.longitude - b.longitude) * 111_319.49 * mean_lat.to_radians().cos();
    let north = (a.latitude - b.latitude) * 110_574.0;
    east.hypot(north)
}

fn line_endpoint_group(line: &DrapedPolygon, start: bool) -> (usize, usize) {
    // WED's DSF Bezier encoding uses two or three consecutive records with
    // exactly coincident anchors at open ends and split nodes. Return the
    // complete coincident group at the selected endpoint.
    let endpoint = if start { 0 } else { line.points.len() - 1 };
    let anchor = line.points[endpoint];
    let same_anchor = |point: &(f64, f64, f64, f64)| {
        (point.0 - anchor.0).abs() <= 1e-12 && (point.1 - anchor.1).abs() <= 1e-12
    };
    if start {
        let mut end = 1;
        while end < line.points.len() && same_anchor(&line.points[end]) {
            end += 1;
        }
        (0, end)
    } else {
        let mut first = endpoint;
        while first > 0 && same_anchor(&line.points[first - 1]) {
            first -= 1;
        }
        (first, line.points.len())
    }
}

fn line_endpoint_control(line: &DrapedPolygon, start: bool) -> LonLat {
    // A WED start group stores [anchor, outgoing] and an end group stores
    // [reflected incoming, anchor]. A split node may have three records.
    // Therefore the start's last record and the end's first record carry the
    // control handle relevant to continuation at that endpoint.
    let (first, end) = line_endpoint_group(line, start);
    let index = if start { end - 1 } else { first };
    line.line_controls.as_ref()
        .and_then(|controls| controls.get(index))
        .copied()
        .unwrap_or(LonLat {
            longitude: line.points[index].0,
            latitude: line.points[index].1,
        })
}


/// Reverse a path while retaining its geometric Bezier handles. A DSF node
/// stores the outgoing handle and X-Plane mirrors it for the incoming side;
/// reversing traversal therefore reflects every handle through its node.
fn reverse_open_line(line: &mut DrapedPolygon) {
    if let Some(controls) = line.line_controls.as_mut() {
        let old_points = line.points.clone();
        controls.reverse();
        for (point, control) in old_points.iter().rev().zip(controls.iter_mut()) {
            control.longitude = 2.0 * point.0 - control.longitude;
            control.latitude = 2.0 * point.1 - control.latitude;
        }
    }
    line.points.reverse();
}

/// A proposed endpoint join between two open paths. `a_end` and `b_end` are
/// 0 for the original first endpoint and 1 for the original last endpoint.
struct LineJoin {
    a: usize,
    b: usize,
    a_end: usize,
    b_end: usize,
    gap_m: f64,
    direction_dot: f64,
    joined: DrapedPolygon,
}

/// Try to join two open features by one endpoint. The returned endpoint IDs
/// refer to the original path orientation, allowing the caller to reject a
/// T-junction where more than one path claims the same vertex.
fn try_join_open_line_paths(a: &DrapedPolygon, b: &DrapedPolygon) -> Option<(DrapedPolygon, usize, usize, f64, f64)> {
    if a.def != b.def || a.line != Some(false) || b.line != Some(false)
        || a.points.len() < 2 || b.points.len() < 2
    {
        return None;
    }
    let mut best: Option<(DrapedPolygon, usize, usize, f64, f64)> = None;
    for reverse_a in [false, true] {
        for reverse_b in [false, true] {
            let mut left = a.clone();
            let mut right = b.clone();
            if reverse_a { reverse_open_line(&mut left); }
            if reverse_b { reverse_open_line(&mut right); }

            let left_end_group = line_endpoint_group(&left, false);
            let right_start_group = line_endpoint_group(&right, true);
            let a_anchor = left.points[left_end_group.0];
            let b_anchor = right.points[right_start_group.0];
            let a_end = LonLat { longitude: a_anchor.0, latitude: a_anchor.1 };
            let b_start = LonLat { longitude: b_anchor.0, latitude: b_anchor.1 };
            let gap = lon_lat_distance_m(a_end, b_start);
            // Merge only endpoints that are coincident within numerical
            // coordinate noise. Even a small visible gap is a real open end;
            // do not force it into another line and invent a Bezier bridge.
            if !gap.is_finite() || gap > 0.001 { continue; }

            let Some(a_prev_index) = left_end_group.0.checked_sub(1) else { continue };
            let Some(&b_next) = right.points.get(right_start_group.1) else { continue };
            let a_prev = left.points[a_prev_index];
            let to_xy = |p: (f64, f64), origin: LonLat| {
                [
                    (p.0 - origin.longitude) * 111_319.49 * origin.latitude.to_radians().cos(),
                    (p.1 - origin.latitude) * 110_574.0,
                ]
            };
            let incoming_prev = to_xy((a_prev.0, a_prev.1), a_end);
            let outgoing = to_xy((b_next.0, b_next.1), a_end);
            let iv = [-incoming_prev[0], -incoming_prev[1]];
            let ov = outgoing;
            let il = iv[0].hypot(iv[1]);
            let ol = ov[0].hypot(ov[1]);
            if il <= 1e-7 || ol <= 1e-7 { continue; }
            let direction_dot = (iv[0] * ov[0] + iv[1] * ov[1]) / (il * ol);
            // Only join numerically coincident, essentially straight
            // continuations. Do not reconnect nearby dead ends or corners.
            if direction_dot < 0.995 { continue; }

            // Snap only the coincident start-anchor records and their handles.
            // Translating the entire right-hand path accumulates each export
            // seam down the chain (A-B-C), moving the far endpoint and changing
            // the authored geometry. The seam is local: moving the start node
            // and its outgoing handle by the same delta preserves its tangent
            // while every later anchor/control remains in its original place.
            let shift_lon = a_end.longitude - b_start.longitude;
            let shift_lat = a_end.latitude - b_start.latitude;
            for point in &mut right.points[right_start_group.0..right_start_group.1] {
                point.0 += shift_lon;
                point.1 += shift_lat;
            }
            if let Some(controls) = right.line_controls.as_mut() {
                for control in &mut controls[right_start_group.0..right_start_group.1] {
                    control.longitude += shift_lon;
                    control.latitude += shift_lat;
                }
            }

            let left_had_controls = left.line_controls.as_ref().is_some_and(|c| c.len() == left.points.len());
            let right_had_controls = right.line_controls.as_ref().is_some_and(|c| c.len() == right.points.len());
            let left_control = line_endpoint_control(&left, false);
            let right_control = line_endpoint_control(&right, true);
            // A .lin node normally stores one mirrored handle. WED preserves a
            // true split node inside one line command with coincident records:
            // reflected incoming handle, anchor, outgoing handle. Join the
            // geometry even when the two controls differ, rather than leaving
            // touching source fragments as separate lines.
            let mismatch = lon_lat_distance_m(left_control, right_control);
            let has_controls = left_had_controls || right_had_controls;
            let left_incoming_exists = left_had_controls && lon_lat_distance_m(left_control, a_end) > 0.001;
            let right_outgoing_exists = right_had_controls && lon_lat_distance_m(right_control, a_end) > 0.001;
            let join_point = (a_end.longitude, a_end.latitude, a_anchor.2, a_anchor.3);

            // Remove the full endpoint groups from both paths, then reconstruct
            // exactly the WED node representation needed at their common point.
            let mut points = left.points[..left_end_group.0].to_vec();
            let line_controls = if has_controls {
                let mut controls = if left_had_controls {
                    left.line_controls.as_ref().unwrap()[..left_end_group.0].to_vec()
                } else {
                    left.points[..left_end_group.0].iter().map(|p| LonLat { longitude: p.0, latitude: p.1 }).collect()
                };

                if left_incoming_exists && right_outgoing_exists && mismatch <= 0.005 {
                    // A normal mirrored node is one record, carrying the exact
                    // outgoing handle from the following segment.
                    points.push(join_point);
                    controls.push(right_control);
                } else {
                    // One-sided endpoints and genuinely split joins use the
                    // same two/three coincident records emitted by WED.
                    points.push(join_point);
                    controls.push(if left_incoming_exists { left_control } else { a_end });
                    if left_incoming_exists {
                        points.push(join_point);
                        controls.push(a_end);
                    }
                    if right_outgoing_exists {
                        points.push(join_point);
                        controls.push(right_control);
                    }
                }

                points.extend(right.points[right_start_group.1..].iter().copied());
                if right_had_controls {
                    controls.extend(right.line_controls.as_ref().unwrap()[right_start_group.1..].iter().copied());
                } else {
                    controls.extend(right.points[right_start_group.1..].iter().map(|p| LonLat { longitude: p.0, latitude: p.1 }));
                }
                Some(controls)
            } else {
                points.push(join_point);
                points.extend(right.points[right_start_group.1..].iter().copied());
                None
            };
            let joined = DrapedPolygon {
                def: left.def,
                points,
                line: Some(false),
                line_controls,
                group: None,
            };
            if joined.line_controls.as_ref().is_some_and(|c| c.len() != joined.points.len()) {
                continue;
            }
            let original_a_end = if reverse_a { 0 } else { 1 };
            let original_b_end = if reverse_b { 1 } else { 0 };
            match &best {
                Some((_, _, _, best_gap, best_dot))
                    if gap > *best_gap || (gap == *best_gap && direction_dot <= *best_dot) => {}
                _ => best = Some((joined, original_a_end, original_b_end, gap, direction_dot)),
            }
        }
    }
    best
}

/// Join coincident endpoints of open line features that use the same .lin
/// definition. Mutual unique-nearest matching avoids merging a branch or a
/// crossing. When the endpoint handles are asymmetric, WED's coincident-point
/// triple notation preserves the split node inside the merged line feature.
fn merge_coincident_line_paths(polygons: &[DrapedPolygon]) -> Vec<DrapedPolygon> {
    merge_coincident_line_paths_with_progress(polygons, &mut |_| {})
}

/// The DSF merge pass can compare a large number of line endpoints when an
/// airport contains many short fragments. Keep the public/test helper simple,
/// but let the production writer report progress during the quadratic scan so
/// the enclosing inactivity watchdog never mistakes active CPU work for a hang.
fn merge_coincident_line_paths_with_progress<F>(
    polygons: &[DrapedPolygon],
    progress: &mut F,
) -> Vec<DrapedPolygon>
where
    F: FnMut(&str),
{
    let mut output: Vec<DrapedPolygon> = Vec::with_capacity(polygons.len());
    for (index, polygon) in polygons.iter().enumerate() {
        if index % 2048 == 0 {
            progress(&format!("DSF line merge: retaining non-mergeable features {}/{}", index + 1, polygons.len()));
        }
        if polygon.line != Some(false) || polygon.points.len() < 2 {
            output.push(polygon.clone());
        }
    }
    let mut groups: BTreeMap<usize, Vec<DrapedPolygon>> = BTreeMap::new();
    for (index, line) in polygons.iter().filter(|p| p.line == Some(false) && p.points.len() >= 2).enumerate() {
        if index % 2048 == 0 {
            progress(&format!("DSF line merge: grouping line fragments ({}/{})", index + 1, polygons.len()));
        }
        groups.entry(line.def).or_default().push(line.clone());
    }
    let group_count = groups.len();
    let mut pair_checks = 0usize;
    for (group_index, (_, mut lines)) in groups.into_iter().enumerate() {
        progress(&format!("DSF line merge: definition group {}/{} ({} fragments)", group_index + 1, group_count, lines.len()));
        loop {
            let mut candidates: Vec<LineJoin> = Vec::new();
            for i in 0..lines.len() {
                for j in i + 1..lines.len() {
                    pair_checks += 1;
                    if pair_checks % 2048 == 0 {
                        progress(&format!("DSF line merge: checked {pair_checks} endpoint pairs; {} fragments remain in current group", lines.len()));
                    }
                    if let Some((joined, a_end, b_end, gap_m, direction_dot)) =
                        try_join_open_line_paths(&lines[i], &lines[j])
                    {
                        candidates.push(LineJoin { a: i, b: j, a_end, b_end, gap_m, direction_dot, joined });
                    }
                }
            }
            if candidates.is_empty() { break; }

            // Count links per actual endpoint, not merely per path. A single
            // line can legitimately continue at both ends in one pass.
            let mut endpoint_links: HashMap<(usize, usize), usize> = HashMap::new();
            for c in &candidates {
                *endpoint_links.entry((c.a, c.a_end)).or_default() += 1;
                *endpoint_links.entry((c.b, c.b_end)).or_default() += 1;
            }
            candidates.retain(|c| {
                endpoint_links.get(&(c.a, c.a_end)) == Some(&1)
                    && endpoint_links.get(&(c.b, c.b_end)) == Some(&1)
            });
            if candidates.is_empty() { break; }
            candidates.sort_by(|a, b| a.gap_m.total_cmp(&b.gap_m)
                .then_with(|| b.direction_dot.total_cmp(&a.direction_dot)));
            let selected = candidates.remove(0);
            lines[selected.a] = selected.joined;
            lines.remove(selected.b);
            progress(&format!("DSF line merge: joined one unique endpoint pair; {} fragments remain", lines.len()));
        }
        output.extend(lines);
    }
    progress(&format!("DSF line merge: complete ({pair_checks} endpoint-pair checks)"));
    output
}

/// Cell size used to group points into pools, in degrees.
const CELL_DEG: f64 = 0.05;

/// The comment command that makes the heights of the object rows after it
/// heights above the ground, where X-Plane reads them above sea level by
/// default (X-Plane 11.50 on): command 32 (a comment of 8-bit length),
/// length 6, comment type 2 (16-bit), value 1 (32-bit).
const ABOVE_GROUND: [u8; 8] = [32, 6, 2, 0, 1, 0, 0, 0];

/// The 1x1 degree tile containing a point, as (south, west).
pub fn tile_of(lat: f64, lon: f64) -> (i32, i32) {
    (lat.floor() as i32, lon.floor() as i32)
}

/// X-Plane's path for a tile: `+20+050/+25+055.dsf`.
pub fn tile_path(south: i32, west: i32) -> PathBuf {
    let dir_s = south.div_euclid(10) * 10;
    let dir_w = west.div_euclid(10) * 10;
    Path::new(&format!("{dir_s:+03}{dir_w:+04}")).join(format!("{south:+03}{west:+04}.dsf"))
}

fn atom(id: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(payload.len() + 8);
    // Atom ids are C multi-character constants written little-endian, so the
    // characters appear reversed in the file.
    out.extend_from_slice(&[id[3], id[2], id[1], id[0]]);
    out.extend_from_slice(&((payload.len() + 8) as u32).to_le_bytes());
    out.extend_from_slice(payload);
    out
}

fn string_table(strings: &[String]) -> Vec<u8> {
    let mut out = Vec::new();
    for s in strings {
        out.extend_from_slice(s.as_bytes());
        out.push(0);
    }
    out
}

/// Quantise a value into a 16-bit plane with the given offset and scale.
fn quantise(v: f64, offset: f64, scale: f64) -> u16 {
    if scale <= 0.0 {
        return 0;
    }
    ((v - offset) / scale * 65_535.0).round().clamp(0.0, 65_535.0) as u16
}

/// A plane's (scale, offset) covering `[min, max]`.
///
/// SCAL stores both as 32-bit floats, and X-Plane decodes with exactly those
/// values. An offset like 55.36 degrees is only good to about 0.4 m in f32, so
/// quantising against the unrounded value would shift every point. Instead the
/// offset is rounded down to an f32 (keeping every value at or above it) and the
/// scale rounded up to one (keeping the maximum in range), and points are then
/// quantised against those exact f32 values.
fn plane_range(min: f64, max: f64) -> (f64, f64) {
    let mut offset = min as f32;
    if (offset as f64) > min {
        offset = offset.next_down();
    }
    // X-Plane decodes a point as raw / 65535 * scale + offset, so the scale
    // is the plane's full span (confirmed against Laminar's own DSFs, whose
    // heading plane has scale 360).
    let span = (max - offset as f64).max(1e-9);
    let mut scale = span as f32;
    if (scale as f64) + (offset as f64) < max {
        scale = scale.next_up();
    }
    (scale as f64, offset as f64)
}

/// The pool cell of a latitude or longitude.
fn cell_key(v: f64) -> i64 {
    (v / CELL_DEG).floor() as i64
}

/// The fixed plane (scale, offset) of a mesh tile's pool in `cell`: from the
/// cell's south or west corner to its far edge, as [`plane_range`] rounds
/// them. Other objects take planes from their own extent; a mesh tile's row
/// is snapped to this one (see [`snap_tile_centre`]) so it decodes exactly.
pub fn fixed_plane(cell: i64) -> (f64, f64) {
    plane_range(cell as f64 * CELL_DEG, (cell + 1) as f64 * CELL_DEG)
}

/// `v` moved to the nearest value the fixed plane of its cell holds
/// (`offset + k / 65535 * scale`, the way a reader decodes it), kept inside
/// the cell so the row is pooled where the snap assumed.
pub fn snap_to_plane(v: f64) -> f64 {
    let cell = cell_key(v);
    let (scale, offset) = fixed_plane(cell);
    let at = |k: f64| k / 65_535.0 * scale + offset;
    let mut k = ((v - offset) / scale * 65_535.0).round().clamp(0.0, 65_535.0);
    while cell_key(at(k)) < cell && k < 65_535.0 {
        k += 1.0;
    }
    while cell_key(at(k)) > cell && k > 0.0 {
        k -= 1.0;
    }
    at(k)
}

/// A mesh tile's centre `(lat, lon)` moved to the nearest values the fixed
/// planes of its pool cell hold (at most a few centimetres), so that the
/// DSF row decodes to exactly the centre the tile's vertices were made for.
pub fn snap_tile_centre(lat: f64, lon: f64) -> (f64, f64) {
    (snap_to_plane(lat), snap_to_plane(lon))
}

/// A cell's polygons in the units a pool takes whole: each polygon alone, or
/// all the polygons of a group together, at the place of the group's first
/// (see [`DrapedPolygon::group`]). A group with more points than a pool holds
/// cannot be kept whole, and its polygons are units of their own.
/// Form DSF polygon-pool units without leaving the watchdog idle while a tile
/// contains a very large number of draped polygons. Groups stay together when
/// they fit a pool; oversized groups are split into individual polygon units.
fn pool_units_with_progress<'a, F>(
    list: Vec<&'a DrapedPolygon>,
    progress: &mut F,
) -> Vec<Vec<&'a DrapedPolygon>>
where
    F: FnMut(&str),
{
    let total = list.len();
    let mut units: Vec<Vec<&DrapedPolygon>> = Vec::with_capacity(list.len());
    let mut of_group: HashMap<u32, usize> = HashMap::new();
    for (index, p) in list.into_iter().enumerate() {
        if index % 2048 == 0 {
            progress(&format!("DSF polygon pools: grouping features {}/{}", index + 1, total));
        }
        match p.group {
            Some(g) => match of_group.get(&g) {
                Some(&u) => units[u].push(p),
                None => {
                    of_group.insert(g, units.len());
                    units.push(vec![p]);
                }
            },
            None => units.push(vec![p]),
        }
    }
    let unit_count = units.len();
    let mut split_units = Vec::with_capacity(units.len());
    for (index, unit) in units.into_iter().enumerate() {
        if index % 2048 == 0 {
            progress(&format!("DSF polygon pools: sizing grouped units {}/{}", index + 1, unit_count));
        }
        if unit.len() > 1 && unit_points(&unit) > 65_535 {
            split_units.extend(unit.into_iter().map(|p| vec![p]));
        } else {
            split_units.push(unit);
        }
    }
    split_units
}

/// The points of the polygons of a unit.
fn unit_points(unit: &[&DrapedPolygon]) -> usize {
    unit.iter().map(|p| p.points.len()).sum()
}

/// Select a definition (object or polygon) for the commands that follow.
fn push_def(cmds: &mut Vec<u8>, def: usize) {
    if def <= u8::MAX as usize {
        cmds.push(3);
        cmds.push(def as u8);
    } else if def <= u16::MAX as usize {
        cmds.push(4);
        cmds.extend_from_slice(&(def as u16).to_le_bytes());
    } else {
        cmds.push(5);
        cmds.extend_from_slice(&(def as u32).to_le_bytes());
    }
}

/// Build one DSF tile's bytes.
pub fn build_tile(
    south: i32,
    west: i32,
    objects: &[String],
    placements: &[Placement],
    polygon_defs: &[String],
    polygons: &[DrapedPolygon],
    agent: &str,
) -> Vec<u8> {
    build_tile_with_mesh_tiles(south, west, objects, placements, &[], polygon_defs, polygons, agent)
}

/// Build one DSF tile's bytes with `mesh_tiles` too: the rows of projected
/// mesh tiles (see `meshtiles`), already snapped to their pool cell's fixed
/// plane by [`snap_tile_centre`] so they decode exactly. Each cell's tile
/// rows take pools of their own on the fixed planes, after the other ground
/// pools; every other row is written as without them.
#[allow(clippy::too_many_arguments)]
pub fn build_tile_with_mesh_tiles(
    south: i32,
    west: i32,
    objects: &[String],
    placements: &[Placement],
    mesh_tiles: &[Placement],
    polygon_defs: &[String],
    polygons: &[DrapedPolygon],
    agent: &str,
) -> Vec<u8> {
    build_tile_with_mesh_tiles_progress(
        south, west, objects, placements, mesh_tiles, polygon_defs, polygons, agent, &mut |_| {},
    )
}

#[allow(clippy::too_many_arguments)]
fn build_tile_with_mesh_tiles_progress<F>(
    south: i32,
    west: i32,
    objects: &[String],
    placements: &[Placement],
    mesh_tiles: &[Placement],
    polygon_defs: &[String],
    polygons: &[DrapedPolygon],
    agent: &str,
    progress: &mut F,
) -> Vec<u8>
where
    F: FnMut(&str),
{
    // Join open line features whose end vertices coincide. Do this before
    // partitioning into DSF point pools so a shared node is represented once
    // inside one line range, rather than as two visually touching features.
    // Only equal .lin definitions may be joined: otherwise their textures
    // (and therefore their appearance) could change along the merged path.
    progress(&format!("DSF tile {south:+03}{west:+04}: merging coincident line fragments"));
    let joined_line_polygons = merge_coincident_line_paths_with_progress(polygons, progress);
    let polygons = joined_line_polygons.as_slice();

    // Group placements into cells, then each cell into chunks of at most
    // 65 535 points (the pool index limit). A chunk's placements on the
    // ground and its placements with a height (a fourth plane) take a pool
    // each, both on the chunk's longitude and latitude planes, so a height
    // moves no placement sideways: a stack stays one above the other.
    let mut cells: BTreeMap<(i64, i64), Vec<Placement>> = BTreeMap::new();
    for (index, p) in placements.iter().enumerate() {
        if index % 4096 == 0 {
            progress(&format!("DSF tile {south:+03}{west:+04}: grouping placements {}/{}", index + 1, placements.len()));
        }
        let key = ((p.lat / CELL_DEG).floor() as i64, (p.lon / CELL_DEG).floor() as i64);
        cells.entry(key).or_default().push(*p);
    }
    // A pool's placements and its longitude and latitude planes.
    type Pool = (Vec<Placement>, (f64, f64), (f64, f64));
    let (mut ground, mut lifted): (Vec<Pool>, Vec<Pool>) = (Vec::new(), Vec::new());
    let placement_cell_count = cells.len();
    for (cell_index, (_, mut list)) in cells.into_iter().enumerate() {
        if cell_index % 32 == 0 {
            progress(&format!("DSF tile {south:+03}{west:+04}: preparing placement cell {}/{}", cell_index + 1, placement_cell_count));
        }
        // Sorting by object lets commands place runs of the same object.
        list.sort_by_key(|p| p.object);
        for chunk in list.chunks(65_535) {
            let (mut lat0, mut lat1, mut lon0, mut lon1) = (f64::MAX, f64::MIN, f64::MAX, f64::MIN);
            for p in chunk {
                lat0 = lat0.min(p.lat);
                lat1 = lat1.max(p.lat);
                lon0 = lon0.min(p.lon);
                lon1 = lon1.max(p.lon);
            }
            let (lon, lat) = (plane_range(lon0, lon1), plane_range(lat0, lat1));
            let (up, down): (Vec<Placement>, Vec<Placement>) = chunk.iter().partition(|p| p.height.is_some());
            if !down.is_empty() {
                ground.push((down, lon, lat));
            }
            if !up.is_empty() {
                lifted.push((up, lon, lat));
            }
        }
    }
    // The mesh tiles' rows: per cell, on the cell's fixed planes (their
    // centres are snapped to them), on the ground.
    let mut tile_cells: BTreeMap<(i64, i64), Vec<Placement>> = BTreeMap::new();
    for (index, p) in mesh_tiles.iter().enumerate() {
        if index % 4096 == 0 {
            progress(&format!("DSF tile {south:+03}{west:+04}: grouping projected mesh rows {}/{}", index + 1, mesh_tiles.len()));
        }
        tile_cells.entry((cell_key(p.lat), cell_key(p.lon))).or_default().push(Placement { height: None, ..*p });
    }
    let mesh_cell_count = tile_cells.len();
    for (cell_index, ((lat_cell, lon_cell), mut list)) in tile_cells.into_iter().enumerate() {
        if cell_index % 32 == 0 {
            progress(&format!("DSF tile {south:+03}{west:+04}: preparing projected-mesh cell {}/{}", cell_index + 1, mesh_cell_count));
        }
        list.sort_by_key(|p| p.object);
        for chunk in list.chunks(65_535) {
            ground.push((chunk.to_vec(), fixed_plane(lon_cell), fixed_plane(lat_cell)));
        }
    }

    let props: Vec<String> = [
        ("sim/west", west.to_string()),
        ("sim/east", (west + 1).to_string()),
        ("sim/south", south.to_string()),
        ("sim/north", (south + 1).to_string()),
        ("sim/planet", "earth".to_string()),
        ("sim/overlay", "1".to_string()),
        ("sim/creation_agent", agent.to_string()),
        // Draw every object regardless of the user's object density setting.
        ("sim/require_object", "1/0".to_string()),
    ]
    .into_iter()
    .flat_map(|(k, v)| [k.to_string(), v])
    .collect();

    let head = atom(b"HEAD", &atom(b"PROP", &string_table(&props)));
    let mut defn = Vec::new();
    defn.extend(atom(b"TERT", &[]));
    defn.extend(atom(b"OBJT", &string_table(objects)));
    defn.extend(atom(b"POLY", &string_table(polygon_defs)));
    defn.extend(atom(b"NETW", &[]));
    defn.extend(atom(b"DEMN", &[]));
    let defn = atom(b"DEFN", &defn);

    let mut geod = Vec::new();
    let mut cmds = Vec::new();
    // The ground pools first, then the pools with a height.
    for (pool_index, (pool, lon, lat)) in ground.iter().chain(&lifted).enumerate() {
        if pool_index % 32 == 0 {
            progress(&format!("DSF tile {south:+03}{west:+04}: encoding object pool {}/{}", pool_index + 1, ground.len() + lifted.len()));
        }
        let mut planes = vec![*lon, *lat, (360.0, 0.0)];
        if pool_index >= ground.len() {
            if pool_index == ground.len() {
                // The heights of every object row from here on.
                cmds.extend_from_slice(&ABOVE_GROUND);
            }
            // A height may be negative (an object lifted more than it
            // should be is let down); the plane's offset covers it.
            let (h0, h1) = pool.iter().filter_map(|p| p.height).fold((f64::MAX, f64::MIN), |(a, b), h| (a.min(h), b.max(h)));
            planes.push(plane_range(h0, h1));
        }
        let mut data = Vec::with_capacity(5 + (pool.len() * 2 + 1) * planes.len());
        data.extend_from_slice(&(pool.len() as u32).to_le_bytes());
        data.push(planes.len() as u8);
        for (k, &(scale, offset)) in planes.iter().enumerate() {
            data.push(0); // raw encoding
            for p in pool {
                let v = match k {
                    0 => p.lon,
                    1 => p.lat,
                    2 => p.heading.rem_euclid(360.0),
                    _ => p.height.unwrap_or(0.0),
                };
                data.extend_from_slice(&quantise(v, offset, scale).to_le_bytes());
            }
        }
        geod.extend(atom(b"POOL", &data));
        let mut scal = Vec::with_capacity(8 * planes.len());
        for &(scale, offset) in &planes {
            scal.extend_from_slice(&(scale as f32).to_le_bytes());
            scal.extend_from_slice(&(offset as f32).to_le_bytes());
        }
        geod.extend(atom(b"SCAL", &scal));

        // Select the pool, then place runs of the same object with ranges.
        cmds.push(1);
        cmds.extend_from_slice(&(pool_index as u16).to_le_bytes());
        let mut i = 0;
        while i < pool.len() {
            if i % 4096 == 0 {
                progress(&format!("DSF tile {south:+03}{west:+04}: writing object commands for pool {} at placement {}/{}", pool_index + 1, i + 1, pool.len()));
            }
            let obj = pool[i].object;
            let mut j = i;
            while j < pool.len() && pool[j].object == obj {
                j += 1;
            }
            if obj <= u8::MAX as usize {
                cmds.push(3);
                cmds.push(obj as u8);
            } else if obj <= u16::MAX as usize {
                cmds.push(4);
                cmds.extend_from_slice(&(obj as u16).to_le_bytes());
            } else {
                cmds.push(5);
                cmds.extend_from_slice(&(obj as u32).to_le_bytes());
            }
            cmds.push(8); // object range: first, last + 1
            cmds.extend_from_slice(&(i as u16).to_le_bytes());
            cmds.extend_from_slice(&(j as u16).to_le_bytes());
            i = j;
        }
    }
    // Draped polygons: pools of (lon, lat, s, t), one polygon range each, with
    // parameter 65535 meaning explicit texture coordinates (as X-Plane's own
    // scenery does). The rows keep the caller's priority order, but that order
    // does not decide what lies above what: X-Plane draws definitions that
    // share a layer group and offset in an order of its own (it changed between
    // two builds with identical rows), so overlapping pieces that must stack
    // carry distinct offsets in their .pol (`decals::tier_decals`).
    let mut poly_cells: BTreeMap<(i64, i64), Vec<&DrapedPolygon>> = BTreeMap::new();
    let mut line_cells: BTreeMap<(i64, i64, bool), Vec<&DrapedPolygon>> = BTreeMap::new();
    // The cell of each group: that of its first polygon (see `DrapedPolygon::group`).
    let mut group_cell: HashMap<u32, (i64, i64)> = HashMap::new();
    for (index, p) in polygons.iter().enumerate() {
        if index % 4096 == 0 {
            progress(&format!("DSF tile {south:+03}{west:+04}: grouping draped features {}/{}", index + 1, polygons.len()));
        }
        let need = if p.line.is_some() { 2 } else { 3 };
        if p.points.len() < need || p.def >= polygon_defs.len() {
            continue;
        }
        let (lon, lat) = (p.points[0].0, p.points[0].1);
        let own = ((lat / CELL_DEG).floor() as i64, (lon / CELL_DEG).floor() as i64);
        let key = match p.group {
            Some(g) if p.line.is_none() => *group_cell.entry(g).or_insert(own),
            _ => own,
        };
        if p.line.is_some() {
            let curved = p.line_controls.as_ref().is_some_and(|controls| controls.len() == p.points.len());
            line_cells.entry((key.0, key.1, curved)).or_default().push(p);
        } else {
            poly_cells.entry(key).or_default().push(p);
        }
    }
    let mut pool_index = ground.len() + lifted.len();
    let polygon_cell_count = poly_cells.len();
    for (cell_index, (_, list)) in poly_cells.into_iter().enumerate() {
        if cell_index % 16 == 0 {
            progress(&format!("DSF tile {south:+03}{west:+04}: encoding polygon cell {}/{}", cell_index + 1, polygon_cell_count));
        }
        let units = pool_units_with_progress(list, progress);
        let mut start = 0;
        let mut pool_chunks = 0usize;
        while start < units.len() {
            if pool_chunks % 64 == 0 {
                progress(&format!("DSF tile {south:+03}{west:+04}: packing polygon cell {} pool chunk {} (unit {}/{})", cell_index + 1, pool_chunks + 1, start + 1, units.len()));
            }
            // Fill a pool with whole units (a polygon, or a whole group), at most 65 535 points.
            let (mut end, mut n) = (start, 0usize);
            while end < units.len() && n + unit_points(&units[end]) <= 65_535 {
                if (end - start) % 2048 == 0 {
                    progress(&format!("DSF tile {south:+03}{west:+04}: sizing polygon pool chunk {} at unit {}/{}", pool_chunks + 1, end + 1, units.len()));
                }
                n += unit_points(&units[end]);
                end += 1;
            }
            if end == start {
                start += 1; // a single polygon too large for any pool
                continue;
            }
            let chunk: Vec<&DrapedPolygon> = units[start..end].iter().flatten().copied().collect();
            let pts: Vec<(f64, f64, f64, f64)> = chunk.iter().flat_map(|p| p.points.iter().copied()).collect();
            let range = |f: fn(&(f64, f64, f64, f64)) -> f64| {
                let (a, b) = pts.iter().map(f).fold((f64::MAX, f64::MIN), |(a, b), x| (a.min(x), b.max(x)));
                plane_range(a, b)
            };
            let planes = [range(|q| q.0), range(|q| q.1), range(|q| q.2), range(|q| q.3)];
            let mut data = Vec::with_capacity(5 + pts.len() * 8 + 4);
            data.extend_from_slice(&(pts.len() as u32).to_le_bytes());
            data.push(4); // planes
            for (k, &(scale, offset)) in planes.iter().enumerate() {
                data.push(0); // raw encoding
                for q in &pts {
                    let v = match k {
                        0 => q.0,
                        1 => q.1,
                        2 => q.2,
                        _ => q.3,
                    };
                    data.extend_from_slice(&quantise(v, offset, scale).to_le_bytes());
                }
            }
            geod.extend(atom(b"POOL", &data));
            let mut scal = Vec::with_capacity(32);
            for (scale, offset) in planes {
                scal.extend_from_slice(&(scale as f32).to_le_bytes());
                scal.extend_from_slice(&(offset as f32).to_le_bytes());
            }
            geod.extend(atom(b"SCAL", &scal));
            cmds.push(1);
            cmds.extend_from_slice(&(pool_index as u16).to_le_bytes());
            let (mut current, mut first) = (usize::MAX, 0usize);
            for p in chunk {
                if p.def != current {
                    push_def(&mut cmds, p.def);
                    current = p.def;
                }
                let last = first + p.points.len();
                cmds.push(13); // polygon range: parameter, first, last + 1
                cmds.extend_from_slice(&65_535u16.to_le_bytes());
                cmds.extend_from_slice(&(first as u16).to_le_bytes());
                cmds.extend_from_slice(&(last as u16).to_le_bytes());
                first = last;
            }
            pool_index += 1;
            pool_chunks += 1;
            start = end;
        }
    }
    // Painted lines (library .lin definitions). Straight lines use the compact
    // two-plane (lon, lat) pool. Curved lines use four planes (lon, lat,
    // control lon, control lat), which X-Plane interprets as Bezier nodes.
    // Keep straight and curved features in separate pools: a two-plane pool
    // must never be mixed with Bezier rows.
    let line_cell_count = line_cells.len();
    for (cell_index, ((_, _, curved), list)) in line_cells.into_iter().enumerate() {
        if cell_index % 16 == 0 {
            progress(&format!("DSF tile {south:+03}{west:+04}: encoding painted-line cell {}/{}", cell_index + 1, line_cell_count));
        }
        let mut start = 0;
        let mut pool_chunks = 0usize;
        while start < list.len() {
            if pool_chunks % 64 == 0 {
                progress(&format!("DSF tile {south:+03}{west:+04}: packing painted-line cell {} pool chunk {} (feature {}/{})", cell_index + 1, pool_chunks + 1, start + 1, list.len()));
            }
            let (mut end, mut n) = (start, 0usize);
            while end < list.len() && n + list[end].points.len() <= 65_535 {
                if (end - start) % 2048 == 0 {
                    progress(&format!("DSF tile {south:+03}{west:+04}: sizing painted-line pool chunk {} at feature {}/{}", pool_chunks + 1, end + 1, list.len()));
                }
                n += list[end].points.len();
                end += 1;
            }
            if end == start {
                start += 1;
                continue;
            }
            let chunk = &list[start..end];
            let mut pts: Vec<[f64; 4]> = Vec::with_capacity(n);
            for p in chunk {
                for (i, point) in p.points.iter().enumerate() {
                    let control = if curved {
                        p.line_controls.as_ref()
                            .and_then(|controls| controls.get(i))
                            .copied()
                            .unwrap_or(LonLat { longitude: point.0, latitude: point.1 })
                    } else {
                        LonLat { longitude: point.0, latitude: point.1 }
                    };
                    // X-Plane's official .lin order is (lon, lat, control lon,
                    // control lat). Name the point coordinates here too, so
                    // neither the source tuple nor the handle can be read in
                    // latitude/longitude order by accident.
                    let anchor = LonLat { longitude: point.0, latitude: point.1 };
                    pts.push([anchor.longitude, anchor.latitude, control.longitude, control.latitude]);
                }
            }
            let plane_count = if curved { 4 } else { 2 };
            let range = |plane: usize| {
                let (a, b) = pts.iter().map(|point| point[plane])
                    .fold((f64::MAX, f64::MIN), |(a, b), value| (a.min(value), b.max(value)));
                plane_range(a, b)
            };
            let planes: Vec<(f64, f64)> = (0..plane_count).map(range).collect();
            let mut data = Vec::with_capacity(5 + pts.len() * plane_count * 2);
            data.extend_from_slice(&(pts.len() as u32).to_le_bytes());
            data.push(plane_count as u8);
            for (k, &(scale, offset)) in planes.iter().enumerate() {
                data.push(0); // raw encoding
                for point in &pts {
                    data.extend_from_slice(&quantise(point[k], offset, scale).to_le_bytes());
                }
            }
            geod.extend(atom(b"POOL", &data));
            let mut scal = Vec::with_capacity(plane_count * 8);
            for (scale, offset) in planes {
                scal.extend_from_slice(&(scale as f32).to_le_bytes());
                scal.extend_from_slice(&(offset as f32).to_le_bytes());
            }
            geod.extend(atom(b"SCAL", &scal));
            cmds.push(1);
            cmds.extend_from_slice(&(pool_index as u16).to_le_bytes());
            let (mut current, mut first) = (usize::MAX, 0usize);
            for p in chunk {
                if p.def != current {
                    push_def(&mut cmds, p.def);
                    current = p.def;
                }
                let last = first + p.points.len();
                cmds.push(13); // line range: open/closed parameter, first, last + 1
                cmds.extend_from_slice(&u16::from(p.line == Some(true)).to_le_bytes());
                cmds.extend_from_slice(&(first as u16).to_le_bytes());
                cmds.extend_from_slice(&(last as u16).to_le_bytes());
                first = last;
            }
            pool_index += 1;
            pool_chunks += 1;
            start = end;
        }
    }
    let geod = atom(b"GEOD", &geod);
    let dems = atom(b"DEMS", &[]);
    let cmds = atom(b"CMDS", &cmds);

    let mut out = Vec::new();
    out.extend_from_slice(b"XPLNEDSF");
    out.extend_from_slice(&1u32.to_le_bytes());
    for part in [head, defn, geod, dems, cmds] {
        out.extend_from_slice(&part);
    }
    let digest = Md5::digest(&out);
    out.extend_from_slice(&digest);
    out
}

/// Split placements, mesh tile rows (see [`build_tile_with_mesh_tiles`]) and
/// draped polygons by tile and build every tile, returning `(relative path,
/// bytes)`. A polygon goes to its first point's tile (a group of polygons, see
/// [`DrapedPolygon::group`], to its first polygon's).
pub fn build_tiles(
    objects: &[String],
    placements: &[Placement],
    mesh_tiles: &[Placement],
    polygon_defs: &[String],
    polygons: &[DrapedPolygon],
    agent: &str,
) -> Vec<(PathBuf, Vec<u8>)> {
    build_tiles_with_progress(objects, placements, mesh_tiles, polygon_defs, polygons, agent, |_| {})
}

/// Build and encode DSF tiles while reporting meaningful sub-stage progress.
/// The old `build_tiles` API remains available for tests and callers that do
/// not need progress. Production object conversion uses this variant so a
/// large BGL does not look idle while millions of point/feature pairs are
/// assigned to tiles or a dense tile is being encoded.
pub fn build_tiles_with_progress<F>(
    objects: &[String],
    placements: &[Placement],
    mesh_tiles: &[Placement],
    polygon_defs: &[String],
    polygons: &[DrapedPolygon],
    agent: &str,
    mut progress: F,
) -> Vec<(PathBuf, Vec<u8>)>
where
    F: FnMut(&str),
{
    type TileContent = (Vec<Placement>, Vec<Placement>, Vec<DrapedPolygon>);
    let mut by_tile: BTreeMap<(i32, i32), TileContent> = BTreeMap::new();
    progress(&format!("DSF tile indexing: assigning {} object placements", placements.len()));
    for (index, p) in placements.iter().enumerate() {
        if index % 4096 == 0 {
            progress(&format!("DSF tile indexing: object placements {}/{}", index + 1, placements.len()));
        }
        if p.lat.is_finite() && p.lon.is_finite() && p.object < objects.len() {
            by_tile.entry(tile_of(p.lat, p.lon)).or_default().0.push(*p);
        }
    }
    progress(&format!("DSF tile indexing: assigning {} projected-mesh rows", mesh_tiles.len()));
    for (index, p) in mesh_tiles.iter().enumerate() {
        if index % 4096 == 0 {
            progress(&format!("DSF tile indexing: projected-mesh rows {}/{}", index + 1, mesh_tiles.len()));
        }
        if p.lat.is_finite() && p.lon.is_finite() && p.object < objects.len() {
            by_tile.entry(tile_of(p.lat, p.lon)).or_default().1.push(*p);
        }
    }
    // A group goes to the tile of its first polygon, so it is written in one file.
    let mut group_tile: HashMap<u32, (i32, i32)> = HashMap::new();
    progress(&format!("DSF tile indexing: assigning {} draped features", polygons.len()));
    for (index, p) in polygons.iter().enumerate() {
        if index % 2048 == 0 {
            progress(&format!("DSF tile indexing: draped features {}/{}", index + 1, polygons.len()));
        }
        if let Some(&(lon, lat, _, _)) = p.points.first() {
            if lat.is_finite() && lon.is_finite() && p.def < polygon_defs.len() {
                let own = tile_of(lat, lon);
                let tile = match p.group {
                    Some(g) => *group_tile.entry(g).or_insert(own),
                    None => own,
                };
                by_tile.entry(tile).or_default().2.push(p.clone());
            }
        }
    }
    let total_tiles = by_tile.len();
    progress(&format!("DSF tile indexing complete: {total_tiles} tile(s) ready; encoding begins"));
    let mut output = Vec::with_capacity(total_tiles);
    for (tile_index, ((s, w), (pl, mt, po))) in by_tile.into_iter().enumerate() {
        progress(&format!(
            "DSF tile {}/{} ({s:+03}{w:+04}): encoding {} object placement(s), {} mesh row(s), {} draped feature(s)",
            tile_index + 1, total_tiles, pl.len(), mt.len(), po.len(),
        ));
        let bytes = build_tile_with_mesh_tiles_progress(
            s, w, objects, &pl, &mt, polygon_defs, &po, agent, &mut |stage| progress(stage),
        );
        let path = tile_path(s, w);
        progress(&format!("DSF tile {}/{} ({s:+03}{w:+04}): encoded {} byte(s)", tile_index + 1, total_tiles, bytes.len()));
        output.push((path, bytes));
    }
    output
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A minimal DSF reader for tests: the atoms it finds and the placements
    /// it decodes, so the writer is checked against the format, not itself.
    pub(crate) struct Parsed {
        pub props: Vec<(String, String)>,
        pub objects: Vec<String>,
        pub placements: Vec<(f64, f64, f64, usize)>,
        /// Each placement's height above the ground, `None` on the ground.
        pub heights: Vec<Option<f64>>,
        /// The plane count of each point pool, in pool order.
        pub pool_planes: Vec<usize>,
        /// How many comments switch object heights to above the ground.
        pub agl_switches: usize,
        pub polygon_defs: Vec<String>,
        /// (definition, parameter, points as plane values)
        pub polygons: Vec<(usize, u16, Vec<Vec<f64>>)>,
    }

    fn atoms(data: &[u8]) -> Vec<([u8; 4], &[u8])> {
        let mut out = Vec::new();
        let mut pos = 0;
        while pos + 8 <= data.len() {
            let id = [data[pos + 3], data[pos + 2], data[pos + 1], data[pos]];
            let len = u32::from_le_bytes([data[pos + 4], data[pos + 5], data[pos + 6], data[pos + 7]]) as usize;
            assert!(len >= 8 && pos + len <= data.len(), "atom length out of range");
            out.push((id, &data[pos + 8..pos + len]));
            pos += len;
        }
        assert_eq!(pos, data.len(), "atoms must tile their parent exactly");
        out
    }

    fn strings(b: &[u8]) -> Vec<String> {
        b.split(|&c| c == 0)
            .filter(|s| !s.is_empty())
            .map(|s| String::from_utf8_lossy(s).to_string())
            .collect()
    }

    pub(crate) fn parse(file: &[u8]) -> Parsed {
        assert_eq!(&file[..8], b"XPLNEDSF");
        let body = &file[12..file.len() - 16];
        let digest = Md5::digest(&file[..file.len() - 16]);
        assert_eq!(&file[file.len() - 16..], digest.as_slice(), "MD5 footer");
        let top = atoms(body);
        let find = |id: &[u8; 4]| top.iter().find(|(i, _)| i == id).map(|(_, b)| *b).unwrap();
        let prop = atoms(find(b"HEAD"))[0].1;
        let kv = strings(prop);
        let props = kv.chunks(2).map(|c| (c[0].clone(), c[1].clone())).collect();
        let defn = atoms(find(b"DEFN"));
        let objects = strings(defn.iter().find(|(i, _)| i == b"OBJT").unwrap().1);
        let polygon_defs = strings(defn.iter().find(|(i, _)| i == b"POLY").unwrap().1);
        let geod = atoms(find(b"GEOD"));
        let mut pools: Vec<Vec<Vec<f64>>> = Vec::new();
        let mut raw_pools: Vec<(usize, Vec<Vec<u16>>)> = Vec::new();
        let mut pool_planes = Vec::new();
        for (id, b) in &geod {
            if id == b"POOL" {
                let n = u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize;
                let planes = b[4] as usize;
                pool_planes.push(planes);
                let mut at = 5;
                let mut vals = Vec::new();
                for _ in 0..planes {
                    assert_eq!(b[at], 0, "raw encoding");
                    at += 1;
                    vals.push((0..n).map(|k| u16::from_le_bytes([b[at + 2 * k], b[at + 2 * k + 1]])).collect());
                    at += 2 * n;
                }
                raw_pools.push((n, vals));
            } else if id == b"SCAL" {
                let (n, vals) = raw_pools.last().unwrap();
                let f = |k: usize| f32::from_le_bytes([b[4 * k], b[4 * k + 1], b[4 * k + 2], b[4 * k + 3]]) as f64;
                pools.push(
                    (0..*n)
                        .map(|i| (0..vals.len()).map(|k| vals[k][i] as f64 / 65_535.0 * f(2 * k) + f(2 * k + 1)).collect())
                        .collect(),
                );
            }
        }
        let cmds = find(b"CMDS");
        let (mut pool, mut def, mut at) = (0usize, 0usize, 0usize);
        let mut placements = Vec::new();
        let mut heights = Vec::new();
        let mut polygons = Vec::new();
        // Heights of 4-plane object rows are above sea level until a comment
        // switches them to above the ground (as X-Plane reads them).
        let (mut agl, mut agl_switches) = (false, 0usize);
        while at < cmds.len() {
            match cmds[at] {
                1 => {
                    pool = u16::from_le_bytes([cmds[at + 1], cmds[at + 2]]) as usize;
                    at += 3;
                }
                3 => {
                    def = cmds[at + 1] as usize;
                    at += 2;
                }
                4 => {
                    def = u16::from_le_bytes([cmds[at + 1], cmds[at + 2]]) as usize;
                    at += 3;
                }
                5 => {
                    def = u32::from_le_bytes([cmds[at + 1], cmds[at + 2], cmds[at + 3], cmds[at + 4]]) as usize;
                    at += 5;
                }
                13 => {
                    let param = u16::from_le_bytes([cmds[at + 1], cmds[at + 2]]);
                    let a = u16::from_le_bytes([cmds[at + 3], cmds[at + 4]]) as usize;
                    let b = u16::from_le_bytes([cmds[at + 5], cmds[at + 6]]) as usize;
                    polygons.push((def, param, pools[pool][a..b].to_vec()));
                    at += 7;
                }
                8 => {
                    let a = u16::from_le_bytes([cmds[at + 1], cmds[at + 2]]) as usize;
                    let b = u16::from_le_bytes([cmds[at + 3], cmds[at + 4]]) as usize;
                    for p in &pools[pool][a..b] {
                        placements.push((p[1], p[0], p[2], def));
                        heights.push(match p.len() {
                            3 => None,
                            4 => {
                                assert!(agl, "a height row above sea level");
                                Some(p[3])
                            }
                            n => panic!("an object pool of {n} planes"),
                        });
                    }
                    at += 5;
                }
                32 => {
                    // A comment: its length, then a 16-bit type; type 2 with a
                    // 32-bit value sets the height datum (1: above the ground).
                    let len = cmds[at + 1] as usize;
                    let body = &cmds[at + 2..at + 2 + len];
                    if u16::from_le_bytes([body[0], body[1]]) == 2 && len == 6 {
                        agl = i32::from_le_bytes([body[2], body[3], body[4], body[5]]) == 1;
                        agl_switches += usize::from(agl);
                    }
                    at += 2 + len;
                }
                other => panic!("unexpected command {other}"),
            }
        }
        Parsed {
            props,
            objects,
            placements,
            heights,
            pool_planes,
            agl_switches,
            polygon_defs,
            polygons,
        }
    }

    #[test]
    fn round_trips_draped_polygons_with_texture_coordinates() {
        let defs = vec!["objects/decals/a.pol".to_string()];
        let square = DrapedPolygon {
            def: 0,
            points: vec![
                (-87.9, 41.97, 0.0, 1.0),
                (-87.8999, 41.97, 10.0, 1.0),
                (-87.8999, 41.97004, 10.0, 0.125),
                (-87.9, 41.97004, 0.0, 0.125),
            ],
            line: None,
            line_controls: None,
            group: None,
        };
        let parsed = parse(&build_tile(41, -88, &[], &[], &defs, std::slice::from_ref(&square), "test"));
        assert_eq!(parsed.polygon_defs, defs);
        assert_eq!(parsed.polygons.len(), 1);
        let (def, param, pts) = &parsed.polygons[0];
        assert_eq!((*def, *param), (0, 65_535), "explicit texture coordinates");
        assert_eq!(pts.len(), 4);
        for (got, want) in pts.iter().zip(&square.points) {
            assert!((got[0] - want.0).abs() < 1e-6 && (got[1] - want.1).abs() < 1e-6, "{got:?}");
            assert!((got[2] - want.2).abs() < 1e-3 && (got[3] - want.3).abs() < 1e-3, "{got:?} vs {want:?}");
        }
        let tiles = build_tiles(&[], &[], &[], &defs, &[square], "test");
        assert_eq!(tiles.len(), 1, "a tile holding only polygons is still written");
    }

    #[test]
    fn build_tiles_with_progress_reports_indexing_merge_and_tile_completion() {
        let objects = vec!["objects/test.obj".to_string()];
        let placements = vec![Placement {
            lat: 22.3,
            lon: 113.9,
            heading: 90.0,
            object: 0,
            height: None,
        }];
        let defs = vec!["objects/ground.pol".to_string()];
        let polygon = DrapedPolygon {
            def: 0,
            points: vec![
                (113.9000, 22.3000, 0.0, 0.0),
                (113.9001, 22.3000, 1.0, 0.0),
                (113.9001, 22.3001, 1.0, 1.0),
            ],
            line: None,
            line_controls: None,
            group: None,
        };
        let mut stages = Vec::new();
        let tiles = build_tiles_with_progress(
            &objects,
            &placements,
            &[],
            &defs,
            &[polygon],
            "test",
            |stage| stages.push(stage.to_string()),
        );
        assert_eq!(tiles.len(), 1);
        assert!(stages.iter().any(|stage| stage.contains("DSF tile indexing")), "{stages:?}");
        assert!(stages.iter().any(|stage| stage.contains("merging coincident line fragments")), "{stages:?}");
        assert!(stages.iter().any(|stage| stage.contains("encoded ")), "{stages:?}");
    }

    #[test]
    fn curved_line_round_trips_four_plane_bezier_handles() {
        let defs = vec!["objects/lines/curved.lin".to_string()];
        let points = vec![(55.3000, 25.2000, 0.0, 0.0), (55.3010, 25.2010, 0.0, 0.0), (55.3020, 25.2000, 0.0, 0.0)];
        let controls = vec![
            LonLat { longitude: 55.30025, latitude: 25.20045 },
            LonLat { longitude: 55.30125, latitude: 25.20045 },
            LonLat { longitude: 55.30225, latitude: 25.19955 },
        ];
        let curve = DrapedPolygon {
            def: 0,
            points: points.clone(),
            line: Some(false),
            line_controls: Some(controls.clone()),
            group: None,
        };
        let parsed = parse(&build_tile(25, 55, &[], &[], &defs, &[curve], "test"));
        assert_eq!(parsed.pool_planes, vec![4], "Bezier lines require lon/lat plus control lon/lat planes");
        assert_eq!(parsed.polygons.len(), 1);
        let row = &parsed.polygons[0];
        assert_eq!(row.2.len(), 3);
        for (i, point) in row.2.iter().enumerate() {
            assert_eq!(point.len(), 4);
            assert!((point[0] - points[i].0).abs() < 1e-5);
            assert!((point[1] - points[i].1).abs() < 1e-5);
            assert!((point[2] - controls[i].longitude).abs() < 1e-5);
            assert!((point[3] - controls[i].latitude).abs() < 1e-5);
            assert!(point[2] > 50.0 && point[3] < 30.0, "control planes must be longitude then latitude: {point:?}");
        }
    }

    #[test]
    fn coincident_open_straight_line_endpoints_merge_into_one_feature() {
        let defs = vec!["objects/lines/taxi.lin".to_string()];
        let pt = |lon: f64, lat: f64| (lon, lat, 0.0, 0.0);
        let a = DrapedPolygon {
            def: 0, points: vec![pt(113.9000, 22.3000), pt(113.9001, 22.3000)],
            line: Some(false), line_controls: None, group: None,
        };
        let b = DrapedPolygon {
            def: 0, points: vec![pt(113.9001, 22.3000), pt(113.9002, 22.3000)],
            line: Some(false), line_controls: None, group: None,
        };
        let joined = merge_coincident_line_paths(&[a, b]);
        assert_eq!(joined.len(), 1, "coincident line segments using the same definition should become one feature");
        assert_eq!(joined[0].points.len(), 3, "the shared vertex must occur once");
        assert_eq!(joined[0].points[1].0, 113.9001);
        let parsed = parse(&build_tile(22, 113, &[], &[], &defs, &joined, "test"));
        assert_eq!(parsed.polygons.len(), 1, "the DSF should contain one line command");
        assert_eq!(parsed.polygons[0].2.len(), 3);
    }

    #[test]
    fn lines_from_different_texture_definitions_are_never_joined() {
        let pt = |lon: f64, lat: f64| (lon, lat, 0.0, 0.0);
        let a = DrapedPolygon {
            def: 0,
            points: vec![pt(113.9000, 22.3000), pt(113.9001, 22.3000)],
            line: Some(false), line_controls: None, group: None,
        };
        let b = DrapedPolygon {
            def: 1,
            points: vec![pt(113.9001, 22.3000), pt(113.9002, 22.3001)],
            line: Some(false), line_controls: None, group: None,
        };
        let remaining = merge_coincident_line_paths(&[a, b]);
        assert_eq!(remaining.len(), 2,
            "coincident endpoints cannot connect when the source textures created distinct .lin definitions");
    }

    #[test]
    fn parallel_double_edge_lines_are_not_joined_across_the_lateral_gap() {
        let pt = |lon: f64, lat: f64| (lon, lat, 0.0, 0.0);
        let a = DrapedPolygon {
            def: 0,
            points: vec![pt(113.9000, 22.3000), pt(113.9001, 22.3000)],
            line: Some(false), line_controls: None, group: None,
        };
        let b = DrapedPolygon {
            def: 0,
            // Parallel rail approximately 11 cm north of the first one.
            points: vec![pt(113.9001, 22.300001), pt(113.9002, 22.300001)],
            line: Some(false), line_controls: None, group: None,
        };
        let remaining = merge_coincident_line_paths(&[a, b]);
        assert_eq!(remaining.len(), 2, "parallel double-edge strokes must remain separate despite the broader seam radius");
    }

    #[test]
    fn dead_end_segments_with_visible_export_seams_are_not_joined() {
        let pt = |lon: f64, lat: f64| (lon, lat, 0.0, 0.0);
        let segment = |a: (f64, f64), b: (f64, f64)| DrapedPolygon {
            def: 0,
            points: vec![pt(a.0, a.1), pt(b.0, b.1)],
            line: Some(false),
            line_controls: None,
            group: None,
        };
        // These source chunks are visibly separated (about 9 cm). They may
        // be independent dead ends and must not be forced into one feature.
        let a = segment((113.90000, 22.30000), (113.90010, 22.30000));
        let b = segment((113.90010 + 0.0000008, 22.30000), (113.90020, 22.30004));
        let c = segment((113.90020, 22.30004 + 0.0000007), (113.90030, 22.30010));
        let remaining = merge_coincident_line_paths(&[a, b, c]);
        assert_eq!(remaining.len(), 3, "visible gaps must remain independent open line features");
    }

    #[test]
    fn five_millimetre_dead_end_gap_is_not_reconnected() {
        let pt = |lon: f64, lat: f64| (lon, lat, 0.0, 0.0);
        let segment = |a: (f64, f64), b: (f64, f64)| DrapedPolygon {
            def: 0,
            points: vec![pt(a.0, a.1), pt(b.0, b.1)],
            line: Some(false),
            line_controls: None,
            group: None,
        };
        // 0.000000045 latitude degrees is approximately 5 mm. This is
        // visibly separated geometry, not floating-point endpoint noise.
        let a = segment((113.90000, 22.30000), (113.90010, 22.30000));
        let b = segment((113.90010, 22.300000045), (113.90020, 22.30000));
        let remaining = merge_coincident_line_paths(&[a, b]);
        assert_eq!(remaining.len(), 2, "even a small real dead-end gap must remain open");
    }

    #[test]
    fn coincident_bezier_endpoints_merge_with_wed_triple_for_split_handles() {
        let pt = |lon: f64| (lon, 22.3, 0.0, 0.0);
        // Each open cubic follows WED's endpoint notation:
        // start [anchor, outgoing], end [reflected incoming, anchor].
        let a = DrapedPolygon {
            def: 0,
            points: vec![pt(113.9000), pt(113.9000), pt(113.9001), pt(113.9001)],
            line: Some(false),
            line_controls: Some(vec![
                LonLat { longitude: 113.9000, latitude: 22.3 },
                LonLat { longitude: 113.90003, latitude: 22.3 },
                LonLat { longitude: 113.90012, latitude: 22.3 },
                LonLat { longitude: 113.9001, latitude: 22.3 },
            ]),
            group: None,
        };
        let b = DrapedPolygon {
            def: 0,
            points: vec![pt(113.9001), pt(113.9001), pt(113.9002), pt(113.9002)],
            line: Some(false),
            line_controls: Some(vec![
                LonLat { longitude: 113.9001, latitude: 22.3 },
                LonLat { longitude: 113.90012, latitude: 22.3 },
                LonLat { longitude: 113.90023, latitude: 22.3 },
                LonLat { longitude: 113.9002, latitude: 22.3 },
            ]),
            group: None,
        };
        let joined = merge_coincident_line_paths(&[a.clone(), b.clone()]);
        assert_eq!(joined.len(), 1);
        assert_eq!(joined[0].points.len(), 5, "compatible handles collapse to one normal node");
        assert_eq!(joined[0].points[0], joined[0].points[1]);
        assert_eq!(joined[0].points[3], joined[0].points[4]);
        assert_eq!(joined[0].line_controls.as_ref().unwrap().len(), 5);

        let mut broken = b;
        broken.line_controls.as_mut().unwrap()[1].longitude = 113.90015;
        let merged_split = merge_coincident_line_paths(&[a, broken]);
        assert_eq!(merged_split.len(), 1, "a broken handle is preserved in one joined feature");
        assert_eq!(merged_split[0].points.len(), 7, "open endpoints plus one split node use seven records");
        assert_eq!(merged_split[0].points[0], merged_split[0].points[1]);
        assert_eq!(merged_split[0].points[2].0, merged_split[0].points[3].0);
        assert_eq!(merged_split[0].points[3].0, merged_split[0].points[4].0);
        assert_eq!(merged_split[0].points[5], merged_split[0].points[6]);
        let controls = merged_split[0].line_controls.as_ref().unwrap();
        assert_eq!(controls.len(), 7);
        assert!((controls[2].longitude - 113.90012).abs() < 1e-10);
        assert!((controls[3].longitude - 113.9001).abs() < 1e-10);
        assert!((controls[4].longitude - 113.90015).abs() < 1e-10);

        // The line remains one 4-plane DSF command. Longitude is plane 0/2;
        // latitude is plane 1/3, including the three split-node records.
        let defs = vec!["objects/lines/split.lin".to_string()];
        let parsed = parse(&build_tile(22, 113, &[], &[], &defs, &merged_split, "test"));
        assert_eq!(parsed.polygons.len(), 1);
        let rows = &parsed.polygons[0].2;
        assert_eq!(rows.len(), 7);
        assert_eq!(parsed.pool_planes, vec![4]);
        assert!((rows[2][0] - rows[3][0]).abs() < 1e-8);
        assert!((rows[3][0] - rows[4][0]).abs() < 1e-8);
        assert!((rows[2][2] - 113.90012).abs() < 1e-6, "incoming handle remains in longitude plane");
        assert!((rows[3][2] - 113.9001).abs() < 1e-6, "split anchor remains in longitude plane");
        assert!((rows[4][2] - 113.90015).abs() < 1e-6, "outgoing handle remains in longitude plane");

        // A straight approach has no incoming handle, so the split node only
        // needs the anchor and outgoing-handle records.
        let straight = DrapedPolygon {
            def: 0,
            points: vec![pt(113.9000), pt(113.9001)],
            line: Some(false), line_controls: None, group: None,
        };
        let curved = DrapedPolygon {
            def: 0,
            points: vec![pt(113.9001), pt(113.9001), pt(113.9002), pt(113.9002)],
            line: Some(false),
            line_controls: Some(vec![
                LonLat { longitude: 113.9001, latitude: 22.3 },
                LonLat { longitude: 113.90015, latitude: 22.3 },
                LonLat { longitude: 113.90023, latitude: 22.3 },
                LonLat { longitude: 113.9002, latitude: 22.3 },
            ]),
            group: None,
        };
        let one_sided = merge_coincident_line_paths(&[straight, curved]);
        assert_eq!(one_sided.len(), 1);
        assert_eq!(one_sided[0].points.len(), 5, "one-sided split plus open end groups use five records");
        assert_eq!(one_sided[0].points[1].0, one_sided[0].points[2].0);
        assert_eq!(one_sided[0].line_controls.as_ref().unwrap().len(), 5);
    }

    #[test]
    fn coincident_bezier_endpoints_merge_when_one_source_path_is_reversed() {
        let pt = |lon: f64| (lon, 22.3, 0.0, 0.0);
        let a = DrapedPolygon {
            def: 0,
            points: vec![pt(113.9000), pt(113.9000), pt(113.9001), pt(113.9001)],
            line: Some(false),
            line_controls: Some(vec![
                LonLat { longitude: 113.9000, latitude: 22.3 },
                LonLat { longitude: 113.90003, latitude: 22.3 },
                LonLat { longitude: 113.90012, latitude: 22.3 },
                LonLat { longitude: 113.9001, latitude: 22.3 },
            ]),
            group: None,
        };
        let mut b = DrapedPolygon {
            def: 0,
            points: vec![pt(113.9001), pt(113.9001), pt(113.9002), pt(113.9002)],
            line: Some(false),
            line_controls: Some(vec![
                LonLat { longitude: 113.9001, latitude: 22.3 },
                LonLat { longitude: 113.90013, latitude: 22.3 },
                LonLat { longitude: 113.90023, latitude: 22.3 },
                LonLat { longitude: 113.9002, latitude: 22.3 },
            ]),
            group: None,
        };
        reverse_open_line(&mut b);
        let joined = merge_coincident_line_paths(&[a, b]);
        assert_eq!(joined.len(), 1, "source paths with opposite vertex order must still connect");
        assert_eq!(joined[0].points.len(), 7, "the asymmetric handles remain a WED split node after reversing the source path");
        assert!((joined[0].points[0].0 - 113.9000).abs() < 1e-10);
        assert!((joined[0].points[6].0 - 113.9002).abs() < 1e-10);
        assert_eq!(joined[0].line_controls.as_ref().unwrap().len(), 7);
    }

    #[test]
    fn line_polygons_round_trip_as_two_plane_rows_with_parameter_zero_or_one() {
        let defs = vec!["objects/decals/a.pol".to_string(), "lib/airport/lines/stand_safety.lin".to_string()];
        let pt = |lon: f64, lat: f64| (lon, lat, 0.0, 0.0);
        let open = DrapedPolygon {
            def: 1,
            points: vec![pt(55.3000, 25.2000), pt(55.3010, 25.2004)],
            line: Some(false),
            line_controls: None,
            group: None,
        };
        // Four points, the closing one not repeated.
        let ring = DrapedPolygon {
            def: 1,
            points: vec![pt(55.3100, 25.2100), pt(55.3110, 25.2100), pt(55.3110, 25.2110), pt(55.3100, 25.2110)],
            line: Some(true),
            line_controls: None,
            group: None,
        };
        let one_point = DrapedPolygon { def: 1, points: vec![pt(55.32, 25.21)], line: Some(false), line_controls: None, group: None };
        let pol = DrapedPolygon {
            def: 0,
            points: vec![(55.30, 25.20, 0.0, 0.0), (55.31, 25.20, 1.0, 0.0), (55.31, 25.21, 1.0, 1.0)],
            line: None,
            line_controls: None,
            group: None,
        };
        let all = [pol.clone(), open.clone(), ring.clone(), one_point];
        let parsed = parse(&build_tile(25, 55, &[], &[], &defs, &all, "test"));
        assert_eq!(parsed.polygon_defs, defs, "the line's definition is its library path");
        assert_eq!(parsed.pool_planes, vec![4, 2, 2], "the .pol pool keeps 4 planes; the lines take 2-plane pools");
        assert_eq!(parsed.polygons.len(), 3, "a one-point line is dropped");
        let by_param = |param: u16| parsed.polygons.iter().filter(move |p| p.1 == param).collect::<Vec<_>>();
        assert_eq!(by_param(65_535).len(), 1, "the .pol row keeps 65535");
        let open_row = by_param(0)[0];
        let ring_row = by_param(1)[0];
        assert_eq!((open_row.0, open_row.2.len()), (1, 2));
        assert_eq!((ring_row.0, ring_row.2.len()), (1, 4), "no repeated closing point");
        for (row, want) in [(open_row, &open), (ring_row, &ring)] {
            for (got, w) in row.2.iter().zip(&want.points) {
                assert_eq!(got.len(), 2);
                assert!((got[0] - w.0).abs() < 1e-5 && (got[1] - w.1).abs() < 1e-5, "{got:?} vs {w:?}");
            }
        }
        let tiles = build_tiles(&[], &[], &[], &defs, &[open], "test");
        assert_eq!(tiles.len(), 1, "a tile holding only a line is written");
    }

    /// A piece straddling the 0.05-degree cell line at longitude 55.05, and the
    /// two quads of its ring on its east and west edges: the east quad's first
    /// point lies in the next cell. `group` is set on all three.
    fn piece_and_quads(group: Option<u32>) -> Vec<DrapedPolygon> {
        let poly = |def: usize, points: Vec<(f64, f64, f64, f64)>| DrapedPolygon { def, points, line: None, line_controls: None, group };
        vec![
            poly(0, vec![(55.0495, 25.2210, 0.0, 0.0), (55.0505, 25.2210, 1.0, 0.0), (55.0505, 25.2212, 1.0, 1.0), (55.0495, 25.2212, 0.0, 1.0)]),
            poly(1, vec![(55.0505, 25.2210, 0.5, 1.0), (55.0510, 25.2210, 0.5, 0.0), (55.0510, 25.2212, 0.5, 0.0), (55.0505, 25.2212, 0.5, 1.0)]),
            poly(1, vec![(55.0495, 25.2212, 0.5, 1.0), (55.0490, 25.2212, 0.5, 0.0), (55.0490, 25.2210, 0.5, 0.0), (55.0495, 25.2210, 0.5, 1.0)]),
        ]
    }

    #[test]
    fn closed_curved_line_round_trips_without_repeated_seam_anchor() {
        let defs = vec!["lib/airport/lines/annular_marking.lin".to_string()];
        let seam = (55.3000, 25.2000, 0.0, 0.0);
        let anchors = vec![
            seam,
            seam,
            seam,
            (55.3010, 25.2010, 0.0, 0.0),
            (55.3020, 25.2000, 0.0, 0.0),
            (55.3010, 25.1990, 0.0, 0.0),
        ];
        let controls = vec![
            LonLat { longitude: 55.2998, latitude: 25.1998 }, // reflected incoming
            LonLat { longitude: 55.3000, latitude: 25.2000 }, // seam anchor
            LonLat { longitude: 55.3002, latitude: 25.2002 }, // outgoing
            LonLat { longitude: 55.3012, latitude: 25.2012 },
            LonLat { longitude: 55.3022, latitude: 25.1998 },
            LonLat { longitude: 55.3008, latitude: 25.1988 },
        ];
        let closed = DrapedPolygon {
            def: 0,
            points: anchors.clone(),
            line: Some(true),
            line_controls: Some(controls.clone()),
            group: None,
        };
        let parsed = parse(&build_tile(25, 55, &[], &[], &defs, &[closed], "test"));
        assert_eq!(parsed.pool_planes, vec![4], "closed Bezier LINs use four coordinate planes");
        assert_eq!(parsed.polygons.len(), 1);
        let row = &parsed.polygons[0];
        assert_eq!(row.0, 0);
        assert_eq!(row.1, 1, "the DSF line-range parameter must mark the loop closed");
        assert_eq!(row.2.len(), anchors.len(), "the closed seam is represented by its node triple, not a repeated closing point");
        assert_ne!(row.2.first().unwrap()[..2], row.2.last().unwrap()[..2]);
        for (i, point) in row.2.iter().enumerate() {
            assert_eq!(point.len(), 4);
            assert!((point[2] - controls[i].longitude).abs() < 1e-5);
            assert!((point[3] - controls[i].latitude).abs() < 1e-5);
        }
    }

    #[test]
    fn a_group_whose_ring_crosses_a_cell_line_is_written_in_one_pool_with_its_vertices_decoded_equal() {
        let defs = vec!["objects/decals/piece.pol".to_string(), "objects/decals/ring.pol".to_string()];
        // Without a group the east quad goes to the next cell's pool.
        let apart = parse(&build_tile(25, 55, &[], &[], &defs, &piece_and_quads(None), "test"));
        assert_eq!(apart.pool_planes, vec![4, 4], "two cells, two pools");
        // With one, the three polygons share the pool of the first.
        let grouped = parse(&build_tile(25, 55, &[], &[], &defs, &piece_and_quads(Some(7)), "test"));
        assert_eq!(grouped.pool_planes, vec![4], "one pool");
        assert_eq!(grouped.polygons.len(), 3);
        let piece = &grouped.polygons.iter().find(|p| p.0 == 0).unwrap().2;
        let east = &grouped.polygons.iter().find(|p| p.0 == 1 && p.2[0][0] > 55.0504).unwrap().2;
        let west = &grouped.polygons.iter().find(|p| p.0 == 1 && p.2[0][0] < 55.0496).unwrap().2;
        // The quad's inner corners decode to exactly the piece's vertices.
        let at = |v: &Vec<f64>| (v[0], v[1]);
        assert_eq!((at(&east[0]), at(&east[3])), (at(&piece[1]), at(&piece[2])), "east edge");
        assert_eq!((at(&west[0]), at(&west[3])), (at(&piece[3]), at(&piece[0])), "west edge");
        assert!(east[1][3] < 1e-3 && (east[0][3] - 1.0).abs() < 1e-3, "t survives the pool's planes: {east:?}");
    }

    #[test]
    fn a_group_follows_its_first_polygon_across_a_tile_line_and_a_group_too_big_for_a_pool_is_not_lost() {
        let defs = vec!["objects/decals/piece.pol".to_string(), "objects/decals/ring.pol".to_string()];
        // The same trio shifted 0.95 degree east: the piece straddles the line at 56.0.
        let shifted = |group| {
            piece_and_quads(group)
                .into_iter()
                .map(|mut p| {
                    p.points.iter_mut().for_each(|q| q.0 += 0.95);
                    p
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(build_tiles(&[], &[], &[], &defs, &shifted(None), "test").len(), 2, "the east quad's own tile");
        let tiles = build_tiles(&[], &[], &[], &defs, &shifted(Some(3)), "test");
        assert_eq!(tiles.len(), 1, "the group is written in the tile of its first polygon");
        assert_eq!(parse(&tiles[0].1).polygons.len(), 3);
        // Two members of 40,000 points each cannot share a pool: both are written, in two.
        let big = |def: usize, lat: f64| DrapedPolygon {
            def,
            points: (0..40_000)
                .map(|i| {
                    let a = std::f64::consts::TAU * f64::from(i) / 40_000.0;
                    (55.30 + 0.001 * a.cos(), lat + 0.001 * a.sin(), 0.5, 0.5)
                })
                .collect(),
            line: None,
            line_controls: None,
            group: Some(1),
        };
        let parsed = parse(&build_tile(25, 55, &[], &[], &defs, &[big(0, 25.30), big(1, 25.30)], "test"));
        assert_eq!((parsed.polygons.len(), parsed.pool_planes), (2, vec![4, 4]));
    }

    #[test]
    fn tile_paths_follow_xplane_naming() {
        assert_eq!(tile_path(25, 55), Path::new("+20+050").join("+25+055.dsf"));
        assert_eq!(tile_path(41, -88), Path::new("+40-090").join("+41-088.dsf"));
        assert_eq!(tile_path(-34, 151), Path::new("-40+150").join("-34+151.dsf"));
        assert_eq!(tile_of(-33.9, 151.2), (-34, 151));
    }

    #[test]
    fn round_trips_placements_to_centimetres() {
        let objects = vec!["objects/a.obj".to_string(), "objects/b.obj".to_string()];
        let placements = vec![
            Placement {
                lat: 25.252_811,
                lon: 55.364_402,
                heading: 211.97,
                object: 1,
                height: None,
            },
            Placement {
                lat: 25.260_004,
                lon: 55.345_123,
                heading: 0.0,
                object: 0,
                height: None,
            },
            Placement {
                lat: 25.249_999,
                lon: 55.380_001,
                heading: 359.5,
                object: 1,
                height: None,
            },
        ];
        let tile = build_tile(25, 55, &objects, &placements, &[], &[], "test");
        let parsed = parse(&tile);
        assert_eq!(parsed.objects, objects);
        assert!(parsed.props.contains(&("sim/west".into(), "55".into())));
        assert!(parsed.props.contains(&("sim/overlay".into(), "1".into())));
        assert_eq!(parsed.placements.len(), 3);
        for p in &placements {
            let got = parsed
                .placements
                .iter()
                .find(|q| q.3 == p.object && (q.0 - p.lat).abs() < 1e-5 && (q.1 - p.lon).abs() < 1e-5)
                .unwrap_or_else(|| panic!("placement {p:?} missing"));
            let err_m = ((got.0 - p.lat) * 110_540.0).hypot((got.1 - p.lon) * 100_000.0);
            assert!(err_m < 0.02, "position error {err_m} m");
            assert!((got.2 - p.heading).abs() < 0.01, "heading {} vs {}", got.2, p.heading);
        }
    }

    #[test]
    fn planes_are_exact_in_f32_and_cover_the_range() {
        for (min, max) in [(55.345_123, 55.380_001), (-87.95, -87.86), (25.249_999, 25.249_999)] {
            let (scale, offset) = plane_range(min, max);
            assert_eq!(offset, offset as f32 as f64, "offset must be an exact f32");
            assert_eq!(scale, scale as f32 as f64, "scale must be an exact f32");
            assert!(offset <= min, "offset {offset} above min {min}");
            assert!(offset + 65_535.0 * scale >= max, "range does not reach max");
        }
    }

    #[test]
    fn placements_are_split_across_tiles() {
        let objects = vec!["objects/a.obj".to_string()];
        let placements = vec![
            Placement {
                lat: 41.99,
                lon: -87.91,
                heading: 0.0,
                object: 0,
                height: None,
            },
            Placement {
                lat: 42.01,
                lon: -87.91,
                heading: 0.0,
                object: 0,
                height: None,
            },
        ];
        let tiles = build_tiles(&objects, &placements, &[], &[], &[], "test");
        assert_eq!(tiles.len(), 2);
        assert_eq!(tiles[0].0, Path::new("+40-090").join("+41-088.dsf"));
        assert_eq!(parse(&tiles[1].1).placements.len(), 1);
    }

    #[test]
    fn many_objects_use_wider_definition_commands() {
        let objects: Vec<String> = (0..300).map(|i| format!("objects/o{i}.obj")).collect();
        let placements: Vec<Placement> = (0..300)
            .map(|i| Placement {
                lat: 25.25 + i as f64 * 1e-5,
                lon: 55.36,
                heading: 90.0,
                object: i,
                height: None,
            })
            .collect();
        let parsed = parse(&build_tile(25, 55, &objects, &placements, &[], &[], "test"));
        assert_eq!(parsed.placements.len(), 300);
        assert!(parsed.placements.iter().any(|p| p.3 == 299));
    }

    #[test]
    fn a_placement_with_a_height_stands_that_high_above_the_ground() {
        // Heathrow Gate 323's docking box and sign, 11 cm apart, each with
        // the height left over from its object's quarter metres, beside an
        // object on the ground and a draped polygon.
        let objects = vec!["objects/box_h11_0.obj".to_string(), "objects/sign_h16_0.obj".to_string()];
        let at = |lon: f64, object: usize, height: Option<f64>| Placement {
            lat: 51.470_797_5,
            lon,
            heading: 235.81,
            object,
            height,
        };
        let placements = vec![
            at(-0.460_172_5, 0, Some(-0.123)),
            at(-0.460_174_0, 1, Some(0.094)),
            at(-0.460_300_0, 0, None),
        ];
        let defs = vec!["objects/decals/a.pol".to_string()];
        let square = DrapedPolygon {
            def: 0,
            points: vec![(-0.4602, 51.4707, 0.0, 0.0), (-0.4601, 51.4707, 1.0, 0.0), (-0.4601, 51.4708, 1.0, 1.0)],
            line: None,
            line_controls: None,
            group: None,
        };
        let parsed = parse(&build_tile(51, -1, &objects, &placements, &defs, &[square], "test"));
        assert_eq!(parsed.placements.len(), 3);
        for p in &placements {
            let i = parsed
                .placements
                .iter()
                .position(|q| q.3 == p.object && (q.1 - p.lon).abs() < 1e-7)
                .unwrap_or_else(|| panic!("placement {p:?} missing"));
            match (parsed.heights[i], p.height) {
                (Some(got), Some(want)) => assert!((got - want).abs() < 0.001, "height {got} vs {want}"),
                (got, want) => assert_eq!(got, want),
            }
            assert!((parsed.placements[i].2 - p.heading).abs() < 0.01);
        }
        // One switch to above the ground, and pools of 3 planes for the
        // object on the ground, 4 for the lifted ones and 4 for the polygon.
        assert_eq!(parsed.agl_switches, 1);
        assert_eq!(parsed.pool_planes, vec![3, 4, 4]);
        assert_eq!(parsed.polygons.len(), 1, "the polygon is still draped");
    }

    /// Forty placements spread over one 0.05-degree cell, two objects, every
    /// third with a height; the first two stand on one spot, the lower on
    /// the ground and the upper 1.387 m up, as Sharjah's stacked containers.
    fn spread_over_a_cell() -> Vec<Placement> {
        let mut out = vec![
            Placement {
                lat: 25.273_456_7,
                lon: 55.381_234_5,
                heading: 12.3,
                object: 0,
                height: None,
            },
            Placement {
                lat: 25.273_456_7,
                lon: 55.381_234_5,
                heading: 12.3,
                object: 0,
                height: Some(1.387),
            },
        ];
        out.extend((0..38).map(|i| Placement {
            lat: 25.250_1 + f64::from(i) * 0.001_31,
            lon: 55.399_9 - f64::from(i) * 0.001_29,
            heading: f64::from(i) * 9.7,
            object: i as usize % 2,
            height: (i % 3 == 0).then(|| f64::from(i) * 0.01 - 0.2),
        }));
        out
    }

    #[test]
    fn a_height_row_and_a_ground_row_on_one_spot_stand_exactly_above_each_other() {
        let objects = vec!["objects/a.obj".to_string(), "objects/b.obj".to_string()];
        let parsed = parse(&build_tile(25, 55, &objects, &spread_over_a_cell(), &[], &[], "test"));
        let at = |up: bool| {
            let i = (0..parsed.placements.len())
                .find(|&i| parsed.heights[i].is_some_and(|h| (h - 1.387).abs() < 0.001) == up && parsed.placements[i].2 > 12.2 && parsed.placements[i].2 < 12.4)
                .expect("placed");
            (parsed.placements[i].0, parsed.placements[i].1)
        };
        assert_eq!(at(false), at(true), "one longitude and latitude");
    }

    #[test]
    fn a_height_moves_no_row_sideways() {
        let objects = vec!["objects/a.obj".to_string(), "objects/b.obj".to_string()];
        let lifted = spread_over_a_cell();
        let flat: Vec<Placement> = lifted.iter().map(|p| Placement { height: None, ..*p }).collect();
        let rows = |placements: &[Placement]| {
            let mut rows = parse(&build_tile(25, 55, &objects, placements, &[], &[], "test")).placements;
            rows.sort_by(|a, b| a.3.cmp(&b.3).then(a.0.total_cmp(&b.0)).then(a.1.total_cmp(&b.1)).then(a.2.total_cmp(&b.2)));
            rows
        };
        assert_eq!(rows(&lifted), rows(&flat));
    }

    #[test]
    fn a_tile_with_no_heights_writes_no_height_rows() {
        let objects = vec!["objects/a.obj".to_string()];
        let placements = [Placement {
            lat: 25.25,
            lon: 55.36,
            heading: 90.0,
            object: 0,
            height: None,
        }];
        let parsed = parse(&build_tile(25, 55, &objects, &placements, &[], &[], "test"));
        assert_eq!((parsed.agl_switches, parsed.pool_planes, parsed.heights), (0, vec![3], vec![None]));
    }

    fn row(lat: f64, lon: f64, object: usize) -> Placement {
        Placement { lat, lon, heading: 0.0, object, height: None }
    }

    #[test]
    fn a_mesh_tile_row_decodes_to_its_snapped_centre() {
        let objects = vec!["objects/a.obj".to_string(), "objects/t.obj".to_string()];
        let (lat, lon) = snap_tile_centre(59.646_851_23, 17.944_981_77);
        // At most a few centimetres from where it was asked for.
        let moved = ((lat - 59.646_851_23) * 111_137.0).hypot((lon - 17.944_981_77) * 56_252.0);
        assert!(moved < 0.05, "{moved} m");
        let tile = row(lat, lon, 1);
        let other = row(59.6469, 17.9451, 0);
        let parsed = parse(&build_tile_with_mesh_tiles(59, 17, &objects, &[other], &[tile], &[], &[], "test"));
        assert_eq!(parsed.placements.len(), 2);
        let got = parsed.placements.iter().find(|p| p.3 == 1).unwrap();
        assert!((got.0 - lat).abs() < 1e-9 && (got.1 - lon).abs() < 1e-9, "{got:?} vs {lat} {lon}");
        assert_eq!(got.2, 0.0, "heading 0 is exact");
        // The tile's pool is its own: two pools, the first the other object's.
        assert_eq!(parsed.pool_planes, vec![3, 3]);
    }

    #[test]
    fn snapping_is_idempotent_and_stays_in_the_cell() {
        for v in [59.646_851_23, 59.65, 59.0, 17.95, 17.949_999_9, -0.05, -0.0500001, -87.9, 49.999_5, 50.0, 25.25] {
            let s = snap_to_plane(v);
            // Half a step (3.8e-7 degrees) in a cell's interior; a whole one at its edge.
            assert!((s - v).abs() < 8e-7, "{v} -> {s}");
            assert_eq!(snap_to_plane(s), s, "idempotent at {v}");
            assert_eq!(cell_key(s), cell_key(v), "cell of {v} and of {s}");
        }
    }

    #[test]
    fn mesh_tile_rows_leave_the_other_rows_as_they_were() {
        let objects = vec!["objects/a.obj".to_string()];
        let placements = [row(41.97, -87.9, 0), row(41.971, -87.901, 0)];
        let plain = build_tile(41, -88, &objects, &placements, &[], &[], "test");
        // build_tile is a wrapper over build_tile_with_mesh_tiles with no tile rows, so byte
        // identity of a pack without tiles is checked on a real pack (the gate), not here.
        // Adding tile rows leaves the other rows' pools as they were.
        let (lat, lon) = snap_tile_centre(41.9725, -87.9005);
        let with = parse(&build_tile_with_mesh_tiles(41, -88, &objects, &placements, &[row(lat, lon, 0)], &[], &[], "test"));
        let without = parse(&plain);
        assert_eq!(with.placements.len(), 3);
        assert_eq!(&with.placements[..2], &without.placements[..]);
    }

    #[test]
    fn a_mesh_tile_south_of_a_degree_line_lands_in_the_southern_dsf() {
        let objects = vec!["objects/t.obj".to_string()];
        let (a_lat, a_lon) = snap_tile_centre(49.9995, 8.5);
        let (b_lat, b_lon) = snap_tile_centre(50.0005, 8.5);
        let tiles = build_tiles(&objects, &[], &[row(a_lat, a_lon, 0), row(b_lat, b_lon, 0)], &[], &[], "test");
        let paths: Vec<_> = tiles.iter().map(|t| t.0.clone()).collect();
        assert_eq!(paths, [Path::new("+40+000").join("+49+008.dsf"), Path::new("+50+000").join("+50+008.dsf")]);
    }
}
