//! Turning raw BGL records into the neutral airport model.
//!
//! This is where simulator-specific numbering becomes meaning: surface codes
//! become materials, flag words become booleans, and the packed parking name
//! and number become the string a pilot reads on the stand.

use crate::bgl::codec::runway_name;
use crate::bgl::records::raw::{self, RawAirport, Variant};
use crate::geo::LatLon;

use super::*;

/// Surface codes are shared by runways, taxiways, aprons and helipads.
pub fn surface_from_code(code: u8) -> Surface {
    match code {
        0x00 => Surface::Concrete,
        0x01 => Surface::Grass,
        0x02 => Surface::Water,
        0x03 => Surface::Cement,
        0x04 => Surface::Asphalt,
        0x07 => Surface::Clay,
        0x08 => Surface::Snow,
        0x09 => Surface::Ice,
        0x0C => Surface::Dirt,
        0x0D => Surface::Coral,
        0x0E => Surface::Gravel,
        0x0F => Surface::OilTreated,
        0x10 => Surface::SteelMats,
        0x11 => Surface::Bituminous,
        0x12 => Surface::Brick,
        0x13 => Surface::Macadam,
        0x14 => Surface::Planks,
        0x15 => Surface::Sand,
        0x16 => Surface::Shale,
        0x17 => Surface::Tarmac,
        0x3F => Surface::Transparent,
        _ => Surface::Unknown,
    }
}

fn light_from_code(code: u8) -> LightLevel {
    match code {
        1 => LightLevel::Low,
        2 => LightLevel::Medium,
        3 => LightLevel::High,
        _ => LightLevel::None,
    }
}

fn als_from_code(code: u8) -> AlsSystem {
    match code {
        0x01 => AlsSystem::Odals,
        0x02 => AlsSystem::Malsf,
        0x03 => AlsSystem::Malsr,
        0x04 => AlsSystem::Ssalf,
        0x05 => AlsSystem::Ssalr,
        0x06 => AlsSystem::Alsf1,
        0x07 => AlsSystem::Alsf2,
        0x08 => AlsSystem::Rail,
        0x09 => AlsSystem::Calvert,
        0x0A => AlsSystem::Calvert2,
        0x0B => AlsSystem::Mals,
        0x0C => AlsSystem::Sals,
        0x0D => AlsSystem::Ssals,
        0x0E => AlsSystem::Salsf,
        _ => AlsSystem::None,
    }
}

/// A record's distance in metres: the source stores them unsigned, so a
/// negative or non-finite value is treated as unset.
fn metres(x: f32) -> f32 {
    if x.is_finite() && x > 0.0 {
        x
    } else {
        0.0
    }
}

fn vasi_from_code(code: u16) -> VasiKind {
    match code {
        0x01..=0x06 => VasiKind::Vasi,
        0x07 => VasiKind::Papi2,
        0x08 => VasiKind::Papi4,
        0x09 => VasiKind::TriColor,
        0x0A => VasiKind::PulsatingVasi,
        0x0B => VasiKind::TVasi,
        // The SDK: BALL is presently remapped to PVASI, PANELS to PAPI2.
        0x0C => VasiKind::PulsatingVasi,
        0x0D => VasiKind::Apap,
        0x0E => VasiKind::Papi2,
        _ => VasiKind::None,
    }
}

fn com_from_code(code: u16) -> ComKind {
    // P3D v5 re-encoded the same types with a 0x07 prefix.
    match code & 0x00FF {
        0x01 => ComKind::Atis,
        0x02 => ComKind::Multicom,
        0x03 => ComKind::Unicom,
        0x04 => ComKind::Ctaf,
        0x05 => ComKind::Ground,
        0x06 => ComKind::Tower,
        0x07 => ComKind::Clearance,
        0x08 => ComKind::Approach,
        0x09 => ComKind::Departure,
        0x0A => ComKind::Center,
        0x0B => ComKind::Fss,
        0x0C => ComKind::Awos,
        0x0D => ComKind::Asos,
        0x0E => ComKind::ClearancePreTaxi,
        0x0F => ComKind::RemoteClearance,
        _ => ComKind::Unknown,
    }
}

fn parking_kind_from_code(code: u8) -> ParkingKind {
    match code {
        0x01 => ParkingKind::RampGa,
        0x02 => ParkingKind::RampGaSmall,
        0x03 => ParkingKind::RampGaMedium,
        0x04 => ParkingKind::RampGaLarge,
        0x05 => ParkingKind::RampCargo,
        0x06 => ParkingKind::RampMilCargo,
        0x07 => ParkingKind::RampMilCombat,
        0x08 => ParkingKind::GateSmall,
        0x09 => ParkingKind::GateMedium,
        0x0A => ParkingKind::GateHeavy,
        0x0B => ParkingKind::DockGa,
        0x0C => ParkingKind::Fuel,
        0x0D => ParkingKind::Vehicle,
        0x0E => ParkingKind::RampGaExtra,
        0x0F => ParkingKind::GateExtra,
        // MSFS 2024 added a code with no published meaning; it behaves as a gate.
        0x10 => ParkingKind::GateMedium,
        _ => ParkingKind::Unknown,
    }
}

/// The word MSFS prints before the stand number.
fn parking_name_prefix(code: u8) -> &'static str {
    match code {
        0x01 => "Parking",
        0x02 => "N Parking",
        0x03 => "NE Parking",
        0x04 => "E Parking",
        0x05 => "SE Parking",
        0x06 => "S Parking",
        0x07 => "SW Parking",
        0x08 => "W Parking",
        0x09 => "NW Parking",
        0x0A => "Gate",
        0x0B => "Dock",
        0x0C..=0x25 => "", // Gate A..Z: the letter alone is the name
        _ => "",
    }
}

/// The letter for the `GATE_A`..`GATE_Z` name and suffix codes.
fn gate_letter(code: u8) -> Option<char> {
    if (0x0C..=0x25).contains(&code) {
        Some((b'A' + (code - 0x0C)) as char)
    } else {
        None
    }
}

/// Build the stand name MSFS would display, e.g. `A12`, `Gate 4`, `Parking 7B`.
pub fn parking_display_name(name_code: u8, number: u16, suffix_code: u8) -> String {
    let suffix = gate_letter(suffix_code).map(|c| c.to_string()).unwrap_or_default();
    match gate_letter(name_code) {
        Some(letter) => format!("{letter}{number}{suffix}"),
        None => {
            let prefix = parking_name_prefix(name_code);
            if prefix.is_empty() {
                format!("{number}{suffix}")
            } else {
                format!("{prefix} {number}{suffix}")
            }
        }
    }
}

fn node_kind_from_code(code: u8) -> NodeKind {
    match code {
        2 => NodeKind::HoldShort,
        4 => NodeKind::IlsHoldShort,
        5 => NodeKind::HoldShortNoDraw,
        6 => NodeKind::IlsHoldShortNoDraw,
        _ => NodeKind::Normal,
    }
}

fn path_kind_from_code(code: u8) -> PathKind {
    match code {
        1 => PathKind::Taxi,
        2 => PathKind::Runway,
        3 => PathKind::Parking,
        4 => PathKind::Path,
        5 => PathKind::Closed,
        6 => PathKind::Vehicle,
        7 => PathKind::Road,
        8 => PathKind::PaintedLine,
        _ => PathKind::Unknown,
    }
}

fn edge_from_code(code: u8) -> EdgeLine {
    match code {
        1 => EdgeLine::Solid,
        2 => EdgeLine::Dashed,
        3 => EdgeLine::SolidDashed,
        _ => EdgeLine::None,
    }
}

fn helipad_kind_from_code(code: u8) -> HelipadKind {
    match code {
        1 => HelipadKind::H,
        2 => HelipadKind::Square,
        3 => HelipadKind::Circle,
        4 => HelipadKind::Medical,
        _ => HelipadKind::None,
    }
}

/// Painted line styles, indexed in the order the MSFS scenery editor lists them.
///
/// The record stores `(index << 1) | lighted`: odd values only ever occur for
/// the first five styles, which are exactly the markings that carry lights in
/// reality (centrelines, hold-short bars and taxiway edges). Read plainly, the
/// byte would leave O'Hare with almost no runway hold-short lines.
///
/// The bit is not proof of lights: iniBuilds sets it on whole line families
/// (white service-road edges, stand boxes, apron seams) that carry no lights in
/// the sim. The converter therefore lights a lit line only along taxi and
/// runway paths (`convert::lines`, task R1 of the look-3 plan).
fn painted_line_kind_from_code(code: u16) -> PaintedLineKind {
    match code {
        0 => PaintedLineKind::Default,
        1 => PaintedLineKind::HoldShortForward,
        2 => PaintedLineKind::HoldShortBackward,
        3 => PaintedLineKind::EdgeDashed,
        4 => PaintedLineKind::EdgeSolid,
        5 => PaintedLineKind::EdgeServiceDashed,
        6 => PaintedLineKind::EdgeServiceSolid,
        7 => PaintedLineKind::HoldShortTaxiway,
        8 => PaintedLineKind::IlsHoldShort,
        9 => PaintedLineKind::ServiceDashed,
        10 => PaintedLineKind::WideYellow,
        11 => PaintedLineKind::NonMovement,
        12 => PaintedLineKind::EnhancedCentre,
        13 => PaintedLineKind::WideWhite,
        14 => PaintedLineKind::NonMovementBack,
        15 => PaintedLineKind::EdgeSolidOrtho,
        16 => PaintedLineKind::EdgeSolidOrtho,
        17 => PaintedLineKind::WideRed,
        18 => PaintedLineKind::SlimRed,
        19 => PaintedLineKind::HoldShortForward,
        20 => PaintedLineKind::HoldShortBackward,
        other => PaintedLineKind::Other(other),
    }
}

/// Convert an MSFS PaintedHatchedArea into clipped straight painted-line
/// segments. Clipping is performed in the airport's local metric plane, so
/// concave outlines are handled without extending stripes outside the authored
/// polygon. The SDK enum is one-based; the lighted variants share the base style.
fn painted_hatch_segments(area: &raw::RawPaintedHatchedArea, datum: LatLon) -> Vec<PaintedLine> {
    use crate::geo::Plane;
    if area.vertices.len() < 3 || !area.spacing_m.is_finite() || area.spacing_m <= 0.0 {
        return Vec::new();
    }
    let (kind, lit) = painted_hatch_kind(area.kind);
    let plane = Plane::new(datum);
    let polygon: Vec<(f64, f64)> = area.vertices.iter()
        .map(|&(lat, lon)| plane.to_xy(LatLon::new(lat, lon)))
        .collect();
    if polygon.iter().any(|(x, y)| !x.is_finite() || !y.is_finite()) { return Vec::new(); }
    let heading = f64::from(area.heading_deg).to_radians();
    // Heading follows the aviation compass convention: 0 north, 90 east.
    let direction = (heading.sin(), heading.cos());
    let normal = (-direction.1, direction.0);
    let project_n = |p: (f64, f64)| p.0 * normal.0 + p.1 * normal.1;
    let project_d = |p: (f64, f64)| p.0 * direction.0 + p.1 * direction.1;
    let min_n = polygon.iter().copied().map(project_n).fold(f64::INFINITY, f64::min);
    let max_n = polygon.iter().copied().map(project_n).fold(f64::NEG_INFINITY, f64::max);
    if !min_n.is_finite() || !max_n.is_finite() || max_n - min_n < 0.01 { return Vec::new(); }
    let spacing = f64::from(area.spacing_m).clamp(0.05, 100.0);
    let first = (min_n / spacing).floor() * spacing;
    let last = (max_n / spacing).ceil() * spacing;
    let line_count = (((last - first) / spacing).floor() as usize).saturating_add(1).min(4096);
    let mut out = Vec::new();
    for index in 0..line_count {
        let offset = first + index as f64 * spacing;
        let mut crossings: Vec<(f64, f64)> = Vec::new();
        for edge in 0..polygon.len() {
            let a = polygon[edge];
            let b = polygon[(edge + 1) % polygon.len()];
            let da = project_n(a) - offset;
            let db = project_n(b) - offset;
            // Half-open crossing rule avoids counting a polygon vertex twice.
            if (da <= 1e-8 && db > 1e-8) || (db <= 1e-8 && da > 1e-8) {
                let t = (offset - project_n(a)) / (project_n(b) - project_n(a));
                crossings.push((a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t));
            }
        }
        crossings.sort_by(|a, b| project_d(*a).total_cmp(&project_d(*b)));
        crossings.dedup_by(|a, b| (a.0 - b.0).hypot(a.1 - b.1) < 0.01);
        for pair in crossings.chunks_exact(2) {
            if (pair[1].0 - pair[0].0).hypot(pair[1].1 - pair[0].1) < 0.05 { continue; }
            let a = plane.to_latlon(pair[0].0, pair[0].1);
            let b = plane.to_latlon(pair[1].0, pair[1].1);
            out.push(PaintedLine {
                kind,
                true_angle: 4,
                lit,
                vertices: vec![a, b],
                material_guid: None,
                material_name: None,
                texture_path: None,
                strip: None,
            });
        }
    }
    out
}

fn painted_hatch_kind(code: u32) -> (PaintedLineKind, bool) {
    let base = match code {
        1 | 22 => PaintedLineKind::Default,
        2 | 4 | 23 | 25 => PaintedLineKind::HoldShortForward,
        3 | 5 | 24 | 26 => PaintedLineKind::HoldShortBackward,
        6 | 27 => PaintedLineKind::IlsHoldShort,
        7 | 28 => PaintedLineKind::EdgeSolid,
        8 | 29 => PaintedLineKind::EdgeDashed,
        9 | 30 => PaintedLineKind::HoldShortTaxiway,
        10 | 31 => PaintedLineKind::ServiceDashed,
        11 | 32 => PaintedLineKind::EdgeServiceSolid,
        12 | 33 => PaintedLineKind::EdgeServiceDashed,
        13 | 34 => PaintedLineKind::WideYellow,
        14 | 35 => PaintedLineKind::WideWhite,
        15 | 36 => PaintedLineKind::WideRed,
        16 | 37 => PaintedLineKind::SlimRed,
        17 | 18 | 38 | 39 => PaintedLineKind::EdgeSolidOrtho,
        19 | 40 => PaintedLineKind::NonMovement,
        20 | 41 => PaintedLineKind::NonMovementBack,
        21 | 42 => PaintedLineKind::EnhancedCentre,
        other => PaintedLineKind::Other(other.min(u16::MAX as u32) as u16),
    };
    (base, code >= 22)
}

fn markings_from_flags(flags: u32, light_flags: u8) -> RunwayMarkings {
    RunwayMarkings {
        edges: flags & (1 << 0) != 0,
        threshold: flags & (1 << 1) != 0,
        fixed_distance: flags & (1 << 2) != 0,
        touchdown: flags & (1 << 3) != 0,
        dashes: flags & (1 << 4) != 0,
        ident: flags & (1 << 5) != 0,
        precision: flags & (1 << 6) != 0,
        edge_pavement: flags & (1 << 7) != 0,
        // The three alternate-threshold/fixed-distance/touchdown bits are in
        // the 16-bit marking word. Alternate precision is a separate bit in
        // the light-flags byte (bit 5), not bit 21 of the marking word.
        alternate: flags & ((1 << 13) | (1 << 14) | (1 << 15)) != 0 || light_flags & (1 << 5) != 0,
    }
}

fn runway_end(raw_end: &raw::RawRunwayEnd, marking_flags: u32, primary: bool, pattern_flags: u8) -> RunwayEnd {
    let (closed_bit, stol_bit, takeoff_bit, landing_bit) = if primary {
        (1u32 << 9, 1u32 << 11, 1u8 << 0, 1u8 << 1)
    } else {
        (1u32 << 10, 1u32 << 12, 1u8 << 3, 1u8 << 4)
    };
    let mut vasi = Vec::new();
    for (raw_vasi, side) in [(&raw_end.vasi_left, Side::Left), (&raw_end.vasi_right, Side::Right)] {
        if let Some(v) = raw_vasi {
            let kind = vasi_from_code(v.kind);
            if kind != VasiKind::None {
                vasi.push(Vasi {
                    kind,
                    side,
                    // A zero pitch means the source left it unset; 3 degrees is
                    // the near-universal default and beats a flat glide path.
                    angle: if v.pitch > 0.1 { v.pitch } else { 3.0 },
                    bias_x: metres(v.bias_x),
                    bias_z: metres(v.bias_z),
                    spacing: metres(v.spacing),
                });
            }
        }
    }
    RunwayEnd {
        name: runway_name(raw_end.number, raw_end.designator),
        closed: marking_flags & closed_bit != 0,
        stol: marking_flags & stol_bit != 0,
        displaced_m: raw_end.offset_threshold_m.max(0.0),
        blast_pad_m: raw_end.blast_pad_m.max(0.0),
        overrun_m: raw_end.overrun_m.max(0.0),
        vasi,
        approach_lights: raw_end.approach_lights.map(|a| ApproachLights {
            system: als_from_code(a.system),
            reil: a.reil,
            touchdown: a.touchdown,
            end_lights: a.end_lights,
        }),
        // The pattern bits are inverted: a set bit disables the operation.
        takeoff: pattern_flags & takeoff_bit == 0,
        landing: pattern_flags & landing_bit == 0,
        ils_ident: Some(raw_end.ils_ident.clone()).filter(|s| !s.is_empty()),
    }
}

/// The definition of the light preset a string names. The string record
/// carries only the preset's name, so the join is by name within the airport
/// record; the first preset of that name with at least one entry wins.
fn light_preset_for(presets: &[raw::RawLightPreset], name: &str) -> Option<Vec<PresetLight>> {
    if name.is_empty() {
        return None;
    }
    let p = presets.iter().find(|p| p.name == name && !p.entries.is_empty())?;
    Some(
        p.entries
            .iter()
            .map(|e| PresetLight {
                kind: e.kind,
                rgb: e.rgb,
                height: e.height,
                across: e.across,
                along: e.along,
                period: e.period,
            })
            .collect(),
    )
}

/// Convert one parsed BGL airport record into the neutral model.
pub fn airport_from_raw(raw: RawAirport, file: &str, package: &str) -> Airport {
    let sim = match raw.variant {
        Variant::Msfs2024 => SimKind::Msfs2024,
        Variant::Msfs2020 => SimKind::Msfs2020,
        Variant::Fsx | Variant::P3dV4 | Variant::P3dV5 | Variant::Fs9 => SimKind::Fsx,
        Variant::Unknown => SimKind::Unknown,
    };

    let runways = raw
        .runways
        .iter()
        .map(|r| Runway {
            centre: LatLon::new(r.lat, r.lon),
            elevation_m: r.alt_m,
            heading_true: r.heading_true,
            length_m: r.length_m,
            width_m: r.width_m,
            surface: surface_from_code(r.surface),
            material_guid: r.material,
            material_name: None,
            brightness: None,
            ends: [
                runway_end(&r.primary, r.marking_flags, true, r.pattern_flags),
                runway_end(&r.secondary, r.marking_flags, false, r.pattern_flags),
            ],
            edge_lights: light_from_code(r.light_flags & 0x3),
            centre_lights: light_from_code((r.light_flags >> 2) & 0x3),
            centre_lights_red_end: r.light_flags & 0x10 != 0,
            markings: markings_from_flags(r.marking_flags, r.light_flags),
        })
        .collect();

    let mut helipads: Vec<Helipad> = raw
        .helipads
        .iter()
        .map(|h| Helipad {
            pos: LatLon::new(h.lat, h.lon),
            elevation_m: h.alt_m,
            heading: h.heading,
            length_m: h.length_m,
            width_m: h.width_m,
            surface: surface_from_code(h.surface),
            kind: helipad_kind_from_code(h.kind),
            closed: h.closed,
            transparent: h.transparent,
        })
        .collect();

    let starts = raw
        .starts
        .iter()
        .map(|s| StartPos {
            pos: LatLon::new(s.lat, s.lon),
            elevation_m: s.alt_m,
            heading: s.heading,
            runway: runway_name(s.number, s.designator),
            is_helipad: s.kind == 3,
        })
        .collect();

    // Some heliports define a helipad start position but no pad. X-Plane needs
    // a pad to put a helicopter there, so a standard 20 m pad is synthesised.
    if helipads.is_empty() {
        for st in raw.starts.iter().filter(|st| st.kind == 3) {
            helipads.push(Helipad {
                pos: LatLon::new(st.lat, st.lon),
                elevation_m: st.alt_m,
                heading: st.heading,
                length_m: 20.0,
                width_m: 20.0,
                surface: Surface::Concrete,
                kind: HelipadKind::H,
                closed: false,
                transparent: false,
            });
        }
    }

    let coms = raw
        .coms
        .iter()
        .map(|c| Com {
            kind: com_from_code(c.kind),
            freq_khz: c.freq_khz,
            name: c.name.clone(),
        })
        .collect();

    // Taxi points and parking stands share one node list: points first in
    // file order, then stands. Paths index the taxi points, except a parking
    // path's end, which numbers its stand from zero and is shifted into this
    // list below. Read against the whole list, it lands on a taxi point
    // kilometres away (Dubai's stand lead-ins became one 4 km² slab).
    let mut taxi_nodes: Vec<TaxiNode> = raw
        .taxi_points
        .iter()
        .enumerate()
        .map(|(i, p)| TaxiNode {
            index: i,
            pos: LatLon::new(p.lat, p.lon),
            kind: node_kind_from_code(p.kind),
            reverse: p.orientation == 2,
        })
        .collect();

    // Prefer the complete stand key, but MSFS2024 packages sometimes emit a
    // different/empty suffix or gate-name code on the jetway child record.
    // In that case the jetway's own geographic placement is a stronger match
    // than assigning it to the first stand with a repeated number.
    let jetway_of = |j: &crate::bgl::records::raw::RawJetway,
                     parking: &raw::RawParking| {
        // Native XP12 still needs a 1500 anchor when a source jetway record
        // omits its embedded scene-object placement. Use its matched stand as
        // a safe docking anchor instead of silently dropping the jetway.
        let placed = j.placement.as_ref().and_then(|pl| {
            let pos = LatLon::new(pl.lat, pl.lon);
            pos.is_valid().then_some((pos, pl.heading))
        });
        let stand_pos = LatLon::new(parking.lat, parking.lon);
        let base = placed.or_else(|| stand_pos.is_valid().then_some((stand_pos, parking.heading)));
        super::StandJetway {
            base,
            model: match (&j.sim_object_title, &j.placement) {
                (Some(title), _) => super::JetwayModel::SimObject(title.clone()),
                (None, Some(pl)) if !pl.guid.is_nil() => super::JetwayModel::Library(pl.guid),
                _ => super::JetwayModel::Unknown,
            },
            spec: None,
            art: None,
            off_stand: false,
        }
    };
    let mut stand_jetways: Vec<Vec<super::StandJetway>> = vec![Vec::new(); raw.parkings.len()];
    let mut unmatched = Vec::new();
    let mut by_key = 0usize;
    for j in &raw.jetways {
        let key = (j.parking_number, j.parking_name, j.parking_suffix);
        match raw.parkings.iter().position(|p| {
            (p.number, p.name as u16, p.suffix as u16) == key
        }) {
            Some(i) => {
                by_key += 1;
                stand_jetways[i].push(jetway_of(j, &raw.parkings[i]));
            }
            None => unmatched.push(j),
        }
    }
    let fallback_from = unmatched.len();
    let mut fallback_by_name = 0usize;
    let mut fallback_by_position = 0usize;
    let mut fallback_unique_number = 0usize;
    for j in unmatched {
        let same_name: Vec<usize> = (0..raw.parkings.len())
            .filter(|&i| {
                raw.parkings[i].number == j.parking_number
                    && raw.parkings[i].name as u16 == j.parking_name
            })
            .collect();
        let same_number: Vec<usize> = (0..raw.parkings.len())
            .filter(|&i| raw.parkings[i].number == j.parking_number)
            .collect();

        let nearest = j.placement.as_ref().and_then(|pl| {
            let jetway_pos = LatLon::new(pl.lat, pl.lon);
            if !jetway_pos.is_valid() { return None; }
            let mut candidates: Vec<(f64, usize)> = same_number.iter().filter_map(|&i| {
                let stand_pos = LatLon::new(raw.parkings[i].lat, raw.parkings[i].lon);
                stand_pos.is_valid().then(|| (crate::geo::inverse(jetway_pos, stand_pos).0, i))
            }).filter(|(distance, _)| distance.is_finite()).collect();
            candidates.sort_by(|a, b| a.0.total_cmp(&b.0));
            let (distance, index) = *candidates.first()?;
            // A jetway base should be close to the parking stand it serves.
            // Refuse a distant or ambiguous number-only guess instead of
            // attaching a gate to the wrong pier.
            if distance > 100.0 { return None; }
            if candidates.get(1).is_some_and(|(next, _)| *next - distance < 2.0) {
                return None;
            }
            Some(index)
        });

        let chosen = nearest.or_else(|| {
            if same_name.len() == 1 { return same_name.first().copied(); }
            if same_name.len() > 1 && j.placement.is_none() {
                return same_name.iter().copied().find(|&i| stand_jetways[i].is_empty());
            }
            if same_number.len() == 1 && j.placement.is_none() {
                return same_number.first().copied();
            }
            None
        });
        if let Some(i) = chosen {
            if nearest.is_some() {
                fallback_by_position += 1;
            } else if !same_name.is_empty() {
                fallback_by_name += 1;
            } else {
                fallback_unique_number += 1;
            }
            stand_jetways[i].push(jetway_of(j, &raw.parkings[i]));
        } else {
            tracing::warn!(
                "{}: jetway record for stand number {} could not be matched unambiguously; no stand placement was created",
                raw.ident, j.parking_number,
            );
        }
    }
    tracing::debug!(
        "{}: {} jetway records, {by_key} matched by full stand key, {fallback_by_name} by number/name, {fallback_by_position} by geographic position, {fallback_unique_number} by unique stand number, {fallback_from} unmatched before fallback",
        raw.ident, raw.jetways.len()
    );
    let mut parkings = Vec::with_capacity(raw.parkings.len());
    for (i, p) in raw.parkings.iter().enumerate() {
        let index = raw.taxi_points.len() + i;
        taxi_nodes.push(TaxiNode {
            index,
            pos: LatLon::new(p.lat, p.lon),
            kind: NodeKind::Parking,
            reverse: false,
        });
        parkings.push(Parking {
            index,
            pos: LatLon::new(p.lat, p.lon),
            heading: p.heading,
            radius_m: p.radius_m,
            kind: parking_kind_from_code(p.kind),
            name: parking_display_name(p.name, p.number, p.suffix),
            airlines: p.airlines.clone(),
            jetways: std::mem::take(&mut stand_jetways[i]),
        });
    }

    let taxi_paths = raw
        .taxi_paths
        .iter()
        .map(|p| {
            let kind = path_kind_from_code(p.kind);
            let name = if kind == PathKind::Runway {
                runway_name(p.runway_number, p.runway_designator)
            } else {
                raw.taxi_names.get(p.name_index as usize).cloned().unwrap_or_default()
            };
            TaxiPath {
                start: p.start as usize,
                // A parking path's end numbers the stand itself, from zero; the
                // stands follow the taxi points in `taxi_nodes`.
                end: if kind == PathKind::Parking {
                    raw.taxi_points.len() + p.end as usize
                } else {
                    p.end as usize
                },
                kind,
                name,
                width_m: p.width_m,
                surface: surface_from_code(p.surface),
                draw_surface: p.draw_surface,
                centre_line: p.centerline,
                centre_line_lit: p.centerline_lit,
                left_edge: edge_from_code(p.left_edge),
                left_edge_lit: p.left_edge_lit,
                right_edge: edge_from_code(p.right_edge),
                right_edge_lit: p.right_edge_lit,
                material_guid: p.material,
                material_name: None,
                brightness: None,
            }
        })
        .collect();

    let aprons = raw
        .aprons
        .iter()
        .enumerate()
        .flat_map(|(index, a)| {
            let mut outlines: Vec<Vec<LatLon>> = Vec::with_capacity(1 + a.additional_outlines.len());
            outlines.push(a.vertices.iter().map(|&(lat, lon)| LatLon::new(lat, lon)).collect());
            outlines.extend(a.additional_outlines.iter().map(|outline| {
                outline.iter().map(|&(lat, lon)| LatLon::new(lat, lon)).collect()
            }));
            // Keep the primary contour as the common plane origin and heading
            // frame, but calculate repeating-texture bounds from every exterior
            // component in the original BGL record. Joining disconnected rings
            // for heading inference would invent artificial edges and could
            // rotate otherwise square pavement unpredictably.
            let has_multiple_components = outlines.len() > 1;
            let parent_frame: Vec<LatLon> = outlines.first().cloned().unwrap_or_default();
            let bounds_frame: Vec<LatLon> = if has_multiple_components {
                outlines.iter().flat_map(|outline| outline.iter().copied()).collect()
            } else {
                Vec::new()
            };
            // Some MSFS 0xD0 records (including all ten VHHH apron records)
            // store MaterialRotation as zero despite having a clear, elongated
            // outline. Resolve zero once from the primary exterior component,
            // before any clipping/splitting, then apply the same angle and
            // texture frame to every disconnected component of that record.
            let primary_vertices = outlines.first().map(|outline| outline.as_slice()).unwrap_or(&[]);
            let (uv_rotation, uv_heading_degrees) = if (raw.variant.is_msfs() || a.material.is_some()) && a.draw_surface {
                if a.uv_rotation.is_finite() && a.uv_rotation.abs() > 1.0e-5 {
                    (a.uv_rotation, Some(a.uv_rotation.to_degrees().rem_euclid(360.0)))
                } else {
                    let inferred = crate::decals::effective_apron_texture_heading(
                        primary_vertices,
                        None,
                        0.0,
                    );
                    if inferred.is_finite() && inferred > 0.01 {
                        tracing::info!(
                            "{} apron {}: inferred zero BGL texture rotation as {:.2}° from its {}-vertex primary outline ({} exterior component(s))",
                            raw.ident.as_str(),
                            index + 1,
                            inferred,
                            primary_vertices.len(),
                            outlines.len(),
                        );
                        (inferred.to_radians(), Some(inferred.rem_euclid(360.0)))
                    } else {
                        // Lock an ambiguous primary outline to north/zero for
                        // every component. Do not let a distant secondary island
                        // independently infer a different rotation.
                        (a.uv_rotation, Some(0.0))
                    }
                }
            } else {
                (a.uv_rotation, None)
            };
            outlines
                .into_iter()
                .enumerate()
                .map(move |(component_index, vertices)| Apron {
                    // With a material GUID the byte at offset 6 is flags, not a surface;
                    // the surface then comes from the material library.
                    surface: if a.material.is_some() {
                        Surface::Unknown
                    } else {
                        surface_from_code(a.surface)
                    },
                    // The MSFS flag byte does not reliably mark decals (O'Hare's base
                    // asphalt and Dubai's use different bits), so overlays are found by
                    // material name when the materials are resolved.
                    draw: a.draw_surface,
                    vertices,
                    material_guid: a.material,
                    material_name: None,
                    tint: a.tint,
                    flags: a.flags,
                    uv_scale: a.uv_scale,
                    uv_rotation,
                    uv_heading_degrees,
                    priority: a.priority,
                    clear: a.clear,
                    falloff_m: a.falloff_m,
                    decal_texture: None,
                    decal_texture_path: None,
                    brightness: None,
                    // All components from one triangulated BGL record share a
                    // tiling origin. Without the parent frame, every island would
                    // restart the texture at its own minimum and adjacent brick
                    // patterns could visibly jump at disconnected boundaries.
                    tiling_frame: if component_index == 0 { None } else { Some(parent_frame.clone()) },
                    uv_bounds_frame: has_multiple_components.then(|| bounds_frame.clone()),
                })
                .collect::<Vec<_>>()
        })
        .collect();

    let mut painted_lines: Vec<PaintedLine> = raw
        .painted_lines
        .iter()
        .map(|l| PaintedLine {
            kind: painted_line_kind_from_code(l.kind >> 1),
            true_angle: l.true_angle,
            lit: l.kind & 1 == 1,
            vertices: l.vertices.iter().map(|&(lat, lon)| LatLon::new(lat, lon)).collect(),
            material_guid: l.material,
            material_name: None,
            texture_path: None,
            strip: None,
        })
        .collect();
    for area in &raw.painted_hatched_areas {
        painted_lines.extend(painted_hatch_segments(area, LatLon::new(raw.lat, raw.lon)));
    }
    let painted_polygons = raw.painted_polygons.iter().map(|polygon| PaintedPolygon {
        colour: polygon.colour,
        vertices: polygon.vertices.iter().map(|&(lat, lon)| LatLon::new(lat, lon)).collect(),
    }).collect();

    let signs = raw
        .signs
        .iter()
        .map(|s| Sign {
            pos: LatLon::new(s.lat, s.lon),
            heading: s.heading,
            size: s.size.clamp(1, 5),
            label: s.label.clone(),
        })
        .collect();

    // A tower position equal to the airport reference means it was never set.
    // MSFS 2024 leaves the field zeroed, which decodes to 90N 180W, so the
    // tower must also be near the airport.
    let tower_pos = LatLon::new(raw.tower_lat, raw.tower_lon);
    let datum = LatLon::new(raw.lat, raw.lon);
    let near = tower_pos.is_valid() && datum.is_valid() && crate::geo::inverse(datum, tower_pos).0 < 10_000.0;
    let tower = if near && (raw.tower_alt_m - raw.alt_m).abs() > 0.5 {
        Some(Tower {
            pos: tower_pos,
            elevation_m: raw.tower_alt_m,
            has_object: raw.has_tower_obj,
        })
    } else {
        None
    };

    Airport {
        icao: raw.ident.clone(),
        name: raw.name.clone(),
        city: None,
        state: None,
        country: None,
        region: Some(raw.region.clone()).filter(|s| !s.is_empty()),
        datum: LatLon::new(raw.lat, raw.lon),
        elevation_m: raw.alt_m,
        magvar: raw.magvar,
        closed: raw.closed,
        flatten: false,
        tower,
        runways,
        helipads,
        starts,
        coms,
        taxi_nodes,
        taxi_paths,
        parkings,
        aprons,
        apron_edge_lights: raw
            .apron_edge_lights
            .iter()
            .map(|s| LightString {
                name: s.name.clone(),
                points: s.vertices.iter().map(|&(lat, lon)| LatLon::new(lat, lon)).collect(),
                preset: light_preset_for(&raw.light_presets, &s.name),
                spacing: s.spacing,
            })
            .collect(),
        painted_lines,
        painted_polygons,
        signs,
        windsocks: Vec::new(),
        beacons: Vec::new(),
        projected_meshes: raw
            .projected_meshes
            .iter()
            .map(|m| ProjectedMesh { placement: m.placement.clone(), layer: m.layer })
            .collect(),
        replaces_stock: raw.delete_airport,
        source: SourceInfo {
            file: file.to_string(),
            package: package.to_string(),
            sim,
            layout: raw.variant.label().to_string(),
        },
        warnings: raw.warnings.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bgl::records::raw::{RawJetway, RawParking, RawTaxiPath, RawTaxiPoint};

    #[test]
    fn painted_hatched_area_becomes_clipped_yellow_line_segments() {
        let datum = LatLon::new(25.0, 55.0);
        let area = raw::RawPaintedHatchedArea {
            kind: 13,
            heading_deg: 90.0,
            spacing_m: 10.0,
            vertices: vec![
                (25.0000, 55.0000),
                (25.0000, 55.0010),
                (25.0010, 55.0010),
                (25.0010, 55.0000),
            ],
        };
        let lines = painted_hatch_segments(&area, datum);
        assert!(lines.len() >= 5, "expected multiple clipped hatch lines, got {}", lines.len());
        assert!(lines.iter().all(|line| line.kind == PaintedLineKind::WideYellow));
        assert!(lines.iter().all(|line| line.true_angle == 4 && line.vertices.len() == 2));
        assert!(lines.iter().all(|line| line.vertices.iter().all(|p|
            p.lat >= 25.0 - 1e-7 && p.lat <= 25.001 + 1e-7
                && p.lon >= 55.0 - 1e-7 && p.lon <= 55.001 + 1e-7
        )), "hatch segments must stay inside the source polygon");
    }

    #[test]
    fn lighted_painted_hatched_area_uses_same_style_and_lit_flag() {
        let (kind, lit) = painted_hatch_kind(34); // WIDE_YELLOW_LIGHTED
        assert_eq!(kind, PaintedLineKind::WideYellow);
        assert!(lit);
        assert_eq!(painted_hatch_kind(13), (PaintedLineKind::WideYellow, false));
    }

    #[test]
    fn surface_codes_map_to_materials() {
        assert_eq!(surface_from_code(0x04), Surface::Asphalt);
        assert_eq!(surface_from_code(0x00), Surface::Concrete);
        assert_eq!(surface_from_code(0x01), Surface::Grass);
        assert_eq!(surface_from_code(0x02), Surface::Water);
        assert_eq!(surface_from_code(0x7E), Surface::Unknown);
    }

    #[test]
    fn parking_names_match_the_simulator() {
        // GATE_A (0x0C) number 12 with no suffix.
        assert_eq!(parking_display_name(0x0C, 12, 0x00), "A12");
        // GATE_A number 12 with suffix GATE_C (0x0E).
        assert_eq!(parking_display_name(0x0C, 12, 0x0E), "A12C");
        assert_eq!(parking_display_name(0x01, 5, 0x00), "Parking 5");
        assert_eq!(parking_display_name(0x0A, 4, 0x00), "Gate 4");
        assert_eq!(parking_display_name(0x03, 2, 0x00), "NE Parking 2");
        assert_eq!(parking_display_name(0x25, 1, 0x00), "Z1");
    }

    #[test]
    fn pattern_flags_are_inverted() {
        // A clear bit means the operation is allowed.
        let end = runway_end(&raw::RawRunwayEnd::default(), 0, true, 0b0000_0000);
        assert!(end.takeoff && end.landing);
        let end = runway_end(&raw::RawRunwayEnd::default(), 0, true, 0b0000_0011);
        assert!(!end.takeoff && !end.landing);
        // The secondary end uses different bits.
        let end = runway_end(&raw::RawRunwayEnd::default(), 0, false, 0b0001_1000);
        assert!(!end.takeoff && !end.landing);
    }

    #[test]
    fn closed_and_stol_flags_pick_the_right_end() {
        let primary = runway_end(&raw::RawRunwayEnd::default(), 1 << 9, true, 0);
        assert!(primary.closed);
        let secondary = runway_end(&raw::RawRunwayEnd::default(), 1 << 9, false, 0);
        assert!(!secondary.closed);
        let secondary = runway_end(&raw::RawRunwayEnd::default(), 1 << 10, false, 0);
        assert!(secondary.closed);
    }

    #[test]
    fn ball_and_panels_follow_the_sdk_remap() {
        // SDK: BALL is presently remapped to PVASI, PANELS to PAPI2.
        assert_eq!(vasi_from_code(0x0C), VasiKind::PulsatingVasi);
        assert_eq!(vasi_from_code(0x0D), VasiKind::Apap);
        assert_eq!(vasi_from_code(0x0E), VasiKind::Papi2);
        assert_eq!(vasi_from_code(0x0F), VasiKind::None);
    }

    #[test]
    fn vasi_position_fields_are_carried_in_metres() {
        let end_raw = raw::RawRunwayEnd {
            vasi_left: Some(raw::RawVasi {
                kind: 0x08,
                bias_x: 37.56,
                bias_z: 1298.5,
                spacing: 91.44,
                pitch: 3.0,
            }),
            vasi_right: Some(raw::RawVasi {
                kind: 0x08,
                bias_x: -5.0,
                bias_z: f32::NAN,
                ..Default::default()
            }),
            ..Default::default()
        };
        let end = runway_end(&end_raw, 0, true, 0);
        assert_eq!(end.vasi.len(), 2);
        assert_eq!(
            (end.vasi[0].bias_x, end.vasi[0].bias_z, end.vasi[0].spacing),
            (37.56, 1298.5, 91.44)
        );
        assert_eq!((end.vasi[1].bias_x, end.vasi[1].bias_z), (0.0, 0.0));
    }

    #[test]
    fn vasi_without_a_pitch_gets_a_three_degree_default() {
        let end_raw = raw::RawRunwayEnd {
            vasi_right: Some(raw::RawVasi {
                kind: 0x08,
                pitch: 0.0,
                ..Default::default()
            }),
            ..Default::default()
        };
        let end = runway_end(&end_raw, 0, true, 0);
        assert_eq!(end.vasi.len(), 1);
        assert_eq!(end.vasi[0].kind, VasiKind::Papi4);
        assert_eq!(end.vasi[0].side, Side::Right);
        assert_eq!(end.vasi[0].angle, 3.0);
    }

    #[test]
    fn parkings_continue_the_taxi_point_index_space() {
        let raw = RawAirport {
            ident: "OMDB".into(),
            variant: Variant::Msfs2020,
            taxi_points: vec![RawTaxiPoint::default(); 3],
            parkings: vec![
                RawParking {
                    number: 1,
                    name: 0x0C,
                    kind: 0x0A,
                    ..Default::default()
                },
                RawParking {
                    number: 2,
                    name: 0x0C,
                    kind: 0x0A,
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        let ap = airport_from_raw(raw, "f.bgl", "pkg");
        assert_eq!(ap.taxi_nodes.len(), 5);
        assert_eq!(ap.parkings[0].index, 3, "first parking follows the last taxi point");
        assert_eq!(ap.parkings[1].index, 4);
        assert_eq!(ap.taxi_nodes[3].kind, NodeKind::Parking);
        assert_eq!(ap.parkings[0].name, "A1");
    }

    #[test]
    fn parking_paths_end_at_their_stand() {
        let raw = RawAirport {
            ident: "OMDB".into(),
            variant: Variant::Msfs2020,
            taxi_points: vec![RawTaxiPoint::default(); 3],
            parkings: vec![RawParking::default(); 2],
            taxi_paths: vec![
                RawTaxiPath {
                    start: 0,
                    end: 1,
                    kind: 3, // parking, to the second stand
                    ..Default::default()
                },
                RawTaxiPath {
                    start: 0,
                    end: 1,
                    kind: 1, // taxi
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        let ap = airport_from_raw(raw, "f.bgl", "pkg");
        assert_eq!(ap.taxi_paths[0].end, 4, "the second stand follows the three taxi points");
        assert_eq!(ap.taxi_nodes[4].kind, NodeKind::Parking);
        assert_eq!(ap.taxi_paths[1].end, 1, "other paths end at a taxi point");
    }

    #[test]
    fn jetways_attach_by_stand_number_and_name() {
        let raw = RawAirport {
            variant: Variant::Msfs2020,
            parkings: vec![
                RawParking {
                    number: 9,
                    name: 0x0C, // A9
                    lat: 25.2528,
                    lon: 55.3644,
                    heading: 90.0,
                    ..Default::default()
                },
                RawParking {
                    number: 9,
                    name: 0x0D, // B9
                    lat: 25.2529,
                    lon: 55.3645,
                    heading: 270.0,
                    ..Default::default()
                },
            ],
            jetways: vec![RawJetway {
                parking_number: 9,
                parking_name: 0x0D,
                placement: None,
                ..Default::default()
            }],
            ..Default::default()
        };
        let ap = airport_from_raw(raw, "f.bgl", "pkg");
        assert!(ap.parkings[0].jetways.is_empty(), "A9 has no jetway");
        assert_eq!(ap.parkings[1].jetways.len(), 1, "B9 has the jetway");
        assert!(ap.parkings[1].jetways[0].base.is_some(), "native jetways need a usable stand anchor when the embedded placement is missing");
    }

    #[test]
    fn jetways_match_the_stand_suffix() {
        let stand = |suffix| RawParking {
            number: 10,
            name: 0x0E,
            suffix,
            ..Default::default()
        };
        let jetway = |suffix| RawJetway {
            parking_number: 10,
            parking_name: 0x0E,
            parking_suffix: suffix,
            ..Default::default()
        };
        let raw = RawAirport {
            variant: Variant::Msfs2020,
            // C10, C10A and C10W.
            parkings: vec![stand(0), stand(12), stand(34)],
            jetways: vec![jetway(34), jetway(0), jetway(12)],
            ..Default::default()
        };
        let ap = airport_from_raw(raw, "f.bgl", "pkg");
        let counts: Vec<usize> = ap.parkings.iter().map(|p| p.jetways.len()).collect();
        assert_eq!(counts, vec![1, 1, 1], "each stand keeps its own jetway");
    }

    #[test]
    fn jetways_use_geographic_position_when_msfs2024_stand_suffix_differs() {
        let raw = RawAirport {
            variant: Variant::Msfs2024,
            parkings: vec![
                RawParking { number: 31, name: 0x0C, lat: 22.3000, lon: 113.9000, heading: 90.0, ..Default::default() },
                RawParking { number: 31, name: 0x0D, lat: 22.3000, lon: 113.9020, heading: 270.0, ..Default::default() },
            ],
            jetways: vec![RawJetway {
                parking_number: 31,
                parking_name: 0xFFFF, // source child uses an unmatched/unknown gate code
                parking_suffix: 99,
                placement: Some(crate::bgl::records::scenery::RawPlacement {
                    lat: 22.3000,
                    lon: 113.90195,
                    alt_m: 0.0,
                    agl: true,
                    pitch: 0.0,
                    bank: 0.0,
                    heading: 180.0,
                    scale: 1.0,
                    guid: crate::bgl::guid::Guid::NIL,
                }),
                ..Default::default()
            }],
            ..Default::default()
        };
        let airport = airport_from_raw(raw, "airport.bgl", "test");
        assert!(airport.parkings[0].jetways.is_empty(), "the nearby A31 stand must not steal the B31 jetway");
        assert_eq!(airport.parkings[1].jetways.len(), 1);
        assert_eq!(airport.parkings[1].jetways[0].base.unwrap().0, LatLon::new(22.3000, 113.90195));
    }

    #[test]
    fn jetway_without_embedded_placement_uses_its_matched_stand_anchor() {
        let raw = RawAirport {
            variant: Variant::Msfs2024,
            parkings: vec![RawParking {
                number: 42, name: 0x0C, suffix: 0,
                lat: 22.3010, lon: 113.9030, heading: 123.0,
                ..Default::default()
            }],
            jetways: vec![RawJetway {
                parking_number: 42, parking_name: 0x0C, parking_suffix: 0,
                placement: None,
                ..Default::default()
            }],
            ..Default::default()
        };
        let airport = airport_from_raw(raw, "airport.bgl", "test");
        let jetway = &airport.parkings[0].jetways[0];
        let (position, heading) = jetway.base.expect("native XP12 jetway remains placeable");
        assert_eq!(position, LatLon::new(22.3010, 113.9030));
        assert_eq!(heading, 123.0);
    }

    #[test]
    fn runway_paths_take_their_name_from_the_runway_number() {
        let raw = RawAirport {
            variant: Variant::Msfs2020,
            taxi_names: vec!["".into(), "A".into()],
            taxi_paths: vec![
                RawTaxiPath {
                    kind: 2, // runway
                    name_index: 12,
                    runway_number: 12,
                    runway_designator: 1,
                    ..Default::default()
                },
                RawTaxiPath {
                    kind: 1, // taxi
                    name_index: 1,
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        let ap = airport_from_raw(raw, "f.bgl", "pkg");
        assert_eq!(ap.taxi_paths[0].name, "12L");
        assert_eq!(ap.taxi_paths[1].name, "A");
    }

    #[test]
    fn tower_is_dropped_when_it_sits_at_the_airport_datum() {
        let raw = RawAirport {
            variant: Variant::Msfs2020,
            lat: 25.25,
            lon: 55.36,
            alt_m: 19.0,
            tower_lat: 25.25,
            tower_lon: 55.36,
            tower_alt_m: 19.0,
            ..Default::default()
        };
        assert!(airport_from_raw(raw, "f.bgl", "pkg").tower.is_none());
    }

    #[test]
    fn tower_is_dropped_when_its_position_is_blank() {
        let raw = RawAirport {
            variant: Variant::Msfs2020,
            lat: 25.25,
            lon: 55.36,
            alt_m: 19.0,
            tower_lat: 90.0,
            tower_lon: -180.0,
            tower_alt_m: 19.0,
            ..Default::default()
        };
        assert!(airport_from_raw(raw, "f.bgl", "pkg").tower.is_none());
    }

    #[test]
    fn a_helipad_start_without_a_pad_gets_one() {
        let raw = RawAirport {
            variant: Variant::Msfs2024,
            starts: vec![crate::bgl::records::raw::RawStart {
                kind: 3,
                lat: 25.1413,
                lon: 55.1852,
                heading: 45.0,
                ..Default::default()
            }],
            ..Default::default()
        };
        let ap = airport_from_raw(raw, "f.bgl", "pkg");
        assert_eq!(ap.helipads.len(), 1);
        assert_eq!(ap.helipads[0].heading, 45.0);
    }

    #[test]
    fn painted_line_type_byte_carries_a_lighted_bit() {
        let raw = RawAirport {
            variant: Variant::Msfs2024,
            painted_lines: vec![
                crate::bgl::records::raw::RawPaintedLine {
                    kind: 5,
                    true_angle: 2,
                    vertices: vec![(25.0, 55.0), (25.001, 55.0)],
                    ..Default::default()
                },
                crate::bgl::records::raw::RawPaintedLine {
                    kind: 36,
                    vertices: vec![(25.0, 55.0), (25.001, 55.0)],
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        let ap = airport_from_raw(raw, "f.bgl", "pkg");
        assert_eq!(ap.painted_lines[0].kind, PaintedLineKind::HoldShortBackward);
        assert_eq!(ap.painted_lines[0].true_angle, 2, "MSFS true-angle metadata survives model conversion");
        assert!(ap.painted_lines[0].lit);
        assert_eq!(ap.painted_lines[1].kind, PaintedLineKind::SlimRed);
        assert!(!ap.painted_lines[1].lit);
    }

    #[test]
    fn com_types_survive_the_p3d_prefix() {
        assert_eq!(com_from_code(0x0006), ComKind::Tower);
        assert_eq!(com_from_code(0x0706), ComKind::Tower);
        assert_eq!(com_from_code(0x000C), ComKind::Awos);
        assert_eq!(com_from_code(0x00FF), ComKind::Unknown);
    }

    #[test]
    fn marking_flags_decode() {
        let m = markings_from_flags(0b0100_0011, 0);
        assert!(m.edges && m.threshold && m.precision);
        assert!(!m.touchdown && !m.dashes);
        assert!(!m.alternate);
        assert!(markings_from_flags(1 << 13, 0).alternate);
        assert!(markings_from_flags(0, 1 << 5).alternate, "alternate precision lives in light_flags bit 5");
        assert!(!markings_from_flags(1 << 21, 0).alternate, "marking_flags is only 16 bits wide");
    }
    #[test]
    fn material_backed_zero_rotation_apron_stores_one_inferred_heading() {
        use crate::geo::Plane;
        use crate::bgl::guid::Guid;

        let datum = LatLon::new(22.31610842, 113.91379014);
        let plane = Plane::new(datum);
        let expected = 79.64f64;
        let angle = expected.to_radians();
        let along = (angle.sin(), angle.cos());
        let across = (angle.cos(), -angle.sin());
        // Keep the collected coordinate type explicit: `clone()` below is
        // otherwise not enough for inference through the RawApron literals.
        let vertices: Vec<(f64, f64)> =
            [(-300.0, -70.0), (300.0, -70.0), (300.0, 70.0), (-300.0, 70.0)]
            .into_iter()
            .map(|(x, y)| {
                let east = along.0 * x + across.0 * y;
                let north = along.1 * x + across.1 * y;
                let point = plane.to_latlon(east, north);
                (point.lat, point.lon)
            })
            .collect();
        let raw = RawAirport {
            ident: "VHHH".into(),
            lat: datum.lat,
            lon: datum.lon,
            variant: Variant::Msfs2020,
            aprons: {
                let textured_ground = raw::RawApron {
                    draw_surface: true,
                    material: Some(Guid([0x2b; 16])),
                    uv_scale: 25.0,
                    uv_rotation: 0.0,
                    vertices: vertices.clone(),
                    ..Default::default()
                };
                vec![
                    textured_ground.clone(),
                    raw::RawApron { draw_surface: false, ..textured_ground },
                    raw::RawApron {
                        draw_surface: true,
                        material: None,
                        uv_rotation: 0.0,
                        vertices,
                        ..Default::default()
                    },
                ]
            },
            ..Default::default()
        };
        let mut airport = airport_from_raw(raw, "VHHH.bgl", "VHHH");
        assert_eq!(airport.aprons.len(), 3);
        assert!((airport.aprons[0].uv_rotation.to_degrees() - expected as f32).abs() < 0.1,
            "the neutral model must store the inferred non-zero rotation, got {:.2}°",
            airport.aprons[0].uv_rotation.to_degrees());
        assert_eq!(airport.aprons[1].uv_rotation, 0.0,
            "an undrawn decal/marking must retain its source UV orientation");
        assert!((airport.aprons[2].uv_rotation.to_degrees() - expected as f32).abs() < 0.1,
            "a drawn zero-rotation pavement must get its geometry heading even when its material GUID is unresolved");

        // Follow the stored value all the way into the projected ground POL.
        airport.aprons[0].decal_texture = Some("VHHH_APRON_ALBEDO.PNG".into());
        let ground = crate::decals::airport_ground(&airport.aprons);
        assert_eq!(ground.len(), 1);
        let expected_uvs = crate::decals::texture_polygon(
            &airport.aprons[0].vertices,
            25.0,
            airport.aprons[0].uv_rotation,
            false,
        ).unwrap();
        assert_eq!(ground[0].points, expected_uvs,
            "the projected ground texture must consume the heading stored by BGL conversion");
        let zero_uvs = crate::decals::texture_polygon(
            &airport.aprons[0].vertices, 25.0, 0.0, false,
        ).unwrap();
        assert_ne!(ground[0].points, zero_uvs,
            "the projected ground texture must not silently revert to zero degrees");
    }

    #[test]
    fn disconnected_msfs_apron_components_keep_one_shared_texture_frame() {
        use crate::bgl::guid::Guid;

        let first = vec![
            (22.3000, 113.9000),
            (22.3000, 113.9010),
            (22.3010, 113.9010),
            (22.3010, 113.9000),
        ];
        let second = vec![
            (22.3030, 113.9030),
            (22.3030, 113.9040),
            (22.3040, 113.9040),
            (22.3040, 113.9030),
        ];
        let raw = RawAirport {
            ident: "VHHH".into(),
            variant: Variant::Msfs2020,
            aprons: vec![raw::RawApron {
                draw_surface: true,
                material: Some(Guid([0x41; 16])),
                uv_scale: 12.5,
                uv_rotation: 0.3,
                vertices: first,
                additional_outlines: vec![second],
                ..Default::default()
            }],
            ..Default::default()
        };
        let mut airport = airport_from_raw(raw, "VHHH.bgl", "VHHH");
        assert_eq!(airport.aprons.len(), 2, "both exterior components must survive model conversion");
        assert_eq!(airport.aprons[0].tiling_frame, None,
            "the primary component remains its own heading/origin frame");
        assert_eq!(airport.aprons[1].tiling_frame, Some(airport.aprons[0].vertices.clone()),
            "the secondary component uses the primary contour for its heading/origin frame");
        let shared_bounds = airport.aprons[0].uv_bounds_frame.clone().expect("multi-component apron uses union texture bounds");
        assert_eq!(airport.aprons[1].uv_bounds_frame, Some(shared_bounds.clone()),
            "all components share the complete record's texture bounds");
        assert_eq!(shared_bounds.len(), 8, "the bounds include vertices from every exterior component");
        assert_eq!(airport.aprons[0].uv_heading_degrees, Some(0.3f32.to_degrees().rem_euclid(360.0)));
        assert_eq!(airport.aprons[1].uv_heading_degrees, airport.aprons[0].uv_heading_degrees,
            "all components must share the record's resolved heading");

        for apron in &mut airport.aprons {
            apron.decal_texture = Some("BRICK_PAVEMENT.PNG".into());
        }
        let ground = crate::decals::airport_ground(&airport.aprons);
        assert_eq!(ground.len(), 2, "both disconnected brick islands must be draped");
        let expected_second = crate::decals::texture_polygon(
            &airport.aprons[1].vertices,
            airport.aprons[1].uv_scale * 1.5,
            airport.aprons[1].uv_rotation,
            false,
        ).unwrap();
        let framed_first = crate::decals::texture_polygon_in_with_bounds(
            &airport.aprons[0].vertices,
            None,
            Some(&shared_bounds),
            airport.aprons[0].uv_scale * 1.5,
            airport.aprons[0].uv_rotation,
            false,
        ).unwrap();
        let framed_second = crate::decals::texture_polygon_in_with_bounds(
            &airport.aprons[1].vertices,
            airport.aprons[1].tiling_frame.as_deref(),
            Some(&shared_bounds),
            airport.aprons[1].uv_scale * 1.5,
            airport.aprons[1].uv_rotation,
            false,
        ).unwrap();
        assert_eq!(ground[0].points, framed_first, "the primary component must also use the union frame");
        assert_eq!(ground[1].points, framed_second);
        assert_ne!(ground[1].points, expected_second,
            "the extra component must not reset its repeating brick texture at its own corner");
    }

    #[test]
    fn ambiguous_primary_apron_locks_heading_for_elongated_secondary_component() {
        use crate::bgl::guid::Guid;

        let first = vec![
            (22.3000, 113.9000),
            (22.3000, 113.9001),
            (22.3001, 113.9001),
            (22.3001, 113.9000),
        ];
        // The secondary island has an unambiguous east-west major axis. It
        // must not use that shape to invent a different heading for the same
        // original BGL apron record whose primary contour is nearly square.
        let second = vec![
            (22.3030, 113.9030),
            (22.3030, 113.9060),
            (22.3032, 113.9060),
            (22.3032, 113.9030),
        ];
        let raw = RawAirport {
            ident: "VHHH".into(),
            variant: Variant::Msfs2020,
            aprons: vec![raw::RawApron {
                draw_surface: true,
                material: Some(Guid([0x42; 16])),
                uv_scale: 25.0,
                uv_rotation: 0.0,
                vertices: first,
                additional_outlines: vec![second],
                ..Default::default()
            }],
            ..Default::default()
        };
        let mut airport = airport_from_raw(raw, "VHHH.bgl", "VHHH");
        assert_eq!(airport.aprons.len(), 2);
        assert_eq!(airport.aprons[0].uv_heading_degrees, Some(0.0));
        assert_eq!(airport.aprons[1].uv_heading_degrees, Some(0.0));
        for apron in &mut airport.aprons {
            apron.decal_texture = Some("BRICK_PAVEMENT.PNG".into());
        }
        let ground = crate::decals::airport_ground(&airport.aprons);
        assert_eq!(ground.len(), 2);
        let zero = crate::decals::texture_polygon_in_with_bounds(
            &airport.aprons[1].vertices,
            airport.aprons[1].tiling_frame.as_deref(),
            airport.aprons[1].uv_bounds_frame.as_deref(),
            37.5,
            0.0,
            false,
        ).unwrap();
        let secondary_axis = crate::decals::texture_polygon_in_with_bounds(
            &airport.aprons[1].vertices,
            airport.aprons[1].tiling_frame.as_deref(),
            airport.aprons[1].uv_bounds_frame.as_deref(),
            37.5,
            std::f32::consts::FRAC_PI_2,
            false,
        ).unwrap();
        assert_eq!(ground[1].points, zero,
            "the projected texture must use the single heading resolved from the primary contour");
        assert_ne!(ground[1].points, secondary_axis,
            "the elongated secondary outline must not rotate the texture independently");
    }

    #[test]
    fn an_apron_carries_its_opacity_and_falloff_from_the_record() {
        let soft = raw::RawApron { clear: 255 - 138, falloff_m: 20.0, ..Default::default() };
        let plain = raw::RawApron::default();
        let raw = RawAirport { ident: "KTST".into(), aprons: vec![soft, plain], ..Default::default() };
        let ap = airport_from_raw(raw, "f", "p");
        assert_eq!((ap.aprons[0].opacity(), ap.aprons[0].falloff_m), (138, 20.0));
        assert_eq!((ap.aprons[1].opacity(), ap.aprons[1].falloff_m), (255, 0.0), "a default record is opaque");
    }

    #[test]
    fn a_light_string_gets_the_definition_of_the_preset_it_names() {
        use crate::bgl::records::raw::{RawLightPreset, RawLightString, RawPresetEntry};
        let entry = RawPresetEntry { kind: 2, rgb: [255, 0, 0], across: -90.0, height: 0.7, ..Default::default() };
        let raw = RawAirport {
            ident: "KTST".into(),
            apron_edge_lights: ["stop", "other", ""]
                .iter()
                .map(|n| RawLightString { name: n.to_string(), vertices: vec![(1.0, 2.0), (1.0, 2.001)], spacing: 3.5 })
                .collect(),
            light_presets: vec![
                RawLightPreset { name: "stop".into(), entries: vec![entry] },
                RawLightPreset { name: "other".into(), entries: vec![] },
            ],
            ..Default::default()
        };
        let ap = airport_from_raw(raw, "f", "p");
        let def = ap.apron_edge_lights[0].preset.as_ref().expect("joined by name");
        assert_eq!(def.len(), 1);
        assert_eq!((def[0].kind, def[0].rgb, def[0].across, def[0].height), (2, [255, 0, 0], -90.0, 0.7));
        assert!(ap.apron_edge_lights[1].preset.is_none(), "a preset without entries is no definition");
        assert!(ap.apron_edge_lights[2].preset.is_none(), "an unnamed string has none");
        assert!(ap.apron_edge_lights.iter().all(|s| s.spacing == 3.5), "the MSFS spacing is carried");
    }
}
