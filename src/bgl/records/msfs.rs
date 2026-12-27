//! MSFS-only records whose layout Asobo has never published: painted lines and
//! taxiway signs.
//!
//! Both are located structurally (see `geoscan`) rather than by a fixed offset
//! table, so they survive the field insertions between MSFS 2020 and 2024.
//! Anything that cannot be identified confidently is left alone rather than
//! guessed at, and the caller is told about it.

use crate::bgl::file::RecordSlice;
use crate::bgl::reader::BglError;

use crate::bgl::guid::Guid;

use super::geoscan::{find_vertex_run, read_pair, read_vertices, Near};
use super::raw::{RawPaintedHatchedArea, RawPaintedLine, RawPaintedPolygon, RawProjectedMesh, RawSign};

/// Painted line (`0x00CF`): a type code and a polyline.
pub fn parse_painted_line(
    rec: &RecordSlice,
    near: &Near,
    warnings: &mut Vec<String>,
) -> Result<RawPaintedLine, BglError> {
    let data = rec.data;
    // MSFS 2020/2024: line type u8 at 6, "true angle" u8 at 7,
    // vertex count u32 at 8, material GUID at 12..28, vertices from 28.
    if data.len() >= 28 {
        let count = u32::from_le_bytes(data[8..12].try_into().unwrap()) as usize;
        if (2..=65_536).contains(&count)
            && count.checked_mul(8).and_then(|bytes| 28usize.checked_add(bytes)).is_some_and(|end| end <= data.len())
        {
            let vertices = read_vertices(data, 28, count);
            if vertices.iter().all(|&(lat, lon)| near.accepts(lat, lon)) {
                return Ok(RawPaintedLine {
                    kind: data[6] as u16,
                    true_angle: data[7],
                    material: Guid::from_slice(&data[12..28]).filter(|g| !g.is_nil()),
                    vertices,
                });
            }
        }
    }
    // Otherwise locate the vertices structurally; the style is then unknown.
    let (start, count) = match find_vertex_run(data, near, 2) {
        Some(v) => v,
        None => {
            warnings.push("painted line: no vertex run found".into());
            return Ok(RawPaintedLine::default());
        }
    };
    Ok(RawPaintedLine {
        kind: 0,
        true_angle: 0,
        material: None,
        vertices: read_vertices(data, start, count),
    })
}

/// Painted polygon (Null child type `0x0000`): u16 vertex count, RGBA bytes, then lon/lat pairs.
/// The format is accepted only when the complete vertex run is local to this
/// airport; malformed or unrelated payloads are left uninterpreted.
pub fn parse_painted_polygon(rec: &RecordSlice, near: &Near) -> Option<RawPaintedPolygon> {
    let data = rec.data;
    if data.len() < 36 { return None; }
    let count = u16::from_le_bytes([data[6], data[7]]) as usize;
    if !(3..=4096).contains(&count) || 12usize.checked_add(count.checked_mul(8)?)? > data.len() {
        return None;
    }
    let vertices = read_vertices(data, 12, count);
    if vertices.len() != count || !vertices.iter().all(|&(lat, lon)| near.accepts(lat, lon)) {
        return None;
    }
    Some(RawPaintedPolygon { colour: [data[8], data[9], data[10], data[11]], vertices })
}

/// Painted hatched area (`0x00D8`): u32 line type, u16 vertex count,
/// f32 heading, f32 spacing in metres, and then lon/lat pairs.
pub fn parse_painted_hatched_area(rec: &RecordSlice, near: &Near) -> Option<RawPaintedHatchedArea> {
    let data = rec.data;
    if data.len() < 44 { return None; }
    let kind = u32::from_le_bytes(data[6..10].try_into().ok()?);
    let count = u16::from_le_bytes(data[10..12].try_into().ok()?) as usize;
    let heading_deg = f32::from_le_bytes(data[12..16].try_into().ok()?);
    let spacing_m = f32::from_le_bytes(data[16..20].try_into().ok()?);
    if !(1..=42).contains(&kind)
        || !(3..=4096).contains(&count)
        || !heading_deg.is_finite()
        || !(0.0..=360.0).contains(&heading_deg)
        || !spacing_m.is_finite()
        || !(0.05..=100.0).contains(&spacing_m)
        || 20usize.checked_add(count.checked_mul(8)?)? > data.len()
    {
        return None;
    }
    let vertices = read_vertices(data, 20, count);
    if vertices.len() != count || !vertices.iter().all(|&(lat, lon)| near.accepts(lat, lon)) {
        return None;
    }
    Some(RawPaintedHatchedArea { kind, heading_deg, spacing_m, vertices })
}

/// Taxiway sign (`0x00D9`): a position, a heading, a size and a label string.
pub fn parse_sign(rec: &RecordSlice, near: &Near, warnings: &mut Vec<String>) -> Result<RawSign, BglError> {
    let data = rec.data;
    let mut found = None;
    let mut at = 6;
    while at + 8 <= data.len() {
        if let Some((lat, lon)) = read_pair(data, at) {
            if near.accepts(lat, lon) {
                found = Some((at, lat, lon));
                break;
            }
        }
        at += 1; // sign records are small, so a byte-wise scan is cheap
    }
    let (pos_at, lat, lon) = match found {
        Some(v) => v,
        None => {
            warnings.push("taxiway sign: no position found".into());
            return Ok(RawSign::default());
        }
    };

    // Heading follows the position (after the altitude). `is_normal` matters:
    // a millimetre altitude reinterpreted as a float is a subnormal value that
    // would otherwise look like a plausible heading.
    let mut heading = 0.0f32;
    for off in (pos_at + 8..(pos_at + 28).min(data.len().saturating_sub(4))).step_by(4) {
        let v = f32::from_le_bytes([data[off], data[off + 1], data[off + 2], data[off + 3]]);
        if v.is_normal() && (0.01..=360.0).contains(&v) {
            heading = v;
            break;
        }
    }

    let (label, size) = find_label(data, pos_at).unwrap_or_default();
    if label.is_empty() {
        warnings.push("taxiway sign: no label found".into());
    }
    Ok(RawSign {
        lat,
        lon,
        heading,
        size,
        justification: 0,
        label,
    })
}

/// Characters that are legal inside an MSFS sign label.
fn is_label_byte(b: u8) -> bool {
    matches!(b,
        b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' |
        b'[' | b']' | b'<' | b'>' | b'^' | b'_' | b'-' | b'|' | b'/' | b'\\' | b'\'' | b'`' | b' ')
}

/// The longest run of label characters that opens with a sign-type letter.
fn find_label(data: &[u8], after: usize) -> Option<(String, u8)> {
    let mut best: Option<(usize, usize)> = None;
    let mut i = 6;
    while i < data.len() {
        if is_label_byte(data[i]) {
            let start = i;
            while i < data.len() && is_label_byte(data[i]) {
                i += 1;
            }
            let len = i - start;
            let opens_ok = matches!(data[start], b'l' | b'd' | b'm' | b'i' | b'r' | b'u');
            if len >= 2 && opens_ok && best.map(|(_, bl)| len > bl).unwrap_or(true) {
                best = Some((start, len));
            }
        } else {
            i += 1;
        }
    }
    let (start, len) = best?;
    let label = String::from_utf8_lossy(&data[start..start + len]).to_string();
    // Sign size: a byte in 1..=5 just before the label or just after the position.
    let mut size = 3u8;
    for probe in [start.wrapping_sub(1), start.wrapping_sub(2), after + 12, after + 13] {
        if probe < data.len() && (1..=5).contains(&data[probe]) {
            size = data[probe];
            break;
        }
    }
    Some((label, size))
}

/// Projected mesh (`0x00E8`, 80 bytes): a flat ground model placed like a
/// library object, in a draw layer. The u16 at +6 holds the layer in its
/// low byte (higher draws on top; EDDF's PM1..PM12 carry 1 to 13 in order);
/// at +14 lies a 64-byte library-object record in the scenery layout.
pub fn parse_projected_mesh(rec: &RecordSlice) -> Option<RawProjectedMesh> {
    let d = rec.data;
    if d.len() < 78 {
        return None;
    }
    let placement = super::scenery::parse_library_object(&d[14..78])?;
    Some(RawProjectedMesh { placement, layer: d[6] })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bgl::records::ids::*;
    use crate::bgl::testutil::{record, Bytes};

    const LAT: f64 = 25.2528;
    const LON: f64 = 55.3644;

    #[test]
    fn structured_painted_line_ignores_trailing_record_payload() {
        let body = Bytes::new()
            .u8(6) // line kind
            .u8(1) // true-angle
            .u32(3) // vertex count is 32-bit, even when the high word is zero
            .zeros(16)
            .pos2(LAT, LON)
            .pos2(LAT + 0.001, LON)
            .pos2(LAT + 0.001, LON + 0.001)
            .pos2(LAT + 0.05, LON + 0.05) // trailing coordinate-like payload, not a vertex
            .done();
        let bytes = record(AP_MSFS_PAINTED_LINE, &body);
        let rec = RecordSlice { id: AP_MSFS_PAINTED_LINE, offset: 0, data: &bytes };
        let line = parse_painted_line(&rec, &Near::new(LAT, LON), &mut Vec::new()).unwrap();
        assert_eq!(line.vertices.len(), 3);
        assert_eq!(line.kind, 6);
    }

    #[test]
    fn reads_the_structured_painted_line_layout() {
        let guid = [
            0xD6u8, 0xE1, 0x30, 0x82, 0x0C, 0x68, 0xB9, 0x4E, 0xA9, 0xFD, 0x01, 0xF9, 0xA3, 0xEF, 0xE3, 0x18,
        ];
        let body = Bytes::new()
            .u8(7)
            .u8(3)
            .u32(3)
            .raw(&guid)
            .pos2(LAT, LON)
            .pos2(LAT + 0.001, LON)
            .pos2(LAT + 0.002, LON + 0.001)
            .done();
        let bytes = record(AP_MSFS_PAINTED_LINE, &body);
        let rec = RecordSlice {
            id: AP_MSFS_PAINTED_LINE,
            offset: 0,
            data: &bytes,
        };
        let mut w = Vec::new();
        let line = parse_painted_line(&rec, &Near::new(LAT, LON), &mut w).unwrap();
        assert!(w.is_empty(), "{w:?}");
        assert_eq!((line.kind, line.true_angle), (7, 3));
        assert_eq!(line.material, Some(Guid(guid)));
        assert_eq!(line.vertices.len(), 3);
        assert!((line.vertices[2].1 - (LON + 0.001)).abs() < 1e-6);
    }

    #[test]
    fn falls_back_to_scanning_when_the_layout_differs() {
        let body = Bytes::new()
            .u16(6)
            .u16(4)
            .u16(3)
            .pos2(LAT, LON)
            .pos2(LAT + 0.001, LON)
            .pos2(LAT + 0.002, LON + 0.001)
            .done();
        let bytes = record(AP_MSFS_PAINTED_LINE, &body);
        let rec = RecordSlice {
            id: AP_MSFS_PAINTED_LINE,
            offset: 0,
            data: &bytes,
        };
        let mut w = Vec::new();
        let line = parse_painted_line(&rec, &Near::new(LAT, LON), &mut w).unwrap();
        assert_eq!(line.vertices.len(), 3);
        assert!(line.material.is_none());
    }

    #[test]
    fn painted_line_far_away_is_rejected() {
        let body = Bytes::new().u16(0).pos2(0.0, 0.0).pos2(0.1, 0.1).done();
        let bytes = record(AP_MSFS_PAINTED_LINE, &body);
        let rec = RecordSlice {
            id: AP_MSFS_PAINTED_LINE,
            offset: 0,
            data: &bytes,
        };
        let mut w = Vec::new();
        let line = parse_painted_line(&rec, &Near::new(LAT, LON), &mut w).unwrap();
        assert!(line.vertices.is_empty());
        assert!(!w.is_empty());
    }

    #[test]
    fn reads_msfs_painted_polygon_rgba_and_vertices() {
        let body = Bytes::new()
            .u16(4)
            .raw(&[255, 204, 0, 240])
            .pos2(LAT, LON)
            .pos2(LAT, LON + 0.001)
            .pos2(LAT + 0.001, LON + 0.001)
            .pos2(LAT + 0.001, LON)
            .done();
        let bytes = record(AP_MSFS_PAINTED_POLYGON, &body);
        let rec = RecordSlice { id: AP_MSFS_PAINTED_POLYGON, offset: 0, data: &bytes };
        let polygon = parse_painted_polygon(&rec, &Near::new(LAT, LON)).expect("painted polygon");
        assert_eq!(polygon.colour, [255, 204, 0, 240]);
        assert_eq!(polygon.vertices.len(), 4);
        assert!((polygon.vertices[2].0 - (LAT + 0.001)).abs() < 1e-6);
    }

    #[test]
    fn reads_msfs_painted_hatched_area_header_and_polygon() {
        let body = Bytes::new()
            .u32(13) // WIDE_YELLOW
            .u16(4)
            .f32(90.0)
            .f32(2.5)
            .pos2(LAT, LON)
            .pos2(LAT, LON + 0.001)
            .pos2(LAT + 0.001, LON + 0.001)
            .pos2(LAT + 0.001, LON)
            .done();
        let bytes = record(AP_MSFS_PAINTED_HATCHED_AREA, &body);
        let rec = RecordSlice { id: AP_MSFS_PAINTED_HATCHED_AREA, offset: 0, data: &bytes };
        let area = parse_painted_hatched_area(&rec, &Near::new(LAT, LON)).expect("painted hatch");
        assert_eq!(area.kind, 13);
        assert_eq!(area.heading_deg, 90.0);
        assert_eq!(area.spacing_m, 2.5);
        assert_eq!(area.vertices.len(), 4);
    }

    #[test]
    fn finds_sign_position_heading_and_label() {
        let mut label = b"l[G]d[F".to_vec();
        label.push(b'\\');
        label.extend_from_slice(b"]m[12R-30L]");
        let body = Bytes::new()
            .u8(2) // size
            .u8(0)
            .pos2(LAT, LON)
            .i32(19_000) // altitude in mm
            .f32(287.5) // heading
            .u16(label.len() as u16)
            .raw(&label)
            .done();
        let bytes = record(AP_MSFS_TAXIWAY_SIGN, &body);
        let rec = RecordSlice {
            id: AP_MSFS_TAXIWAY_SIGN,
            offset: 0,
            data: &bytes,
        };
        let mut w = Vec::new();
        let sign = parse_sign(&rec, &Near::new(LAT, LON), &mut w).unwrap();
        assert!(w.is_empty(), "{w:?}");
        assert!((sign.lat - LAT).abs() < 1e-6);
        assert!((sign.lon - LON).abs() < 1e-6);
        assert!((sign.heading - 287.5).abs() < 0.01);
        assert_eq!(sign.label, String::from_utf8_lossy(&label));
    }

    #[test]
    fn sign_without_label_warns() {
        let body = Bytes::new().pos2(LAT, LON).i32(0).f32(90.0).done();
        let bytes = record(AP_MSFS_TAXIWAY_SIGN, &body);
        let rec = RecordSlice {
            id: AP_MSFS_TAXIWAY_SIGN,
            offset: 0,
            data: &bytes,
        };
        let mut w = Vec::new();
        let sign = parse_sign(&rec, &Near::new(LAT, LON), &mut w).unwrap();
        assert!(sign.label.is_empty());
        assert!(!w.is_empty());
    }

    #[test]
    fn a_projected_mesh_record_is_a_placement_with_a_layer() {
        // ESSA's first record (pm-E8-rawhex-OMAA-NZQN-OBBI-ESSA.txt): layer 1 at +6,
        // an embedded library object at +14: lon/lat near 17.9446 E 59.6464 N,
        // heading u16 at +36, GUID at 58..74, scale 1.0 at 74.
        let mut d = vec![0u8; 80];
        d[0..6].copy_from_slice(&[0xE8, 0x00, 0x50, 0x00, 0x00, 0x00]);
        d[6..8].copy_from_slice(&1u16.to_le_bytes());
        d[8..10].copy_from_slice(&0x33u16.to_le_bytes());
        d[12..14].copy_from_slice(&0x40u16.to_le_bytes());
        d[14..18].copy_from_slice(&[0x0B, 0x00, 0x40, 0x00]);
        let lon = ((17.944582 + 180.0) / 360.0 * 0x30000000u32 as f64) as u32;
        let lat = ((90.0 - 59.646407) / 180.0 * 0x20000000u32 as f64) as u32;
        d[18..22].copy_from_slice(&lon.to_le_bytes());
        d[22..26].copy_from_slice(&lat.to_le_bytes());
        d[30..32].copy_from_slice(&1u16.to_le_bytes());
        d[36..38].copy_from_slice(&16384u16.to_le_bytes()); // a quarter turn: 90 degrees
        d[58..74].copy_from_slice(&[0x1A, 0xCA, 0x76, 0xBC, 0x1E, 0x93, 0x69, 0x41, 0xB3, 0x93, 0x76, 0x92, 0x21, 0x1A, 0x33, 0xC4]);
        d[74..78].copy_from_slice(&1.0f32.to_le_bytes());
        let rec = RecordSlice { id: 0x00E8, offset: 0, data: &d };
        let pm = parse_projected_mesh(&rec).unwrap();
        assert_eq!(pm.layer, 1);
        assert!((pm.placement.lon - 17.944582).abs() < 1e-5 && (pm.placement.lat - 59.646407).abs() < 1e-5);
        assert!((pm.placement.heading - 90.0).abs() < 0.01);
        assert_eq!(pm.placement.guid.to_string(), "{bc76ca1a-931e-4169-b393-7692211a33c4}");
        assert_eq!(pm.placement.scale, 1.0);
        assert!(parse_projected_mesh(&RecordSlice { id: 0x00E8, offset: 0, data: &d[..60] }).is_none(), "too short");
    }
}
