//! Stock MSFS models that are a light and nothing else.
//!
//! Authors light the ground under and in front of their buildings by hanging
//! one of MSFS's stock light models in the air: a model with no lamp to see
//! that only throws light. MSFS 2024 streams its stock models, encrypted, so
//! they are not on this PC, and the converter would write nothing for them:
//! El Calafate's terminal stays dark at night, its 27 roof lamps glowing but
//! lighting nothing, where its author hung 11 of these lights 10 m up in
//! front of them.
//!
//! Every placement names its model by GUID, and the MSFS scenery editor
//! writes the model's name beside each placement in an author's project.
//! Public scenery projects name these three GUIDs the same way (9, 6 and 5
//! independent authors): Light_Warm, Light_Cold and Light_Warm_Medium. The
//! 36 packages measured place them 2,302 times, in 8 of them.
//!
//! MSFS publishes no colour, cone or strength for them: the values here are
//! the project's own. Authors say these lights show no bulb and light the
//! area below them, so each is one light at its model's origin shining
//! straight down over a half sphere (a 180 degree cone), with no glare.
//! Cold is white and warm a slight orange.
//!
//! Each light has a strength of its own, so a light hung high stays the
//! weak, wide fill it is in MSFS, where a light's strength is fixed and the
//! ground under it grows fainter with the square of its height, rather than
//! becoming the strongest flood in the scene. Its full strength puts the
//! brightness rule's ground light (100 lux) on the ground from the height
//! authors typically hang it; its nominal intensity, a tenth of that (see
//! [`FULL_STRENGTH`]), puts 10 lux there. Over a surface a light is written
//! at the rule's ground light for its height or at its full strength,
//! whichever is less (see `flood::unknown_light_levels`): hung lower than
//! authors typically hang it, it lights the ground as the rule's floods do;
//! hung higher, up to 45 m, it keeps its full strength. Higher than that,
//! or aimed away from the ground (less than 10 degrees below level), the
//! rule finds no surface under it and it is written at its nominal
//! intensity, a tenth of its full strength. The typical heights are the
//! medians of their 1,273 placements in public projects: Light_Warm 21.13
//! m, Light_Warm_Medium 6.94 m, Light_Cold 48.06 m; the values are rounded,
//! Light_Warm_Medium's down (480 cd, full strength 4,800 cd, where 100 lux
//! from 6.94 m is 4,816 cd), so that it stays under `flood::FLOOD_CD` and
//! is drawn as the small light it is, not as far as a flood.
//!
//! A light hung over a placed model, such as a lamp over a building's roof,
//! is measured to the highest broad surface of the models below it instead
//! of the ground, when it hangs 1 m or more over it and that lowers its
//! candela (see `objects::surface_below`); a cut-out (alpha-masked)
//! material, which lets the light through its holes, is no such surface.

use crate::bgl::guid::Guid;
use crate::model3d::glb::{LightPoint, Model};

/// One stock light model: its GUID, the scenery editor's name for it, and
/// the light it holds.
#[derive(Debug, Clone, PartialEq)]
pub struct StockLight {
    pub guid: Guid,
    pub name: &'static str,
    pub color: [f32; 3],
    /// Full cone angle in degrees.
    pub cone_deg: f32,
    /// Nominal candela: 10 lux on the ground from the height authors
    /// typically hang the light, written where the brightness rule finds no
    /// surface under it. Its full strength is [`FULL_STRENGTH`] times this.
    pub intensity: f32,
}

/// A stock light's full strength, as a multiple of its nominal intensity:
/// from the height authors typically hang the light, the nominal value puts
/// 10 lux on the ground and the full strength the brightness rule's 100 lux.
/// Light_Cold's full strength (230,000 cd) is more than the rule ever gives,
/// so the rule's own limit holds it.
pub const FULL_STRENGTH: f32 = 10.0;

/// Warm white: a slight orange, as of a filament lamp.
const WARM: [f32; 3] = [1.0, 0.86, 0.72];

/// The stock light models.
pub static STOCK_LIGHTS: [StockLight; 3] = [
    StockLight {
        guid: guid("{db0162e7-91a2-46e9-81b7-55a66cec8839}"),
        name: "Light_Warm",
        color: WARM,
        cone_deg: 180.0,
        intensity: 4_500.0,
    },
    StockLight {
        guid: guid("{ae075b92-df21-4465-8ab5-6ed2c20dcadf}"),
        name: "Light_Warm_Medium",
        color: WARM,
        cone_deg: 180.0,
        intensity: 480.0,
    },
    StockLight {
        guid: guid("{8ef4c350-65f3-455b-af52-64511d7f9510}"),
        name: "Light_Cold",
        color: [1.0; 3],
        cone_deg: 180.0,
        intensity: 23_000.0,
    },
];

/// The stock light model of `guid`, if it is one.
pub fn find(guid: &Guid) -> Option<&'static StockLight> {
    STOCK_LIGHTS.iter().find(|s| s.guid == *guid)
}

impl StockLight {
    /// The model the missing file stands for: this light alone at its
    /// origin, shining straight down (a light node's +Z turned to the
    /// model's -Y), lighting the ground with no glare, and no mesh.
    pub fn model(&self) -> Model {
        Model {
            lights: vec![LightPoint {
                pos: [0.0; 3],
                dir: [0.0, -1.0, 0.0],
                color: self.color,
                intensity: self.intensity,
                cone_deg: self.cone_deg,
                spill: true,
                flashing: false,
                blink: None,
                turn: None,
                flare: Some(false),
                candela: false,
                part: None,
            }],
            ..Default::default()
        }
    }
}

/// A GUID's stored bytes from its text form, as `Guid`'s `from_str` reads
/// it, at compile time: the hex digits in order, the first three groups
/// turned little-endian.
const fn guid(text: &str) -> Guid {
    let s = text.as_bytes();
    let mut t = [0u8; 16];
    let (mut i, mut n) = (0, 0);
    while i < s.len() {
        let digit = match s[i] {
            c @ b'0'..=b'9' => Some(c - b'0'),
            c @ b'a'..=b'f' => Some(c - b'a' + 10),
            c @ b'A'..=b'F' => Some(c - b'A' + 10),
            _ => None,
        };
        if let Some(d) = digit {
            t[n / 2] = t[n / 2] * 16 + d;
            n += 1;
        }
        i += 1;
    }
    assert!(n == 32, "a GUID has 32 hex digits");
    Guid([t[3], t[2], t[1], t[0], t[5], t[4], t[7], t[6], t[8], t[9], t[10], t[11], t[12], t[13], t[14], t[15]])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model3d::flood;

    #[test]
    fn the_table_holds_the_three_stock_lights_and_nothing_else() {
        let named = |text: &str| find(&text.parse::<Guid>().unwrap()).map(|s| s.name);
        assert_eq!(named("{db0162e7-91a2-46e9-81b7-55a66cec8839}"), Some("Light_Warm"));
        assert_eq!(named("{8ef4c350-65f3-455b-af52-64511d7f9510}"), Some("Light_Cold"));
        assert_eq!(named("{AE075B92-DF21-4465-8AB5-6ED2C20DCADF}"), Some("Light_Warm_Medium"));
        assert_eq!(STOCK_LIGHTS.len(), 3);
        // El Calafate's own terminal, and no model at all.
        assert_eq!(named("{a52a3a90-1237-4552-922b-c885ac2d36d9}"), None);
        assert_eq!(find(&Guid::NIL), None);
    }

    #[test]
    fn a_stock_light_is_one_light_shining_down_with_no_mesh_and_no_glare() {
        for s in &STOCK_LIGHTS {
            let m = s.model();
            assert!(m.meshes.is_empty() && m.materials.is_empty() && m.parts.is_empty(), "{}", s.name);
            let light = LightPoint {
                pos: [0.0; 3],
                dir: [0.0, -1.0, 0.0],
                color: s.color,
                intensity: s.intensity,
                cone_deg: 180.0,
                spill: true,
                flashing: false,
                blink: None,
                turn: None,
                flare: Some(false),
                candela: false,
                part: None,
            };
            assert_eq!(m.lights, vec![light], "{}", s.name);
        }
    }

    fn row(name: &str) -> &'static StockLight {
        STOCK_LIGHTS.iter().find(|s| s.name == name).unwrap()
    }

    /// The candela written for stock light `name` hung `up` metres over the
    /// ground.
    fn written(name: &str, up: f32) -> Option<f32> {
        flood::unknown_light_levels(&row(name).model(), 1.0, up, FULL_STRENGTH)[0]
    }

    #[test]
    fn a_stock_light_over_the_ground_gives_it_the_rules_light_up_to_its_full_strength() {
        let all = ["Light_Warm", "Light_Warm_Medium", "Light_Cold"];
        // Hung lower than authors typically hang them: the rule's 100 lux,
        // 1,600 cd from 4 m.
        for name in all {
            assert_eq!(written(name, 4.0), Some(1_600.0), "{name}");
        }
        // From 10 m 100 lux is 10,000 cd; Light_Warm_Medium, typically 6.94
        // m up, is held to its full strength, 4,800 cd.
        assert_eq!(written("Light_Warm", 10.0), Some(10_000.0));
        assert_eq!(written("Light_Warm_Medium", 10.0), Some(4_800.0));
        assert_eq!(written("Light_Cold", 10.0), Some(10_000.0));
        // Higher than its typical 21.13 m, Light_Warm keeps its full
        // strength (the floor from 30 m is 90,000 cd). Light_Cold's full
        // strength, 230,000 cd, is more than the rule's most, which holds
        // it from 45 m.
        assert_eq!(written("Light_Warm", 30.0), Some(45_000.0));
        assert_eq!(written("Light_Warm_Medium", 30.0), Some(4_800.0));
        assert_eq!(written("Light_Cold", 45.0), Some(200_000.0));
        // Higher than a flood, with no surface under it: its nominal value.
        for name in all {
            assert_eq!(written(name, 46.0), Some(row(name).intensity), "{name}");
        }
    }

    #[test]
    fn a_stock_light_gives_10_lux_nominal_and_100_lux_full_from_the_height_authors_hang_it() {
        for (name, height) in [("Light_Warm", 21.13_f32), ("Light_Warm_Medium", 6.94), ("Light_Cold", 48.06)] {
            let s = row(name);
            let lux = s.intensity / (height * height);
            assert!((9.5..=10.5).contains(&lux), "{name}: {lux} lux nominal");
            let full = s.intensity * FULL_STRENGTH / (height * height);
            assert!((95.0..=105.0).contains(&full), "{name}: {full} lux at full strength");
        }
    }

    #[test]
    fn light_warm_medium_at_full_strength_is_no_flood() {
        // A flood is drawn to 2,000 m; Light_Warm_Medium is a small light.
        assert_eq!(row("Light_Warm_Medium").intensity * FULL_STRENGTH, 4_800.0);
        assert!(row("Light_Warm_Medium").intensity * FULL_STRENGTH < flood::FLOOD_CD);
    }
}
