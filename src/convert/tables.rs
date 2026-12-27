//! Code tables mapping MSFS concepts onto apt.dat values.
//!
//! These are judgement calls as much as lookups: MSFS has two dozen surface
//! materials, X-Plane has a handful, and several MSFS lighting systems have no
//! exact X-Plane twin. Each choice here picks the closest visual result.

use crate::model::{luma, AlsSystem, Apron, ComKind, LightLevel, RunwayMarkings, Side, Surface, VasiKind};
use crate::xplane::apt::{row, surface};

/// Nearest X-Plane surface code.
pub fn surface_code(s: &Surface) -> u8 {
    match s {
        Surface::Asphalt | Surface::Bituminous | Surface::Tarmac | Surface::Macadam | Surface::OilTreated => {
            surface::ASPHALT
        }
        Surface::Concrete | Surface::Cement | Surface::Brick | Surface::SteelMats | Surface::Planks => {
            surface::CONCRETE
        }
        Surface::Grass => surface::GRASS,
        Surface::Dirt | Surface::Clay | Surface::Sand | Surface::Shale | Surface::Coral => surface::DIRT,
        Surface::Gravel => surface::GRAVEL,
        Surface::Snow | Surface::Ice => surface::SNOW_ICE,
        Surface::Water => surface::WATER,
        Surface::Transparent => surface::TRANSPARENT,
        Surface::Unknown => surface::ASPHALT,
    }
}

/// X-Plane 12 surface code with a shade chosen from a brightness (0..=255):
/// the asphalt variants 20/24/27/31/35 run from light to near black and the
/// concrete variants 50/53/55 from new to dark. The steps sit halfway between
/// the lumas of X-Plane's own pavement textures (asphalt 130, 108, 89, 62, 46;
/// concrete 177, 136, 116), so a brightness picks the family whose albedo it
/// is nearest. Without a brightness the plain X-Plane 11 codes stand.
pub fn shaded_surface_code(s: &Surface, brightness: Option<u8>) -> u8 {
    let base = surface_code(s);
    match (base, brightness) {
        (surface::ASPHALT, Some(b)) => match b {
            120.. => 20,
            99..=119 => 24,
            76..=98 => 27,
            55..=75 => 31,
            _ => 35,
        },
        (surface::CONCRETE, Some(b)) => match b {
            157.. => 50,
            126..=156 => 53,
            _ => 55,
        },
        _ => base,
    }
}

/// The albedo an apt.dat pavement row needs so that X-Plane shows it at the
/// luma `l` MSFS shows (see [`Apron::colour`]).
///
/// X-Plane draws its own pavement rows brighter than their albedo `a`: the
/// screen value is `1.56 a` up to an albedo of 60 (screen 94), then bends into
/// a shoulder towards 300, `s = 300 - 206 exp(-1.56 (a - 60) / 206)`. This is
/// the inverse: `l / 1.56` for `l` up to 94, and
/// `60 + (206 / 1.56) ln(206 / (300 - l))` above it, rounded half away from
/// zero and clamped to 0..=255. It replaces the single factor the shade used
/// to be scaled by, which was wrong in shape. The rows follow a brighter curve
/// than the drapes (see [`crate::model::xp_colour`]), so the two differ.
pub fn row_albedo(l: u8) -> u8 {
    let l = l as f64;
    let a = if l <= 94.0 { l / 1.56 } else { 60.0 + (206.0 / 1.56) * (206.0 / (300.0 - l)).ln() };
    a.round().clamp(0.0, 255.0) as u8
}

/// The apt.dat surface code of a drawn apron. A runway row takes the code of
/// the pieces that cover its rectangle (`runways::cover_shares`).
///
/// The shade comes from the colour MSFS shows the apron in (its tint, see
/// [`Apron::colour`]): the luma of that colour taken through [`row_albedo`] to
/// the albedo X-Plane needs to show it; an apron with no colour keeps the mean
/// of its texture, and one with neither the plain code. The class (asphalt or
/// concrete) is the apron's own surface.
pub fn apron_code(a: &Apron) -> u8 {
    let shade = a.colour().map(|c| row_albedo(luma(c))).or(a.brightness);
    shaded_surface_code(&a.surface, shade)
}

/// Runway marking style for one end.
///
/// Precision beats non-precision beats visual; MSFS's "alternate" flags mark the
/// ICAO layout, which X-Plane calls EASA.
pub fn marking_code(m: &RunwayMarkings) -> u8 {
    if m.precision {
        if m.alternate {
            7
        } else {
            3
        }
    } else if m.touchdown || m.fixed_distance {
        if m.alternate {
            6
        } else {
            2
        }
    } else if m.threshold || m.ident || m.edges || m.dashes {
        1
    } else {
        0
    }
}

/// Approach lighting system code.
pub fn als_code(a: AlsSystem) -> u8 {
    match a {
        AlsSystem::None => 0,
        AlsSystem::Alsf1 => 1,
        AlsSystem::Alsf2 => 2,
        AlsSystem::Calvert => 3,
        AlsSystem::Calvert2 => 4,
        AlsSystem::Ssalr => 5,
        AlsSystem::Ssalf => 6,
        // X-Plane has one "SALS" type for the whole simplified family.
        AlsSystem::Sals | AlsSystem::Ssals | AlsSystem::Salsf => 7,
        AlsSystem::Malsr => 8,
        AlsSystem::Malsf => 9,
        AlsSystem::Mals => 10,
        AlsSystem::Odals => 11,
        AlsSystem::Rail => 12,
    }
}

pub fn edge_light_code(l: LightLevel) -> u8 {
    match l {
        LightLevel::None => 0,
        LightLevel::Low => 1,
        LightLevel::Medium => 2,
        LightLevel::High => 3,
    }
}

/// The 8.33 kHz frequency row for a radio service, if X-Plane has one.
pub fn com_code(k: ComKind) -> Option<u16> {
    Some(match k {
        ComKind::Atis | ComKind::Awos | ComKind::Asos => row::FREQ_AWOS,
        ComKind::Unicom | ComKind::Ctaf | ComKind::Multicom => row::FREQ_CTAF,
        ComKind::Clearance | ComKind::ClearancePreTaxi | ComKind::RemoteClearance => row::FREQ_CLEARANCE,
        ComKind::Ground => row::FREQ_GROUND,
        ComKind::Tower => row::FREQ_TOWER,
        ComKind::Approach => row::FREQ_APPROACH,
        ComKind::Departure => row::FREQ_DEPARTURE,
        ComKind::Center | ComKind::Fss | ComKind::Unknown => return None,
    })
}

/// Light object type for a glideslope indicator on a given side.
pub fn vasi_code(k: VasiKind, side: Side) -> Option<u8> {
    Some(match (k, side) {
        (VasiKind::Papi4, Side::Left) => 2,
        (VasiKind::Papi4, Side::Right) => 3,
        (VasiKind::Vasi | VasiKind::PulsatingVasi | VasiKind::TVasi | VasiKind::Ball, _) => 1,
        (VasiKind::TriColor, _) => 5,
        // X-Plane's two-light objects: the PAPI-2 of MSFS and the APAPI.
        (VasiKind::Papi2 | VasiKind::Apap, Side::Left) => 7,
        (VasiKind::Papi2 | VasiKind::Apap, Side::Right) => 8,
        (VasiKind::None, _) => return None,
    })
}

/// ICAO aircraft size class from wingspan in metres.
/// The MSFS radius is the wingspan rounded up to a whole metre, halved, so a radius-18 stand
/// (an A320, 35.8 m) has span 36.0 and is class C, as Laminar and the ICAO code letters have it.
pub fn width_class_from_span(span_m: f32) -> char {
    match span_m {
        s if s <= 15.0 => 'A',
        s if s <= 24.0 => 'B',
        s if s <= 36.0 => 'C',
        s if s <= 52.0 => 'D',
        s if s <= 65.0 => 'E',
        _ => 'F',
    }
}

/// ICAO taxiway class from pavement width in metres (Annex 14 minimum widths).
pub fn width_class_from_taxiway(width_m: f32) -> char {
    match width_m {
        w if w < 10.5 => 'A',
        w if w < 15.0 => 'B',
        w if w < 18.0 => 'C',
        w if w < 23.0 => 'D',
        w if w < 25.0 => 'E',
        _ => 'F',
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn surfaces_collapse_to_the_nearest_texture() {
        assert_eq!(surface_code(&Surface::Tarmac), surface::ASPHALT);
        assert_eq!(surface_code(&Surface::Cement), surface::CONCRETE);
        assert_eq!(surface_code(&Surface::Sand), surface::DIRT);
        assert_eq!(surface_code(&Surface::Water), surface::WATER);
        assert_eq!(surface_code(&Surface::Transparent), surface::TRANSPARENT);
        // iniBuilds' Dubai: taxiway asphalt averages 75, concrete tiles 141,
        // Asobo's cement 107.
        assert_eq!(shaded_surface_code(&Surface::Asphalt, Some(75)), 31);
        assert_eq!(shaded_surface_code(&Surface::Asphalt, Some(40)), 35);
        assert_eq!(shaded_surface_code(&Surface::Asphalt, Some(120)), 20);
        assert_eq!(shaded_surface_code(&Surface::Concrete, Some(141)), 53);
        assert_eq!(shaded_surface_code(&Surface::Cement, Some(107)), 55);
        assert_eq!(shaded_surface_code(&Surface::Concrete, Some(80)), 55);
        assert_eq!(shaded_surface_code(&Surface::Asphalt, None), surface::ASPHALT);
        assert_eq!(shaded_surface_code(&Surface::Dirt, Some(200)), surface::DIRT);
    }

    #[test]
    fn the_ladder_steps_at_the_midpoints_of_x_planes_pavement_families() {
        // Asphalt families measure luma 130 / 108 / 89 / 62 / 46: the steps
        // sit halfway between them (120, 99, 76, 55).
        for (b, code) in [(255, 20), (120, 20), (119, 24), (99, 24), (98, 27), (76, 27), (75, 31), (55, 31), (54, 35), (0, 35)] {
            assert_eq!(shaded_surface_code(&Surface::Asphalt, Some(b)), code, "asphalt {b}");
        }
        // Concrete families: 177 / 136 / 116, steps at 157 and 126.
        for (b, code) in [(255, 50), (157, 50), (156, 53), (126, 53), (125, 55), (0, 55)] {
            assert_eq!(shaded_surface_code(&Surface::Concrete, Some(b)), code, "concrete {b}");
        }
    }

    /// An apron whose class comes from its tint, as `materials` does for a
    /// piece no library names.
    fn tinted_apron(tint: [u8; 4]) -> Apron {
        Apron {
            surface: crate::materials::surface_from_tint(tint).unwrap_or(Surface::Asphalt),
            tint,
            ..Default::default()
        }
    }

    #[test]
    fn an_apron_row_takes_its_shade_from_the_colour() {
        // The worked tints (R,G,B), colour then luma then the albedo that
        // X-Plane's row curve needs for that luma:
        // (28,28,29) -> (94,94,95) -> 94 -> 60 -> asphalt 31.
        assert_eq!(apron_code(&tinted_apron([28, 28, 29, 255])), 31);
        // (108,121,130) -> (174,183,189) -> 181 -> 132 -> concrete 53.
        assert_eq!(apron_code(&tinted_apron([108, 121, 130, 255])), 53);
        // (46,47,49) -> (118,119,121) -> 119 -> 77 -> asphalt 27.
        assert_eq!(apron_code(&tinted_apron([46, 47, 49, 255])), 27);
    }

    #[test]
    fn the_row_albedo_inverts_x_planes_pavement_row_curve() {
        // The curve is s = 1.56 a up to a = 60 (s = 94), then
        // s = 300 - 206 exp(-1.56 (a - 60) / 206).
        for (l, a) in [(0, 0), (40, 26), (94, 60), (95, 61), (125, 82), (134, 89), (171, 122), (205, 162), (254, 255), (255, 255)] {
            assert_eq!(row_albedo(l), a, "luma {l}");
        }
        // (Above 253 the albedo clamps at 255 and the curve cannot reach the luma.)
        // It runs forward through the curve back to the luma it was given.
        for l in 0..=253u8 {
            let a = row_albedo(l) as f64;
            let s = if a <= 60.0 { 1.56 * a } else { 300.0 - 206.0 * (-1.56 * (a - 60.0) / 206.0).exp() };
            assert!((s - l as f64).abs() < 2.0, "luma {l}: albedo {a} shows {s}");
        }
        let mut last = 0;
        for l in 0..=255u8 {
            assert!(row_albedo(l) >= last, "luma {l}");
            last = row_albedo(l);
        }
    }

    #[test]
    fn the_row_albedo_picks_the_rungs_the_measured_pavements_sit_on() {
        // The five lumas worked by hand: colour luma -> albedo -> rung.
        for (l, a, code) in [(134, 89, 27), (125, 82, 27), (94, 60, 31)] {
            assert_eq!(row_albedo(l), a, "luma {l}");
            assert_eq!(shaded_surface_code(&Surface::Asphalt, Some(row_albedo(l))), code, "asphalt luma {l}");
        }
        for (l, a, code) in [(205, 162, 50), (171, 122, 55)] {
            assert_eq!(row_albedo(l), a, "luma {l}");
            assert_eq!(shaded_surface_code(&Surface::Concrete, Some(row_albedo(l))), code, "concrete luma {l}");
        }
    }

    #[test]
    fn an_apron_row_goes_through_the_row_curve_not_a_single_factor() {
        // A grey of luma 134 (stored 61 -> encoded 134): the old factor 0.8
        // gave 107 -> asphalt 24, the curve gives albedo 89 -> asphalt 27.
        let mut a = tinted_apron([61, 61, 61, 255]);
        a.surface = Surface::Asphalt;
        assert_eq!(a.colour().map(luma), Some(134));
        assert_eq!(apron_code(&a), 27);
        // The same grey on concrete: 134 -> 89 is under the 126 step: 55.
        let mut c = tinted_apron([61, 61, 61, 255]);
        c.surface = Surface::Concrete;
        assert_eq!(apron_code(&c), 55);
        // A pale concrete, luma 205: albedo 162 -> 50.
        let mut p = tinted_apron([155, 155, 155, 255]);
        p.surface = Surface::Concrete;
        assert_eq!(p.colour().map(luma), Some(205));
        assert_eq!(apron_code(&p), 50);
    }

    #[test]
    fn the_colour_wins_over_the_texture_mean() {
        // A package-textured piece (brightness 200) with a dark tint is as dark
        // as the tint says: (28,28,29) -> 94 -> albedo 60 -> 31, not the brightness's 20.
        let mut a = tinted_apron([28, 28, 29, 255]);
        a.brightness = Some(200);
        assert_eq!(apron_code(&a), 31);
    }

    #[test]
    fn without_a_colour_the_texture_mean_stands() {
        // An identity tint gives no colour: the brightness decides (75 -> 31).
        let mut a = tinted_apron([255, 255, 255, 255]);
        a.surface = Surface::Asphalt;
        a.brightness = Some(75);
        assert_eq!(a.colour(), None);
        assert_eq!(apron_code(&a), 31);
        // Alpha 0 and an all-zero tint give none either.
        let mut b = tinted_apron([9, 9, 9, 0]);
        b.surface = Surface::Concrete;
        b.brightness = Some(141);
        assert_eq!(apron_code(&b), 53);
        let mut c = tinted_apron([0, 0, 0, 255]);
        c.surface = Surface::Asphalt;
        c.brightness = Some(40);
        assert_eq!(apron_code(&c), 35);
    }

    #[test]
    fn a_zero_tint_and_no_brightness_gives_the_plain_code() {
        let a = Apron {
            surface: Surface::Asphalt,
            ..Default::default()
        };
        assert_eq!(apron_code(&a), surface::ASPHALT);
        let b = Apron {
            surface: Surface::Concrete,
            ..Default::default()
        };
        assert_eq!(apron_code(&b), surface::CONCRETE);
        // Classes without a shade ladder pass through.
        let g = Apron {
            surface: Surface::Gravel,
            tint: [120, 120, 120, 255],
            ..Default::default()
        };
        assert_eq!(apron_code(&g), surface::GRAVEL);
    }

    #[test]
    fn markings_pick_the_most_capable_style() {
        let mut m = RunwayMarkings {
            threshold: true,
            ..Default::default()
        };
        assert_eq!(marking_code(&m), 1);
        m.touchdown = true;
        assert_eq!(marking_code(&m), 2);
        m.precision = true;
        assert_eq!(marking_code(&m), 3);
        m.alternate = true;
        assert_eq!(marking_code(&m), 7);
        assert_eq!(marking_code(&RunwayMarkings::default()), 0);
    }

    #[test]
    fn approach_lights_and_radios_map() {
        assert_eq!(als_code(AlsSystem::Alsf2), 2);
        assert_eq!(als_code(AlsSystem::Ssals), 7);
        assert_eq!(als_code(AlsSystem::Rail), 12);
        assert_eq!(com_code(ComKind::Tower), Some(row::FREQ_TOWER));
        assert_eq!(com_code(ComKind::Asos), Some(row::FREQ_AWOS));
        assert_eq!(com_code(ComKind::Center), None);
    }

    #[test]
    fn papi_side_decides_handedness() {
        assert_eq!(vasi_code(VasiKind::Papi4, Side::Left), Some(2));
        assert_eq!(vasi_code(VasiKind::Papi4, Side::Right), Some(3));
        assert_eq!(vasi_code(VasiKind::None, Side::Left), None);
        // Two-light PAPIs are X-Plane's own two-light objects (7 left, 8 right).
        assert_eq!(vasi_code(VasiKind::Papi2, Side::Left), Some(7));
        assert_eq!(vasi_code(VasiKind::Papi2, Side::Right), Some(8));
        assert_eq!(vasi_code(VasiKind::Apap, Side::Left), Some(7));
        assert_eq!(vasi_code(VasiKind::Apap, Side::Right), Some(8));
        assert_eq!(vasi_code(VasiKind::Ball, Side::Left), Some(1));
    }

    #[test]
    fn size_classes() {
        assert_eq!(width_class_from_span(11.0), 'A');
        assert_eq!(width_class_from_span(35.8), 'C'); // A320
        assert_eq!(width_class_from_span(36.0), 'C'); // radius-18 stand: boundary is the lower class
        assert_eq!(width_class_from_span(36.1), 'D');
        assert_eq!(width_class_from_span(64.8), 'E'); // 777-300ER
        assert_eq!(width_class_from_span(79.8), 'F'); // A380
        assert_eq!(width_class_from_taxiway(23.0), 'E');
        assert_eq!(width_class_from_taxiway(7.5), 'A');
    }
}
