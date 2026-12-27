//! WorldEditor facades for custom jetways.
//!
//! A custom jetway is written as a `1500` row followed by a `1501` row that
//! names its object (`objects/<stem>.obj`). X-Plane draws that object, but
//! WorldEditor (WED) imports such a row only through a facade whose
//! `#tunnel` tags name the object: it looks the `1501` path up among the
//! tunnel objects of every facade in the pack, keyed by the facade's folder
//! plus the tag's file name (`WED_ResourceMgr.cpp` `WED_JWFacades::load`).
//! Without one, WED drops the jetway on export. So beside each custom object
//! the converter writes a small facade, `objects/<stem>.fac`. X-Plane draws
//! nothing from it (the `1501` object is the jetway), but after a WED export
//! the DSF lists the facade as a polygon definition without any polygon
//! (`WED_DSFExport.cpp`:1292 adds the definition, :1417-1421 drops the
//! docking jetway's nodes), so X-Plane may parse it: it must stay a valid
//! type-2 facade.
//!
//! The facade is an open chain (`RING 0`) of nine walls laid out like
//! Laminar's jetway facades (`jetway_1_solid.fac`): 0 rotunda extension,
//! 1 rotunda, 2 parked tunnel, 3 the cab tagged `#cabin <style>`, 4 to 7 the
//! tunnels of sizes 0 to 3, each tagged `#tunnel <stem>.obj <size>`, 8 the
//! connection. These are also the walls WED assumes when it finds no facade
//! (`WED_FacadePlacement.cpp`:336 tunnel node = wall 4 + size, :346 cab
//! node = wall 3), so a WED project made before the pack had a facade, or
//! with hand-made facades of Laminar's layout, stays valid after the pack is
//! converted again. WED's import picks the tunnel by its position in the
//! `#tunnel` list (:334) and its export writes the size of the tunnel wall
//! the node names (:248-258), hence exactly four tags in size order. Every
//! wall spells one tiny segment, the smallest type-2 facade WED's parser
//! reads without complaint.

use std::collections::HashMap;
use std::path::Path;

use super::apt::AptAirport;

/// One custom jetway object that gets a facade beside it.
#[derive(Debug, Clone, PartialEq)]
pub struct JetwayFacade {
    /// The object's pack-relative path, as its `1501` rows name it
    /// (`objects/<stem>.obj`).
    pub object: String,
    /// The `1500` row's style code (0-3), written back by WED on export.
    pub style: u8,
}

/// Wall names of the four tunnels, by size code (the reach of
/// `convert::ramps`' tunnel sizes).
const TUNNELS: [&str; 4] = ["Tunnel_11-23m", "Tunnel_14-29m", "Tunnel_17-38m", "Tunnel_20-47m"];

/// The facade text for the jetway object `object_file` (its bare file name,
/// relative to the facade's own folder) of style `style`, with `texture`
/// (relative to the facade's folder) as its wall texture when given.
pub fn facade_text(object_file: &str, style: u8, texture: Option<&str>) -> String {
    let mut s = String::from("A\n1000\nFACADE\n\n");
    s.push_str("# WorldEditor's record of a custom jetway, written by msfs2xp. X-Plane draws\n");
    s.push_str("# nothing from it: the object the apt.dat 1501 row names is the jetway.\n\n");
    s.push_str("RING 0\nSHADER_WALL\n");
    if let Some(t) = texture {
        s.push_str(&format!("TEXTURE {t}\n"));
    }
    // One floor with one 1 m segment, a 2 m high quad (Laminar's jetway
    // facades start the same way).
    s.push_str("\nFLOOR jetway\nSEGMENT 0\nMESH 0 5000 1 4 6\n");
    s.push_str("VERTEX 0 1 0 1 0 0 0 1\n");
    s.push_str("VERTEX 0 -1 0 1 0 0 0 0\n");
    s.push_str("VERTEX 0 -1 -1 1 0 0 1 0\n");
    s.push_str("VERTEX 0 1 -1 1 0 0 1 1\n");
    s.push_str("IDX 3 2 1 3 1 0\n\n");
    // Walls 0-2 untagged, 3 the cab, 4-7 the tunnels by size, 8 the end
    // (see the module doc for why these indices).
    s.push_str("WALL 4 61 0 0 Rotunda_extension\nSPELLING 0\n");
    s.push_str("WALL 61 10000 0 0 Rotunda_jetway\nSPELLING 0\n");
    s.push_str("WALL 61 10000 0 0 Tunnel_parked\nSPELLING 0\n");
    s.push_str(&format!("WALL 0 4 0 0 Cabin\n#cabin {style}\nSPELLING 0\n"));
    for (size, name) in TUNNELS.iter().enumerate() {
        s.push_str(&format!("WALL 61 10000 0 0 {name}\n#tunnel {object_file} {size}\nSPELLING 0\n"));
    }
    s.push_str("WALL 61 10000 0 0 Connection\nSPELLING 0\n");
    s
}

/// The custom jetway objects of `airports`, one per distinct object path in
/// first-seen order, each with the style of the first row that names it;
/// and a note for every object that later rows name with another style.
pub fn jetway_facades<'a>(airports: impl IntoIterator<Item = &'a AptAirport>) -> (Vec<JetwayFacade>, Vec<String>) {
    let mut facades: Vec<JetwayFacade> = Vec::new();
    let mut index: HashMap<String, usize> = HashMap::new();
    let mut noted: Vec<String> = Vec::new();
    let mut notes = Vec::new();
    for ap in airports {
        for j in &ap.jetways {
            for object in &j.custom {
                match index.get(object) {
                    None => {
                        index.insert(object.clone(), facades.len());
                        facades.push(JetwayFacade { object: object.clone(), style: j.style });
                    }
                    Some(&i) if facades[i].style != j.style && !noted.contains(object) => {
                        noted.push(object.clone());
                        notes.push(format!(
                            "jetway object {object} is named with styles {} and {}; its WorldEditor facade keeps {}",
                            facades[i].style, j.style, facades[i].style
                        ));
                    }
                    Some(_) => {}
                }
            }
        }
    }
    (facades, notes)
}

/// Write each facade beside its object in the pack folder `dir`
/// (`objects/<stem>.obj` gets `objects/<stem>.fac`), naming the object's own
/// day texture when its file has one. A path that does not end in `.obj` is
/// skipped. X-Plane draws nothing from these files; they are for WorldEditor
/// (see the module doc).
pub fn write_facades(dir: &Path, facades: &[JetwayFacade]) -> std::io::Result<()> {
    for f in facades {
        let Some(base) = f.object.strip_suffix(".obj") else { continue };
        let file = f.object.rsplit('/').next().unwrap_or(&f.object);
        let texture = std::fs::read_to_string(dir.join(&f.object))
            .ok()
            .and_then(|obj| obj.lines().find_map(|l| l.strip_prefix("TEXTURE ").map(|t| t.trim().to_string())))
            .filter(|t| !t.is_empty());
        std::fs::write(dir.join(format!("{base}.fac")), facade_text(file, f.style, texture.as_deref()))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::xplane::apt::Jetway;

    fn jetway(custom: &[&str], style: u8) -> Jetway {
        Jetway { style, size: 1, custom: custom.iter().map(|s| s.to_string()).collect(), ..Default::default() }
    }

    fn airport(jetways: Vec<Jetway>) -> AptAirport {
        AptAirport { icao: "TEST".into(), jetways, ..Default::default() }
    }

    #[test]
    fn a_jetway_facade_names_its_object_for_every_tunnel_size_and_its_style() {
        let text = facade_text("ini_jw_07.obj", 2, Some("textures/ini_jw_07_atlas.png"));
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines[..3], ["A", "1000", "FACADE"], "{text}");
        assert!(lines.contains(&"RING 0"), "an open chain: {text}");
        assert!(lines.contains(&"SHADER_WALL"), "{text}");
        assert!(lines.contains(&"TEXTURE textures/ini_jw_07_atlas.png"), "{text}");
        assert!(!lines.iter().any(|l| l.starts_with("OBJ ")), "no objects for X-Plane to load: {text}");
        // Walls in file order, laid out as WED's best guess and Laminar's
        // facades: the cab is wall 3, the tunnels of sizes 0..3 are walls
        // 4..7; each tag sits right under its own WALL line.
        let walls: Vec<usize> = (0..lines.len()).filter(|&i| lines[i].starts_with("WALL ")).collect();
        assert_eq!(walls.len(), 9, "{text}");
        assert_eq!(lines[walls[3] + 1], "#cabin 2", "{text}");
        for (n, &w) in walls[4..8].iter().enumerate() {
            assert_eq!(lines[w + 1], format!("#tunnel ini_jw_07.obj {n}"), "{text}");
        }
        for i in [0, 1, 2, 8] {
            assert!(!lines[walls[i] + 1].starts_with('#'), "no tag under wall {i}: {text}");
        }
        assert_eq!(text.matches("#tunnel ").count(), 4, "{text}");
        assert_eq!(text.matches("#cabin ").count(), 1, "{text}");
        let sizes: Vec<&str> = lines.iter().filter_map(|l| l.strip_prefix("#tunnel ini_jw_07.obj ")).collect();
        assert_eq!(sizes, ["0", "1", "2", "3"], "{text}");
        // One floor and a segment that every wall spells.
        assert_eq!(lines.iter().filter(|l| l.starts_with("FLOOR")).count(), 1, "{text}");
        let floor = lines.iter().position(|l| l.starts_with("FLOOR")).unwrap();
        let segment = lines.iter().position(|l| *l == "SEGMENT 0").unwrap();
        assert!(floor < segment && segment < walls[0], "{text}");
        for (i, &w) in walls.iter().enumerate() {
            let end = walls.get(i + 1).copied().unwrap_or(lines.len());
            assert!(lines[w..end].contains(&"SPELLING 0"), "wall {i}: {text}");
        }
        // Without a texture the line is left out.
        assert!(!facade_text("x.obj", 0, None).contains("TEXTURE"));
    }

    #[test]
    fn each_custom_object_gets_one_facade_with_its_first_rows_style() {
        let a = airport(vec![jetway(&["objects/a.obj"], 1), jetway(&[], 0), jetway(&["objects/a.obj"], 3)]);
        let b = airport(vec![jetway(&["objects/b.obj"], 2), jetway(&["objects/a.obj"], 1)]);
        let (facades, notes) = jetway_facades([&a, &b]);
        assert_eq!(
            facades,
            [
                JetwayFacade { object: "objects/a.obj".into(), style: 1 },
                JetwayFacade { object: "objects/b.obj".into(), style: 2 },
            ]
        );
        assert_eq!(notes.len(), 1, "{notes:?}");
        assert!(notes[0].contains("objects/a.obj"), "{notes:?}");
    }

    #[test]
    fn a_jetway_without_custom_objects_gets_no_facade() {
        let a = airport(vec![jetway(&[], 0), jetway(&[], 3)]);
        let (facades, notes) = jetway_facades([&a]);
        assert!(facades.is_empty() && notes.is_empty());
        let dir = tempfile::tempdir().unwrap();
        write_facades(dir.path(), &facades).unwrap();
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0, "nothing written");
    }

    #[test]
    fn a_facade_is_written_beside_its_object_with_the_objects_texture() {
        let dir = tempfile::tempdir().unwrap();
        let objects = dir.path().join("objects");
        std::fs::create_dir_all(&objects).unwrap();
        std::fs::write(
            objects.join("jw.obj"),
            "I\n800\nOBJ\n\nTEXTURE textures/jw_atlas.png\nTEXTURE_LIT textures/jw_atlas_lit.png\n",
        )
        .unwrap();
        let facades = [JetwayFacade { object: "objects/jw.obj".into(), style: 3 }];
        write_facades(dir.path(), &facades).unwrap();
        let text = std::fs::read_to_string(objects.join("jw.fac")).unwrap();
        assert_eq!(text, facade_text("jw.obj", 3, Some("textures/jw_atlas.png")));
    }
}
