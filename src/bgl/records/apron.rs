//! Aprons, apron edge lights and the legacy triangulated apron record.
//!
//! The MSFS apron record (`0xD0`, `0xD3`) stores a vertex array followed by
//! triangle indices. The vertex array is not guaranteed to be in boundary
//! order: its indices describe a triangulated surface. Rebuild the exterior
//! outline from edges used by exactly one triangle, discarding internal mesh
//! diagonals before writing an X-Plane draped polygon.

use crate::bgl::file::RecordSlice;
use crate::bgl::reader::BglError;

use crate::bgl::guid::Guid;
use crate::geo::{LatLon, Plane};
use std::collections::{BTreeMap, BTreeSet};

use super::geoscan::{count_matches, find_vertex_run, read_vertices, run_length, Near};
use super::ids::*;
use super::raw::{RawApron, RawLightPreset, RawLightString, RawPresetEntry};

/// Apron boundary record (`0x37`, `0xAF`, `0xD3`, `0xD0`).
pub fn parse_apron(rec: &RecordSlice, near: &Near, warnings: &mut Vec<String>) -> Result<RawApron, BglError> {
    let mut r = rec.body();
    let surface = r.u8()? & 0x7F;
    let data = rec.data;

    // MSFS layout: a flag byte at 6 (where older formats kept the surface),
    // the tint at 8..12 and the material GUID at 12..28. The tint is stored
    // blue first (B,G,R,A) and kept here as R,G,B,A. In the FSX and P3D
    // layouts bytes 8..12 are the vertex count and the first coordinate, not
    // a colour, so those records carry no tint.
    let flags = data.get(6).copied().unwrap_or(0);
    let is_msfs = rec.id == AP_APRON_FIRST_MSFS || rec.id == AP_APRON_FIRST_MSFS_NEW;
    let tint = match data.get(8..12) {
        Some(t) if is_msfs => [t[2], t[1], t[0], t[3]],
        _ => [0; 4],
    };
    let material = if is_msfs {
        data.get(12..28).and_then(Guid::from_slice).filter(|g| !g.is_nil())
    } else {
        None
    };

    // Decal texture placement, MSFS layout only: repeat size, rotation, and
    // draw order. The BGL field is a compass heading in radians; positive
    // values rotate the texture clockwise from north (see the MSFS apron
    // format's `heading` field).
    //
    // The same head holds the editor's other two properties: Opacity (byte 7,
    // an integer 0..255, 255 opaque) and Falloff (the f32 at 36, metres). The
    // editor's Properties panel lists no other property that could sit in
    // those two slots. Kept as `clear` (255 minus the opacity) so that a
    // record without them reads opaque; a negative or non-finite falloff is 0.
    let f32_at = |at: usize| f32::from_le_bytes([data[at], data[at + 1], data[at + 2], data[at + 3]]);
    let (uv_scale, uv_rotation, priority, clear, falloff_m) = if is_msfs && data.len() >= 44 {
        let falloff = f32_at(36);
        (
            f32_at(28),
            f32_at(32),
            u32::from_le_bytes([data[40], data[41], data[42], data[43]]),
            // Opacity/falloff belong to a material-backed decal. A nil GUID
            // is an untextured apron record: keep its default opaque behaviour
            // and do not interpret bytes 7/36 as decal opacity/falloff.
            if material.is_some() { 255 - data[7] } else { 0 },
            if material.is_some() && falloff.is_finite() && falloff > 0.0 { falloff } else { 0.0 },
        )
    } else {
        (0.0, 0.0, 0, 0, 0.0)
    };

    let outlines = if is_msfs {
        read_msfs_apron_outlines(data, rec.id, near)
    } else {
        None
    };
    let mut additional_outlines = Vec::new();
    let vertices = match outlines {
        Some(mut outlines) if !outlines.is_empty() => {
            additional_outlines.extend(outlines.drain(1..));
            outlines.remove(0)
        }
        _ => {
            let found = find_vertex_run(data, near, 3);
            let (at, count) = match found {
                Some(v) => v,
                None => {
                    warnings.push(format!("apron 0x{:04X}: no vertex run found", rec.id));
                    return Ok(RawApron {
                        surface,
                        draw_surface: true,
                        draw_detail: true,
                        vertices: Vec::new(),
                        additional_outlines: Vec::new(),
                        flags,
                        tint,
                        material,
                        uv_scale,
                        uv_rotation,
                        priority,
                        clear,
                        falloff_m,
                    });
                }
            };
            if !count_matches(data, at, count) {
                warnings.push(format!(
                    "apron 0x{:04X}: vertex count field does not match the {count} vertices found",
                    rec.id
                ));
            }
            read_vertices(data, at, count)
        }
    };
    Ok(RawApron {
        surface,
        draw_surface: true,
        draw_detail: true,
        vertices,
        additional_outlines,
        flags,
        tint,
        material,
        uv_scale,
        uv_rotation,
        priority,
        clear,
        falloff_m,
    })
}

/// True when every non-boundary vertex of `candidate` lies strictly inside
/// `container`. Touching at a shared articulation is not containment: at least
/// one candidate vertex will lie outside the other loop.
fn ring_is_contained(candidate: &[usize], container: &[usize], vertices: &[(f64, f64)]) -> bool {
    if candidate.len() < 3 || container.len() < 3 {
        return false;
    }
    let origin = LatLon::new(vertices[candidate[0]].0, vertices[candidate[0]].1);
    let plane = Plane::new(origin);
    let candidate_xy: Vec<(f64, f64)> = candidate.iter().map(|&i| {
        let (lat, lon) = vertices[i];
        plane.to_xy(LatLon::new(lat, lon))
    }).collect();
    let container_xy: Vec<(f64, f64)> = container.iter().map(|&i| {
        let (lat, lon) = vertices[i];
        plane.to_xy(LatLon::new(lat, lon))
    }).collect();

    let mut strictly_inside = false;
    // Testing vertices alone is insufficient for a concave container: a
    // candidate edge can leave the container through a notch even when both
    // of its endpoints lie inside separate arms. Check for proper boundary
    // crossings, then sample each edge midpoint as a guard for nearly
    // coincident/degenerate boundaries.
    for index in 0..candidate_xy.len() {
        let point = candidate_xy[index];
        let next = candidate_xy[(index + 1) % candidate_xy.len()];
        for edge in 0..container_xy.len() {
            if segments_properly_intersect(
                point,
                next,
                container_xy[edge],
                container_xy[(edge + 1) % container_xy.len()],
            ) {
                return false;
            }
        }
        let midpoint = ((point.0 + next.0) * 0.5, (point.1 + next.1) * 0.5);
        for sample in [point, midpoint] {
            match point_in_ring(sample, &container_xy) {
                -1 => return false,
                0 => {},
                _ => strictly_inside = true,
            }
        }
    }
    strictly_inside

}

/// Whether two line segments cross away from their endpoints. Touching or
/// collinear overlap is not a proper crossing and is left to point-in-ring's
/// boundary classification.
fn segments_properly_intersect(
    a: (f64, f64),
    b: (f64, f64),
    c: (f64, f64),
    d: (f64, f64),
) -> bool {
    let orient = |p: (f64, f64), q: (f64, f64), r: (f64, f64)| {
        (q.0 - p.0) * (r.1 - p.1) - (q.1 - p.1) * (r.0 - p.0)
    };
    let o1 = orient(a, b, c);
    let o2 = orient(a, b, d);
    let o3 = orient(c, d, a);
    let o4 = orient(c, d, b);
    let epsilon = 1.0e-8;
    ((o1 > epsilon && o2 < -epsilon) || (o1 < -epsilon && o2 > epsilon))
        && ((o3 > epsilon && o4 < -epsilon) || (o3 < -epsilon && o4 > epsilon))
}

/// Returns -1 outside, 0 on the boundary, and 1 strictly inside a simple ring.
fn point_in_ring(point: (f64, f64), ring: &[(f64, f64)]) -> i8 {
    let mut inside = false;
    for index in 0..ring.len() {
        let a = ring[index];
        let b = ring[(index + 1) % ring.len()];
        let dx = b.0 - a.0;
        let dy = b.1 - a.1;
        let cross = (point.0 - a.0) * dy - (point.1 - a.1) * dx;
        let length = dx.hypot(dy).max(1.0);
        let within = point.0 >= a.0.min(b.0) - 1.0e-6
            && point.0 <= a.0.max(b.0) + 1.0e-6
            && point.1 >= a.1.min(b.1) - 1.0e-6
            && point.1 <= a.1.max(b.1) + 1.0e-6;
        if cross.abs() <= 1.0e-7 * length && within {
            return 0;
        }
        if (a.1 > point.1) != (b.1 > point.1) {
            let crossing_x = a.0 + (point.1 - a.1) * dx / dy;
            if point.0 < crossing_x {
                inside = !inside;
            }
        }
    }
    if inside { 1 } else { -1 }
}

/// Read an MSFS apron from its explicit count/vertex/triangle arrays and
/// recover every filled exterior component. The 2020 `0xD3` layout puts the
/// count at 0x2c and vertices at 0x30; the newer `0xD0` layout has an extra
/// DWORD and starts those arrays at 0x30/0x34. Offsets are measured from the
/// start of the BGL record, including its six-byte record header. Nested odd
/// containment-depth loops are holes and are not emitted as filled pavement.
fn read_msfs_apron_outlines(data: &[u8], id: u16, near: &Near) -> Option<Vec<Vec<(f64, f64)>>> {
    let (count_at, vertices_at) = match id {
        AP_APRON_FIRST_MSFS => (44usize, 48usize),
        AP_APRON_FIRST_MSFS_NEW => (48usize, 52usize),
        _ => return None,
    };
    let count = u16::from_le_bytes(data.get(count_at..count_at + 2)?.try_into().ok()?) as usize;
    let triangle_count = u16::from_le_bytes(data.get(count_at + 2..count_at + 4)?.try_into().ok()?) as usize;
    if count < 3 || vertices_at.checked_add(count.checked_mul(8)?)? > data.len() {
        return None;
    }
    let vertices = read_vertices(data, vertices_at, count);
    if vertices.len() != count || !vertices.iter().all(|&(lat, lon)| near.accepts(lat, lon)) {
        return None;
    }

    // Some airports omit the index list. In that case the explicit vertex
    // array is the best available outline; do not broaden it with a byte scan.
    if triangle_count == 0 {
        return Some(vec![vertices]);
    }
    let triangles_at = vertices_at.checked_add(count.checked_mul(8)?)?;
    let triangles_bytes = triangle_count.checked_mul(6)?;
    if triangles_at.checked_add(triangles_bytes)? > data.len() {
        return Some(vec![vertices]);
    }

    // Count undirected triangle edges. Internal diagonals occur twice; an
    // exterior edge occurs once. More than two uses is non-manifold input and
    // falls back to the ordered vertex array rather than inventing a boundary.
    let mut edge_uses: BTreeMap<(usize, usize), usize> = BTreeMap::new();
    for i in 0..triangle_count {
        let at = triangles_at + i * 6;
        let a = u16::from_le_bytes([data[at], data[at + 1]]) as usize;
        let b = u16::from_le_bytes([data[at + 2], data[at + 3]]) as usize;
        let c = u16::from_le_bytes([data[at + 4], data[at + 5]]) as usize;
        if a >= count || b >= count || c >= count || a == b || b == c || c == a {
            return Some(vec![vertices]);
        }
        for (u, v) in [(a, b), (b, c), (c, a)] {
            let edge = if u < v { (u, v) } else { (v, u) };
            *edge_uses.entry(edge).or_default() += 1;
        }
    }
    if edge_uses.values().any(|&uses| uses > 2) {
        return Some(vec![vertices]);
    }

    let boundary: Vec<(usize, usize)> = edge_uses
        .into_iter()
        .filter_map(|(edge, uses)| (uses == 1).then_some(edge))
        .collect();
    if boundary.len() < 3 {
        return Some(vec![vertices]);
    }
    let mut adjacent = vec![Vec::<usize>::new(); count];
    let mut remaining = BTreeSet::new();
    for &(a, b) in &boundary {
        adjacent[a].push(b);
        adjacent[b].push(a);
        remaining.insert((a, b));
    }
    // Most apron boundaries are disjoint closed loops. A small number of
    // records contain two loops that touch at one vertex; that produces one
    // degree-four articulation even though each contour is individually
    // simple. Split that articulation into its separate paths instead of
    // treating the triangle-index order as a perimeter (which can introduce
    // a long diagonal across the apron).
    let branches: Vec<usize> = adjacent
        .iter()
        .enumerate()
        .filter_map(|(index, neighbours)| {
            (!neighbours.is_empty() && neighbours.len() != 2).then_some(index)
        })
        .collect();

    let mut loops: Vec<Vec<usize>> = Vec::new();
    if branches.is_empty() {
        // Ordinary manifold boundary: the remaining edges are cycles.
    } else if branches.len() == 1 && adjacent[branches[0]].len() == 4 {
        let branch = branches[0];
        let mut component_seen = BTreeSet::new();
        for &seed in &adjacent[branch] {
            if component_seen.contains(&seed) {
                continue;
            }
            let mut component = BTreeSet::new();
            let mut stack = vec![seed];
            while let Some(node) = stack.pop() {
                if node == branch || !component.insert(node) {
                    continue;
                }
                component_seen.insert(node);
                for &next in &adjacent[node] {
                    if next != branch && !component.contains(&next) {
                        stack.push(next);
                    }
                }
            }
            let attachments: Vec<usize> = adjacent[branch]
                .iter()
                .copied()
                .filter(|node| component.contains(node))
                .collect();
            if attachments.len() != 2 {
                return Some(vec![vertices]);
            }

            // Walk the unique path through this component between the two
            // neighbours of the articulation, then close it back at branch.
            let (start, end) = (attachments[0], attachments[1]);
            let mut ring = vec![branch];
            let (mut previous, mut current) = (branch, start);
            let mut closed = false;
            for _ in 0..=boundary.len() {
                ring.push(current);
                if current == end {
                    closed = true;
                    break;
                }
                let next: Vec<usize> = adjacent[current]
                    .iter()
                    .copied()
                    .filter(|&candidate| candidate != previous && candidate != branch)
                    .collect();
                if next.len() != 1 {
                    return Some(vec![vertices]);
                }
                previous = current;
                current = next[0];
            }
            if !closed || ring.len() < 4 {
                return Some(vec![vertices]);
            }
            for edge in ring.windows(2).map(|pair| (pair[0], pair[1])).chain(std::iter::once((end, branch))) {
                remaining.remove(&(edge.0.min(edge.1), edge.0.max(edge.1)));
            }
            loops.push(ring);
        }
    } else {
        // Unknown non-manifold topology: don't invent a boundary.
        return Some(vec![vertices]);
    }

    // Any remaining edges are ordinary cycles, for example interior rings
    // that do not touch the exterior at a vertex.
    while let Some(&(start, first)) = remaining.iter().next() {
        let mut ring = vec![start];
        let (mut previous, mut current) = (start, first);
        remaining.remove(&(start, first));
        let mut closed = false;
        for _ in 0..=boundary.len() {
            if current == start {
                closed = true;
                break;
            }
            ring.push(current);
            let next = adjacent[current]
                .iter()
                .copied()
                .find(|&candidate| {
                    candidate != previous
                        && remaining.contains(&(current.min(candidate), current.max(candidate)))
                });
            let Some(next) = next else { break };
            remaining.remove(&(current.min(next), current.max(next)));
            previous = current;
            current = next;
        }
        if !closed || ring.len() < 3 {
            return Some(vec![vertices]);
        }
        loops.push(ring);
    }
    // A single BGL apron record may contain multiple disconnected filled
    // islands (for example separate brick-paved pads) as well as interior
    // boundary loops around holes. Keeping only the largest loop silently
    // removed smaller islands and made the pavement footprint look shrunken.
    // Classify containment depth instead: even-depth loops are filled
    // components, odd-depth loops are holes and are not emitted as pavement.
    let ring_area = |ring: &[usize]| {
        let origin = LatLon::new(vertices[ring[0]].0, vertices[ring[0]].1);
        let plane = Plane::new(origin);
        let xy: Vec<(f64, f64)> = ring.iter().map(|&i| {
            let (lat, lon) = vertices[i];
            plane.to_xy(LatLon::new(lat, lon))
        }).collect();
        (0..xy.len()).map(|i| {
            let p = xy[i];
            let q = xy[(i + 1) % xy.len()];
            p.0 * q.1 - q.0 * p.1
        }).sum::<f64>().abs()
    };
    let mut exterior: Vec<(f64, Vec<usize>)> = loops
        .iter()
        .enumerate()
        .filter_map(|(index, ring)| {
            let depth = loops.iter().enumerate()
                .filter(|(other_index, other)| *other_index != index && ring_is_contained(ring, other, &vertices))
                .count();
            (depth % 2 == 0).then(|| (ring_area(ring), ring.clone()))
        })
        .collect();
    if exterior.is_empty() {
        return Some(vec![vertices]);
    }
    // Keep the largest component first to preserve the established heading
    // inference used for records whose stored MaterialRotation is zero.
    exterior.sort_by(|a, b| b.0.total_cmp(&a.0));
    Some(exterior.into_iter().map(|(_, ring)| {
        ring.into_iter().map(|i| vertices[i]).collect()
    }).collect())
}

/// Legacy triangulated apron (`0x30`, `0x41`, `0xB0`), FSX/P3D only.
/// Only the boundary is kept; the triangle list has no X-Plane equivalent.
pub fn parse_apron2(rec: &RecordSlice) -> Result<RawApron, BglError> {
    let mut r = rec.body();
    let surface = r.u8()? & 0x7F;
    let flags = r.u8()?;
    let head_extra = match rec.id {
        AP_APRON_SECOND_P3D_V5 => 20,
        AP_APRON_SECOND_P3D_V4 => 16,
        _ => 0,
    };
    r.skip(head_extra)?;
    let count = r.u16()? as usize;
    let _triangles = r.u16()?;
    Ok(RawApron {
        surface,
        draw_surface: flags & 1 != 0,
        draw_detail: flags & 2 != 0,
        vertices: read_vertices(rec.data, r.pos(), count),
        ..Default::default()
    })
}

/// Light strings (`0x31`): a vertex count at 8, the name's length at 10, the
/// light spacing (f32) at 20, vertices from 24 and then the MSFS light preset's
/// name. Records without that layout fall back to a vertex scan.
pub fn parse_apron_edge_lights(rec: &RecordSlice, near: &Near) -> Result<RawLightString, BglError> {
    let d = rec.data;
    if d.len() >= 24 {
        let count = u16::from_le_bytes([d[8], d[9]]) as usize;
        let name_len = u16::from_le_bytes([d[10], d[11]]) as usize;
        let end = 24 + count * 8;
        if count >= 2 && end + name_len <= d.len() && run_length(d, 24, near) >= count {
            let name = String::from_utf8_lossy(&d[end..end + name_len])
                .trim_end_matches('\0')
                .trim()
                .to_string();
            let spacing = f32::from_le_bytes([d[20], d[21], d[22], d[23]]);
            return Ok(RawLightString {
                name,
                vertices: read_vertices(d, 24, count),
                spacing: if spacing.is_finite() && spacing > 0.0 { spacing } else { 0.0 },
            });
        }
    }
    let vertices = match find_vertex_run(d, near, 2) {
        Some((at, count)) => read_vertices(d, at, count),
        None => Vec::new(),
    };
    Ok(RawLightString {
        name: String::new(),
        vertices,
        spacing: 0.0,
    })
}

/// Offset of a light preset's name in its `0x58` header (a GUID sits at 12).
const PRESET_NAME_AT: usize = 32;
/// Length of a preset entry (`0x59`), header included.
const PRESET_ENTRY_LEN: usize = 68;

/// A light preset header (`0x58`): its name; the entries follow as `0x59` records.
pub fn parse_light_preset(rec: &RecordSlice) -> Option<RawLightPreset> {
    let d = rec.data;
    if d.len() <= PRESET_NAME_AT {
        return None;
    }
    let name = String::from_utf8_lossy(&d[PRESET_NAME_AT..])
        .trim_end_matches('\0')
        .trim()
        .to_string();
    Some(RawLightPreset { name, entries: Vec::new() })
}

/// One light of the preceding preset (`0x59`).
pub fn parse_light_preset_entry(rec: &RecordSlice) -> Option<RawPresetEntry> {
    let d = rec.data;
    if d.len() < PRESET_ENTRY_LEN {
        return None;
    }
    let f = |at: usize| f32::from_le_bytes([d[at], d[at + 1], d[at + 2], d[at + 3]]);
    Some(RawPresetEntry {
        kind: d[7],
        height: f(12),
        across: f(20),
        along: f(28),
        radius: f(44),
        rgb: [d[50], d[49], d[48]],
        intensity: f(52),
        duration: f(56),
        period: f(60),
        phase: f(64),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bgl::testutil::{record, Bytes};

    const LAT: f64 = 25.2528;
    const LON: f64 = 55.3644;

    #[test]
    fn parses_msfs_apron_with_guid_and_unknown_fields() {
        // Mirrors the MSFS 2024 `0xD0` layout: an extra DWORD precedes the
        // vertex count at offset 48; vertices begin at 52, then triangle indices.
        let body = Bytes::new()
            .u8(3) // flags
            .u8(0xFF)
            .raw(&[0x69, 0x6E, 0x72, 0xFF]) // tint
            .zeros(16) // material GUID: none
            .f32(25.0)
            .f32(0.0)
            .f32(2.0)
            .u32(1)
            .u32(0)
            .u16(4) // vertex count, at record offset 48
            .u16(2) // triangle count
            .pos2(LAT, LON)
            .pos2(LAT + 0.001, LON)
            .pos2(LAT + 0.001, LON + 0.001)
            .pos2(LAT, LON + 0.001)
            .u16(0)
            .u16(1)
            .u16(2)
            .u16(0)
            .u16(2)
            .u16(3)
            .done();
        let bytes = record(AP_APRON_FIRST_MSFS_NEW, &body);
        assert_eq!(
            u16::from_le_bytes([bytes[48], bytes[49]]),
            4,
            "count must sit at offset 48"
        );
        let rec = RecordSlice {
            id: AP_APRON_FIRST_MSFS_NEW,
            offset: 0,
            data: &bytes,
        };
        let mut w = Vec::new();
        let a = parse_apron(&rec, &Near::new(LAT, LON), &mut w).unwrap();
        assert!(w.is_empty(), "{w:?}");
        assert_eq!(a.surface, 3);
        assert_eq!(a.flags, 3);
        // The record stores the tint blue first (B,G,R,A); the model holds R,G,B,A.
        assert_eq!(a.tint, [0x72, 0x6E, 0x69, 0xFF]);
        assert!(a.material.is_none(), "an all-zero GUID means no material");
        assert_eq!(a.vertices.len(), 4);
        assert!((a.vertices[0].0 - LAT).abs() < 1e-6);
        assert!((a.vertices[2].1 - (LON + 0.001)).abs() < 1e-6);
    }

    #[test]
    fn msfs_apron_uses_triangle_boundary_not_internal_mesh_diagonals() {
        // Vertex order is deliberately scrambled: 0=SW, 1=NE, 2=NW, 3=SE.
        // The shared 0--1 diagonal is an interior triangle edge, not part of
        // the apron outline. The boundary is 0--3--1--2--0.
        for id in [AP_APRON_FIRST_MSFS, AP_APRON_FIRST_MSFS_NEW] {
            let mut head = Bytes::new()
                .u8(3).u8(255).raw(&[0x69, 0x6E, 0x72, 0xFF])
                .zeros(16)
                .f32(25.0).f32(0.0).f32(0.0)
                .u32(1);
            if id == AP_APRON_FIRST_MSFS_NEW {
                head = head.u32(0); // MSFS 2024's extra DWORD before the array counts
            }
            let body = head
                .u16(4).u16(2)
                .pos2(LAT, LON)                         // 0 SW
                .pos2(LAT + 0.001, LON + 0.001)         // 1 NE
                .pos2(LAT + 0.001, LON)                 // 2 NW
                .pos2(LAT, LON + 0.001)                 // 3 SE
                .u16(0).u16(3).u16(1)
                .u16(0).u16(1).u16(2)
                .done();
            let bytes = record(id, &body);
            let rec = RecordSlice { id, offset: 0, data: &bytes };
            let apron = parse_apron(&rec, &Near::new(LAT, LON), &mut Vec::new()).unwrap();
            assert_eq!(apron.vertices.len(), 4, "{id:#06x}");
            let index_of = |p: &(f64, f64)| {
                [
                    (LAT, LON),
                    (LAT + 0.001, LON + 0.001),
                    (LAT + 0.001, LON),
                    (LAT, LON + 0.001),
                ].iter().position(|q| (p.0 - q.0).abs() < 1e-6 && (p.1 - q.1).abs() < 1e-6).unwrap()
            };
            let order: Vec<usize> = apron.vertices.iter().map(index_of).collect();
            for i in 0..order.len() {
                let a = order[i];
                let b = order[(i + 1) % order.len()];
                assert_ne!((a.min(b), a.max(b)), (0, 1), "{id:#06x}: internal diagonal leaked into outline: {order:?}");
            }
            assert_eq!(
                order.iter().copied().collect::<std::collections::BTreeSet<_>>(),
                [0, 1, 2, 3].into_iter().collect(),
                "{id:#06x}"
            );
        }
    }

    #[test]
    fn msfs_apron_preserves_two_contours_touching_at_one_vertex() {
        // Two filled contours share one articulation. They must be split into
        // separate apron components rather than being joined across a diagonal.
        let head = Bytes::new()
            .u8(3).u8(255).raw(&[0x69, 0x6E, 0x72, 0xFF])
            .zeros(16)
            .f32(25.0).f32(0.0).f32(0.0)
            .u32(1);
        let body = head
            .u16(7).u16(4)
            .pos2(LAT, LON)                    // 0 shared articulation
            .pos2(LAT, LON + 0.001)            // 1 large contour
            .pos2(LAT + 0.001, LON + 0.001)    // 2
            .pos2(LAT + 0.001, LON)            // 3
            .pos2(LAT - 0.0001, LON - 0.0001)  // 4 small contour
            .pos2(LAT - 0.0001, LON - 0.0002)  // 5
            .pos2(LAT - 0.0002, LON - 0.0002)  // 6
            .u16(0).u16(1).u16(2)
            .u16(0).u16(2).u16(3)
            .u16(0).u16(4).u16(5)
            .u16(0).u16(5).u16(6)
            .done();
        let bytes = record(AP_APRON_FIRST_MSFS, &body);
        let apron = parse_msfs(&bytes, AP_APRON_FIRST_MSFS);
        assert_eq!(apron.vertices.len(), 4, "the largest exterior contour remains first");
        assert_eq!(apron.additional_outlines.len(), 1, "the touching secondary island must not be discarded");
        // The small component has three new vertices plus the shared
        // articulation vertex. Keep all four: dropping the articulation or
        // one of the source corners would change the actual filled contour.
        assert_eq!(apron.additional_outlines[0].len(), 4);
        assert_eq!(
            apron.additional_outlines[0]
                .iter()
                .filter_map(|&(lat, lon)| {
                    ((lat - LAT).abs() < 1e-6 && (lon - LON).abs() < 1e-6).then_some(())
                })
                .count(),
            1,
            "the two contours share exactly one articulation vertex"
        );
        assert!(apron.vertices.iter().all(|&(lat, lon)| {
            lat >= LAT - 1e-6 && lat <= LAT + 0.001 + 1e-6
                && lon >= LON - 1e-6 && lon <= LON + 0.001 + 1e-6
        }), "the primary loop must be the large apron boundary: {:?}", apron.vertices);
        assert!(apron.additional_outlines[0].iter().all(|&(lat, lon)| {
            (lat - LAT).abs() < 1e-6 && (lon - LON).abs() < 1e-6
                || lat < LAT && lon < LON
        }), "the secondary component must remain separate and retain its shared articulation: {:?}", apron.additional_outlines[0]);
    }

    #[test]
    fn msfs_apron_preserves_disconnected_exterior_components() {
        let head = Bytes::new()
            .u8(3).u8(255).raw(&[0x69, 0x6E, 0x72, 0xFF])
            .zeros(16)
            .f32(25.0).f32(0.0).f32(0.0)
            .u32(1);
        let body = head
            .u16(8).u16(4)
            .pos2(LAT, LON)
            .pos2(LAT + 0.001, LON)
            .pos2(LAT + 0.001, LON + 0.001)
            .pos2(LAT, LON + 0.001)
            .pos2(LAT + 0.003, LON + 0.003)
            .pos2(LAT + 0.004, LON + 0.003)
            .pos2(LAT + 0.004, LON + 0.004)
            .pos2(LAT + 0.003, LON + 0.004)
            .u16(0).u16(1).u16(2).u16(0).u16(2).u16(3)
            .u16(4).u16(5).u16(6).u16(4).u16(6).u16(7)
            .done();
        let bytes = record(AP_APRON_FIRST_MSFS, &body);
        let apron = parse_msfs(&bytes, AP_APRON_FIRST_MSFS);
        assert_eq!(apron.vertices.len(), 4);
        assert_eq!(apron.additional_outlines.len(), 1);
        assert_eq!(apron.additional_outlines[0].len(), 4);
        assert!(apron.additional_outlines[0].iter().all(|&(lat, lon)| lat > LAT + 0.002 && lon > LON + 0.002));
    }

    #[test]
    fn msfs_apron_excludes_nested_hole_boundaries() {
        let head = Bytes::new()
            .u8(3).u8(255).raw(&[0x69, 0x6E, 0x72, 0xFF])
            .zeros(16)
            .f32(25.0).f32(0.0).f32(0.0)
            .u32(1);
        let body = head
            .u16(8).u16(8)
            .pos2(LAT, LON)                       // outer SW
            .pos2(LAT, LON + 0.004)               // outer SE
            .pos2(LAT + 0.004, LON + 0.004)       // outer NE
            .pos2(LAT + 0.004, LON)               // outer NW
            .pos2(LAT + 0.001, LON + 0.001)       // inner SW
            .pos2(LAT + 0.001, LON + 0.003)       // inner SE
            .pos2(LAT + 0.003, LON + 0.003)       // inner NE
            .pos2(LAT + 0.003, LON + 0.001)       // inner NW
            // Triangulate the four bands around the hole.
            .u16(0).u16(1).u16(5).u16(0).u16(5).u16(4)
            .u16(1).u16(2).u16(6).u16(1).u16(6).u16(5)
            .u16(2).u16(3).u16(7).u16(2).u16(7).u16(6)
            .u16(3).u16(0).u16(4).u16(3).u16(4).u16(7)
            .done();
        let bytes = record(AP_APRON_FIRST_MSFS, &body);
        let apron = parse_msfs(&bytes, AP_APRON_FIRST_MSFS);
        assert_eq!(apron.vertices.len(), 4);
        assert!(apron.additional_outlines.is_empty(), "the inner boundary is a hole, not another pavement island");
    }

    #[test]
    fn apron_loop_containment_checks_edges_through_concave_notches() {
        let origin = LatLon::new(22.30, 113.90);
        let plane = Plane::new(origin);
        let mut vertices = Vec::new();
        // A U-shaped container. All four candidate corners sit inside its
        // left/right arms, but its top and bottom edges cross the open notch.
        for (east, north) in [
            (0.0, 0.0), (10.0, 0.0), (10.0, 10.0), (7.0, 10.0),
            (7.0, 3.0), (3.0, 3.0), (3.0, 10.0), (0.0, 10.0),
        ] {
            vertices.push(plane.to_latlon(east, north));
        }
        let candidate_start = vertices.len();
        for (east, north) in [(1.0, 8.0), (9.0, 8.0), (9.0, 9.0), (1.0, 9.0)] {
            vertices.push(plane.to_latlon(east, north));
        }
        let candidate = (candidate_start..vertices.len()).collect::<Vec<_>>();
        let container = (0..candidate_start).collect::<Vec<_>>();
        let raw_vertices = vertices.iter().map(|p| (p.lat, p.lon)).collect::<Vec<_>>();
        assert!(!ring_is_contained(&candidate, &container, &raw_vertices),
            "a ring crossing a concave notch is not a nested hole");
    }

    #[test]
    fn parses_fsx_apron() {
        let body = Bytes::new()
            .u8(0)
            .u16(3)
            .pos2(LAT, LON)
            .pos2(LAT + 0.001, LON)
            .pos2(LAT, LON + 0.001)
            .done();
        let bytes = record(AP_APRON_FIRST, &body);
        let rec = RecordSlice {
            id: AP_APRON_FIRST,
            offset: 0,
            data: &bytes,
        };
        let mut w = Vec::new();
        let a = parse_apron(&rec, &Near::new(LAT, LON), &mut w).unwrap();
        assert_eq!(a.vertices.len(), 3);
        assert!(w.is_empty(), "{w:?}");
        // In the FSX layout bytes 8..12 are the vertex data, not a colour.
        assert!(bytes[8..12].iter().any(|&b| b != 0), "the fixture must put coordinates at 8..12");
        assert_eq!(a.tint, [0; 4]);
    }

    #[test]
    fn the_p3d_v5_apron_has_no_tint_either() {
        let body = Bytes::new()
            .u8(0)
            .u16(3)
            .pos2(LAT, LON)
            .pos2(LAT + 0.001, LON)
            .pos2(LAT, LON + 0.001)
            .done();
        let bytes = record(AP_APRON_FIRST_P3D_V5, &body);
        let rec = RecordSlice {
            id: AP_APRON_FIRST_P3D_V5,
            offset: 0,
            data: &bytes,
        };
        let mut w = Vec::new();
        let a = parse_apron(&rec, &Near::new(LAT, LON), &mut w).unwrap();
        assert_eq!(a.tint, [0; 4]);
    }

    /// MSFS apron fixture: the shared material fields end at 44, then the
    /// `0xD3` layout stores counts/vertices from 44/48 and the `0xD0` layout
    /// inserts a DWORD and stores them from 48/52.
    fn msfs_apron_bytes(id: u16, opacity: u8, falloff: f32) -> Vec<u8> {
        let mut head = Bytes::new()
            .u8(3) // flags
            .u8(opacity)
            .raw(&[0x72, 0x6E, 0x69, 0xFF]) // tint
            .raw(&[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16]) // material GUID
            .f32(25.0)
            .f32(0.0)
            .f32(falloff)
            .u32(1);
        if id == AP_APRON_FIRST_MSFS_NEW {
            head = head.u32(0); // MSFS 2024 extra DWORD at offset 44
        }
        let body = head
            .u16(4)
            .u16(2)
            .pos2(LAT, LON)
            .pos2(LAT + 0.001, LON)
            .pos2(LAT + 0.001, LON + 0.001)
            .pos2(LAT, LON + 0.001)
            .u16(0).u16(1).u16(2)
            .u16(0).u16(2).u16(3)
            .done();
        record(id, &body)
    }

    fn parse_msfs(bytes: &[u8], id: u16) -> RawApron {
        let rec = RecordSlice { id, offset: 0, data: bytes };
        parse_apron(&rec, &Near::new(LAT, LON), &mut Vec::new()).unwrap()
    }

    #[test]
    fn an_msfs_apron_reads_its_opacity_and_falloff() {
        for id in [AP_APRON_FIRST_MSFS_NEW, AP_APRON_FIRST_MSFS] {
            let bytes = msfs_apron_bytes(id, 138, 20.0);
            assert_eq!(f32::from_le_bytes([bytes[36], bytes[37], bytes[38], bytes[39]]), 20.0, "the falloff sits at 36");
            let a = parse_msfs(&bytes, id);
            assert!(a.material.is_some());
            assert_eq!(a.vertices.len(), 4);
            // The record keeps the opacity as byte 7 (138); the model holds its complement.
            assert_eq!(a.clear, 255 - 138, "{id:#06x}");
            assert_eq!(a.falloff_m, 20.0, "{id:#06x}");
        }
    }

    #[test]
    fn msfs_apron_rotation_is_read_even_when_the_material_guid_is_nil() {
        let mut bytes = msfs_apron_bytes(AP_APRON_FIRST_MSFS, 255, 0.0);
        bytes[12..28].fill(0); // a nil material GUID must not hide the rest of the apron properties
        bytes[32..36].copy_from_slice(&std::f32::consts::FRAC_PI_2.to_le_bytes());
        let apron = parse_msfs(&bytes, AP_APRON_FIRST_MSFS);
        assert!(apron.material.is_none());
        assert!((apron.uv_rotation - std::f32::consts::FRAC_PI_2).abs() < 1e-6);
    }

    #[test]
    fn an_opaque_apron_with_no_falloff_reads_as_such() {
        let a = parse_msfs(&msfs_apron_bytes(AP_APRON_FIRST_MSFS_NEW, 255, 0.0), AP_APRON_FIRST_MSFS_NEW);
        assert_eq!((a.clear, a.falloff_m), (0, 0.0));
        let a = parse_msfs(&msfs_apron_bytes(AP_APRON_FIRST_MSFS_NEW, 0, 0.0), AP_APRON_FIRST_MSFS_NEW);
        assert_eq!(a.clear, 255, "opacity 0 is a clear piece");
    }

    #[test]
    fn a_head_shorter_than_44_bytes_stays_opaque_with_no_falloff() {
        let bytes = msfs_apron_bytes(AP_APRON_FIRST_MSFS_NEW, 138, 20.0);
        // Byte 7 and the f32 at 36 are both inside the 40 bytes kept, but the
        // fields are read only inside the head guard (44 bytes and a material).
        let rec = RecordSlice { id: AP_APRON_FIRST_MSFS_NEW, offset: 0, data: &bytes[..40] };
        let a = parse_apron(&rec, &Near::new(LAT, LON), &mut Vec::new()).unwrap();
        assert!(a.material.is_some());
        assert_eq!((a.clear, a.falloff_m), (0, 0.0));
    }

    #[test]
    fn an_apron_without_a_material_stays_opaque_with_no_falloff() {
        let mut bytes = msfs_apron_bytes(AP_APRON_FIRST_MSFS_NEW, 138, 20.0);
        bytes[12..28].fill(0);
        let a = parse_msfs(&bytes, AP_APRON_FIRST_MSFS_NEW);
        assert!(a.material.is_none());
        assert_eq!((a.clear, a.falloff_m), (0, 0.0));
    }

    #[test]
    fn fsx_and_p3d_aprons_stay_opaque_with_no_falloff() {
        // In the FSX layout bytes 7 and 8 are the vertex count: not an opacity.
        let body = Bytes::new()
            .u8(0)
            .u16(3)
            .pos2(LAT, LON)
            .pos2(LAT + 0.001, LON)
            .pos2(LAT, LON + 0.001)
            .done();
        for id in [AP_APRON_FIRST, AP_APRON_FIRST_P3D_V5] {
            let bytes = record(id, &body);
            assert_ne!(bytes[7], 255, "the fixture must put a count at byte 7");
            let a = parse_msfs(&bytes, id);
            assert_eq!((a.clear, a.falloff_m), (0, 0.0), "{id:#06x}");
        }
        let second = Bytes::new()
            .u8(0)
            .u8(3)
            .u16(3)
            .u16(1)
            .pos2(LAT, LON)
            .pos2(LAT + 0.001, LON)
            .pos2(LAT, LON + 0.001)
            .done();
        let bytes = record(AP_APRON_SECOND, &second);
        let rec = RecordSlice { id: AP_APRON_SECOND, offset: 0, data: &bytes };
        let a = parse_apron2(&rec).unwrap();
        assert_eq!(a.vertices.len(), 3);
        assert_eq!((a.clear, a.falloff_m), (0, 0.0));
    }

    #[test]
    fn a_negative_or_non_finite_falloff_reads_as_zero() {
        for bad in [-5.0, -0.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            let a = parse_msfs(&msfs_apron_bytes(AP_APRON_FIRST_MSFS_NEW, 200, bad), AP_APRON_FIRST_MSFS_NEW);
            assert_eq!(a.falloff_m, 0.0, "{bad}");
            assert!(a.falloff_m.is_sign_positive(), "{bad}");
            assert_eq!(a.clear, 55, "the opacity is read on its own");
        }
        let a = parse_msfs(&msfs_apron_bytes(AP_APRON_FIRST_MSFS_NEW, 255, 0.4), AP_APRON_FIRST_MSFS_NEW);
        assert_eq!(a.falloff_m, 0.4, "a small positive falloff is kept as read");
    }

    #[test]
    fn parses_apron_edge_lights() {
        let body = Bytes::new()
            .u16(3)
            .pos2(LAT, LON)
            .pos2(LAT + 0.0005, LON)
            .pos2(LAT + 0.001, LON)
            .done();
        let bytes = record(AP_APRON_EDGE_LIGHTS, &body);
        let rec = RecordSlice {
            id: AP_APRON_EDGE_LIGHTS,
            offset: 0,
            data: &bytes,
        };
        let v = parse_apron_edge_lights(&rec, &Near::new(LAT, LON)).unwrap();
        assert_eq!(v.vertices.len(), 3);
        assert!(v.name.is_empty());
    }

    #[test]
    fn reads_the_msfs_light_preset_name() {
        // The layout O'Hare and Dubai use: vertex count, name length, spacing,
        // vertices, name.
        let body = Bytes::new()
            .u16(0x0100)
            .u16(2)
            .u16(16)
            .zeros(8)
            .f32(3.0)
            .pos2(LAT, LON)
            .pos2(LAT + 0.0005, LON)
            .raw(b"Holdshort Lights")
            .done();
        let bytes = record(AP_APRON_EDGE_LIGHTS, &body);
        let rec = RecordSlice {
            id: AP_APRON_EDGE_LIGHTS,
            offset: 0,
            data: &bytes,
        };
        let v = parse_apron_edge_lights(&rec, &Near::new(LAT, LON)).unwrap();
        assert_eq!(v.name, "Holdshort Lights");
        assert_eq!(v.spacing, 3.0, "the light spacing is carried from the record");
        assert_eq!(v.vertices.len(), 2);
        assert!((v.vertices[1].0 - (LAT + 0.0005)).abs() < 1e-6);
    }


    /// Bytes of two sub-records of the OTHH pack (iniBuilds Doha, MSFS 2020
    /// airport record), copied from a hex dump: the `0x58` header of the
    /// preset "ini-hold-short-bar" and its single `0x59` entry (red,
    /// unidirectional, direction -90 across the string).
    fn hex(s: &str) -> Vec<u8> {
        s.split_whitespace().map(|b| u8::from_str_radix(b, 16).unwrap()).collect()
    }
    const OTHH_PRESET_0058: &str = "58 00 34 00 00 00 00 12 00 00 00 00 22 d0 ba 6b 53 fb 83 45 ad 44 c6 2d be 8d 61 ae 00 00 00 00 69 6e 69 2d 68 6f 6c 64 2d 73 68 6f 72 74 2d 62 61 72 00 00";
    const OTHH_PRESET_0059: &str = "59 00 44 00 00 00 00 02 00 00 00 00 cd cc 4c 3d 00 00 00 00 00 00 b4 c2 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 00 80 3f 00 00 48 42 00 00 ff 00 00 00 00 40 00 00 00 00 00 00 00 00 00 00 00 00";

    #[test]
    fn decodes_a_light_preset_header_and_entry() {
        let head = hex(OTHH_PRESET_0058);
        let rec = RecordSlice { id: AP_MSFS_LIGHT_PRESET, offset: 0, data: &head };
        let p = parse_light_preset(&rec).unwrap();
        assert_eq!(p.name, "ini-hold-short-bar");
        assert!(p.entries.is_empty());
        let body = hex(OTHH_PRESET_0059);
        let rec = RecordSlice { id: AP_MSFS_LIGHT_PRESET_ENTRY, offset: 0, data: &body };
        let e = parse_light_preset_entry(&rec).unwrap();
        assert_eq!(e.kind, 2, "unidirectional");
        assert_eq!(e.rgb, [255, 0, 0], "stored blue, green, red; read as red");
        assert_eq!((e.across, e.along), (-90.0, 0.0));
        assert_eq!(e.height, 0.05, "an embedded light sits 5 cm up");
        assert_eq!((e.radius, e.intensity), (50.0, 2.0));
        assert_eq!((e.duration, e.period, e.phase), (0.0, 0.0, 0.0), "steady");
    }

    #[test]
    fn a_short_preset_entry_is_not_decoded() {
        let body = hex(OTHH_PRESET_0059);
        let rec = RecordSlice { id: AP_MSFS_LIGHT_PRESET_ENTRY, offset: 0, data: &body[..60] };
        assert!(parse_light_preset_entry(&rec).is_none());
    }

    #[test]
    fn unparseable_apron_returns_empty_and_warns() {
        let bytes = record(AP_APRON_FIRST_MSFS, &[4, 0xFF, 0xFF, 0xFF]);
        let rec = RecordSlice {
            id: AP_APRON_FIRST_MSFS,
            offset: 0,
            data: &bytes,
        };
        let mut w = Vec::new();
        let a = parse_apron(&rec, &Near::new(LAT, LON), &mut w).unwrap();
        assert!(a.vertices.is_empty());
        assert!(!w.is_empty());
    }
}
