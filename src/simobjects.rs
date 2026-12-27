//! SimObjects placed in the scenery as static models.
//!
//! A SimObject placement (records 0x1D, 0x19) names its object by title, not
//! by model GUID; the jetway pass keeps the airport's rigged jetways among
//! them (`crate::jetways`). Of the rest, a static model the package also
//! carries in its model library is placed as that library object, and the
//! object pass draws it as any other. Heathrow places its stand gantries
//! and posts this way (178, among them the gantry that holds Gate 330's
//! sign; report G4); its library holds the same four models under another
//! GUID, with the same name, LOD0 bounds equal to 4 decimals and the same
//! textures (report V4).
//!
//! Any other static SimObject is drawn from its own model folder: the
//! folder's ModelInfo XML and glTF files, read as a library of one model
//! (`ModelLibrary::folder`) under a GUID made from the folder (see
//! [`folder_guid`]), when the data says MSFS shows it (see
//! [`folder_verdict`]). Heathrow's 10 docking boxes (whose library model
//! under the same GUID also holds every docking symbol) and its factory come
//! this way, as do Dubai's hangar doors. A title that picks a skin of its
//! own (`texture=<t>` in sim.cfg; Gatwick's numbered gate posts and
//! crossbars, Zvartnots' coloured vehicles and flags) is drawn from its
//! folder with that skin, its own model for each skin (see [`skin_dirs`]),
//! never as the library copy, which carries the library's textures; a title
//! without one takes the folder's plain `texture` folder, as in MSFS.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

use crate::bgl::guid::Guid;
use crate::bgl::modellib::{parse_model_info, ModelCatalog, ModelLibrary};
use crate::bgl::records::scenery::{RawPlacement, RawSimObject};
use crate::geo::{inverse, LatLon};
use crate::model3d::glb::{load_glb, load_glb_playing, AlphaMode, Model};

/// A library model is the folder's model only when their LOD0 bounds agree
/// to this many metres on every axis (and their textures, see
/// [`same_model`]). Heathrow's four copies agree to 0.0001 m (report V4,
/// v4_cmp).
const SAME_BOUNDS_M: f32 = 0.05;
/// A placement of the copy this close to the SimObject ...
const SAME_SPOT_M: f64 = 0.5;
/// ... and turned no more than this from it already draws it.
const SAME_HEADING_DEG: f64 = 1.0;

/// What [`place_static`] did with the SimObject placements the jetway pass
/// did not take, for the conversion notes.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct StaticStats {
    /// Placed as the package's own library model.
    pub library: usize,
    /// Drawn from their own model folders.
    pub folder: usize,
    /// Drawable, but a placement of their model already stands on their
    /// spot: the library's own, or one this pass made for an identical
    /// record (Gatwick's two EGKK_GateMarker_158).
    pub on_spot: usize,
    /// Not drawn: the title names no model folder in the package ...
    pub not_in_package: usize,
    /// ... its sim.cfg's category is not `StaticObject` ...
    pub not_static: usize,
    /// ... the folder lists no level whose file is there and reads ...
    pub no_lods: usize,
    /// ... its most detailed level draws nothing MSFS shows ...
    pub draws_nothing: usize,
    /// ... it is a skinned mesh ...
    pub skinned: usize,
    /// ... its own animation carries it away ...
    pub carried_away: usize,
    /// ... or its position cannot be read.
    pub bad_position: usize,
}

/// `n` and `one` for 1, `many` otherwise ("1 title", "2 titles").
fn count(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

impl StaticStats {
    /// The placements not drawn.
    pub fn not_drawn(&self) -> usize {
        self.not_in_package
            + self.not_static
            + self.no_lods
            + self.draws_nothing
            + self.skinned
            + self.carried_away
            + self.bad_position
    }

    /// The conversion note; none when the jetway pass took every SimObject
    /// placement, or there was none.
    pub fn note(&self) -> Option<String> {
        if self.library + self.folder + self.on_spot + self.not_drawn() == 0 {
            return None;
        }
        let mut drawn = vec![
            count(self.library, "placed as the package's own library model", "placed as the package's own library models"),
            count(self.folder, "drawn from its own model folder", "drawn from their own model folders"),
        ];
        if self.on_spot > 0 {
            drawn.push(format!("{} already drawn by a placement on the spot", self.on_spot));
        }
        let mut note = format!("static SimObjects: {}", drawn.join(", "));
        let groups = [
            (self.not_in_package, "with a title not in the package", "with titles not in the package"),
            (self.not_static, "not a static object (sim.cfg category)", "not static objects (sim.cfg category)"),
            (self.draws_nothing, "draws nothing", "draw nothing"),
            (self.no_lods, "without a readable LOD list", "without a readable LOD list"),
            (self.skinned, "a skinned mesh", "skinned meshes"),
            (self.carried_away, "carried away by its own animation", "carried away by their own animation"),
            (self.bad_position, "with an unreadable position", "with an unreadable position"),
        ];
        let why: Vec<String> = groups.iter().filter(|g| g.0 > 0).map(|&(n, one, many)| count(n, one, many)).collect();
        if !why.is_empty() {
            note.push_str(&format!(
                "; {} not drawn: {}",
                count(self.not_drawn(), "SimObject placement", "SimObject placements"),
                why.join(", ")
            ));
        }
        Some(note)
    }
}

/// A static SimObject model drawn from its own folder (see [`place_static`]):
/// the GUID its placements carry, the model folder, and the skin its titles
/// pick (`texture=`; empty for the plain `texture` folder).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SimModel {
    pub guid: Guid,
    pub dir: PathBuf,
    pub skin: String,
}

/// Place every SimObject of `sims` the jetway pass did not take (`taken`,
/// see `jetways::resolve_scenery`), appended to `placements`, when
/// - its title names a model folder in the package,
/// - its sim.cfg's category is `StaticObject` (not a vehicle that drives a
///   path, an animal or a person),
/// - and no placement of its model already stands on its spot: the
///   library's own, or one this pass made for an identical record.
///
/// It is placed as a model of the package's model libraries
/// (`model_libraries`) when they hold the same model (see [`library_copy`])
/// and its title picks no skin of its own (`texture=` empty). Otherwise it
/// is drawn from its own folder, with its title's skin, when the data says
/// MSFS shows it (see [`folder_verdict`]); the folder's model with that
/// skin is added to `models` once, under a GUID no library model has (see
/// [`folder_guid`]).
///
/// The placement keeps the record's position, height, AGL flag, heading,
/// pitch and bank, and its scale of 1 as `parse_sim_object` reads it, with
/// the model's GUID.
pub(crate) fn place_static(
    root: &Path,
    model_libraries: &[PathBuf],
    sims: &[RawSimObject],
    taken: &[bool],
    placements: &mut Vec<RawPlacement>,
    models: &mut Vec<SimModel>,
) -> StaticStats {
    let mut st = StaticStats::default();
    let untaken: Vec<&RawSimObject> =
        sims.iter().enumerate().filter(|(i, _)| !taken.get(*i).copied().unwrap_or(false)).map(|(_, s)| s).collect();
    if untaken.is_empty() {
        return st;
    }
    let folders = crate::jetways::simobject_folders(root);
    let mut catalog: Option<ModelCatalog> = None;
    let mut names: Option<Vec<(Guid, String)>> = None;
    // Each folder's verdicts and models, by its path in lower case: `model=A`
    // and `model=a` name one folder.
    let lower = |p: &Path| PathBuf::from(p.to_string_lossy().to_ascii_lowercase());
    let mut copies: HashMap<PathBuf, LibraryCopy> = HashMap::new();
    let mut verdicts: HashMap<PathBuf, FolderVerdict> = HashMap::new();
    // The GUID of each folder model, by folder and skin (lower case).
    let mut own: HashMap<(PathBuf, String), Guid> = HashMap::new();
    for s in untaken {
        let Some(title) = folders.get(&s.title.to_ascii_lowercase()) else {
            st.not_in_package += 1;
            continue;
        };
        if !title.category.eq_ignore_ascii_case("StaticObject") {
            st.not_static += 1;
            continue;
        }
        let p = &s.placement;
        if !LatLon::new(p.lat, p.lon).is_valid() {
            st.bad_position += 1;
            continue;
        }
        let dir = &title.dir;
        let skin = title.texture.trim();
        let catalog = catalog.get_or_insert_with(|| package_catalog(model_libraries));
        let copy = match skin.is_empty() {
            true => *copies.entry(lower(dir)).or_insert_with(|| library_copy(dir, catalog, &mut names)),
            false => LibraryCopy::None,
        };
        let (guid, from_folder) = match copy {
            LibraryCopy::Same(guid) => (guid, false),
            LibraryCopy::Other | LibraryCopy::None => {
                match *verdicts.entry(lower(dir)).or_insert_with(|| folder_verdict(dir)) {
                    FolderVerdict::Draws => {}
                    FolderVerdict::NoLods => {
                        st.no_lods += 1;
                        continue;
                    }
                    FolderVerdict::DrawsNothing => {
                        st.draws_nothing += 1;
                        continue;
                    }
                    FolderVerdict::Skinned => {
                        st.skinned += 1;
                        continue;
                    }
                    FolderVerdict::CarriedAway => {
                        st.carried_away += 1;
                        continue;
                    }
                }
                let key = (lower(dir), skin.to_ascii_lowercase());
                let guid = match own.get(&key) {
                    Some(&g) => g,
                    None => {
                        let used: HashSet<Guid> = own.values().copied().collect();
                        let g = folder_guid(root, dir, skin, |g| catalog.find(g).is_some() || used.contains(g));
                        own.insert(key, g);
                        models.push(SimModel { guid: g, dir: dir.clone(), skin: skin.to_string() });
                        g
                    }
                };
                (guid, true)
            }
        };
        if placements.iter().any(|q| q.guid == guid && same_spot(p, q)) {
            st.on_spot += 1;
            continue;
        }
        placements.push(RawPlacement { guid, ..p.clone() });
        if from_folder {
            st.folder += 1;
        } else {
            st.library += 1;
        }
    }
    st
}

/// The GUID the model of the SimObject model folder `dir` with the skin
/// `skin` is placed and converted under: made from the folder's path within
/// the package `root` and the skin, in lower case (an MD5 digest), so it is
/// the same in every run, differs between two skins of one folder and
/// between two folders that share a ModelInfo GUID (three of Doha's sound
/// folders do), and is never `taken`, the GUID of a library model or of
/// another folder's: Heathrow's model.vdgs has the ModelInfo GUID of a
/// library model that also draws every docking symbol (report R13).
fn folder_guid(root: &Path, dir: &Path, skin: &str, taken: impl Fn(&Guid) -> bool) -> Guid {
    use md5::{Digest, Md5};
    let rel = dir.strip_prefix(root).unwrap_or(dir);
    let parts: Vec<String> = rel.components().map(|c| c.as_os_str().to_string_lossy().to_ascii_lowercase()).collect();
    let key = format!("msfs2xp simobject {} {}", parts.join("/"), skin.to_ascii_lowercase());
    let mut n = 0u32;
    loop {
        let digest = Md5::digest(format!("{key} {n}").as_bytes());
        let mut bytes = [0u8; 16];
        bytes.copy_from_slice(&digest);
        let g = Guid(bytes);
        if g != Guid::NIL && !taken(&g) {
            return g;
        }
        n += 1;
    }
}

/// Whether MSFS shows the model of a SimObject model folder, as the data
/// says (see [`folder_verdict`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FolderVerdict {
    Draws,
    /// The folder's ModelInfo XML does not read, lists no level whose file
    /// is in the folder, or its most detailed one does not load.
    NoLods,
    /// Its most detailed level draws nothing MSFS shows (see [`shows_something`]).
    DrawsNothing,
    /// That level holds a glTF skin, which the loader does not pose.
    Skinned,
    /// Its own animation carries it away (see [`carried_away`]).
    CarriedAway,
}

/// Whether MSFS shows the model of the SimObject model folder `dir`, by its
/// data alone, in this order:
/// 1. its model.cfg names a ModelInfo XML that reads and lists a level
///    whose file is in the XML's folder; the first such level is its most
///    detailed, and loads as the object pass loads it (with the XML's
///    self-playing animations),
/// 2. that level draws something MSFS shows ([`shows_something`]) or has a
///    light (a standalone floodlight),
/// 3. it holds no glTF skin,
/// 4. its own animation does not carry it away ([`carried_away`]).
fn folder_verdict(dir: &Path) -> FolderVerdict {
    let Some((xml, home)) = model_xml_at(dir) else { return FolderVerdict::NoLods };
    let info = parse_model_info(xml.trim_start_matches('\u{feff}'));
    let Some(lod0) = info.lods.iter().find(|l| !l.file.is_empty() && home.join(&l.file).is_file()) else {
        return FolderVerdict::NoLods;
    };
    let Some(glb) = std::fs::read(home.join(&lod0.file))
        .ok()
        .and_then(|b| if b.starts_with(b"glTF") { Some(b) } else { crate::jetways::gltf_to_glb(&b, &home).ok() })
    else {
        return FolderVerdict::NoLods;
    };
    let Ok(model) = load_glb_playing(&glb, &info.autoplay) else { return FolderVerdict::NoLods };
    if !shows_something(&model) && model.lights.is_empty() {
        return FolderVerdict::DrawsNothing;
    }
    let skins = crate::jetways::glb_json(&glb).and_then(|j| j["skins"].as_array().map(Vec::len)).unwrap_or(0);
    if skins > 0 {
        return FolderVerdict::Skinned;
    }
    if carried_away(&model, &glb, &info.autoplay) {
        return FolderVerdict::CarriedAway;
    }
    FolderVerdict::Draws
}

/// The ModelInfo XML the model.cfg of the SimObject model folder `dir` names
/// (see `jetways::model_xml_path`), and the folder it lies in, which holds
/// its levels: model.cfg may name an XML in another folder
/// (`normal=..\model.3\x.xml`, Sheremetyevo's jetway folders).
fn model_xml_at(dir: &Path) -> Option<(String, PathBuf)> {
    let path = lexical(&crate::jetways::model_xml_path(dir)?);
    let xml = std::fs::read_to_string(&path).ok()?;
    Some((xml, path.parent().unwrap_or(dir).to_path_buf()))
}

/// A level whose shown meshes stay within this many metres on every axis,
/// all together, draws nothing to see: Warsaw's chimney smoke carriers are
/// 2 triangles 0.03 m across.
const SHOWN_MIN_M: f32 = 0.05;

/// Whether MSFS shows mesh `m` of `model`: it has triangles, and its
/// material is not cut away whole, as a MASK material whose base-colour
/// factor's alpha is under its cutoff (the sound boxes of Sheremetyevo) or
/// a BLEND one whose factor's alpha is 0 is; the factor multiplies a
/// texture's alpha, so this holds with a texture too. (Invisible materials,
/// the emitters of Doha's sound folders, are left out by the loader.)
fn mesh_shown(model: &Model, m: &crate::model3d::glb::Mesh) -> bool {
    let Some(mat) = model.materials.get(m.material) else { return false };
    let a = mat.base_color_factor[3];
    let cut = match mat.alpha {
        AlphaMode::Mask => a < mat.alpha_cutoff,
        AlphaMode::Blend => a <= 0.0,
        AlphaMode::Opaque => false,
    };
    !cut && m.indices.len() >= 3 && !m.vertices.is_empty()
}

/// Whether a loaded level draws anything MSFS shows: its shown meshes (see
/// [`mesh_shown`]), taken together, are more than [`SHOWN_MIN_M`] across on
/// some axis (forty 4 cm bolts along 10 m are seen).
fn shows_something(model: &Model) -> bool {
    let mut points = model.meshes.iter().filter(|m| mesh_shown(model, m)).flat_map(|m| m.vertices.iter().map(|v| v.pos));
    let Some(first) = points.next() else { return false };
    let (lo, hi) = points.fold((first, first), |(lo, hi), p| ([0, 1, 2].map(|k| lo[k].min(p[k])), [0, 1, 2].map(|k| hi[k].max(p[k]))));
    (0..3).any(|k| hi[k] - lo[k] > SHOWN_MIN_M)
}

/// Whether the self-playing animations `autoplay` (the XML's) carry the
/// model `model`, loaded from `glb`, away, as the object pass's moving-part
/// rules decide (`model3d::glb::load_glb_playing`):
/// - those rules cannot write the motion as a loop in place, and every
///   shown mesh sits at or under a node the animations move (see
///   [`rides_whole`]): the model would stand still in one pose of a motion
///   MSFS plays (a train's run along its track needs more keys than are
///   written). A still building whose small part moves in a way the rules
///   cannot write is drawn with that part still, as a library model is;
/// - or they write it and every shown mesh rides on a part whose origin
///   slides (a vehicle that drives a loop).
///
/// A part that turns about its origin, or slides under a still base (a
/// radar's head, a wig-wag), stays in place, and the model is drawn as a
/// library model would be. A model of lights alone is never carried away.
fn carried_away(model: &Model, glb: &[u8], autoplay: &[String]) -> bool {
    if autoplay.is_empty() || !model.meshes.iter().any(|m| mesh_shown(model, m)) {
        return false;
    }
    if model.warnings.iter().any(|w| w.starts_with("self-playing animation not written")) {
        return rides_whole(glb, autoplay);
    }
    if model.parts.is_empty() {
        return false;
    }
    let slides = |mut part: Option<usize>| {
        while let Some(p) = part.and_then(|i| model.parts.get(i)) {
            if !p.slide.is_empty() {
                return true;
            }
            part = p.parent;
        }
        false
    };
    model.meshes.iter().filter(|m| mesh_shown(model, m)).all(|m| slides(m.part))
}

/// Whether every shown mesh of the level `glb` sits at or under a node that
/// a channel of the animations `autoplay` targets: the level loaded without
/// the meshes of those nodes and of the nodes under them shows no mesh.
fn rides_whole(glb: &[u8], autoplay: &[String]) -> bool {
    let Some(mut json) = crate::jetways::glb_json(glb) else { return true };
    let mut stack: Vec<usize> = json["animations"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|a| autoplay.iter().any(|c| a["name"].as_str().is_some_and(|n| n.eq_ignore_ascii_case(c))))
        .flat_map(|a| a["channels"].as_array().into_iter().flatten().filter_map(|c| c["target"]["node"].as_u64()))
        .map(|n| n as usize)
        .collect();
    let mut seen = HashSet::new();
    while let Some(n) = stack.pop() {
        if !seen.insert(n) {
            continue;
        }
        stack.extend(json["nodes"][n]["children"].as_array().into_iter().flatten().filter_map(|c| c.as_u64()).map(|c| c as usize));
        if let Some(node) = json["nodes"][n].as_object_mut() {
            node.remove("mesh");
        }
    }
    // The binary chunk follows the JSON chunk and its 8-byte head.
    let word = |at: usize| glb.get(at..at + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize);
    let at = 20 + word(12).unwrap_or(0);
    let bin = word(at).and_then(|len| glb.get(at + 8..at + 8 + len)).unwrap_or(&[]);
    load_glb(&crate::jetways::pack_glb(&json, bin)).map_or(true, |rest| !rest.meshes.iter().any(|m| mesh_shown(&rest, m)))
}

/// The library of one model that draws a folder model of [`place_static`]:
/// its folder's ModelInfo XML and levels under its GUID, named as the
/// XML names it or else as its most detailed level's file
/// ("EGLL_Factory_LOD0.gltf" names "EGLL_Factory"), with `_` and the skin
/// after it for a skin ("EGKK_Gate_Number_Crossbar_105"), and with the
/// textures of its skin (see [`skin_dirs`]); its levels are read from its
/// XML's folder (see [`model_xml_at`]). `None` when the XML cannot be read
/// or lists no level whose file is there.
pub(crate) fn folder_library(m: &SimModel) -> Option<ModelLibrary> {
    let (xml, home) = model_xml_at(&m.dir)?;
    let info = parse_model_info(xml.trim_start_matches('\u{feff}'));
    let lod0 = info.lods.iter().find(|l| !l.file.is_empty() && home.join(&l.file).is_file())?;
    let mut name = if info.name.trim().is_empty() { level_name(&lod0.file) } else { info.name.trim().to_string() };
    if !m.skin.is_empty() {
        name = format!("{name}_{}", m.skin);
    }
    Some(ModelLibrary::folder(m.guid, &home, xml, name, skin_dirs(&m.dir, &m.skin)))
}

/// The folders the textures of the model in the SimObject model folder
/// `dir` are found in with the skin `skin`, in the order MSFS searches them:
/// `texture.<skin>`, then the plain `texture` folder (alone without a skin),
/// each followed by the folders its own `texture.cfg` falls back to
/// (`fallback.1`, `fallback.2` ... in number order, relative to it), and
/// those by theirs; each folder once, so two folders falling back to each
/// other end.
pub(crate) fn skin_dirs(dir: &Path, skin: &str) -> Vec<PathBuf> {
    fn visit(folder: PathBuf, out: &mut Vec<PathBuf>) {
        if out.iter().any(|o| o.to_string_lossy().eq_ignore_ascii_case(&folder.to_string_lossy())) {
            return;
        }
        let cfg = std::fs::read(folder.join("texture.cfg")).map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default();
        let mut fallbacks: Vec<(u32, String)> = cfg
            .lines()
            .filter_map(|line| {
                let (key, value) = line.split("//").next()?.split_once('=')?;
                let n = key.trim().to_ascii_lowercase().strip_prefix("fallback.")?.parse().ok()?;
                Some((n, value.trim().trim_matches('"').to_string()))
            })
            .filter(|f| !f.1.is_empty())
            .collect();
        fallbacks.sort();
        out.push(folder.clone());
        for (_, f) in fallbacks {
            visit(lexical(&folder.join(f)), out);
        }
    }
    let home = dir.parent().unwrap_or(dir);
    let mut out = Vec::new();
    if !skin.is_empty() {
        visit(home.join(format!("texture.{skin}")), &mut out);
    }
    visit(home.join("texture"), &mut out);
    out
}

/// `path` with its `.` and `..` steps taken (`texture.1\..\texture` is
/// `texture`), as the texture index names the files it finds.
fn lexical(path: &Path) -> PathBuf {
    use std::path::Component;
    // MSFS configuration files use Windows separators even when the scenery
    // is being converted on macOS or Linux. Treat both separators as path
    // separators before resolving `.` and `..`.
    let portable = path.to_string_lossy().replace('\\', "/");
    let mut out = PathBuf::new();
    for c in Path::new(&portable).components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// The name a level's file gives its model: the file's stem without
/// `_LOD0` (any letter case), its letters as they are.
fn level_name(file: &str) -> String {
    let stem = Path::new(file).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let cut = stem.len().saturating_sub("_lod0".len());
    match stem.get(cut..) {
        Some(tail) if tail.eq_ignore_ascii_case("_lod0") => stem[..cut].to_string(),
        _ => stem,
    }
}

/// The package's model libraries, searched as the object pass searches them.
fn package_catalog(model_libraries: &[PathBuf]) -> ModelCatalog {
    let mut catalog = ModelCatalog::default();
    for path in model_libraries {
        if let Ok(lib) = ModelLibrary::open(path) {
            catalog.add(lib);
        }
    }
    catalog
}

/// What [`library_copy`] found for a SimObject model folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LibraryCopy {
    /// The library holds the same model under this GUID.
    Same(Guid),
    /// The library holds a model under the folder's GUID or name, but it
    /// draws something else (Heathrow's model.vdgs, Gatwick's crossbar).
    Other,
    /// The library holds no model under the folder's GUID or name, or the
    /// folder's model does not load.
    None,
}

/// The GUID under which `catalog` holds the model of the SimObject model
/// folder `dir` (see [`place_static`]): the model under the folder's own
/// ModelInfo GUID, or else a model named as the folder's first level
/// ("egll-ident-double-vdgs-base_LOD0.gltf" names
/// "egll-ident-double-vdgs-base", any letter case), and on either route only
/// when it draws what the folder's model draws (see [`same_model`]). A GUID
/// alone does not make the same model: Heathrow's model.vdgs shares its GUID
/// with a library model that also holds 1,042 triangles of docking symbols
/// (report R13). `names` caches the name of every model the catalog finds,
/// read once.
fn library_copy(dir: &Path, catalog: &ModelCatalog, names: &mut Option<Vec<(Guid, String)>>) -> LibraryCopy {
    let Some((xml, home)) = model_xml_at(dir) else { return LibraryCopy::None };
    let info = parse_model_info(xml.trim_start_matches('\u{feff}'));
    let Some(lod0) = info.lods.first() else { return LibraryCopy::None };
    let Some(folder) = folder_drawn(&home, &lod0.file) else { return LibraryCopy::None };
    let same = |g: &Guid| library_drawn(catalog, g).is_some_and(|l| same_model(&l, &folder));
    let by_guid = info.guid.filter(|g| catalog.find(g).is_some());
    let mut found = false;
    if let Some(g) = by_guid {
        found = true;
        if same(&g) {
            return LibraryCopy::Same(g);
        }
    }
    if let Some(stem) = crate::jetways::lod_stem(&lod0.file) {
        let names = names.get_or_insert_with(|| {
            let mut out = Vec::new();
            for lib in catalog.libraries() {
                // A model in two libraries is the first one's, as `find` has it.
                out.extend(lib.names().into_iter().filter(|(g, _)| catalog.find(g).is_some_and(|f| std::ptr::eq(f, lib))));
            }
            out
        });
        for (g, _) in names.iter().filter(|(g, n)| n.eq_ignore_ascii_case(&stem) && Some(*g) != by_guid) {
            found = true;
            if same(g) {
                return LibraryCopy::Same(*g);
            }
        }
    }
    if found {
        LibraryCopy::Other
    } else {
        LibraryCopy::None
    }
}

type Bounds = ([f32; 3], [f32; 3]);

/// What a model's most detailed level draws, as the object pass loads it:
/// its bounds, and the base-colour textures of its textured materials (file
/// stems, lower case: "egll_vdgs_1_albd").
#[derive(Debug)]
struct Drawn {
    bounds: Bounds,
    textures: BTreeSet<String>,
}

fn drawn(glb: &[u8]) -> Option<Drawn> {
    let m = load_glb(glb).ok()?;
    let textures = m
        .meshes
        .iter()
        .filter(|x| !x.indices.is_empty())
        .filter_map(|x| m.materials.get(x.material)?.base_color.as_deref())
        .map(|t| t.split('.').next().unwrap_or(t).to_ascii_lowercase())
        .collect();
    Some(Drawn { bounds: m.bounds()?, textures })
}

/// What level `file` of a SimObject model folder draws.
fn folder_drawn(dir: &Path, file: &str) -> Option<Drawn> {
    let bytes = std::fs::read(dir.join(file)).ok()?;
    let glb = if bytes.starts_with(b"glTF") { bytes } else { crate::jetways::gltf_to_glb(&bytes, dir).ok()? };
    drawn(&glb)
}

/// What a library model's most detailed level draws.
fn library_drawn(catalog: &ModelCatalog, guid: &Guid) -> Option<Drawn> {
    drawn(&catalog.find(guid)?.load_lod(guid, 0).ok()?)
}

/// Whether two levels draw the same model: the same bounds within
/// [`SAME_BOUNDS_M`] and the same base-colour textures. Untextured
/// materials are left out on both sides (the folder's `lod_dummy` screen,
/// 872 triangles that the library copies lack). The triangles per texture
/// are not compared: Heathrow's four kinds are another export of the same
/// model, with LOD0 counts close but not equal (folder against library:
/// double EGLL_VDGS_1 7,812 / 7,876 and EGLL_VDGS_2 2,534 / 2,538; single
/// 7,410 / 7,420; above 145 / 148 and 120 / 120; below 145 / 148 and
/// 112 / 112; examples/i7_tex in the I7 scratch).
fn same_model(a: &Drawn, b: &Drawn) -> bool {
    let (a0, a1, b0, b1) = (a.bounds.0, a.bounds.1, b.bounds.0, b.bounds.1);
    (0..3).all(|k| (a0[k] - b0[k]).abs() <= SAME_BOUNDS_M && (a1[k] - b1[k]).abs() <= SAME_BOUNDS_M) && a.textures == b.textures
}

/// Whether `q` stands where `p` does (see [`SAME_SPOT_M`]).
fn same_spot(p: &RawPlacement, q: &RawPlacement) -> bool {
    let turn = (f64::from(p.heading) - f64::from(q.heading)).rem_euclid(360.0);
    inverse(LatLon::new(p.lat, p.lon), LatLon::new(q.lat, q.lon)).0 <= SAME_SPOT_M
        && turn.min(360.0 - turn) <= SAME_HEADING_DEG
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::bgl::guid::Guid;
    use crate::bgl::modellib::SECTION_MODEL_DATA;
    use crate::bgl::testutil::{BglBuilder, Bytes};
    use crate::geo::LatLon;
    use crate::model::{Airport, Parking, ParkingKind};
    use serde_json::Value;

    /// Heathrow Gate 330's gantry: LOD0 bounds of the library copy
    /// `egll-ident-double-vdgs-base` (report V4, v4_cmp).
    const GANTRY: ([f32; 3], [f32; 3]) = ([-6.0299, -0.0034, -0.3609], [5.7245, 7.0653, 0.6461]);
    const LIB_GUID: [u8; 16] = [0x51; 16];
    const FOLDER_GUID: &str = "{12e032be-489a-462a-8762-0bec7be40236}";

    /// One box of a test model: its corners and the base-colour texture of
    /// its material (none: untextured, as Heathrow's `lod_dummy` screen).
    type Part<'a> = ([f32; 3], [f32; 3], Option<&'a str>);

    /// Boxes (8 corners, 12 triangles each, one primitive and one material
    /// each): a glTF document and its binary buffer.
    pub(crate) fn parts_gltf(parts: &[Part]) -> (Value, Vec<u8>) {
        let sides: [u16; 36] = [
            0, 1, 3, 0, 3, 2, 4, 6, 7, 4, 7, 5, 0, 4, 5, 0, 5, 1, 2, 3, 7, 2, 7, 6, 0, 2, 6, 0, 6, 4, 1, 5, 7, 1, 7, 3,
        ];
        let (mut bin, mut views, mut accessors, mut prims, mut materials, mut textures, mut images) =
            (Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new());
        for (n, &(lo, hi, texture)) in parts.iter().enumerate() {
            let at = bin.len();
            for i in 0..8 {
                for k in 0..3 {
                    let c = if i >> k & 1 == 0 { lo[k] } else { hi[k] };
                    bin.extend_from_slice(&c.to_le_bytes());
                }
            }
            bin.extend(std::iter::repeat_n(0u8, 64)); // TEXCOORD_0, all 0
            for i in sides {
                bin.extend_from_slice(&i.to_le_bytes());
            }
            views.push(serde_json::json!({"buffer": 0, "byteOffset": at, "byteLength": 96}));
            views.push(serde_json::json!({"buffer": 0, "byteOffset": at + 96, "byteLength": 64}));
            views.push(serde_json::json!({"buffer": 0, "byteOffset": at + 160, "byteLength": 72}));
            accessors.push(serde_json::json!({"bufferView": 3 * n, "componentType": 5126, "count": 8, "type": "VEC3", "min": lo, "max": hi}));
            accessors.push(serde_json::json!({"bufferView": 3 * n + 1, "componentType": 5126, "count": 8, "type": "VEC2"}));
            accessors.push(serde_json::json!({"bufferView": 3 * n + 2, "componentType": 5123, "count": 36, "type": "SCALAR"}));
            prims.push(serde_json::json!({"attributes": {"POSITION": 3 * n, "TEXCOORD_0": 3 * n + 1}, "indices": 3 * n + 2, "material": n}));
            materials.push(match texture {
                Some(t) => {
                    images.push(serde_json::json!({"uri": format!("..\\TEXTURE\\{t}")}));
                    textures.push(serde_json::json!({"source": images.len() - 1}));
                    serde_json::json!({"name": format!("m{n}"), "pbrMetallicRoughness": {"baseColorTexture": {"index": textures.len() - 1}}})
                }
                None => serde_json::json!({"name": format!("m{n}")}),
            });
        }
        let json = serde_json::json!({
            "asset": {"version": "2.0"},
            "scene": 0,
            "scenes": [{"nodes": [0]}],
            "nodes": [{"mesh": 0}],
            "meshes": [{"primitives": prims}],
            "materials": materials,
            "textures": textures,
            "images": images,
            "buffers": [{"byteLength": bin.len()}],
            "bufferViews": views,
            "accessors": accessors
        });
        (json, bin)
    }

    fn parts_glb(parts: &[Part]) -> Vec<u8> {
        let (json, bin) = parts_gltf(parts);
        crate::jetways::pack_glb(&json, &bin)
    }

    /// One untextured box from `lo` to `hi`.
    pub(crate) fn box_glb(lo: [f32; 3], hi: [f32; 3]) -> Vec<u8> {
        parts_glb(&[(lo, hi, None)])
    }

    /// A model library BGL of `models` (GUID, name, level 0 GLB), as
    /// MSFS compiles one: the index (GUID, offset from the index, size),
    /// then each model's container.
    fn library(models: &[([u8; 16], &str, Vec<u8>)]) -> Vec<u8> {
        let chunk = |id: &[u8; 4], body: &[u8]| {
            let mut c = id.to_vec();
            c.extend_from_slice(&(body.len() as u32).to_le_bytes());
            c.extend_from_slice(body);
            if body.len() % 2 == 1 {
                c.push(0);
            }
            c
        };
        let blobs: Vec<Vec<u8>> = models
            .iter()
            .map(|(g, name, glb)| {
                let xml = format!(
                    r#"<ModelInfo guid="{}" name="{name}"><LODS><LOD ModelFile="{name}_LOD0.gltf"/></LODS></ModelInfo>"#,
                    Guid(*g)
                );
                let mut form = b"GLTF".to_vec();
                form.extend(chunk(b"GXML", xml.as_bytes()));
                form.extend(chunk(b"GLBD", &chunk(b"GLB\0", glb)));
                chunk(b"RIFF", &form)
            })
            .collect();
        // One index entry per record, so the subsection counts the models;
        // the containers follow the last.
        let mut records = Vec::new();
        let mut at = 24 * models.len();
        for ((g, _, _), blob) in models.iter().zip(&blobs) {
            records.push(Bytes::new().raw(g).u32(at as u32).u32(blob.len() as u32).done());
            at += blob.len();
        }
        if let Some(last) = records.last_mut() {
            last.extend(blobs.concat());
        }
        BglBuilder::new().section(SECTION_MODEL_DATA, records).build()
    }

    /// Write `models` as the package's one model library; its path.
    pub(crate) fn write_library(root: &Path, models: &[([u8; 16], &str, Vec<u8>)]) -> PathBuf {
        let scenery = root.join("Scenery");
        std::fs::create_dir_all(&scenery).unwrap();
        let path = scenery.join("modelLib.BGL");
        std::fs::write(&path, library(models)).unwrap();
        path
    }

    /// A SimObject `title` of `category` whose model folder `model.<model>`
    /// holds ModelInfo `guid` and one level, `<stem>_LOD0.gltf` and its
    /// `.bin`, an untextured box from `lo` to `hi`. Several titles share a
    /// sim.cfg per `container` folder.
    #[allow(clippy::too_many_arguments)]
    fn simobject(root: &Path, container: &str, title: &str, category: &str, model: &str, guid: &str, stem: &str, lo: [f32; 3], hi: [f32; 3]) {
        simobject_parts(root, container, title, category, model, guid, stem, &[(lo, hi, None)]);
    }

    /// [`simobject`] with its level made of `parts`.
    #[allow(clippy::too_many_arguments)]
    fn simobject_parts(root: &Path, container: &str, title: &str, category: &str, model: &str, guid: &str, stem: &str, parts: &[Part]) {
        let sim = root.join("SimObjects").join("Landmarks").join(container);
        let dir = sim.join(format!("model.{model}"));
        std::fs::create_dir_all(&dir).unwrap();
        let cfg = sim.join("sim.cfg");
        let mut text = std::fs::read_to_string(&cfg).unwrap_or_default();
        let n = text.matches("[fltsim.").count();
        text = text.replace(&format!("[General]\ncategory={category}\n"), "");
        text.push_str(&format!("[fltsim.{n}]\ntitle={title}\nmodel={model}\ntexture=\n\n[General]\ncategory={category}\n"));
        std::fs::write(&cfg, text).unwrap();
        std::fs::write(dir.join("model.cfg"), format!("[models]\nnormal={stem}.xml\n")).unwrap();
        std::fs::write(
            dir.join(format!("{stem}.xml")),
            format!(r#"<?xml version="1.0"?><ModelInfo guid="{guid}" version="1.1"><LODS><LOD minSize="25" ModelFile="{stem}_LOD0.gltf"/></LODS></ModelInfo>"#),
        )
        .unwrap();
        let (mut json, bin) = parts_gltf(parts);
        json["buffers"][0]["uri"] = Value::from(format!("{stem}_LOD0.bin"));
        std::fs::write(dir.join(format!("{stem}_LOD0.gltf")), serde_json::to_vec(&json).unwrap()).unwrap();
        std::fs::write(dir.join(format!("{stem}_LOD0.bin")), bin).unwrap();
    }

    /// Gate 330's SimObject placement, as `parse_sim_object` reads it.
    fn at_330(title: &str) -> RawSimObject {
        RawSimObject {
            title: title.into(),
            placement: RawPlacement {
                lat: 51.47374213,
                lon: -0.46290949,
                alt_m: 0.0,
                agl: true,
                pitch: 0.01,
                bank: 0.01,
                heading: 56.13,
                scale: 1.0,
                guid: Guid::NIL,
            },
        }
    }

    fn moved(s: &RawSimObject, bearing: f64, metres: f64, heading: f32) -> RawSimObject {
        let p = crate::geo::destination(LatLon::new(s.placement.lat, s.placement.lon), bearing, metres);
        let mut s = s.clone();
        (s.placement.lat, s.placement.lon, s.placement.heading) = (p.lat, p.lon, heading);
        s
    }

    fn run(root: &Path, libs: &[PathBuf], sims: &[RawSimObject], placements: &mut Vec<RawPlacement>) -> StaticStats {
        run_models(root, libs, sims, placements).0
    }

    /// [`run`], with the folder models it adds.
    fn run_models(root: &Path, libs: &[PathBuf], sims: &[RawSimObject], placements: &mut Vec<RawPlacement>) -> (StaticStats, Vec<SimModel>) {
        let mut models = Vec::new();
        let st = place_static(root, libs, sims, &vec![false; sims.len()], placements, &mut models);
        (st, models)
    }

    #[test]
    fn a_static_simobject_whose_folder_guid_is_in_the_library_is_placed() {
        // Heathrow's model.vdgs: its ModelInfo GUID is in the package's
        // model library (report V4).
        let dir = tempfile::tempdir().unwrap();
        let (lo, hi) = ([-0.75, 5.4, -0.5], [0.75, 6.8, 0.5]);
        let lib = write_library(dir.path(), &[(LIB_GUID, "egll-vdgs-base", box_glb(lo, hi))]);
        let guid = Guid(LIB_GUID).to_string();
        simobject(dir.path(), "vdgs", "noolaero VDGS EGLL GATE 216", "StaticObject", "vdgs", &guid, "egll-vdgs-base", lo, hi);
        let mut sim = at_330("noolaero VDGS EGLL GATE 216");
        // Every field of the record is carried as read.
        (sim.placement.alt_m, sim.placement.agl, sim.placement.pitch, sim.placement.bank) = (2.5, false, 3.0, -4.0);
        let mut placements = Vec::new();
        let st = run(dir.path(), &[lib], std::slice::from_ref(&sim), &mut placements);
        assert_eq!(placements, vec![RawPlacement { guid: Guid(LIB_GUID), ..sim.placement }]);
        assert_eq!(st, StaticStats { library: 1, ..Default::default() });
    }

    #[test]
    fn a_static_simobject_matched_by_name_and_bounds_is_placed_as_the_library_model() {
        // Heathrow's model.double: its own GUID is not in the library, which
        // holds a model of the same name (another letter case here) whose
        // LOD0 bounds are the folder's to 4 decimals; here 3 cm off.
        let dir = tempfile::tempdir().unwrap();
        let lib = write_library(
            dir.path(),
            &[
                ([0x11; 16], "egll-ident-330", box_glb([1.55, 5.51, 0.0], [3.11, 6.33, 0.0])),
                (LIB_GUID, "EGLL-Ident-Double-VDGS-Base", box_glb(GANTRY.0, GANTRY.1)),
            ],
        );
        let (lo, mut hi) = GANTRY;
        hi[1] += 0.03;
        simobject(dir.path(), "vdgs", "noolaero VDGS EGLL GATE 330", "StaticObject", "double", FOLDER_GUID, "egll-ident-double-vdgs-base", lo, hi);
        let sim = at_330("noolaero VDGS EGLL GATE 330");
        let mut placements = Vec::new();
        let st = run(dir.path(), &[lib], std::slice::from_ref(&sim), &mut placements);
        assert_eq!(placements, vec![RawPlacement { guid: Guid(LIB_GUID), ..sim.placement }]);
        assert_eq!(st.library, 1);
    }

    /// The one placement of `sim` drawn from its own folder, `dir` the
    /// model folder: placed under the GUID of the one folder model added,
    /// which is not a library GUID.
    fn assert_from_folder(placements: &[RawPlacement], models: &[SimModel], st: StaticStats, sim: &RawSimObject, dir: &Path) {
        assert_eq!(st, StaticStats { folder: 1, ..Default::default() });
        assert_eq!(models.len(), 1, "{models:?}");
        assert_eq!((models[0].dir.as_path(), models[0].skin.as_str()), (dir, ""));
        assert_eq!(placements, [RawPlacement { guid: models[0].guid, ..sim.placement.clone() }]);
        assert!(![Guid(LIB_GUID), Guid::NIL, FOLDER_GUID.parse().unwrap()].contains(&models[0].guid));
    }

    /// The model folder `model.<model>` of the SimObject container `container`.
    fn model_dir(root: &Path, container: &str, model: &str) -> PathBuf {
        root.join("SimObjects").join("Landmarks").join(container).join(format!("model.{model}"))
    }

    #[test]
    fn the_same_name_with_other_bounds_is_drawn_from_its_folder() {
        let dir = tempfile::tempdir().unwrap();
        let lib = write_library(dir.path(), &[(LIB_GUID, "egll-ident-double-vdgs-base", box_glb(GANTRY.0, GANTRY.1))]);
        let (mut lo, hi) = GANTRY;
        lo[0] -= 0.06;
        simobject(dir.path(), "vdgs", "Gate", "StaticObject", "double", FOLDER_GUID, "egll-ident-double-vdgs-base", lo, hi);
        let mut placements = Vec::new();
        let (st, models) = run_models(dir.path(), &[lib], &[at_330("Gate")], &mut placements);
        assert_from_folder(&placements, &models, st, &at_330("Gate"), &model_dir(dir.path(), "vdgs", "double"));
    }

    #[test]
    fn a_static_simobject_without_a_library_copy_is_drawn_from_its_folder() {
        // Heathrow's EGLL_Factory: no library model has its GUID or name.
        let dir = tempfile::tempdir().unwrap();
        let lib = write_library(dir.path(), &[(LIB_GUID, "egll-terminal", box_glb(GANTRY.0, GANTRY.1))]);
        simobject(dir.path(), "factory", "EGLL_Factory", "StaticObject", "factory", FOLDER_GUID, "EGLL_Factory", [-53.0, 0.0, -37.0], [53.0, 201.0, 38.0]);
        let mut sim = at_330("EGLL_Factory");
        (sim.placement.alt_m, sim.placement.agl, sim.placement.pitch, sim.placement.bank) = (2.5, false, 3.0, -4.0);
        let mut placements = Vec::new();
        let (st, models) = run_models(dir.path(), &[lib], std::slice::from_ref(&sim), &mut placements);
        assert_from_folder(&placements, &models, st, &sim, &model_dir(dir.path(), "factory", "factory"));
    }

    #[test]
    fn a_simobject_of_another_category_is_not_placed() {
        // Skardu's OPSD_Bus: an AI vehicle that drives a path.
        let dir = tempfile::tempdir().unwrap();
        let lib = write_library(dir.path(), &[(LIB_GUID, "bus", box_glb(GANTRY.0, GANTRY.1))]);
        let guid = Guid(LIB_GUID).to_string();
        simobject(dir.path(), "bus", "OPSD_Bus", "GroundVehicle", "a", &guid, "bus", GANTRY.0, GANTRY.1);
        simobject(dir.path(), "van", "ZV_van", "GroundVehicle", "b", FOLDER_GUID, "van", GANTRY.0, GANTRY.1);
        let mut placements = Vec::new();
        let st = run(dir.path(), &[lib], &[at_330("OPSD_Bus"), at_330("ZV_van")], &mut placements);
        assert!(placements.is_empty());
        assert_eq!(st, StaticStats { not_static: 2, ..Default::default() });
    }

    const VDGS_1: &str = "EGLL_VDGS_1_ALBD.PNG.KTX2";
    const VDGS_2: &str = "EGLL_VDGS_2_ALBD.PNG.KTX2";
    /// Heathrow's untextured `lod_dummy` docking screen, 0.6 by 0.65 m.
    const SCREEN: Part = ([-0.97, 6.02, 0.17], [-0.37, 6.67, 0.18], None);

    #[test]
    fn a_library_model_with_the_folders_guid_that_draws_more_is_not_taken() {
        // Heathrow's model.vdgs: the library model under the folder's own
        // GUID also holds 1,042 triangles of VDGS symbols on SYMBOLS, which
        // X-Plane would draw all at once (report R13, M1). The folder's
        // model is drawn, under a GUID of its own.
        let dir = tempfile::tempdir().unwrap();
        let (lo, hi) = ([-0.45, 5.36, -0.42], [0.45, 6.82, 0.65]);
        let box_ = |t| (lo, hi, Some(t));
        let symbols: Part = ([-0.3, 5.6, 0.2], [0.3, 6.6, 0.3], Some("SYMBOLS.PNG.KTX2"));
        let lib = write_library(dir.path(), &[(LIB_GUID, "egll-vdgs-base", parts_glb(&[box_(VDGS_1), box_(VDGS_2), symbols, SCREEN]))]);
        let guid = Guid(LIB_GUID).to_string();
        simobject_parts(dir.path(), "vdgs", "Gate 216", "StaticObject", "vdgs", &guid, "egll-vdgs-base", &[box_(VDGS_1), box_(VDGS_2), SCREEN]);
        let mut placements = Vec::new();
        let (st, models) = run_models(dir.path(), &[lib], &[at_330("Gate 216")], &mut placements);
        assert_from_folder(&placements, &models, st, &at_330("Gate 216"), &model_dir(dir.path(), "vdgs", "vdgs"));
    }

    #[test]
    fn a_copy_without_the_folders_untextured_screen_is_taken() {
        // Heathrow's model.double: the folder's LOD0 adds the untextured
        // screen, and its triangle counts differ a little from the library
        // export's (7,812 against 7,876 on EGLL_VDGS_1).
        let dir = tempfile::tempdir().unwrap();
        let frame: Part = (GANTRY.0, GANTRY.1, Some(VDGS_1));
        let posts: Part = ([-5.81, 0.13, -0.15], [5.48, 6.56, 0.25], Some(VDGS_2));
        let lib = write_library(dir.path(), &[(LIB_GUID, "egll-ident-double-vdgs-base", parts_glb(&[frame, frame, posts]))]);
        simobject_parts(dir.path(), "vdgs", "Gate 330", "StaticObject", "double", FOLDER_GUID, "egll-ident-double-vdgs-base", &[frame, posts, SCREEN]);
        let mut placements = Vec::new();
        let st = run(dir.path(), &[lib], &[at_330("Gate 330")], &mut placements);
        assert_eq!((st.library, placements.len()), (1, 1), "{st:?}");
        assert_eq!(placements[0].guid, Guid(LIB_GUID));
    }

    #[test]
    fn a_same_name_model_with_other_textures_is_not_taken() {
        // Gatwick's crossbar: the folder's number panel is EGKK_NUMBER, the
        // library namesake's centre face MAT_EGKK_GROUND_CLUTTER_02.
        let dir = tempfile::tempdir().unwrap();
        let frame: Part = (GANTRY.0, GANTRY.1, Some("MAT_EGKK_GROUND_CLUTTER_01_ALBD.PNG.KTX2"));
        let panel = |t| ([-3.15, 6.21, 0.26], [-1.53, 7.06, 0.27], Some(t));
        let lib = write_library(
            dir.path(),
            &[(LIB_GUID, "EGKK_Gate_Number_Crossbar", parts_glb(&[frame, panel("MAT_EGKK_GROUND_CLUTTER_02_ALBD.PNG.KTX2")]))],
        );
        simobject_parts(dir.path(), "gm", "EGKK_GateMarker_158", "StaticObject", "crossbar", FOLDER_GUID, "EGKK_Gate_Number_Crossbar", &[frame, panel("EGKK_NUMBER_ALBD.PNG.KTX2")]);
        let mut placements = Vec::new();
        let (st, models) = run_models(dir.path(), &[lib], &[at_330("EGKK_GateMarker_158")], &mut placements);
        assert_from_folder(&placements, &models, st, &at_330("EGKK_GateMarker_158"), &model_dir(dir.path(), "gm", "crossbar"));
    }

    #[test]
    fn the_guid_route_also_needs_the_same_bounds() {
        let dir = tempfile::tempdir().unwrap();
        let (lo, mut hi) = GANTRY;
        hi[1] += 1.0;
        let lib = write_library(dir.path(), &[(LIB_GUID, "other", box_glb(lo, hi))]);
        let guid = Guid(LIB_GUID).to_string();
        simobject(dir.path(), "vdgs", "Gate", "StaticObject", "vdgs", &guid, "egll-vdgs-base", GANTRY.0, GANTRY.1);
        let mut placements = Vec::new();
        let (st, models) = run_models(dir.path(), &[lib], &[at_330("Gate")], &mut placements);
        assert_from_folder(&placements, &models, st, &at_330("Gate"), &model_dir(dir.path(), "vdgs", "vdgs"));
    }

    #[test]
    fn two_identical_records_on_one_spot_are_placed_once() {
        // Gatwick's two EGKK_GateMarker_158 records: exact repeats in one BGL.
        let dir = tempfile::tempdir().unwrap();
        let lib = write_library(dir.path(), &[(LIB_GUID, "egll-ident-double-vdgs-base", box_glb(GANTRY.0, GANTRY.1))]);
        simobject(dir.path(), "vdgs", "Gate", "StaticObject", "double", FOLDER_GUID, "egll-ident-double-vdgs-base", GANTRY.0, GANTRY.1);
        let mut placements = Vec::new();
        let st = run(dir.path(), &[lib], &[at_330("Gate"), at_330("Gate")], &mut placements);
        assert_eq!(placements.len(), 1);
        assert_eq!(st, StaticStats { library: 1, on_spot: 1, ..Default::default() });
    }

    #[test]
    fn two_identical_records_of_a_folder_model_are_drawn_once() {
        // Heathrow's EGLL_Factory and Dubai's hangar doors: each placed by
        // two identical records.
        let dir = tempfile::tempdir().unwrap();
        let lib = write_library(dir.path(), &[(LIB_GUID, "egll-terminal", box_glb(GANTRY.0, GANTRY.1))]);
        simobject(dir.path(), "factory", "EGLL_Factory", "StaticObject", "factory", FOLDER_GUID, "EGLL_Factory", [-53.0, 0.0, -37.0], [53.0, 201.0, 38.0]);
        let mut placements = Vec::new();
        let (st, models) = run_models(dir.path(), &[lib], &[at_330("EGLL_Factory"), at_330("EGLL_Factory")], &mut placements);
        assert_eq!((placements.len(), models.len()), (1, 1));
        assert_eq!(st, StaticStats { folder: 1, on_spot: 1, ..Default::default() });
    }

    #[test]
    fn a_folder_model_never_takes_a_guid_a_library_or_another_folder_has() {
        // Heathrow's model.vdgs has the ModelInfo GUID of a library model
        // that draws something else; three of Doha's sound folders share
        // one ModelInfo GUID.
        let dir = tempfile::tempdir().unwrap();
        let lib = write_library(dir.path(), &[(LIB_GUID, "egll-vdgs-base", box_glb([0.0; 3], [9.0; 3]))]);
        let shared = Guid(LIB_GUID).to_string();
        for (container, title) in [("a", "A"), ("b", "B"), ("c", "C")] {
            simobject(dir.path(), container, title, "StaticObject", "vdgs", &shared, "egll-vdgs-base", GANTRY.0, GANTRY.1);
        }
        let sims = [at_330("A"), moved(&at_330("B"), 0.0, 5.0, 56.13), moved(&at_330("C"), 0.0, 9.0, 56.13)];
        let mut placements = Vec::new();
        let (st, models) = run_models(dir.path(), std::slice::from_ref(&lib), &sims, &mut placements);
        assert_eq!(st, StaticStats { folder: 3, ..Default::default() });
        let guids: HashSet<Guid> = placements.iter().map(|p| p.guid).collect();
        assert_eq!(guids.len(), 3, "{placements:?}");
        assert!(!guids.contains(&Guid(LIB_GUID)));
        assert_eq!(guids, models.iter().map(|m| m.guid).collect());
        // The same in every run.
        let mut again = Vec::new();
        run(dir.path(), std::slice::from_ref(&lib), &sims, &mut again);
        assert_eq!(again, placements);
        // A library model that has the GUID folder A's path gives at first
        // try: folder A takes another.
        let first = models.iter().find(|m| m.dir == model_dir(dir.path(), "a", "vdgs")).unwrap().guid;
        let pkg = tempfile::tempdir().unwrap();
        simobject(pkg.path(), "a", "A", "StaticObject", "vdgs", &shared, "egll-vdgs-base", GANTRY.0, GANTRY.1);
        let lib = write_library(pkg.path(), &[(first.0, "something else", box_glb([0.0; 3], [9.0; 3]))]);
        let mut placements = Vec::new();
        let (st, models) = run_models(pkg.path(), &[lib], &[at_330("A")], &mut placements);
        assert_eq!(st, StaticStats { folder: 1, ..Default::default() });
        assert!(models[0].guid != first && models[0].guid != Guid::NIL, "{models:?}");
        assert_eq!(placements[0].guid, models[0].guid);
    }

    #[test]
    fn one_folder_named_in_two_letter_cases_is_one_model() {
        let dir = tempfile::tempdir().unwrap();
        simobject(dir.path(), "posts", "Post 1", "StaticObject", "Post", FOLDER_GUID, "post", GANTRY.0, GANTRY.1);
        simobject(dir.path(), "posts", "Post 2", "StaticObject", "post", FOLDER_GUID, "post", GANTRY.0, GANTRY.1);
        let mut placements = Vec::new();
        let (st, models) = run_models(dir.path(), &[], &sims_of(&["Post 1", "Post 2"]), &mut placements);
        assert_eq!(st, StaticStats { folder: 2, ..Default::default() });
        assert_eq!(models.len(), 1, "{models:?}");
        assert!(placements.iter().all(|p| p.guid == models[0].guid));
    }

    #[test]
    fn a_model_cfg_may_name_an_xml_in_another_folder() {
        // Sheremetyevo's jetway folders model.12 ... model.27 read
        // `normal=..\model.3\DD_UUEE_Jetway_02.xml`; the levels lie beside
        // that XML.
        let dir = tempfile::tempdir().unwrap();
        simobject(dir.path(), "shared", "Base", "StaticObject", "3", FOLDER_GUID, "kiosk", [0.0; 3], [2.0, 3.0, 2.0]);
        simobject(dir.path(), "shared", "Copy", "StaticObject", "12", FOLDER_GUID, "kiosk", [0.0; 3], [2.0, 3.0, 2.0]);
        let copy = model_dir(dir.path(), "shared", "12");
        for f in ["kiosk.xml", "kiosk_LOD0.gltf", "kiosk_LOD0.bin"] {
            std::fs::remove_file(copy.join(f)).unwrap();
        }
        std::fs::write(copy.join("model.cfg"), "[models]\nnormal=..\\model.3\\kiosk.xml\n").unwrap();
        let mut placements = Vec::new();
        let (st, models) = run_models(dir.path(), &[], &sims_of(&["Copy"]), &mut placements);
        assert_eq!(st, StaticStats { folder: 1, ..Default::default() });
        let lib = folder_library(&models[0]).unwrap();
        assert_eq!(load_glb(&lib.load_lod(&models[0].guid, 0).unwrap()).unwrap().triangle_count(), 12);
        // Its textures are still its own folder's.
        assert_eq!(lib.texture_dirs(), [copy.parent().unwrap().join("texture")]);
    }

    #[test]
    fn a_folder_library_reads_the_folders_model() {
        let dir = tempfile::tempdir().unwrap();
        simobject(dir.path(), "factory", "EGLL_Factory", "StaticObject", "factory", FOLDER_GUID, "EGLL_Factory", [-1.0, 0.0, -1.0], [1.0, 2.0, 1.0]);
        let folder = model_dir(dir.path(), "factory", "factory");
        let guid = Guid([0x77; 16]);
        let lib = folder_library(&SimModel { guid, dir: folder.clone(), skin: String::new() }).unwrap();
        assert_eq!((lib.guids(), lib.len(), lib.path()), (&[guid][..], 1, folder.as_path()));
        assert!(lib.contains(&guid) && !lib.contains(&FOLDER_GUID.parse().unwrap()));
        let info = lib.info(&guid).unwrap();
        // The name of its most detailed level's file, the GUID its own.
        assert_eq!((info.name.as_str(), info.guid, info.lods.len()), ("EGLL_Factory", Some(guid), 1));
        assert_eq!(lib.names(), [(guid, "EGLL_Factory".to_string())]);
        assert!(lib.xml(&guid).unwrap().unwrap().contains("EGLL_Factory_LOD0.gltf"));
        let m = load_glb(&lib.load_lod(&guid, 0).unwrap()).unwrap();
        assert_eq!(m.triangle_count(), 12);
        assert_eq!(m.bounds(), Some(([-1.0, 0.0, -1.0], [1.0, 2.0, 1.0])));
        assert!(lib.load_lod(&guid, 1).is_err());
        assert!(lib.info(&Guid(LIB_GUID)).is_err() && lib.load_lod(&Guid(LIB_GUID), 0).is_err());
        // Its textures are the folder's `texture`, beside the model folder.
        assert_eq!(lib.texture_dirs(), [folder.parent().unwrap().join("texture")]);
        let mut catalog = ModelCatalog::default();
        catalog.add(lib);
        assert!(catalog.find(&guid).is_some());
    }

    /// Overwrite the ModelInfo XML of a test SimObject model folder.
    fn set_xml(root: &Path, container: &str, model: &str, stem: &str, xml: &str) {
        std::fs::write(model_dir(root, container, model).join(format!("{stem}.xml")), xml).unwrap();
    }

    /// A SimObject `title` in its own container, whose model is `json` and
    /// `bin` (see [`simobject_parts`]).
    fn simobject_json(root: &Path, title: &str, json: Value, bin: &[u8]) {
        simobject(root, title, title, "StaticObject", "m", FOLDER_GUID, title, [0.0; 3], [1.0; 3]);
        let dir = model_dir(root, title, "m");
        let mut json = json;
        json["buffers"][0]["uri"] = Value::from(format!("{title}_LOD0.bin"));
        std::fs::write(dir.join(format!("{title}_LOD0.gltf")), serde_json::to_vec(&json).unwrap()).unwrap();
        std::fs::write(dir.join(format!("{title}_LOD0.bin")), bin).unwrap();
    }

    /// Each title's placement, 20 m apart.
    fn sims_of(titles: &[&str]) -> Vec<RawSimObject> {
        titles.iter().enumerate().map(|(i, t)| moved(&at_330(t), 90.0, 20.0 * i as f64, 56.13)).collect()
    }

    #[test]
    fn a_folder_without_a_readable_lod_list_is_not_drawn() {
        // Warsaw's template windsocks list no level; Doha's tram repeats an
        // attribute, so its XML does not read; a listed file that is not
        // there.
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        for t in ["template", "tram", "gone", "fine"] {
            simobject(root, t, t, "StaticObject", "m", FOLDER_GUID, t, [0.0; 3], [2.0; 3]);
        }
        set_xml(root, "template", "m", "template", r#"<ModelInfo version="1.1"><Behaviors><Include ModelBehaviorFile="Asobo\Generic\Windsock.xml"/></Behaviors></ModelInfo>"#);
        set_xml(root, "tram", "m", "tram", r#"<ModelInfo length="2700" length="2700"><LODS><LOD ModelFile="tram_LOD0.gltf"/></LODS></ModelInfo>"#);
        set_xml(root, "gone", "m", "gone", r#"<ModelInfo><LODS><LOD ModelFile="elsewhere_LOD0.gltf"/></LODS></ModelInfo>"#);
        let mut placements = Vec::new();
        let st = run(root, &[], &sims_of(&["template", "tram", "gone", "fine"]), &mut placements);
        assert_eq!(st, StaticStats { folder: 1, no_lods: 3, ..Default::default() });
        assert_eq!(placements.len(), 1);
    }

    #[test]
    fn a_skinned_model_is_not_drawn() {
        // Trabzon's and Istanbul's wind-blown flags: a glTF skin.
        let dir = tempfile::tempdir().unwrap();
        let (mut json, bin) = parts_gltf(&[([0.0; 3], [1.0, 9.0, 0.1], None)]);
        json["nodes"] = serde_json::json!([{"mesh": 0}, {"name": "bone"}]);
        json["skins"] = serde_json::json!([{"joints": [1]}]);
        simobject_json(dir.path(), "flag", json, &bin);
        let mut placements = Vec::new();
        let st = run(dir.path(), &[], &sims_of(&["flag"]), &mut placements);
        assert_eq!(st, StaticStats { skinned: 1, ..Default::default() });
        assert!(placements.is_empty());
    }

    #[test]
    fn a_model_that_draws_nothing_msfs_shows_is_not_drawn() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let one = |material: Value| {
            let (mut json, bin) = parts_gltf(&[([0.0; 3], [1.0; 3], None)]);
            json["materials"][0] = material;
            (json, bin)
        };
        // Sheremetyevo's sound boxes: MASK, no texture, alpha under the cutoff.
        let (json, bin) = one(serde_json::json!({"alphaMode": "MASK", "alphaCutoff": 0.5, "pbrMetallicRoughness": {"baseColorFactor": [1, 1, 1, 0]}}));
        simobject_json(root, "sound", json, &bin);
        let (json, bin) = one(serde_json::json!({"alphaMode": "BLEND", "pbrMetallicRoughness": {"baseColorFactor": [1, 1, 1, 0]}}));
        simobject_json(root, "blend", json, &bin);
        // Doha's sound emitters: an invisible material.
        let (json, bin) = one(serde_json::json!({"extensions": {"ASOBO_material_invisible": {}}}));
        simobject_json(root, "invisible", json, &bin);
        // Warsaw's chimney smoke carriers: 0.03 m across.
        let (json, bin) = parts_gltf(&[([0.0; 3], [0.03; 3], None)]);
        simobject_json(root, "smoke", json, &bin);
        // A texture under a factor alpha of 0 (BLEND) or under the cutoff
        // (MASK): glTF multiplies the two, so nothing shows either.
        let textured = |mode: &str, alpha: f32| {
            let (mut json, bin) = parts_gltf(&[([0.0; 3], [1.0; 3], Some("SIGN.PNG"))]);
            json["materials"][0]["alphaMode"] = Value::from(mode);
            json["materials"][0]["pbrMetallicRoughness"]["baseColorFactor"] = serde_json::json!([1, 1, 1, alpha]);
            (json, bin)
        };
        let (json, bin) = textured("BLEND", 0.0);
        simobject_json(root, "sign", json, &bin);
        let (json, bin) = textured("MASK", 0.2);
        simobject_json(root, "cutsign", json, &bin);
        // Shown: MASK at its cutoff, a texture over a factor alpha above
        // the cutoff, and forty 4 cm bolts along 10 m, each too small alone.
        let (json, bin) = one(serde_json::json!({"alphaMode": "MASK", "alphaCutoff": 0.5, "pbrMetallicRoughness": {"baseColorFactor": [1, 1, 1, 0.5]}}));
        simobject_json(root, "mask", json, &bin);
        let (json, bin) = textured("MASK", 0.8);
        simobject_json(root, "masksign", json, &bin);
        let bolts: Vec<Part> = (0..40).map(|i| ([0.25 * i as f32, 0.0, 0.0], [0.25 * i as f32 + 0.04, 0.04, 0.04], None)).collect();
        let (json, bin) = parts_gltf(&bolts);
        simobject_json(root, "bolts", json, &bin);
        let mut placements = Vec::new();
        let titles = ["sound", "blend", "invisible", "smoke", "sign", "cutsign", "mask", "masksign", "bolts"];
        let st = run(root, &[], &sims_of(&titles), &mut placements);
        assert_eq!(st, StaticStats { folder: 3, draws_nothing: 6, ..Default::default() });
    }

    #[test]
    fn a_model_of_lights_alone_is_drawn() {
        // A standalone floodlight or obstruction light: no mesh, one light.
        let dir = tempfile::tempdir().unwrap();
        let json = serde_json::json!({
            "asset": {"version": "2.0"},
            "scene": 0,
            "scenes": [{"nodes": [0]}],
            "nodes": [{"name": "lamp", "translation": [0, 12, 0],
                "extensions": {"ASOBO_macro_light": {"color": [1, 1, 1], "cone_angle": 360, "intensity": 100}}}],
            "buffers": [{"byteLength": 4}]
        });
        simobject_json(dir.path(), "lamp", json, &[0; 4]);
        let mut placements = Vec::new();
        let st = run(dir.path(), &[], &sims_of(&["lamp"]), &mut placements);
        assert_eq!(st, StaticStats { folder: 1, ..Default::default() });
    }

    /// `parts` as one node each under a root, with the animation `Spin`
    /// moving node `node` (0 the root, 1.. the parts) along `path` at
    /// `keys` (seconds, values).
    fn animated(parts: &[Part], node: usize, path: &str, keys: &[(f32, Vec<f32>)]) -> (Value, Vec<u8>) {
        animated_by(parts, node, path, keys, "LINEAR")
    }

    /// [`animated`] with the keys' `interpolation`.
    fn animated_by(parts: &[Part], node: usize, path: &str, keys: &[(f32, Vec<f32>)], interpolation: &str) -> (Value, Vec<u8>) {
        let (mut json, mut bin) = parts_gltf(parts);
        let prims = json["meshes"][0]["primitives"].as_array().unwrap().clone();
        json["meshes"] = Value::Array(prims.into_iter().map(|p| serde_json::json!({"primitives": [p]})).collect());
        let mut nodes = vec![serde_json::json!({"children": (1..=parts.len()).collect::<Vec<_>>()})];
        nodes.extend((0..parts.len()).map(|i| serde_json::json!({"mesh": i})));
        json["nodes"] = Value::Array(nodes);
        let mut add = |json: &mut Value, data: Vec<f32>, kind: &str| {
            let (at, count) = (bin.len(), keys.len());
            bin.extend(data.iter().flat_map(|x| x.to_le_bytes()));
            let views = json["bufferViews"].as_array_mut().unwrap();
            views.push(serde_json::json!({"buffer": 0, "byteOffset": at, "byteLength": data.len() * 4}));
            let view = views.len() - 1;
            let accessors = json["accessors"].as_array_mut().unwrap();
            accessors.push(serde_json::json!({"bufferView": view, "componentType": 5126, "count": count, "type": kind}));
            accessors.len() - 1
        };
        let input = add(&mut json, keys.iter().map(|k| k.0).collect(), "SCALAR");
        let kind = if path == "rotation" { "VEC4" } else { "VEC3" };
        let output = add(&mut json, keys.iter().flat_map(|k| k.1.clone()).collect(), kind);
        json["animations"] = serde_json::json!([{"name": "Spin",
            "channels": [{"sampler": 0, "target": {"node": node, "path": path}}],
            "samplers": [{"input": input, "output": output, "interpolation": interpolation}]}]);
        json["buffers"][0]["byteLength"] = Value::from(bin.len());
        (json, bin)
    }

    /// An XML listing one level, `<title>_LOD0.gltf`, and playing `Spin` by itself.
    fn playing_xml(title: &str) -> String {
        format!(r#"<ModelInfo><LODS><LOD ModelFile="{title}_LOD0.gltf"/></LODS><Animation name="Spin" guid="a" type="Standard" typeParam="AutoPlay"/></ModelInfo>"#)
    }

    #[test]
    fn a_model_its_own_animation_carries_away_is_not_drawn() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let body: Part = ([-1.0, 0.0, -5.0], [1.0, 3.0, 5.0], None);
        let head: Part = ([-0.5, 3.0, -2.0], [0.5, 3.5, 2.0], None);
        let turn = |deg: f32| {
            let h = (deg / 2.0).to_radians();
            vec![0.0, h.sin(), 0.0, h.cos()]
        };
        let spin: Vec<(f32, Vec<f32>)> = (0..5).map(|k| (k as f32, turn(90.0 * k as f32))).collect();
        // A tram that runs a loop of its track: the whole model slides.
        let run_keys: Vec<(f32, Vec<f32>)> = vec![(0.0, vec![0.0; 3]), (10.0, vec![0.0, 0.0, 300.0]), (20.0, vec![0.0; 3])];
        let (json, bin) = animated(&[body, head], 0, "translation", &run_keys);
        simobject_json(root, "tram", json, &bin);
        // A train whose run cannot be written as a loop (it grows on the way).
        let grow: Vec<(f32, Vec<f32>)> = vec![(0.0, vec![1.0; 3]), (10.0, vec![2.0; 3])];
        let (json, bin) = animated(&[body, head], 0, "scale", &grow);
        simobject_json(root, "train", json, &bin);
        // A radar: its head turns on a still base.
        let (json, bin) = animated(&[body, head], 2, "rotation", &spin);
        simobject_json(root, "radar", json, &bin);
        // A sign that turns about its own origin.
        let (json, bin) = animated(&[head], 0, "rotation", &spin);
        simobject_json(root, "sign", json, &bin);
        // A hangar whose roof vent pulses in size, or turns by STEP keys:
        // motions the rules cannot write, on a part of a still building,
        // which is drawn with the vent still, as a library model is.
        let hangar: Part = ([-20.0, 0.0, -20.0], [20.0, 15.0, 20.0], None);
        let vent: Part = ([-0.3, 15.0, -0.3], [0.3, 15.6, 0.3], None);
        let (json, bin) = animated(&[hangar, vent], 2, "scale", &grow);
        simobject_json(root, "vent_scale", json, &bin);
        let (json, bin) = animated_by(&[hangar, vent], 2, "rotation", &spin, "STEP");
        simobject_json(root, "vent_step", json, &bin);
        let playing = ["tram", "train", "radar", "sign", "vent_scale", "vent_step"];
        for t in playing {
            set_xml(root, t, "m", t, &playing_xml(t));
        }
        // The same tram, its run not played by itself (Dubai's hangar
        // doors move by a PartInfo, not autoplay): drawn at rest.
        let (json, bin) = animated(&[body, head], 0, "translation", &run_keys);
        simobject_json(root, "parked", json, &bin);
        let mut placements = Vec::new();
        let st = run(root, &[], &sims_of(&["tram", "train", "radar", "sign", "parked", "vent_scale", "vent_step"]), &mut placements);
        assert_eq!(st, StaticStats { folder: 5, carried_away: 2, ..Default::default() });
    }

    #[test]
    fn a_heading_across_north_is_the_same_heading() {
        let p = |heading| RawPlacement { heading, ..at_330("x").placement };
        assert!(same_spot(&p(359.8), &p(0.2)));
        assert!(same_spot(&p(0.2), &p(359.8)));
        assert!(!same_spot(&p(359.0), &p(0.2)), "1.2 degrees apart");
    }

    /// Give the test title `title` of `container` the skin `skin` (`texture=`).
    fn set_skin(root: &Path, container: &str, title: &str, skin: &str) {
        let cfg = root.join("SimObjects").join("Landmarks").join(container).join("sim.cfg");
        let text = std::fs::read_to_string(&cfg).unwrap();
        let head = format!("title={title}\n");
        let (before, after) = text.split_at(text.find(&head).unwrap() + head.len());
        std::fs::write(&cfg, format!("{before}{}", after.replacen("texture=\n", &format!("texture={skin}\n"), 1))).unwrap();
    }

    #[test]
    fn a_title_with_a_skin_of_its_own_is_drawn_from_its_folder_with_that_skin() {
        // Gatwick's gate-number crossbars: each title picks its number with
        // `texture=<n>` (texture.<n>\EGKK_NUMBER_ALBD); the library copy of
        // the model carries the library's textures, not the skin, so it is
        // not used for them. A title without a skin is still the library
        // copy.
        let dir = tempfile::tempdir().unwrap();
        let lib = write_library(dir.path(), &[(LIB_GUID, "EGKK_Gate_Number_Crossbar", box_glb(GANTRY.0, GANTRY.1))]);
        let guid = Guid(LIB_GUID).to_string();
        for title in ["EGKK_GateMarker_1", "EGKK_GateMarker_2", "EGKK_GateMarker_158", "EGKK_GateMarker_1A"] {
            simobject(dir.path(), "gatemarkers", title, "StaticObject", "crossbar", &guid, "EGKK_Gate_Number_Crossbar", GANTRY.0, GANTRY.1);
        }
        set_skin(dir.path(), "gatemarkers", "EGKK_GateMarker_1", "1");
        set_skin(dir.path(), "gatemarkers", "EGKK_GateMarker_2", "2");
        // Another title of skin 1: the same model.
        set_skin(dir.path(), "gatemarkers", "EGKK_GateMarker_1A", "1");
        let sims = sims_of(&["EGKK_GateMarker_1", "EGKK_GateMarker_2", "EGKK_GateMarker_158", "EGKK_GateMarker_1A"]);
        let mut placements = Vec::new();
        let (st, models) = run_models(dir.path(), &[lib], &sims, &mut placements);
        assert_eq!(st, StaticStats { library: 1, folder: 3, ..Default::default() });
        let folder = model_dir(dir.path(), "gatemarkers", "crossbar");
        let skins: Vec<(&Path, &str)> = models.iter().map(|m| (m.dir.as_path(), m.skin.as_str())).collect();
        assert_eq!(skins, [(folder.as_path(), "1"), (folder.as_path(), "2")]);
        let guids: Vec<Guid> = placements.iter().map(|p| p.guid).collect();
        assert_eq!(guids, [models[0].guid, models[1].guid, Guid(LIB_GUID), models[0].guid]);
        assert_ne!(models[0].guid, models[1].guid);
    }

    #[test]
    fn a_skin_is_looked_up_in_its_folder_its_fallbacks_and_then_the_plain_folder() {
        let dir = tempfile::tempdir().unwrap();
        let sim = dir.path().join("SimObjects").join("Landmarks").join("gm");
        let model = sim.join("model.crossbar");
        std::fs::create_dir_all(sim.join("texture.1")).unwrap();
        std::fs::write(
            sim.join("texture.1").join("texture.cfg"),
            "[fltsim]\r\n// shared signs first\r\nFALLBACK.2=..\\texture\r\nfallback.1 = ..\\texture.common\r\n",
        )
        .unwrap();
        assert_eq!(skin_dirs(&model, "1"), [sim.join("texture.1"), sim.join("texture.common"), sim.join("texture")]);
        // No texture.cfg: the skin's folder, then the plain one.
        assert_eq!(skin_dirs(&model, "2"), [sim.join("texture.2"), sim.join("texture")]);
        assert_eq!(skin_dirs(&model, ""), [sim.join("texture")]);
        // Every folder's own texture.cfg is followed, the plain folder's
        // too, each folder once, even when two fall back to each other.
        std::fs::create_dir_all(sim.join("texture")).unwrap();
        std::fs::write(sim.join("texture").join("texture.cfg"), "[fltsim]\nfallback.1=..\\texture.base\n").unwrap();
        std::fs::create_dir_all(sim.join("texture.base")).unwrap();
        std::fs::write(sim.join("texture.base").join("texture.cfg"), "[fltsim]\nfallback.1=..\\texture\nfallback.2=..\\texture.1\n").unwrap();
        assert_eq!(skin_dirs(&model, ""), [sim.join("texture"), sim.join("texture.base"), sim.join("texture.1"), sim.join("texture.common")]);
        assert_eq!(
            skin_dirs(&model, "1"),
            [sim.join("texture.1"), sim.join("texture.common"), sim.join("texture"), sim.join("texture.base")]
        );
        assert_eq!(skin_dirs(&model, "2"), [sim.join("texture.2"), sim.join("texture"), sim.join("texture.base"), sim.join("texture.1"), sim.join("texture.common")]);
    }

    /// A one-colour PNG of `rgb` at `path`.
    fn png(path: &Path, rgb: [u8; 3]) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        image::RgbaImage::from_pixel(4, 4, image::Rgba([rgb[0], rgb[1], rgb[2], 255])).save(path).unwrap();
    }

    #[test]
    fn each_skin_draws_its_own_images() {
        // Gatwick: EGKK_NUMBER_ALBD holds another number in each of about
        // 199 texture.<n> folders; texture.cfg falls back to the plain
        // texture folder for the post's own images. Gate 158's title picks
        // no skin, and MSFS shows the plain folder's number there.
        let dir = tempfile::tempdir().unwrap();
        let pkg = dir.path().join("test-airport-skins");
        let frame: Part = ([-3.0, 0.0, -0.2], [3.0, 7.0, 0.2], Some("FRAME.PNG"));
        let panel: Part = ([-1.0, 6.0, 0.3], [1.0, 7.0, 0.4], Some("NUM.PNG"));
        let titles = ["GM_1", "GM_2", "GM_158"];
        for t in titles {
            simobject_parts(&pkg, "gm", t, "StaticObject", "crossbar", FOLDER_GUID, "Crossbar", &[frame, panel]);
        }
        // The number also glows at night, from NUM_EMIS.PNG.
        let level = pkg.join("SimObjects").join("Landmarks").join("gm").join("model.crossbar").join("Crossbar_LOD0.gltf");
        let mut json: Value = serde_json::from_slice(&std::fs::read(&level).unwrap()).unwrap();
        json["images"].as_array_mut().unwrap().push(serde_json::json!({"uri": "..\\TEXTURE\\NUM_EMIS.PNG"}));
        json["textures"].as_array_mut().unwrap().push(serde_json::json!({"source": 2}));
        json["materials"][1]["emissiveTexture"] = serde_json::json!({"index": 2});
        json["materials"][1]["emissiveFactor"] = serde_json::json!([1, 1, 1]);
        std::fs::write(&level, serde_json::to_vec(&json).unwrap()).unwrap();
        set_skin(&pkg, "gm", "GM_1", "1");
        set_skin(&pkg, "gm", "GM_2", "2");
        let sim = pkg.join("SimObjects").join("Landmarks").join("gm");
        let (red, green, blue, grey) = ([200, 0, 0], [0, 200, 0], [0, 0, 200], [90, 90, 90]);
        png(&sim.join("texture").join("FRAME.PNG"), grey);
        png(&sim.join("texture").join("NUM.PNG"), blue);
        png(&sim.join("texture.1").join("NUM.PNG"), red);
        std::fs::write(sim.join("texture.1").join("texture.cfg"), "[fltsim]\nfallback.1=..\\texture\n").unwrap();
        png(&sim.join("texture.2").join("NUM.PNG"), green);
        let (yellow, cyan, magenta) = ([200, 200, 0], [0, 200, 200], [200, 0, 200]);
        png(&sim.join("texture").join("NUM_EMIS.PNG"), yellow);
        png(&sim.join("texture.1").join("NUM_EMIS.PNG"), cyan);
        png(&sim.join("texture.2").join("NUM_EMIS.PNG"), magenta);
        // A library of another model, so the package has one.
        write_library(&pkg, &[(LIB_GUID, "egll-terminal", box_glb([0.0; 3], [1.0; 3]))]);
        let records = vec![sim_record(51.4701, -0.46, 0, "GM_1"), sim_record(51.4702, -0.46, 0, "GM_2"), sim_record(51.4703, -0.46, 0, "GM_158")];
        let pack = dir.path().join("pack");
        let (loaded, report, files) = convert(&pkg, records, &pack);
        assert_eq!(loaded.sim_models.len(), 3, "{:?}", loaded.notes);
        assert_eq!((report.placed, report.failed_models.len()), (3, 0), "{report:?}");
        assert!(report.missing_textures.is_empty(), "skin texture conversion was skipped or failed: {:?}", report.missing_textures);
        // Each skin's objects, by the colour of the number and the frame
        // they draw.
        let objects = pack.join("objects");
        let colour = |texture: &str| {
            let path = objects.join(texture);
            let bytes = std::fs::read(&path).unwrap_or_else(|error| {
                panic!("OBJ references missing skin texture {texture:?} at {}: {error}; missing conversions: {:?}", path.display(), report.missing_textures)
            });
            let (_, _, rgba) = crate::texture::decode_within(&bytes, 4).unwrap();
            [rgba[0], rgba[1], rgba[2]]
        };
        let mut drawn: std::collections::BTreeMap<String, Vec<[u8; 3]>> = Default::default();
        let mut lit: std::collections::BTreeMap<String, Vec<[u8; 3]>> = Default::default();
        for f in &files {
            let text = std::fs::read_to_string(objects.join(f)).unwrap();
            let texture = text.lines().find_map(|l| l.strip_prefix("TEXTURE ")).unwrap().to_string();
            let model = f.rsplit_once('_').unwrap().0.to_string();
            drawn.entry(model.clone()).or_default().push(colour(&texture));
            if let Some(night) = text.lines().find_map(|l| l.strip_prefix("TEXTURE_LIT ")) {
                lit.entry(model).or_default().push(colour(night));
            }
        }
        let near = |a: [u8; 3], b: [u8; 3]| (0..3).all(|k| a[k].abs_diff(b[k]) <= 12);
        for (model, glow) in [("Crossbar", yellow), ("Crossbar_1", cyan), ("Crossbar_2", magenta)] {
            let got = lit.get(model).cloned().unwrap_or_default();
            assert!(got.len() == 1 && near(got[0], glow), "{model} glows {got:?}, not {glow:?}");
        }
        for colours in drawn.values_mut() {
            colours.sort();
        }
        let expect = [("Crossbar", blue), ("Crossbar_1", red), ("Crossbar_2", green)];
        assert_eq!(drawn.keys().collect::<Vec<_>>(), expect.iter().map(|e| e.0).collect::<Vec<_>>(), "{files:?}");
        for (model, number) in expect {
            let got = &drawn[model];
            assert_eq!(got.len(), 2, "{model}: {got:?}");
            assert!(got.iter().any(|&c| near(c, number)) && got.iter().any(|&c| near(c, grey)), "{model}: {got:?}");
        }
    }

    #[test]
    fn a_title_not_in_the_package_is_not_placed() {
        // Bahrain's stock ASO_* vehicles: the package does not carry them.
        let dir = tempfile::tempdir().unwrap();
        let lib = write_library(dir.path(), &[(LIB_GUID, "egll-vdgs-base", box_glb(GANTRY.0, GANTRY.1))]);
        let mut placements = Vec::new();
        let st = run(dir.path(), &[lib], &[at_330("ASO_Tug01")], &mut placements);
        assert!(placements.is_empty());
        assert_eq!(st, StaticStats { not_in_package: 1, ..Default::default() });
    }

    #[test]
    fn a_rigged_jetway_simobject_stays_with_the_jetway_pass() {
        // A rigged jetway, static by its sim.cfg and with a copy of its own
        // GUID in the library: the jetway pass takes it, and it is not
        // placed a second time as a library object.
        let dir = tempfile::tempdir().unwrap();
        let folder = crate::jetways::tests::write_simobject(dir.path());
        let cfg = folder.parent().unwrap().join("sim.cfg");
        let text = std::fs::read_to_string(&cfg).unwrap();
        std::fs::write(&cfg, format!("{text}[General]\ncategory=StaticObject\n")).unwrap();
        let xml = std::fs::read_to_string(folder.join("jw.xml")).unwrap();
        std::fs::write(folder.join("jw.xml"), xml.replacen("<ModelInfo>", &format!(r#"<ModelInfo guid="{}">"#, Guid(LIB_GUID)), 1)).unwrap();
        // The library's copy is the jetway's own level 0.
        let level0 = crate::jetways::gltf_to_glb(&std::fs::read(folder.join("JW_LOD0.gltf")).unwrap(), &folder).unwrap();
        let lib = write_library(dir.path(), &[(LIB_GUID, "jw", level0)]);
        let stand = LatLon::new(51.47, -0.45);
        let s2 = crate::geo::destination(stand, 90.0, 40.0);
        let gate = |pos| Parking { kind: ParkingKind::GateHeavy, pos, ..Default::default() };
        let mut airports = vec![Airport { parkings: vec![gate(stand), gate(s2)], ..Default::default() }];
        let mut sim = at_330("Test Jetway");
        let p = crate::geo::destination(stand, 90.0, 18.0);
        (sim.placement.lat, sim.placement.lon, sim.placement.heading) = (p.lat, p.lon, 180.0);
        let sims = vec![sim];
        let (st, taken) = crate::jetways::resolve_scenery(&mut airports, dir.path(), std::slice::from_ref(&lib), &sims);
        assert_eq!((st.added, taken.clone()), (1, vec![true]), "the jetway pass takes it");
        let (mut placements, mut models) = (Vec::new(), Vec::new());
        let stats = place_static(dir.path(), std::slice::from_ref(&lib), &sims, &taken, &mut placements, &mut models);
        assert!(placements.is_empty() && models.is_empty(), "drawn once, as a jetway: {placements:?}");
        assert_eq!(stats, StaticStats::default());
        assert_eq!(stats.note(), None);
        // Not taken, the same placement would be one.
        assert_eq!(run(dir.path(), &[lib], &sims, &mut placements).library, 1);
    }

    #[test]
    fn a_library_placement_on_the_spot_is_not_doubled() {
        // The pack already draws egll-ident-double-vdgs-base at 11 stands
        // through library records; a SimObject on such a spot (0.3 m and
        // 0.5 degrees off) adds nothing. One 0.7 m away, or on the spot
        // turned 2 degrees, is another placement.
        let dir = tempfile::tempdir().unwrap();
        let lib = write_library(dir.path(), &[(LIB_GUID, "egll-ident-double-vdgs-base", box_glb(GANTRY.0, GANTRY.1))]);
        simobject(dir.path(), "vdgs", "Gate", "StaticObject", "double", FOLDER_GUID, "egll-ident-double-vdgs-base", GANTRY.0, GANTRY.1);
        let base = at_330("Gate");
        let library_one = RawPlacement { guid: Guid(LIB_GUID), heading: 56.63, ..base.placement.clone() };
        let other_model = RawPlacement { guid: Guid([0x22; 16]), ..base.placement.clone() };
        let sims = vec![moved(&base, 0.0, 0.3, 56.13), moved(&base, 0.0, 0.7, 56.13), moved(&base, 0.0, 0.0, 58.7)];
        let mut placements = vec![other_model.clone(), library_one.clone()];
        let st = run(dir.path(), &[lib], &sims, &mut placements);
        assert_eq!(st, StaticStats { library: 2, on_spot: 1, ..Default::default() });
        assert_eq!(
            placements,
            vec![
                other_model,
                library_one,
                RawPlacement { guid: Guid(LIB_GUID), ..sims[1].placement.clone() },
                RawPlacement { guid: Guid(LIB_GUID), ..sims[2].placement.clone() },
            ]
        );
    }

    #[test]
    fn without_simobjects_nothing_changes_and_there_is_no_note() {
        let dir = tempfile::tempdir().unwrap();
        let lib = write_library(dir.path(), &[(LIB_GUID, "egll-vdgs-base", box_glb(GANTRY.0, GANTRY.1))]);
        let before = vec![RawPlacement { guid: Guid(LIB_GUID), ..at_330("x").placement }];
        let mut placements = before.clone();
        let st = run(dir.path(), &[lib], &[], &mut placements);
        assert_eq!(placements, before);
        assert_eq!((st, st.note()), (StaticStats::default(), None));
    }

    #[test]
    fn the_note_counts_each_route_and_each_reason() {
        // Heathrow as measured (report G5).
        let heathrow = StaticStats { library: 178, folder: 11, on_spot: 1, ..Default::default() };
        assert_eq!(
            heathrow.note().as_deref(),
            Some("static SimObjects: 178 placed as the package's own library models, 11 drawn from their own model folders, 1 already drawn by a placement on the spot")
        );
        // Doha.
        let doha = StaticStats { not_in_package: 4, draws_nothing: 47, no_lods: 1, ..Default::default() };
        assert_eq!(
            doha.note().as_deref(),
            Some("static SimObjects: 0 placed as the package's own library models, 0 drawn from their own model folders; 52 SimObject placements not drawn: 4 with titles not in the package, 47 draw nothing, 1 without a readable LOD list")
        );
        let ones = StaticStats {
            library: 1,
            folder: 1,
            not_in_package: 1,
            not_static: 1,
            no_lods: 1,
            draws_nothing: 1,
            skinned: 1,
            carried_away: 1,
            bad_position: 1,
            ..Default::default()
        };
        assert_eq!(ones.not_drawn(), 7);
        assert_eq!(
            ones.note().as_deref(),
            Some("static SimObjects: 1 placed as the package's own library model, 1 drawn from its own model folder; 7 SimObject placements not drawn: 1 with a title not in the package, 1 not a static object (sim.cfg category), 1 draws nothing, 1 without a readable LOD list, 1 a skinned mesh, 1 carried away by its own animation, 1 with an unreadable position")
        );
        let twos = StaticStats { not_static: 2, skinned: 2, carried_away: 2, ..Default::default() };
        assert_eq!(
            twos.note().as_deref(),
            Some("static SimObjects: 0 placed as the package's own library models, 0 drawn from their own model folders; 6 SimObject placements not drawn: 2 not static objects (sim.cfg category), 2 skinned meshes, 2 carried away by their own animation")
        );
        let one_out = StaticStats { not_in_package: 1, ..Default::default() };
        assert!(one_out.note().unwrap().ends_with("; 1 SimObject placement not drawn: 1 with a title not in the package"));
    }

    /// A SimObject placement record (0x1D) naming `title`, laid out as
    /// Heathrow's: the library head, the scale, the title's length, four
    /// bytes and the text.
    fn sim_record(lat: f64, lon: f64, heading_u16: u16, title: &str) -> Vec<u8> {
        let size = 0x36 + title.len();
        Bytes::new()
            .u16(crate::bgl::records::scenery::SO_SIM_OBJECT)
            .u16(size as u16)
            .pos2(lat, lon)
            .i32(0)
            .u16(0x0001) // above ground
            .zeros(4) // pitch, bank
            .u16(heading_u16)
            .zeros(4)
            .zeros(16) // instance id
            .f32(1.0)
            .u16(title.len() as u16)
            .zeros(4)
            .raw(title.as_bytes())
            .done()
    }

    #[test]
    fn a_loaded_package_places_its_static_simobjects_and_says_so() {
        use crate::bgl::file::SECTION_SCENERY_OBJECT;
        let dir = tempfile::tempdir().unwrap();
        let pkg = dir.path().join("test-airport-vdgs");
        std::fs::create_dir_all(&pkg).unwrap();
        std::fs::write(pkg.join("manifest.json"), r#"{"title":"vdgs test"}"#).unwrap();
        write_library(&pkg, &[(LIB_GUID, "egll-ident-double-vdgs-base", box_glb(GANTRY.0, GANTRY.1))]);
        simobject(&pkg, "vdgs", "noolaero VDGS EGLL GATE 330", "StaticObject", "double", FOLDER_GUID, "egll-ident-double-vdgs-base", GANTRY.0, GANTRY.1);
        let records = vec![
            sim_record(51.47374213, -0.46290949, 0x27EA, "noolaero VDGS EGLL GATE 330"),
            sim_record(51.47, -0.46, 0, "ASO_Tug01"),
        ];
        std::fs::write(pkg.join("Scenery").join("objects.bgl"), BglBuilder::new().section(SECTION_SCENERY_OBJECT, records).build()).unwrap();
        let src = &crate::package::discover(&pkg.to_string_lossy()).unwrap()[0];
        let loaded = crate::package::load(src, None);
        assert_eq!(loaded.placements.len(), 1, "{:?}", loaded.notes);
        let p = &loaded.placements[0];
        assert_eq!(p.guid, Guid(LIB_GUID));
        assert!((p.lat - 51.47374213).abs() < 1e-6 && (p.lon + 0.46290949).abs() < 1e-6);
        assert!((p.heading - 56.13).abs() < 0.01, "{}", p.heading);
        assert!(
            loaded.notes.iter().any(|n| n
                == "static SimObjects: 1 placed as the package's own library model, 0 drawn from their own model folders; 1 SimObject placement not drawn: 1 with a title not in the package"),
            "{:?}",
            loaded.notes
        );
        assert!(loaded.sim_models.is_empty());
    }

    /// A library object placement record (0x0B) of `guid`, upright, on the ground.
    fn library_record(lat: f64, lon: f64, guid: &[u8; 16]) -> Vec<u8> {
        use crate::bgl::records::scenery::SO_LIBRARY_OBJECT;
        Bytes::new()
            .u16(SO_LIBRARY_OBJECT)
            .u16(64)
            .pos2(lat, lon)
            .i32(0)
            .u16(0x0001)
            .zeros(10)
            .zeros(16)
            .raw(guid)
            .f32(1.0)
            .done()
    }

    /// Load the test package `pkg` holding `records` and convert its
    /// objects into `pack`: what loading it gave, and the object files
    /// written (their names).
    fn convert(pkg: &Path, records: Vec<Vec<u8>>, pack: &Path) -> (crate::package::Loaded, crate::objects::ObjectsReport, BTreeSet<String>) {
        use crate::bgl::file::SECTION_SCENERY_OBJECT;
        std::fs::write(pkg.join("manifest.json"), r#"{"title":"simobjects test"}"#).unwrap();
        std::fs::create_dir_all(pkg.join("Scenery")).unwrap();
        std::fs::write(pkg.join("Scenery").join("objects.bgl"), BglBuilder::new().section(SECTION_SCENERY_OBJECT, records).build()).unwrap();
        let src = &crate::package::discover(&pkg.to_string_lossy()).unwrap()[0];
        let loaded = crate::package::load(src, None);
        let report = crate::objects::build(&loaded, pack, &crate::objects::ObjectOptions::default()).unwrap();
        let files = std::fs::read_dir(pack.join("objects"))
            .unwrap()
            .filter_map(Result::ok)
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.ends_with(".obj"))
            .collect();
        (loaded, report, files)
    }

    #[test]
    fn folder_models_never_write_another_models_files() {
        // A library model named as a folder's level (Heathrow's model.vdgs
        // and egll-vdgs-base), and two folders whose levels have one name
        // in two letter cases.
        let dir = tempfile::tempdir().unwrap();
        let pkg = dir.path().join("test-airport-names");
        write_library(&pkg, &[(LIB_GUID, "egll-vdgs-base", box_glb([0.0; 3], [1.0, 9.0, 1.0]))]);
        simobject(&pkg, "vdgs", "Gate 216", "StaticObject", "vdgs", FOLDER_GUID, "egll-vdgs-base", [0.0; 3], [2.0, 3.0, 2.0]);
        simobject(&pkg, "a", "Post A", "StaticObject", "post", FOLDER_GUID, "Post", [0.0; 3], [0.5, 7.0, 0.5]);
        simobject(&pkg, "b", "Post B", "StaticObject", "post", FOLDER_GUID, "POST", [0.0; 3], [0.5, 4.0, 0.5]);
        let records = vec![
            library_record(51.47, -0.46, &LIB_GUID),
            sim_record(51.4701, -0.46, 0, "Gate 216"),
            sim_record(51.4702, -0.46, 0, "Post A"),
            sim_record(51.4703, -0.46, 0, "Post B"),
        ];
        let pack = dir.path().join("pack");
        let (loaded, report, files) = convert(&pkg, records, &pack);
        assert_eq!(loaded.sim_models.len(), 3, "{:?}", loaded.notes);
        assert_eq!((report.placed, report.models_converted, report.failed_models.len()), (4, 4, 0), "{report:?}");
        let lower: BTreeSet<String> = files.iter().map(|f| f.to_ascii_lowercase()).collect();
        assert_eq!((files.len(), lower.len()), (4, 4), "{files:?}");
        assert!(files.contains("egll-vdgs-base_0.obj"), "the library model keeps its name: {files:?}");
        // Each file holds its own model: the four heights differ.
        let tops: BTreeSet<String> = files
            .iter()
            .map(|f| {
                let text = std::fs::read_to_string(pack.join("objects").join(f)).unwrap();
                let top = text.lines().filter_map(|l| l.strip_prefix("VT ")).filter_map(|v| v.split_whitespace().nth(1)?.parse::<f32>().ok()).fold(f32::MIN, f32::max);
                format!("{top:.1}")
            })
            .collect();
        assert_eq!(tops, ["3.0", "4.0", "7.0", "9.0"].map(String::from).into(), "{files:?}");
    }

    /// A model of two lens boxes, a hopping box and a light under it, with a
    /// clip "anim_light" that slides the box half a metre in a second.
    fn clock_model() -> (Value, Vec<u8>) {
        let (mut json, mut bin) = parts_gltf(&[([0.0; 3], [1.0; 3], None), ([2.0, 0.0, 0.0], [3.0, 1.0, 1.0], None), ([4.0, 0.0, 0.0], [5.0, 1.0, 1.0], None)]);
        json["meshes"] = serde_json::json!([
            {"primitives": [json["meshes"][0]["primitives"][0].clone()]},
            {"primitives": [json["meshes"][0]["primitives"][1].clone()]},
            {"primitives": [json["meshes"][0]["primitives"][2].clone()]}
        ]);
        json["nodes"] = serde_json::json!([
            {"name": "x0_lamp_L", "mesh": 0},
            {"name": "x0_lamp_R", "mesh": 1},
            {"name": "hopper", "mesh": 2, "children": [3]},
            {"name": "bulb", "translation": [4.5, 1.0, 0.5], "extensions": {"ASOBO_macro_light": {"cone_angle": 360, "intensity": 100}}}
        ]);
        json["scenes"] = serde_json::json!([{"nodes": [0, 1, 2]}]);
        let at = bin.len();
        for x in [0.0f32, 1.0, 0.0, 0.0, 0.0, 0.5, 0.0, 0.0] {
            bin.extend_from_slice(&x.to_le_bytes());
        }
        let views = json["bufferViews"].as_array_mut().unwrap();
        views.push(serde_json::json!({"buffer": 0, "byteOffset": at, "byteLength": 8}));
        views.push(serde_json::json!({"buffer": 0, "byteOffset": at + 8, "byteLength": 24}));
        let (v, a) = (views.len() - 2, json["accessors"].as_array().unwrap().len());
        json["accessors"].as_array_mut().unwrap().extend([
            serde_json::json!({"bufferView": v, "componentType": 5126, "count": 2, "type": "SCALAR"}),
            serde_json::json!({"bufferView": v + 1, "componentType": 5126, "count": 2, "type": "VEC3"}),
        ]);
        json["animations"] = serde_json::json!([{
            "name": "anim_light",
            "channels": [{"sampler": 0, "target": {"node": 2, "path": "translation"}}],
            "samplers": [{"input": a, "output": a + 1, "interpolation": "LINEAR"}]
        }]);
        json["buffers"][0]["byteLength"] = Value::from(bin.len());
        (json, bin)
    }

    /// The blink and hop of a folder model whose behaviour code reads the
    /// simulation clock are written, and counted once.
    #[test]
    fn a_behaviour_clock_model_writes_its_loops_and_is_counted() {
        let dir = tempfile::tempdir().unwrap();
        let pkg = dir.path().join("test-clock");
        let (json, bin) = clock_model();
        simobject_json(&pkg, "m", json, &bin);
        let sim = pkg.join("SimObjects").join("Landmarks").join("m");
        let model = sim.join("model.m");
        // The fixture pair: the model XML includes `..\lib\signals.xml`.
        let (tmp, _) = crate::bgl::behavior::tests::pair();
        std::fs::create_dir_all(sim.join("lib")).unwrap();
        std::fs::copy(tmp.path().join("lib").join("signals.xml"), sim.join("lib").join("signals.xml")).unwrap();
        let xml = crate::bgl::behavior::tests::MODEL
            .replace("<ModelInfo version=\"1.1\">", &format!("<ModelInfo guid=\"{FOLDER_GUID}\" version=\"1.1\">"));
        std::fs::write(model.join("m.xml"), xml).unwrap();
        let records = vec![sim_record(51.4701, -0.46, 0, "m")];
        let pack = dir.path().join("pack");
        let (loaded, report, files) = convert(&pkg, records, &pack);
        assert_eq!(loaded.sim_models.len(), 1, "{:?}", loaded.notes);
        assert_eq!((report.placed, report.failed_models.len()), (1, 0), "{report:?}");
        let text: String = files.iter().map(|f| std::fs::read_to_string(pack.join("objects").join(f)).unwrap()).collect();
        assert!(text.contains("ANIM_hide "), "{text}");
        assert!(text.contains("ANIM_trans_begin sim/time/total_running_time_sec"), "{text}");
        assert!(text.contains("ANIM_keyframe_loop 1.3000"), "{text}");
        assert_eq!(report.behaviour_clock_models, 1);
        assert!(serde_json::to_string(&report).unwrap().contains("\"behaviour_clock_models\":1"));
    }

    /// A package without drives keeps its report as it was.
    #[test]
    fn a_package_without_drives_reports_no_behaviour_clock_key() {
        let dir = tempfile::tempdir().unwrap();
        let pkg = dir.path().join("test-no-clock");
        simobject(&pkg, "post", "Post", "StaticObject", "post", FOLDER_GUID, "Post", [0.0; 3], [0.5, 7.0, 0.5]);
        let (_, report, _) = convert(&pkg, vec![sim_record(51.4701, -0.46, 0, "Post")], &dir.path().join("pack"));
        assert_eq!(report.placed, 1, "{report:?}");
        assert_eq!(report.behaviour_clock_models, 0);
        assert!(!serde_json::to_string(&report).unwrap().contains("behaviour_clock_models"));
    }
    #[test]
    fn a_loaded_package_without_simobjects_has_no_simobject_note() {
        use crate::bgl::file::SECTION_SCENERY_OBJECT;
        let dir = tempfile::tempdir().unwrap();
        let pkg = dir.path().join("test-landmarks");
        std::fs::create_dir_all(&pkg).unwrap();
        std::fs::write(pkg.join("manifest.json"), r#"{"title":"landmarks"}"#).unwrap();
        write_library(&pkg, &[(LIB_GUID, "LANDMARK", box_glb(GANTRY.0, GANTRY.1))]);
        let placement = library_record(24.7136, 46.6753, &LIB_GUID);
        std::fs::write(pkg.join("Scenery").join("objects.bgl"), BglBuilder::new().section(SECTION_SCENERY_OBJECT, vec![placement]).build()).unwrap();
        let src = &crate::package::discover(&pkg.to_string_lossy()).unwrap()[0];
        let loaded = crate::package::load(src, None);
        assert_eq!(loaded.placements.len(), 1);
        assert!(loaded.notes.iter().all(|n| !n.contains("SimObject")), "{:?}", loaded.notes);
    }
}
