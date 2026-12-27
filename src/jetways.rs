//! Reading MSFS jetway models for their parked shape and reach.
//!
//! X-Plane 12 draws its own animated jetways from one apt.dat row each, so
//! what a converted jetway needs from MSFS is where its tunnel points when
//! parked, how long it is, how far it reaches and what it looks like.
//! Asobo's jetway template spells that out: the ModelInfo XML names an IK
//! chain from the rotunda to the cab pivot (`IK_MainHandle`, `Rotation_Base`
//! to `Pivot`), and X limits on its telescoping bones give the reach. The
//! rest pose of that chain in the glTF node tree is the parked jetway. Some
//! variants rename the skeleton (`SKEL_ROTUNDA` to `SKEL_CABIN`) while their
//! XML keeps the template's names; the constraint on `BoneNN` then applies to
//! the NN-th node below the rotunda.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::bgl::guid::Guid;
use crate::bgl::modellib::{ModelCatalog, ModelLibrary};
use crate::bgl::records::scenery::{RawPlacement, RawSimObject};
use crate::geo::{inverse, LatLon};
use crate::model::{Airport, JetwayArt, JetwayModel, JetwaySpec, StandJetway};
use crate::model3d::glb::{load_glb_rigged, Model, Rig, RigPart};

/// What resolving found, for the conversion notes.
#[derive(Debug, Default, Clone, Copy)]
pub struct JetwayStats {
    pub jetways: usize,
    pub measured: usize,
    /// Records without art of their own that took the rigged SimObject
    /// jetway on their spot ([`ON_SPOT_M`]) ...
    pub on_spot: usize,
    /// ... or near it ([`NEAR_RECORD_M`]).
    pub near: usize,
    /// Rigged SimObject jetways no record took, each written as a jetway of
    /// the stand nearest its parked cab ...
    pub added: usize,
    /// ... or, further than [`STAND_M`] from every stand or right of the
    /// nearest one's centre line, at its own spot.
    pub off_stand: usize,
    /// Loose model-library jetways promoted from static scenery placements.
    pub loose_library: usize,
}

/// A rigged SimObject jetway this close to a jetway record stands on its
/// spot: it is that record's jetway (Heathrow: 63 stock records, each with
/// the airport's own jetway within this distance; report G2).
const ON_SPOT_M: f64 = 0.5;
/// A record without art of its own also takes the rigged SimObject jetway
/// within this distance when no other record is nearer to it (Heathrow's
/// Gates 316-322: 12.8-12.9 m; Dubai: 9 at 12.8-14 m).
pub(crate) const NEAR_RECORD_M: f64 = 20.0;
/// A SimObject jetway no record took belongs to the stand nearest its parked
/// cab within this distance (Heathrow: at most 55.4 m for each one serving a
/// stand, 329.6 m for the one that serves none).
pub(crate) const STAND_M: f64 = 80.0;
/// A parked cab this close to a stand's centre line counts as on its left.
const ON_LINE_M: f64 = 0.01;

/// A SimObject model folder's parked shape, and its rotunda's place when its
/// rig reads (see [`read_rig`]).
type Measured = (JetwaySpec, Option<[f32; 2]>);

/// What [`measure_folder`] gives: the parked shape, the most detailed
/// glTF's stem and the rotunda's place when the rig reads.
type FolderShape = (JetwaySpec, String, Option<[f32; 2]>);

/// An IK constraint of a ModelInfo XML: its node, its axis (`X`, `Bank`,
/// `Heading`) and its (min, max) when it gives them.
type Constraint = (String, String, Option<(f64, f64)>);

/// Fill in every placed jetway's shape from the package's SimObjects and
/// model libraries (jetway records only; see [`resolve_with_scenery`]).
pub fn resolve_airports(airports: &mut [Airport], root: &Path, model_libraries: &[PathBuf]) -> JetwayStats {
    resolve_with_scenery(airports, root, model_libraries, &[])
}

/// [`resolve_airports`], then the package's rigged SimObject jetways placed
/// in its scenery (`sims`): a record without art of its own takes the one on
/// its spot, and every other becomes a jetway of the stand nearest its parked
/// cab (see [`attach_scenery`]).
pub fn resolve_with_scenery(airports: &mut [Airport], root: &Path, model_libraries: &[PathBuf], sims: &[RawSimObject]) -> JetwayStats {
    resolve_scenery(airports, root, model_libraries, sims).0
}

/// [`resolve_with_scenery`], and for each of `sims` whether it is a jetway:
/// its model folder measures as one (see [`measure_folder`]), whether or not
/// this pass draws it. No other pass draws such a SimObject
/// (`simobjects::place_static`), as a library copy of a jetway is a static
/// jetway beside X-Plane's.
pub fn resolve_scenery(
    airports: &mut [Airport],
    root: &Path,
    model_libraries: &[PathBuf],
    sims: &[RawSimObject],
) -> (JetwayStats, Vec<bool>) {
    let (stats, taken, _) = resolve_scenery_with_library_placements(airports, root, model_libraries, sims, &[]);
    (stats, taken)
}

/// [`resolve_scenery`], additionally resolving loose model-library jetway
/// placements. Many MSFS airports ship two versions of each jetway: an
/// animated SimObject model folder, and a `_Static` model-library copy used
/// for the parked scenery representation. A loose library placement must
/// not be sent to the ordinary DSF object pass: it is promoted to a native
/// X-Plane jetway, or consumed by the corresponding airport jetway record.
/// The returned third vector says which library placements were successfully
/// represented by a native jetway and should therefore be removed from the
/// ordinary static-object path.
pub fn resolve_scenery_with_library_placements(
    airports: &mut [Airport],
    root: &Path,
    model_libraries: &[PathBuf],
    sims: &[RawSimObject],
    placements: &[RawPlacement],
) -> (JetwayStats, Vec<bool>, Vec<bool>) {
    let mut stats = JetwayStats::default();
    let mut taken = vec![false; sims.len()];
    let mut library_taken = vec![false; placements.len()];
    let jetways = || airports.iter().flat_map(|a| &a.parkings).flat_map(|p| &p.jetways);
    let stands = || airports.iter().flat_map(|a| &a.parkings).any(|p| p.kind.is_aircraft_stand());
    if jetways().next().is_none() && (sims.is_empty() || !stands()) && placements.is_empty() {
        // No jetway is placed, but the jetways among `sims` are still
        // jetways and must not fall through to the static SimObject pass.
        let titles = simobject_titles(root);
        let mut measured: HashMap<&PathBuf, bool> = HashMap::new();
        for (s, taken) in sims.iter().zip(taken.iter_mut()) {
            if let Some(dir) = titles.get(&s.title.to_ascii_lowercase()) {
                *taken = *measured.entry(dir).or_insert_with(|| measure_folder(dir).is_some());
            }
        }
        return (stats, taken, library_taken);
    }
    let needs_libraries = placements.iter().any(library_jetway_placement_allowed)
        || jetways().any(|j| matches!(j.model, JetwayModel::Library(_)));

    let titles = simobject_titles(root);
    let mut folders: HashMap<PathBuf, Option<Measured>> = HashMap::new();
    // Folders whose measuring logged why they give no jetway.
    let mut told: HashSet<PathBuf> = HashSet::new();
    // Most detailed glTF stem -> parked shape, for static copies of animated jetways.
    let mut by_stem: HashMap<String, JetwaySpec> = HashMap::new();
    // The same lookup, but only where the source folder has a complete rig
    // and a rotunda, so its mesh can actually be written as a docking object.
    let mut rigged_by_stem: HashMap<String, JetwaySource> = HashMap::new();
    for dir in titles.values() {
        if folders.contains_key(dir) {
            continue;
        }
        let (measured, said) = measure_folder_told(dir);
        if said {
            told.insert(dir.clone());
        }
        if let Some((spec, stem, rotunda)) = &measured {
            by_stem.entry(stem.clone()).or_insert(*spec);
            if let Some(rotunda) = rotunda {
                if jetway_files_noting(dir, &mut Vec::new()).is_some() {
                    rigged_by_stem.entry(stem.clone()).or_insert_with(|| JetwaySource {
                        folder: dir.clone(),
                        spec: *spec,
                        rotunda: *rotunda,
                    });
                }
            }
        }
        folders.insert(dir.clone(), measured.map(|(spec, _, rotunda)| (spec, rotunda)));
    }

    let mut catalog = ModelCatalog::default();
    if needs_libraries {
        for path in model_libraries {
            if let Ok(lib) = ModelLibrary::open(path) {
                catalog.add(lib);
            }
        }
        // Jetway models the package names but does not carry are stock MSFS
        // models; an MSFS 2020 install keeps those libraries on disk.
        if jetways().any(|j| matches!(&j.model, JetwayModel::Library(g) if catalog.find(g).is_none())) {
            for lib in stock_model_libraries() {
                catalog.add(lib);
            }
        }
    }
    let mut library: HashMap<Guid, Option<JetwaySpec>> = HashMap::new();
    let mut library_names: HashMap<Guid, Option<String>> = HashMap::new();
    // Record folders that did not measure, each named once.
    let mut unmeasured: HashSet<&PathBuf> = HashSet::new();

    for ap in airports.iter_mut() {
        for p in &mut ap.parkings {
            for j in &mut p.jetways {
                stats.jetways += 1;
                j.spec = match &j.model {
                    JetwayModel::SimObject(title) => {
                        let dir = titles.get(&title.to_ascii_lowercase());
                        let found = dir.and_then(|d| folders.get(d).copied().flatten());
                        // Frankfurt's 97 records fell back to X-Plane's
                        // default jetway without a word; only a record's
                        // folder is named, as every SimObject folder is
                        // measured, vehicles too. A folder whose measuring
                        // said why (see `measure_folder_told`) is not named
                        // again.
                        if let (Some(dir), None) = (dir, found) {
                            if !told.contains(dir) && unmeasured.insert(dir) {
                                tracing::warn!(
                                    "jetway model {}: its ModelInfo XML and first level give no IK_MainHandle or \
                                     SKEL_ROTUNDA chain to measure; X-Plane's default jetway stands at its gates",
                                    dir.display()
                                );
                            }
                        }
                        // A measured model whose rig reads is also written as
                        // its own docking object (see `read_rig`).
                        if let (Some(dir), Some((_, Some(rotunda)))) = (dir, found) {
                            j.art = Some(JetwayArt { folder: dir.clone(), rotunda, objects: Vec::new() });
                        }
                        found.map(|(spec, _)| spec)
                    }
                    JetwayModel::Library(guid) => {
                        let name = library_names.entry(*guid).or_insert_with(|| {
                            catalog.find(guid).and_then(|lib| lib.info(guid).ok().map(|info| info.name))
                        });
                        // A library `_Static` model is the parked scenery
                        // counterpart of the animated SimObject in the
                        // package. Use that SimObject's rigged mesh as the
                        // 1501 custom object; otherwise only the FAC/default
                        // X-Plane jetway animates and the source mesh is lost.
                        if let Some(source) = name.as_deref().and_then(|n| rigged_library_source(n, &rigged_by_stem)) {
                            j.art = Some(source.art());
                        }
                        *library.entry(*guid).or_insert_with(|| library_spec(&catalog, guid, &by_stem))
                    }
                    JetwayModel::Unknown => None,
                };
                if j.spec.is_some() {
                    stats.measured += 1;
                }
            }
        }
    }

    let mut scenery = scenery_jetways(sims, &titles, &folders, &mut taken);
    let sim_jetways = scenery.len();
    let loose_library = scenery_library_jetways(placements, &catalog, &rigged_by_stem);
    scenery.extend(loose_library.iter().map(|(_, jetway)| jetway.clone()));
    let used = attach_scenery(airports, &scenery, &mut stats);
    for (offset, (index, _)) in loose_library.iter().enumerate() {
        if used.get(sim_jetways + offset).copied().unwrap_or(false) {
            library_taken[*index] = true;
            stats.loose_library += 1;
        }
    }
    (stats, taken, library_taken)
}

/// A source SimObject model folder paired with a library's `_Static` copy.
#[derive(Debug, Clone)]
struct JetwaySource {
    folder: PathBuf,
    spec: JetwaySpec,
    rotunda: [f32; 2],
}

impl JetwaySource {
    fn art(&self) -> JetwayArt {
        JetwayArt { folder: self.folder.clone(), rotunda: self.rotunda, objects: Vec::new() }
    }
}

/// The name of a jetway model-library item, reduced to the matching
/// SimObject LOD stem. A case-insensitive `_Static` suffix is removed.
fn library_jetway_stem(name: &str) -> Option<String> {
    let lower = name.trim().to_ascii_lowercase();
    let stem = lower.strip_suffix("_static").unwrap_or(&lower);
    stem.contains("jetway").then(|| stem.to_string())
}

fn rigged_library_source<'a>(name: &str, sources: &'a HashMap<String, JetwaySource>) -> Option<&'a JetwaySource> {
    let stem = library_jetway_stem(name)?;
    sources.get(&stem)
}

/// X-Plane's 1500/1501 records cannot express a translated, pitched, banked,
/// or scaled library model. Convert only level, full-size, ground-relative
/// placements whose source altitude can be represented by the native row.
fn library_jetway_placement_allowed(placement: &RawPlacement) -> bool {
    placement.agl
        && placement.alt_m.abs() <= 0.25
        && (placement.scale - 1.0).abs() <= 0.001
        && placement.pitch.abs() <= 0.25
        && placement.bank.abs() <= 0.25
}

/// A jetway placed as a loose scenery object whose source model folder has a
/// rig the converter can write. `model` preserves the origin: SimObjects are
/// named by title, while model-library placements retain their GUID.
#[derive(Debug, Clone)]
struct SceneryJetway {
    model: JetwayModel,
    pos: LatLon,
    heading: f32,
    folder: PathBuf,
    spec: JetwaySpec,
    rotunda: [f32; 2],
}

impl SceneryJetway {
    /// The jetway it is: placed where MSFS draws it, with its folder's shape
    /// and art.
    fn jetway(&self) -> StandJetway {
        StandJetway {
            base: Some((self.pos, self.heading)),
            model: self.model.clone(),
            spec: Some(self.spec),
            art: Some(JetwayArt { folder: self.folder.clone(), rotunda: self.rotunda, objects: Vec::new() }),
            off_stand: false,
        }
    }
}

/// The rigged SimObject jetways of `sims` (see [`SceneryJetway`]). Every
/// one whose folder measures as a jetway, rigged or not, is marked in
/// `taken` (see [`resolve_scenery`]).
fn scenery_jetways(
    sims: &[RawSimObject],
    titles: &HashMap<String, PathBuf>,
    folders: &HashMap<PathBuf, Option<Measured>>,
    taken: &mut [bool],
) -> Vec<SceneryJetway> {
    let mut rigged: HashMap<&Path, bool> = HashMap::new();
    let mut out = Vec::new();
    for (s, taken) in sims.iter().zip(taken.iter_mut()) {
        let Some(dir) = titles.get(&s.title.to_ascii_lowercase()) else { continue };
        let Some((spec, rotunda)) = folders.get(dir).copied().flatten() else { continue };
        *taken = true;
        let Some(rotunda) = rotunda else { continue };
        // The object pass writes the folder through `jetway_files`.
        // Quietly: the object pass reads it again and warns.
        if !*rigged.entry(dir.as_path()).or_insert_with(|| jetway_files_noting(dir, &mut Vec::new()).is_some()) {
            continue;
        }
        let pos = LatLon::new(s.placement.lat, s.placement.lon);
        if pos.is_valid() {
            out.push(SceneryJetway {
                model: JetwayModel::SimObject(s.title.clone()),
                pos,
                heading: s.placement.heading,
                folder: dir.clone(),
                spec,
                rotunda,
            });
        }
    }
    out
}

/// The package's loose `_Static` library placements, paired with the
/// corresponding rigged SimObject model folder. Only placements representable
/// by a native apt.dat jetway record are returned; each retains its source
/// placement index so the static object pass can omit it after successful
/// promotion.
fn scenery_library_jetways(
    placements: &[RawPlacement],
    catalog: &ModelCatalog,
    sources: &HashMap<String, JetwaySource>,
) -> Vec<(usize, SceneryJetway)> {
    let mut names: HashMap<Guid, Option<String>> = HashMap::new();
    let mut out = Vec::new();
    for (index, placement) in placements.iter().enumerate() {
        if !library_jetway_placement_allowed(placement) {
            continue;
        }
        let name = names.entry(placement.guid).or_insert_with(|| {
            catalog.find(&placement.guid).and_then(|lib| lib.info(&placement.guid).ok().map(|info| info.name))
        });
        let Some(name) = name.as_deref() else { continue };
        // Only `_Static` library objects are promoted from loose scenery.
        // Other library models remain untouched, even if their names happen
        // to contain the word "jetway".
        if !name.to_ascii_lowercase().ends_with("_static") {
            continue;
        }
        let Some(source) = rigged_library_source(name, sources) else { continue };
        let pos = LatLon::new(placement.lat, placement.lon);
        if !pos.is_valid() {
            continue;
        }
        out.push((index, SceneryJetway {
            model: JetwayModel::Library(placement.guid),
            pos,
            heading: placement.heading,
            folder: source.folder.clone(),
            spec: source.spec,
            rotunda: source.rotunda,
        }));
    }
    out
}

/// The package's rigged scenery jetways as jetways of its stands. Existing
/// airport jetway records take a matching loose model on their spot or nearby;
/// every other jetway becomes a jetway of the stand nearest its parked cab.
/// The returned flags identify the scenery jetways represented by a record.
fn attach_scenery(airports: &mut [Airport], jets: &[SceneryJetway], stats: &mut JetwayStats) -> Vec<bool> {
    if jets.is_empty() {
        return Vec::new();
    }
    // Every placed record: (airport, stand, jetway), its base, whether it has
    // art, its source model identity and (when present) the folder providing it.
    let mut records: Vec<((usize, usize, usize), LatLon, bool, JetwayModel, Option<PathBuf>)> = Vec::new();
    for (a, ap) in airports.iter().enumerate() {
        for (p, park) in ap.parkings.iter().enumerate() {
            for (j, jw) in park.jetways.iter().enumerate() {
                if let Some((base, _)) = jw.base {
                    records.push(((a, p, j), base, jw.art.is_some(), jw.model.clone(), jw.art.as_ref().map(|art| art.folder.clone())));
                }
            }
        }
    }
    let nearest_record = |pos: LatLon| {
        records
            .iter()
            .enumerate()
            .map(|(r, rec)| (inverse(rec.1, pos).0, r))
            .min_by(|a, b| a.0.total_cmp(&b.0))
    };
    let mut used = vec![false; jets.len()];
    let mut record_taken = vec![false; records.len()];
    let take = |airports: &mut [Airport], r: usize, k: usize| {
        let (a, p, j) = records[r].0;
        airports[a].parkings[p].jetways[j] = jets[k].jetway();
    };
    let same_model = |r: usize, k: usize| {
        records[r].3 == jets[k].model
            || records[r].4.as_ref().is_some_and(|folder| folder == &jets[k].folder)
    };
    // On a record's spot, then near one; the closest pairs first.
    let near: Vec<Option<(f64, usize)>> = jets.iter().map(|jet| nearest_record(jet.pos)).collect();
    for (limit, count) in [(ON_SPOT_M, &mut stats.on_spot), (NEAR_RECORD_M, &mut stats.near)] {
        let mut pairs: Vec<(f64, usize, usize)> = Vec::new();
        for (k, n) in near.iter().enumerate() {
            let Some((d, r)) = *n else { continue };
            if used[k] || d > limit {
                continue;
            }
            if limit == ON_SPOT_M {
                // On a record's spot it is that record's jetway, whatever
                // that record has.
                used[k] = true;
            }
            if !records[r].2 {
                pairs.push((d, k, r));
            } else if limit != ON_SPOT_M && same_model(r, k) {
                // This is the closest record, and it already has its own
                // custom object. Do not let the loose jetway fall through to
                // a farther record without art. A library `_Static` copy is
                // already drawn by this record, so consume it; a SimObject
                // remains unused here and is emitted as its own jetway below.
                if matches!(&jets[k].model, JetwayModel::Library(_)) {
                    used[k] = true;
                }
            }
        }
        pairs.sort_by(|a, b| a.0.total_cmp(&b.0));
        for (_, k, r) in pairs {
            if record_taken[r] || (limit != ON_SPOT_M && used[k]) {
                continue;
            }
            take(airports, r, k);
            (record_taken[r], used[k]) = (true, true);
            *count += 1;
        }
    }
    // Every other one is a jetway of its own, at the stand nearest its parked
    // cab, when the cab is on that aircraft's left or its centre line (X-Plane
    // boards on the left); one far from every stand or right of the nearest
    // is still drawn, at its own spot.
    let stands: Vec<(usize, usize, LatLon, f32)> = airports
        .iter()
        .enumerate()
        .flat_map(|(a, ap)| ap.parkings.iter().enumerate().map(move |(p, park)| (a, p, park)))
        .filter(|(_, _, park)| park.kind.is_aircraft_stand() && park.pos.is_valid())
        .map(|(a, p, park)| (a, p, park.pos, park.heading))
        .collect();
    // Use an index loop here so the eligibility check does not keep an
    // immutable borrow of `used` alive for the whole loop. We mark each
    // successfully attached scenery jetway as used below.
    for k in 0..jets.len() {
        if used[k] {
            continue;
        }
        let jet = &jets[k];
        let cab = parked_cab(jet.pos, jet.heading, jet.rotunda, &jet.spec);
        let by_distance = |s: &(usize, usize, LatLon, f32)| inverse(cab, s.2).0;
        let on_left = |s: &(usize, usize, LatLon, f32)| {
            let (d, bearing) = inverse(s.2, cab);
            d * (f64::from(s.3) - bearing).to_radians().sin() >= -ON_LINE_M
        };
        let nearest = stands.iter().min_by(|a, b| by_distance(a).total_cmp(&by_distance(b)));
        // The nearest stand, joined when its aircraft has the cab on its left.
        let Some(s @ &(a, p, _, _)) = nearest else { continue };
        let mut jw = jets[k].jetway();
        jw.off_stand = by_distance(s) > STAND_M || !on_left(s);
        match jw.off_stand {
            true => stats.off_stand += 1,
            false => stats.added += 1,
        }
        airports[a].parkings[p].jetways.push(jw);
        used[k] = true;
    }
    used
}

/// Where a jetway placed at `placed`, `heading` parks its cab: its rotunda
/// (`rotunda`, in the model's axes) and the parked tunnel `spec.rest_m`
/// long, `spec.angle_deg` from the model's forward axis towards its left.
fn parked_cab(placed: LatLon, heading: f32, rotunda: [f32; 2], spec: &JetwaySpec) -> LatLon {
    let (sin, cos) = spec.angle_deg.to_radians().sin_cos();
    let at = [rotunda[0] + spec.rest_m * sin, rotunda[1] + spec.rest_m * cos];
    crate::convert::ramps::rotunda_position(placed, heading, at)
}

/// The model libraries of the MSFS 2020 install's official packages.
fn stock_model_libraries() -> Vec<ModelLibrary> {
    let mut out = Vec::new();
    for official in crate::materials::stock_official_dirs() {
        let Ok(entries) = std::fs::read_dir(&official) else { continue };
        for e in entries.filter_map(Result::ok) {
            if !e.file_name().to_string_lossy().to_ascii_lowercase().contains("modellib") {
                continue;
            }
            for f in walkdir::WalkDir::new(e.path()).into_iter().filter_map(Result::ok) {
                if f.path().extension().is_some_and(|x| x.eq_ignore_ascii_case("bgl")) {
                    if let Ok(lib) = ModelLibrary::open(f.path()) {
                        out.push(lib);
                    }
                }
            }
        }
    }
    out
}

/// What a package's sim.cfg says of one SimObject title.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SimTitle {
    /// The model folder it uses.
    pub dir: PathBuf,
    /// Its sim.cfg's category ("StaticObject"); empty when none.
    pub category: String,
    /// Its `texture=`, the skin it picks (`texture.<t>`); empty for the
    /// folder's plain `texture`.
    pub texture: String,
}

/// Every SimObject title in a package (lower case) and what its sim.cfg
/// says of it.
pub(crate) fn simobject_folders(root: &Path) -> HashMap<String, SimTitle> {
    let mut out = HashMap::new();
    let Ok(entries) = std::fs::read_dir(root) else {
        return out;
    };

    // A normal scenery package stores its SimObjects under `SimObjects/`.
    // Some add-on jetway packs instead have `sim.cfg` and their `model.*`
    // folders directly at the pack root. Accept that root layout and a pack
    // unpacked one directory below the scenery package root, too.
    let root_cfg = root.join("sim.cfg");
    let mut configs = Vec::new();
    if root_cfg.is_file() {
        configs.push(root_cfg);
    }
    for entry in entries.filter_map(Result::ok) {
        let path = entry.path();
        if entry.file_name().to_string_lossy().eq_ignore_ascii_case("simobjects") {
            for e in walkdir::WalkDir::new(path).into_iter().filter_map(Result::ok) {
                if e.file_name().to_string_lossy().eq_ignore_ascii_case("sim.cfg") {
                    configs.push(e.path().to_path_buf());
                }
            }
        } else if path.is_dir() && path.join("sim.cfg").is_file() {
            // Standalone jetway pack extracted as e.g.
            // `<airport package>/WF_VHHH_Jetways/sim.cfg`.
            configs.push(path.join("sim.cfg"));
        }
    }
    configs.sort();
    configs.dedup();

    for config in configs {
        let Ok(bytes) = std::fs::read(&config) else { continue };
        let Some(dir) = config.parent() else { continue };
        let text = String::from_utf8_lossy(&bytes);
        let category = sim_cfg_category(&text);
        for (title, model, texture) in sim_cfg_entries(&text) {
            let folder = if model.is_empty() {
                "model".to_string()
            } else {
                format!("model.{model}")
            };
            out.entry(title.to_ascii_lowercase()).or_insert_with(|| SimTitle {
                dir: dir.join(folder),
                category: category.clone(),
                texture,
            });
        }
    }
    out
}

/// Every SimObject title in a package and the model folder it uses.
fn simobject_titles(root: &Path) -> HashMap<String, PathBuf> {
    simobject_folders(root).into_iter().map(|(t, s)| (t, s.dir)).collect()
}

/// The `category` of a sim.cfg's `[General]` section ("StaticObject",
/// "GroundVehicle"); empty when it gives none.
fn sim_cfg_category(text: &str) -> String {
    let mut general = false;
    for line in text.lines() {
        let line = line.split("//").next().unwrap_or("").trim();
        if let Some(section) = line.strip_prefix('[') {
            general = section.trim_end_matches(']').trim().eq_ignore_ascii_case("general");
            continue;
        }
        let Some((key, value)) = line.split_once('=') else { continue };
        if general && key.trim().eq_ignore_ascii_case("category") {
            return value.trim().trim_matches('"').to_string();
        }
    }
    String::new()
}

/// `(title, model, texture)` of every `[fltsim.N]` section in a sim.cfg.
fn sim_cfg_entries(text: &str) -> Vec<(String, String, String)> {
    let mut sections: Vec<(Option<String>, String, String)> = vec![(None, String::new(), String::new())];
    for line in text.lines() {
        let line = line.split("//").next().unwrap_or("").trim();
        if line.starts_with('[') {
            sections.push((None, String::new(), String::new()));
            continue;
        }
        let Some((key, value)) = line.split_once('=') else { continue };
        let value = value.trim().trim_matches('"').to_string();
        let last = sections.last_mut().expect("starts with one section");
        match key.trim().to_ascii_lowercase().as_str() {
            "title" => last.0 = Some(value),
            "model" => last.1 = value,
            "texture" => last.2 = value,
            _ => {}
        }
    }
    sections
        .into_iter()
        .filter_map(|(title, model, texture)| Some((title?, model, texture)))
        .collect()
}

/// The ModelInfo XML a SimObject model folder's model.cfg names (`normal=`),
/// with the files it includes for its rig spliced in (see
/// [`splice_includes`]).
pub(crate) fn model_xml(dir: &Path) -> Option<String> {
    let path = model_xml_path(dir)?;
    let xml = std::fs::read_to_string(&path).ok()?;
    Some(splice_includes(&xml, path.parent().unwrap_or(dir)))
}

/// `text` as one XML document, read as MSFS reads a model XML. Two faults
/// MSFS passes over and roxmltree refuses are repaired, in any order and
/// together:
/// - what follows the root element: the text is wrapped in one root
///   `<msfs2xp>`, any `<?xml ?>` declaration kept in front, so
///   `descendants()` finds every element. Mombasa's, Sharjah's and
///   Islamabad's jetway XMLs follow `</ModelInfo>` with a
///   `<ModelBehaviors>` element ("unknown token"), so their rigs were never
///   read;
/// - an element whose start tag has a nameless attribute (`<Z="90.0"/>`,
///   Bahrain's and Madinah's `<IKConstraint>` lists): that one element is
///   cut out, up to eight times, and the rest is read.
///
/// The text itself when it parses (`Cow::Borrowed`); the repaired text
/// when any repair was needed; the text itself again when a repair does not
/// make it parse, for the parse to report.
pub(crate) fn lenient_xml(text: &str) -> Cow<'_, str> {
    const MAX_CUTS: usize = 8;
    let mut current = text.to_string();
    let (mut cuts, mut wrapped) = (0, false);
    loop {
        let error = match roxmltree::Document::parse(&current) {
            Ok(_) => return if cuts == 0 && !wrapped { Cow::Borrowed(text) } else { Cow::Owned(current) },
            Err(e) => e,
        };
        let at = byte_at(&current, error.pos());
        if cuts < MAX_CUTS {
            if let Some(range) = nameless_attribute_element(&current, at) {
                current.replace_range(range, "");
                cuts += 1;
                continue;
            }
        }
        // The root closed before the token: what comes before it parses alone.
        let after_root = matches!(error, roxmltree::Error::UnknownToken(_)) && !wrapped;
        if !after_root || roxmltree::Document::parse(&current[..at]).is_err() {
            return Cow::Borrowed(text);
        }
        let body = current.trim_start_matches('\u{feff}');
        let (declaration, rest) = match body.strip_prefix("<?xml").and_then(|r| r.find("?>")) {
            Some(end) => body.split_at("<?xml".len() + end + 2),
            None => ("", body),
        };
        current = format!("{declaration}<msfs2xp>{rest}</msfs2xp>");
        wrapped = true;
    }
}

/// The byte range of the element whose start tag has a nameless attribute
/// (`<Name="v"/>`, a `=` straight after the tag's name) when the parse
/// stopped at `at`, the `=`: from its `<` to the end of its `/>`, or of its
/// `</Name>` when the tag is not self-closing (only the start tag when that
/// is missing). None when the text at `at` is not that.
fn nameless_attribute_element(text: &str, at: usize) -> Option<std::ops::Range<usize>> {
    let (before, after) = (text.get(..at)?, text.get(at..)?);
    let start = before.rfind('<')?;
    let name = &before[start + 1..];
    if name.is_empty() || name.starts_with(['/', '!', '?']) || name.contains(|c: char| c.is_whitespace() || matches!(c, '>' | '"' | '\'' | '=')) {
        return None;
    }
    let value = after.strip_prefix('=')?.trim_start();
    let quote = value.chars().next().filter(|c| matches!(c, '"' | '\''))?;
    let closing = value[1..].find(quote)? + 2;
    let tail = &value[closing..];
    let tag_end = at + (after.len() - value.len()) + closing;
    let tail_trimmed = tail.trim_start();
    let tag_end = tag_end + (tail.len() - tail_trimmed.len());
    if tail_trimmed.starts_with("/>") {
        return Some(start..tag_end + 2);
    }
    // Another attribute may follow; find the tag's `>` outside quotes.
    let (mut quoted, mut end) = (None, None);
    for (i, c) in tail_trimmed.char_indices() {
        match (quoted, c) {
            (Some(q), c) if c == q => quoted = None,
            (Some(_), _) => {}
            (None, '"' | '\'') => quoted = Some(c),
            (None, '>') => {
                end = Some(i);
                break;
            }
            (None, '<') => return None,
            _ => {}
        }
    }
    let end = tag_end + end?;
    if text[..end].ends_with('/') {
        return Some(start..end + 1);
    }
    let close = format!("</{name}>");
    Some(start..text[end + 1..].find(&close).map_or(end + 1, |i| end + 1 + i + close.len()))
}

/// The byte offset in `text` of roxmltree's position `pos` (a row from 1,
/// and a column from 1 in characters, as roxmltree counts them).
fn byte_at(text: &str, pos: roxmltree::TextPos) -> usize {
    let mut at = 0;
    for (row, line) in text.split_inclusive('\n').enumerate() {
        if row + 1 == pos.row as usize {
            return at + line.char_indices().nth((pos.col as usize).saturating_sub(1)).map_or(line.len(), |(i, _)| i);
        }
        at += line.len();
    }
    text.len()
}

/// Whether the model XML of the SimObject model folder `dir` reads only
/// leniently (see [`lenient_xml`]), for the conversion log.
fn read_leniently(dir: &Path) -> bool {
    model_xml_path(dir)
        .and_then(|p| std::fs::read_to_string(p).ok())
        .is_some_and(|x| matches!(lenient_xml(&x), Cow::Owned(_)))
}

/// `xml` with the body of the root of each file it includes for its rig
/// spliced in before its own root's end tag, one level deep: the files of
/// `<AnimationInclude><Include File>` (IK chains, constraints, animation
/// declarations) and of `<IncludeBase File>` (behaviours, Asobo's wheel
/// templates among them). Aerosoft's Frankfurt keeps every jetway's rig
/// there: its model XMLs hold only their levels and the two includes, the
/// IK chain in `..\animations_00N.xml` and the wheel templates in
/// `..\behaviors_00N.xml`, so none of its 97 jetways read without them. A
/// path is read from `xml_dir`, the XML's own folder, `\` as `/`; a file
/// missing, unreadable or not XML is skipped, and a file named twice is
/// spliced once (`measure` adds up every X limit it reads).
/// `<Include ModelBehaviorFile>` (Asobo's library inside the simulator) and
/// `<Include RelativeFile>` (behaviour template libraries, ESSA's
/// JetwaysV210.xml) are left alone.
fn splice_includes(xml: &str, xml_dir: &Path) -> String {
    // Read leniently (see [`lenient_xml`]): an include in the element
    // after the root is followed, and the bodies go in before the end of
    // the wrapper, where `descendants()` finds them as well.
    let text = lenient_xml(xml.trim_start_matches('\u{feff}'));
    let Ok(doc) = roxmltree::Document::parse(&text) else { return xml.to_string() };
    let followed = |n: &roxmltree::Node| {
        n.has_tag_name("IncludeBase")
            || (n.has_tag_name("Include") && n.parent().is_some_and(|p| p.has_tag_name("AnimationInclude")))
    };
    let mut bodies = String::new();
    let mut spliced_files: HashSet<PathBuf> = HashSet::new();
    for file in doc.descendants().filter(followed).filter_map(|n| n.attribute("File")) {
        let file = file.replace('\\', "/");
        let mut rel = file.as_str();
        while let Some(rest) = rel.strip_prefix("./") {
            rel = rest;
        }
        // The canonical path only names the file once; it is read by the
        // joined path, as some volumes (RAM disks, some network drives)
        // give no canonical path.
        let path = xml_dir.join(rel);
        let key = std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
        if !spliced_files.insert(key) {
            continue;
        }
        if let Ok(included) = std::fs::read_to_string(&path) {
            bodies.push_str(&root_body(included.trim_start_matches('\u{feff}')).unwrap_or_default());
        }
    }
    if bodies.is_empty() {
        return xml.to_string();
    }
    let root = doc.root_element().range();
    let Some(end_tag) = text[root.clone()].rfind("</").map(|at| root.start + at) else { return xml.to_string() };
    let spliced = format!("{}{bodies}{}", &text[..end_tag], &text[end_tag..]);
    // A body that reads only inside its own file (a namespace prefix its
    // root declares) leaves the XML as it was. Built on the lenient text,
    // the spliced one needs no leniency of its own.
    match roxmltree::Document::parse(&spliced) {
        Ok(_) => spliced,
        Err(_) => xml.to_string(),
    }
}

/// The text between an XML document's root start and end tags, without the
/// root's `<LODS>`: levels belong to the file that names them, their paths
/// relative to its own folder (ESSA's still_service.xml includes
/// `..\model\still.xml`, which lists five). A file with a second element
/// after its root (read leniently, see [`lenient_xml`]) gives the bodies
/// of both, in order. `None` when it does not parse or its root is empty.
fn root_body(text: &str) -> Option<String> {
    let text = lenient_xml(text);
    let doc = roxmltree::Document::parse(&text).ok()?;
    let roots: Vec<roxmltree::Node> = match matches!(text, Cow::Owned(_)) {
        true => doc.root_element().children().filter(|c| c.is_element()).collect(),
        false => vec![doc.root_element()],
    };
    let mut body = String::new();
    for root in roots {
        let Some(first) = root.first_child() else { continue };
        let range = root.range();
        let Some(end) = text[range.clone()].rfind("</").map(|at| range.start + at) else { continue };
        let mut at = first.range().start;
        for lods in root.children().filter(|c| c.has_tag_name("LODS")) {
            body.push_str(&text[at..lods.range().start]);
            at = lods.range().end;
        }
        body.push_str(&text[at..end]);
    }
    (!body.is_empty()).then_some(body)
}

/// The file of the ModelInfo XML a SimObject model folder's model.cfg
/// names (`normal=`), which may lie in another folder
/// (`normal=..\model.3\x.xml`).
pub(crate) fn model_xml_path(dir: &Path) -> Option<PathBuf> {
    let cfg = std::fs::read_to_string(dir.join("model.cfg"))
        .or_else(|_| std::fs::read_to_string(dir.join("model.CFG")))
        .ok()?;
    let xml_name = cfg.lines().find_map(|l| {
        let (k, v) = l.split_once('=')?;
        k.trim().eq_ignore_ascii_case("normal").then(|| v.trim().to_string())
    })?;
    let portable = xml_name.replace('\\', "/");
    Some(dir.join(portable))
}

/// The JSON of a `.gltf` file or of a GLB.
fn gltf_json(bytes: &[u8]) -> Option<Value> {
    if bytes.starts_with(b"glTF") {
        glb_json(bytes)
    } else {
        serde_json::from_slice(bytes).ok()
    }
}

/// The stem a model's most detailed glTF file gives its objects
/// ("INI_OMDB_JETWAY_01_LOD0.gltf" is "ini_omdb_jetway_01").
pub(crate) fn lod_stem(file: &str) -> Option<String> {
    let stem = Path::new(file).file_stem()?.to_string_lossy().to_ascii_lowercase();
    Some(stem.strip_suffix("_lod0").unwrap_or(&stem).to_string())
}

/// The parked shape of the jetway in a SimObject model folder, the stem of
/// its most detailed glTF file ("ini_omdb_jetway_01"), and where its rotunda
/// stands when the model can be written as its own docking jetway (see
/// [`read_rig`]). Why its rig cannot be read, when it says, is logged as a
/// warning naming the folder; it is measured once per conversion. A jetway
/// whose model XML reads only leniently (see [`lenient_xml`]) is named at
/// info level.
fn measure_folder(dir: &Path) -> Option<FolderShape> {
    measure_folder_told(dir).0
}

/// [`measure_folder`], and whether it logged why the folder gives no
/// jetway (a model XML that is not well-formed even leniently), so that no
/// record of the folder logs another reason after it: the record's warning
/// that the XML names no jetway chain followed Bahrain's note and
/// contradicted it.
fn measure_folder_told(dir: &Path) -> (Option<FolderShape>, bool) {
    let mut notes = Vec::new();
    let measured = measure_folder_noting(dir, &mut notes);
    let told = measured.is_none() && !notes.is_empty();
    for note in notes {
        tracing::warn!("jetway model {}: {note}", dir.display());
    }
    if measured.is_some() && read_leniently(dir) {
        tracing::info!("jetway model {}: model XML read leniently: content after its root element", dir.display());
    }
    (measured, told)
}

/// [`measure_folder`], adding to `notes` why the rig cannot be read (see
/// [`read_rig_noting`]), and that the model XML is not well-formed when it
/// names a jetway chain (`IK_MainHandle`) but does not parse, even
/// leniently. A rig that reads leaves its notes to [`jetway_files`], which
/// the object pass calls to write it.
fn measure_folder_noting(dir: &Path, notes: &mut Vec<String>) -> Option<FolderShape> {
    let xml = model_xml(dir)?;
    let xml = xml.trim_start_matches('\u{feff}');
    let text = lenient_xml(xml);
    let doc = match roxmltree::Document::parse(&text) {
        Ok(doc) => doc,
        Err(e) => {
            if xml.contains("IK_MainHandle") {
                let file = model_xml_path(dir).and_then(|p| p.file_name().map(|f| f.to_string_lossy().to_string())).unwrap_or_default();
                notes.push(format!(
                    "its model XML {file} is not well-formed ({e}), so its rig is not read and X-Plane's default jetway stands at its gates"
                ));
            }
            return None;
        }
    };
    let lod0 = doc
        .descendants()
        .find(|n| n.has_tag_name("LOD"))?
        .attribute("ModelFile")?
        .to_string();
    let gltf = gltf_json(&std::fs::read(dir.join(&lod0)).ok()?)?;
    let (rest_m, reach_m, angle_deg) = measure(xml, &gltf)?;
    let mut rig_notes = Vec::new();
    // The parked length (`fixed_bridge`, which makes the row park a fixed
    // bridge at its size code's shortest length) comes from this read, with
    // no binary buffer; the object's bend keys from the object pass's own
    // read, with it (`jetway_files_noting`). The two agree only while the
    // bend does not depend on the buffer: for a fixed bridge it only
    // yields a note, so it does not.
    let read = read_rig_noting(xml, &gltf, None, &mut rig_notes);
    if read.is_none() {
        notes.append(&mut rig_notes);
    }
    let fixed_bridge = read.as_ref().is_some_and(|(rig, _)| rig.fixed_bridge);
    let rotunda = read.map(|(_, r)| r);
    let folder = dir.file_name()?.to_string_lossy().to_string();
    let (glass, second_design) = looks(folder.trim_start_matches("model."));
    Some((
        JetwaySpec {
            rest_m,
            reach_m,
            angle_deg,
            glass,
            second_design,
            fixed_bridge,
        },
        lod_stem(&lod0)?,
        rotunda,
    ))
}

/// The shape of a jetway placed as a library model: measured from its own
/// XML and glTF when it is animated, or borrowed from the animated SimObject
/// it is a static copy of ("INI_OMDB_JETWAY_01_static").
fn library_spec(catalog: &ModelCatalog, guid: &Guid, by_stem: &HashMap<String, JetwaySpec>) -> Option<JetwaySpec> {
    let lib = catalog.find(guid)?;
    let name = lib.info(guid).ok()?.name;
    let (glass, second_design) = looks(&name);
    let xml = lib.xml(guid).ok().flatten();
    let gltf = lib.load_lod(guid, 0).ok().and_then(|b| glb_json(&b));
    if let (Some(xml), Some(gltf)) = (xml, gltf) {
        if let Some((rest_m, reach_m, angle_deg)) = measure(&xml, &gltf) {
            return Some(JetwaySpec {
                rest_m,
                reach_m,
                angle_deg,
                glass,
                second_design,
                fixed_bridge: false,
            });
        }
    }
    let lower = name.to_ascii_lowercase();
    let stem = lower.strip_suffix("_static").unwrap_or(&lower);
    by_stem.get(stem).map(|s| JetwaySpec {
        glass,
        second_design,
        ..*s
    })
}

/// The JSON chunk of a GLB file.
pub(crate) fn glb_json(glb: &[u8]) -> Option<Value> {
    if glb.len() < 20 || !glb.starts_with(b"glTF") {
        return None;
    }
    let len = u32::from_le_bytes([glb[12], glb[13], glb[14], glb[15]]) as usize;
    let json = glb.get(20..20 + len)?;
    let end = json.iter().rposition(|&c| c != 0 && c != b' ').map_or(0, |p| p + 1);
    serde_json::from_slice(&json[..end]).ok()
}

/// Laminar's jetway datarefs, as its own jetways name them
/// (`jetway_1g_3t_11-23.obj:9413-9517`).
const JW_BASE: &str = "sim/graphics/animation/jetways/jw_base_rotation";
const JW_PITCH: &str = "sim/graphics/animation/jetways/jw_tunnel_pitch";
const JW_EXTENSION: &str = "sim/graphics/animation/jetways/jw_tunnel_extension";
const JW_CABIN: &str = "sim/graphics/animation/jetways/jw_cabin_rotation";
const JW_BOGIE_ELEVATION: &str = "sim/graphics/animation/jetways/jw_bogie_elevation";
const JW_BOGIE_ROTATION: &str = "sim/graphics/animation/jetways/jw_bogie_rotation";
const JW_WHEEL: &str = "sim/graphics/animation/jetways/jw_wheel_left";

/// The height of Laminar's cab floor at rest, in metres: its cab pivot, the
/// inner section's floor and the pitch pivot (`ANIM_trans 0 4 -1.3`) in all
/// of `jetway_{1,2}{g,s}_3t_*.obj` (measured 2026-10-03, `examples/jetwayfit.rs`).
const LAMINAR_CAB_FLOOR_M: f64 = 4.0;

/// How far ahead of its cab pivot the sim's docking point stands, in
/// metres, in a cab that pitches with the tunnel and turns by
/// `jw_cabin_rotation` from it. X-Plane 12 steers the pitch p until
/// Laminar's floor, 4 m - (ext - 1.27 + 2.8 cos r) sin p, meets the door:
/// this docking point ahead of a cab pivot ext - [`SIM_PIVOT_BACK_M`] out
/// from its pitch pivot, which stands 1.3 m out from the rotunda axis (its
/// solver, read from X-Plane.exe on 2026-10-12,
/// as measured). The
/// cab's turn, cos r, is taken by the sim's-point chain on every cab but a
/// fixed bridge's (see [`add_sims_point_chain`]).
///
/// X-Plane docks a jetway with its cab pivot this far short of the door,
/// along the cab's heading: it drives the cab pivot's horizontal distance
/// (ext + 0.03) cos p to D_T, the distance from the rotunda to a point T
/// this far outside the door, D_T = D - 2.8 cos r for a door D out and a
/// cab turned r from the tunnel's line, between D - 2.8 and D (the same
/// report, "The length in the trigonometry"). A fixed bridge's bends are
/// keyed by it.
const SIM_DOCK_AHEAD_M: f64 = 2.8;

/// How far short of `jw_tunnel_extension` out from its pitch pivot the
/// sim's cab pivot stands, in metres (see [`SIM_DOCK_AHEAD_M`]); docked, the
/// sim's floor at a door D out is 4 m - (D - 1.27) sin p, with no r in it to
/// first order (the sim docks at D_T / cos p - 0.03, so D_T (1/cos p - 1)
/// sin p is left: 0.6 cm at 5 degrees, 4.6 cm at 10, and up to 2 cm at 5
/// degrees with the cab turned near 90).
const SIM_PIVOT_BACK_M: f64 = 1.27;

/// The cab part's keys: `jw_cabin_rotation` r turns the cab by -r about the
/// model's +Y over the sim's whole range, [-90, 30] (its solver, read
/// 2026-10-12). Laminar's own table stops at 0
/// (`jetway_1g_3t_11-23.obj:9449-9452`), and the writer emits every table as
/// a keyframe table (`src/model3d/obj8.rs:883-906`). Whether X-Plane holds a
/// keyframe table at its last key or carries on along its last slope is not
/// settled (the project's own texts disagree; the research report lists it
/// as unknown): keys over the sim's whole range give the same turn under
/// either reading, which is why there are three. The same keys turn the
/// sim's-point chain by the sim's own r (see [`sims_point_chain`]), so the
/// cab's turn and the chain's are one turn and the chain's nests merge with
/// the cab part (see [`add_sims_point_chain`]).
const CAB_TURN_KEYS: [(f32, f32); 3] = [(-90.0, 90.0), (0.0, 0.0), (30.0, -30.0)];

/// A joint whose Heading limit spans less than this, in degrees, is locked:
/// a cab joint so locked gets no cab turn, a chain start so locked makes a
/// fixed bridge (see [`read_rig_noting`]). ESSA's T5AB locks both its cab
/// joint and its bridge to -0.01..0.01; of the 78 jetway XMLs installed on
/// 2026-10-11 no other limits a heading to under a degree.
const JOINT_LOCK_DEG: f64 = 1.0;

/// How far, in metres, short of the shortest length the sim docks a fixed
/// bridge at, a fixed bridge's bend by the length (see [`read_rig_noting`])
/// is whole. Its `1500` row parks it at its size code's shortest length,
/// where the sim holds it from the airport's load until it first docks,
/// unbent. The sim then drives its length to D_T / cos p - 0.03 at 1 m/s,
/// D_T the distance from the rotunda to a point 2.8 m outside the door
/// ([`SIM_DOCK_AHEAD_M`]): D - 2.8 cos r for a door D out, at least D - 2.8.
/// Our box docks at the door where its docking point stands, at the box's
/// reach from the rotunda, so the sim's length is at least that reach less
/// 2.8 m; the bend comes in over the metres between and is whole by this
/// much short of it. Brought back after docking, the sim stops within about
/// 0.1 m of the parked length (its drive's speed falls to nothing 0.1 m
/// out, on a one-second lag; the sim's solver, read 2026-10-12): a few per
/// cent of the bend.
const FIXED_WHOLE_SHORT_OF_REACH_M: f64 = 0.1;

/// The least room, in metres, from the size code's shortest length to where
/// a fixed bridge's bend is whole for its row to park it at that length. A
/// bridge parked so near the size code's end (or whose box reaches so far
/// below its parked length) that the bend would come in over less keeps the
/// bend round the parked length that the next two give, and its row keeps
/// the parked length.
const FIXED_PARK_ROOM_M: f64 = 0.5;

/// With no room (see [`FIXED_PARK_ROOM_M`]): how near the parked length, in
/// metres, a fixed bridge's bend by the length is nothing, and from how far
/// it is whole. The sim holds a jetway at its `1500` row's length, which
/// the row rounds to 5 mm, from the airport's load until it first docks,
/// and docks a fixed bridge about 2.8 cos r short of its docking point's
/// distance (the parked length only by a coincidence within a centimetre);
/// the bend is nothing within a centimetre of the parked length and whole
/// from 3 cm off, eased in over 2 cm. A bridge brought back stops about 0.1
/// m from its parked point, so it mostly parks with its whole bend, at the
/// last door's height, where the sim keeps its own jetway's floor.
const FIXED_PARK_HOLD_M: f64 = 0.01;
const FIXED_PARK_WHOLE_M: f64 = 0.03;

/// The pitch part's keys: `jw_tunnel_pitch` p turns the tunnel by -p about
/// the model's -X (the object's +X), far end down for p > 0. Over the
/// sim's whole range: X-Plane 12 clamps the pitch it steers to +-10 degrees
/// (its jetway solver, read from X-Plane.exe on 2026-10-12,
/// as measured), while
/// Laminar's own objects stop their keys at +-8, so OBJ8 held the tunnel
/// at 8 degrees for a sill the sim reaches between 8 and 10.
const TUNNEL_PITCH_KEYS: [(f32, f32); 3] = [(-10.0, 10.0), (0.0, 0.0), (10.0, -10.0)];

/// Each node's parent.
fn parent_map(nodes: &[Value]) -> HashMap<usize, usize> {
    let mut parent = HashMap::new();
    for (i, n) in nodes.iter().enumerate() {
        for c in n["children"].as_array().into_iter().flatten().filter_map(Value::as_u64) {
            parent.insert(c as usize, i);
        }
    }
    parent
}

/// A node's children, in the file's order; an index past the node list is
/// skipped.
fn children(nodes: &[Value], i: usize) -> Vec<usize> {
    nodes
        .get(i)
        .and_then(|n| n["children"].as_array())
        .into_iter()
        .flatten()
        .filter_map(Value::as_u64)
        .map(|c| c as usize)
        .filter(|&c| c < nodes.len())
        .collect()
}

/// Every node below `i`, depth first in the file's order.
fn descendants(nodes: &[Value], i: usize) -> Vec<usize> {
    let mut out = Vec::new();
    let mut stack: Vec<usize> = children(nodes, i).into_iter().rev().collect();
    while let Some(n) = stack.pop() {
        // A tree has no more nodes than the file: anything longer is a cycle.
        if out.len() >= nodes.len() {
            break;
        }
        out.push(n);
        stack.extend(children(nodes, n).into_iter().rev());
    }
    out
}

/// The ANIM_NAME a ModelInfo XML gives Asobo's behaviour template
/// `template`, read as text, as the self-playing names are
/// (`bgl::modellib::autoplay_names`).
fn template_anim(xml: &str, template: &str) -> Option<String> {
    let at = xml.find(&format!("\"{template}\"")).or_else(|| xml.find(&format!("'{template}'")))?;
    let rest = &xml[at..];
    let body = &rest[..rest.find("</UseTemplate>").unwrap_or(rest.len())];
    let start = body.find("<ANIM_NAME>")? + "<ANIM_NAME>".len();
    let len = body[start..].find("</ANIM_NAME>")?;
    Some(body[start..start + len].trim().to_string())
}

/// The node the first channel of the glTF animation `name` (any letter
/// case) moves.
fn animated_node(gltf: &Value, name: &str) -> Option<usize> {
    let clip = gltf["animations"]
        .as_array()?
        .iter()
        .find(|a| a["name"].as_str().is_some_and(|n| n.eq_ignore_ascii_case(name)))?;
    clip["channels"][0]["target"]["node"].as_u64().map(|n| n as usize)
}

/// A jetway model's rig in Laminar's layout (see [`Rig`]): the parts
/// X-Plane's jetway datarefs drive, by node name, with Laminar's key values;
/// the turn about +Y that lays the parked tunnel along +Z and the shift that
/// puts the rotunda on the origin; and the rotunda's place (x, z) in the
/// model's own axes. The chain, pitch bone, sliding bones, cab turning joint
/// and wheel leg are read as the spec's "Reading a jetway into Laminar's
/// parts" says. `None` when the rotunda, the cab pivot or a sliding bone
/// cannot be named; a missing wheel-leg node only leaves that part out.
pub fn read_rig(xml: &str, gltf: &Value) -> Option<(Rig, [f32; 2])> {
    read_rig_noting(xml, gltf, None, &mut Vec::new())
}

/// A chain bone limited along its parent's Y or Z (see
/// [`read_rig_noting`]): the bone, the unit direction it slides along in
/// model space, its travel either side of rest, and the axis its limit
/// names.
type CrossSlide = (usize, [f64; 3], (f64, f64), String);

/// [`read_rig`], adding to `notes` what it had to leave out: the turn by
/// the tunnel's length when no turn holds the docking point at Laminar's
/// floor over the size code's range (see [`tilt_table`]); and, when it
/// returns `None`, a chain bone whose only limit lifts it. A chain bone
/// limited along Y or Z slides in its parent's frame, as an X one does;
/// with no X slide and a direction across the tunnel it is a cross slide,
/// keyed by the tunnel's length together with a turn about the rotunda
/// that keeps the docking point on the sim's line and the same turn the
/// other way on the cab. A cab joint whose heading limit spans under
/// [`JOINT_LOCK_DEG`] gets no cab turn: MSFS never turns it (ESSA's T5AB,
/// whose whole end box hangs under that joint). A cross slide whose chain
/// start's heading is so locked is a fixed bridge (T5AB again, a
/// nose-loader bridge fixed along the lead-in line): it never swings, its
/// slide is keyed by the bearing to T, 2.8 m outside the door (`jw_base_rotation`), its bend to
/// Laminar's floor by the length, from the size code's shortest length,
/// where its row parks it ([`Rig::fixed_bridge`]), so it bends only docked,
/// over the travel to the door, and what the sim's pitch changes about that
/// bend on the sim's lever by the pitch; a free cab on it turns by the sim's
/// swing as well as by its own turn.
/// A cab joint MSFS leaves free about the tunnel's pitch axis stays
/// level on the tunnel's end: turns on its pivot undo the sim's pitch and
/// the bends, the bends solved for the joint (ESSA's T5AB end box, whose
/// joint is free in Pitch; Istanbul's, Wellington's and Dusseldorf's cabs).
/// Every cab but a fixed bridge's, level or pitching with the tunnel, then
/// gets the sim's-point chain ([`add_sims_point_chain`]), which carries its
/// docking point to where X-Plane brings its own jetway's floor for the
/// sim's length, pitch and cab rotation together; a cab that pitches with
/// the tunnel turns about the tunnel's tilted vertical, as in MSFS, and the
/// chain takes back what its turn does to its point's height. A fixed
/// bridge's bends take the sim's lever themselves. The ground
/// lock's start joint, hanging below the pitch node off the tunnel's
/// chain, stays upright the same way when MSFS leaves it so free, and the
/// wheel leg below it, plumb, is lifted by the length by the joint's own
/// drop (ESSA's T5AB lift carriage, the T2 and T4 wheel legs: free in
/// Bank). A levelling joint's limits are read from its rest twist.
fn read_rig_noting(xml: &str, gltf: &Value, bin: Option<&[u8]>, notes: &mut Vec<String>) -> Option<(Rig, [f32; 2])> {
    let (rest, (_, hi), angle) = measure(xml, gltf)?;
    let text = lenient_xml(xml);
    let doc = roxmltree::Document::parse(&text).ok()?;
    let child_text = |node: roxmltree::Node, tag: &str| {
        node.children()
            .find(|c| c.has_tag_name(tag))
            .and_then(|c| c.text())
            .map(|t| t.trim().to_string())
    };
    let ends = |name: &str| {
        doc.descendants()
            .find(|n| n.has_tag_name("IKChain") && n.attribute("Name") == Some(name))
            .and_then(|c| Some((child_text(c, "Start")?, child_text(c, "End")?)))
    };
    let mut constraints: Vec<Constraint> = Vec::new();
    for c in doc.descendants().filter(|n| n.has_tag_name("IKConstraint")) {
        let Some(node) = child_text(c, "Node") else { continue };
        for axis in c.children().filter(|n| n.is_element() && !n.has_tag_name("Node")) {
            let num = |a: &str| axis.attribute(a).and_then(|v| v.parse::<f64>().ok());
            constraints.push((node.clone(), axis.tag_name().name().to_string(), num("min").zip(num("max"))));
        }
    }
    let nodes = gltf["nodes"].as_array()?;
    let find = |name: &str| nodes.iter().position(|n| n["name"].as_str() == Some(name));
    let name_of = |i: usize| nodes.get(i).and_then(|n| n["name"].as_str()).unwrap_or_default().to_string();
    let (start, end) = ends("IK_MainHandle").unwrap_or_default();
    let (s, e) = match (find(&start), find(&end)) {
        (Some(s), Some(e)) => (s, e),
        _ => (find("SKEL_ROTUNDA")?, find("SKEL_CABIN")?),
    };
    let parent = parent_map(nodes);
    // The chain from the rotunda down to the cab pivot, as `measure` walks it.
    let mut chain = vec![e];
    while chain[chain.len() - 1] != s {
        chain.push(*parent.get(&chain[chain.len() - 1])?);
        if chain.len() > 64 {
            return None;
        }
    }
    chain.reverse();
    // A constraint names a chain node by name, or a template bone `BoneNN`
    // by its place below the rotunda (see `measure`).
    let on_chain = |name: &str| {
        find(name).filter(|i| chain.contains(i)).or_else(|| {
            let n: usize = name.strip_prefix("Bone")?.parse().ok()?;
            chain.get(n).copied().filter(|&i| i != e)
        })
    };
    let has = |i: usize, axis: &str| constraints.iter().any(|c| c.1 == axis && c.0 == name_of(i));
    // The pitch bone: the chain node with a Bank limit, else the first below
    // the rotunda.
    let pitch = constraints
        .iter()
        .filter(|c| c.1 == "Bank" && c.2.is_some())
        .find_map(|c| on_chain(&c.0))
        .or_else(|| chain.get(1).copied())?;
    // The sliding bones in chain order, each with the length it slides.
    let mut slides: Vec<(usize, f64)> = Vec::new();
    for (node, axis, limit) in &constraints {
        let (Some((min, max)), "X") = (limit, axis.as_str()) else { continue };
        if let Some(i) = on_chain(node).filter(|i| !slides.iter().any(|s| s.0 == *i)) {
            slides.push((i, max - min));
        }
    }
    // A chain bone limited along Y or Z slides in its parent's frame, as an
    // X one does (T5F's wheel leg: its X limit lengthens the leg downwards).
    // Read only when no X slide exists (every model read before this rule
    // stays as it is): the first such bone in chain order, with the
    // direction it slides along and its travel either side of rest. ESSA's
    // T5AB: a 15.8 m bridge whose heading is locked, carrying a 10.3 m end
    // box that slides 2.7 m along its own length, 77 degrees off the tunnel
    // line.
    let cross = slides
        .is_empty()
        .then(|| {
            let mut found: Vec<CrossSlide> = constraints
                .iter()
                .filter_map(|(node, axis, limit)| {
                    let k = ["X", "Y", "Z"].iter().position(|a| a == axis).filter(|&k| k > 0)?;
                    // A min above its max, or not a number, names no travel.
                    let (min, max) = (*limit).filter(|&(a, b)| a <= b)?;
                    let i = on_chain(node)?;
                    let r = nodes[i]["translation"][k].as_f64().unwrap_or(0.0);
                    Some((i, slide_direction(nodes, &parent, i, k), (min - r, max - r), axis.clone()))
                })
                .collect();
            found.sort_by_key(|c| chain.iter().position(|&n| n == c.0));
            found.into_iter().next()
        })
        .flatten();
    // The docking point (the chain end) from the rotunda, horizontally.
    let (ps, pe) = (world_position(nodes, &parent, s), world_position(nodes, &parent, e));
    let p = [pe[0] - ps[0], pe[2] - ps[2]];
    let cross = match cross {
        // A limit that only lifts is no slide (see `cross_reach`).
        Some((i, u, travel, axis)) if cross_reach(p, u, travel).is_none() => {
            notes.push(format!(
                "its only sliding section {} lifts along {axis} with no horizontal travel, so its rig is not read and X-Plane's default jetway stands at its gates",
                name_of(i)
            ));
            return None;
        }
        c => c,
    };
    slides.sort_by_key(|s| chain.iter().position(|&c| c == s.0));
    let total: f64 = slides.iter().map(|s| s.1).sum();
    if cross.is_none() && (slides.is_empty() || total <= 0.0 || !total.is_finite()) {
        return None;
    }
    // The cab turns on the end node's first child with a Heading constraint,
    // else on the end node.
    let cab = children(nodes, e).into_iter().find(|&c| has(c, "Heading")).unwrap_or(e);
    // A cab joint whose heading MSFS locks does not turn: it gets no
    // `jw_cabin_rotation` part, and what hangs under it stays rigid on its
    // section. ESSA's T5AB: its whole 10 m end box, the gate signs and the
    // hood hang under the cab joint, whose heading MSFS locks to a hundredth
    // of a degree; the sim's cab rotation turned the box about its door end
    // when docking. A Heading constraint with no limits stays free.
    let locked = |i: usize| {
        constraints
            .iter()
            .any(|(node, axis, limit)| *node == name_of(i) && axis == "Heading" && limit.is_some_and(|(lo, hi)| (hi - lo).abs() < JOINT_LOCK_DEG))
    };
    let cab_locked = locked(cab);
    // Whether MSFS leaves joint `i` free about the tunnel's pitch axis (the
    // horizontal across the chain), so that it keeps what hangs from it
    // level or upright while the tunnel pitches. MSFS names a joint's local
    // X Pitch and its Z Bank; the one of them lying within 26 degrees of the
    // pitch axis is free when its entry has no limits, or limits spanning
    // [`JOINT_LOCK_DEG`] or more. A joint with no entry for that axis is
    // locked on it: Laminar-style cabs (Heading only) and most ground locks
    // (no axes at all) turn with the tunnel in MSFS, and so here. `None`
    // when locked; else its limits, if it has any, as its turn from rest in
    // degrees about the part's axis (the rig's -X). MSFS's limits are the
    // joint's own angle about its axis, not a range about its rest, so the
    // rest twist, from the joint's own rotation (the twist of its
    // swing-twist split), taken in the turn nearest the limits' middle,
    // comes off both ends. They are read in MSFS's sense per axis: Pitch
    // right-handed about the glTF local X; Bank and Heading negated, the
    // negative of the right-handed turn about the local Z and Y (MSFS's
    // left-handed frame mirrors the glTF's X on import). Read from the
    // installed packages on 2026-10-12, not from the sim's code, which is
    // encrypted, so these limits are measured, not documented:
    // Aerosoft Frankfurt's nine cab Pivots rest inside their Heading ranges
    // only negated, four on a limit; Bahrain's Bank of 3 puts the cab at a
    // door's height only negated; El Calafate's and Sochi's commented-out
    // -104.2..-48.2 on a ground-lock start resting at -90 right-handed fit
    // the right-handed reading, which their authors seem to have tried and
    // disabled. A test jetway with one asymmetric limit per axis would
    // settle Pitch and confirm Bank. Where the joint's axis runs along the
    // part's axis the part turns the same way, where it runs against it the
    // range flips. No levelling or upright joint installed has live limits.
    // Limits that leave out the rest are an authoring error: the joint is
    // read as locked, and a note names it.
    let (sin_a, cos_a) = f64::from(angle).to_radians().sin_cos();
    let levelling = |i: usize, notes: &mut Vec<String>| -> Option<Option<(f64, f64)>> {
        let q = posed_world(nodes, &parent, i, &HashMap::new()).1;
        let (k, limit, across) = [(0, "Pitch"), (2, "Bank")].into_iter().find_map(|(k, name)| {
            let mut unit = [0.0; 3];
            unit[k] = 1.0;
            let a = rotate(q, unit);
            // Its component along (cos a, 0, -sin a), the rig's +X: the
            // part's axis is the rig's -X, so a joint axis with a negative
            // component runs along it.
            let across = a[0] * cos_a - a[2] * sin_a;
            if across.abs() < 0.9 {
                return None;
            }
            constraints.iter().find(|(node, axis, _)| *node == name_of(i) && axis == name).map(|c| (k, c.2, across))
        })?;
        let Some((lo, hi)) = limit else { return Some(None) };
        if (hi - lo).abs() < JOINT_LOCK_DEG {
            return None;
        }
        let own = |c: usize| nodes[i]["rotation"][c].as_f64().unwrap_or(if c == 3 { 1.0 } else { 0.0 });
        // MSFS's sense against the right-handed one: Bank negated.
        let sense = if k == 2 { -1.0 } else { 1.0 };
        let rest = (sense * 2.0 * own(k).atan2(own(3)).to_degrees() + 180.0).rem_euclid(360.0) - 180.0;
        // In the turn the limits are written in: a rest of -180 is 180 to
        // limits of 170..190.
        let turned = rest + 360.0 * ((0.5 * (lo + hi) - rest) / 360.0).round();
        let (from, to) = (lo.min(hi) - turned, lo.max(hi) - turned);
        // Right-handed about the joint's axis, then in the part's sense.
        let (from, to) = if sense > 0.0 { (from, to) } else { (-to, -from) };
        let (from, to) = if across < 0.0 { (from, to) } else { (-to, -from) };
        if from > 1e-3 || to < -1e-3 {
            notes.push(format!(
                "the limits {lo}..{hi} of its joint {} about the tunnel's pitch axis leave out the angle it rests at ({rest:.1} degrees in MSFS's sense), so it turns with the tunnel",
                name_of(i)
            ));
            return None;
        }
        Some(Some((from.min(0.0), to.max(0.0))))
    };
    // A cab joint so free keeps the cab level while the tunnel pitches:
    // ESSA's T5AB, whose end box joint is free in Pitch, its X running along
    // the box, across the bridge.
    let level = if cab != pitch { levelling(cab, notes) } else { None };
    // So does the start of the ground lock (MSFS's `IK_WheelsGroundLock`,
    // from a joint on the tunnel down to the foot the IK keeps on the
    // ground) keep what hangs from it upright: ESSA's T5AB lift carriage and
    // the T2 and T4 wheel legs hang from a joint free in Bank, its Z across
    // the tunnel. Only one hanging below the pitch node, which the turns
    // undo, off the tunnel's own chain, whose sections must pitch, and not
    // below the cab, whose turns would come between: the counter-turns
    // would undo a level cab's pitch a second time, or turn about the axis
    // a turning cab has swung.
    let top = ends("IK_WheelsGroundLock").and_then(|(top, _)| find(&top));
    let below = |i: usize, ancestor: usize| {
        let mut at = parent.get(&i).copied();
        for _ in 0..64 {
            match at {
                Some(p) if p == ancestor => return true,
                Some(p) => at = parent.get(&p).copied(),
                None => break,
            }
        }
        false
    };
    let upright = match top {
        Some(t) if t != pitch && t != cab && !chain.contains(&t) && below(t, pitch) && !below(t, cab) => levelling(t, notes),
        _ => None,
    };
    // A fixed bridge: a cross slide on a chain whose start MSFS never turns.
    // ESSA's T5AB is a nose-loader bridge (FMT, Sweden): fixed along the
    // lead-in line, its end box telescoping 2.7 m toward the door and the
    // whole raised and lowered by a lift column; MSFS locks its bridge's
    // heading to a hundredth of a degree. It never swings: the box's slide
    // follows the bearing the sim would swing to, and the bend to Laminar's
    // floor the sim's pitch. A locked base on a rig without a cross slide
    // keeps the swinging reading (none is installed; its sections already
    // follow the length). Nor does one whose slide sweeps the bearing to T
    // by less than a degree between its travel's ends: a nose-loader whose
    // section telescopes along the tunnel's own line gives every travel the
    // same bearing, so there is nothing for the bearing to key (it would
    // park the section at whichever sample float noise sorts first), and
    // the sim's length drives it as it drives any telescoping tunnel. The
    // span is the angle between the docking point at the two ends, free of
    // any wrap of the heading.
    let sweeps = cross.as_ref().is_some_and(|(_, u, (t_lo, t_hi), _)| {
        let end = |t: f64| [p[0] + t * u[0], p[1] + t * u[2]];
        let (a, b) = (end(*t_lo), end(*t_hi));
        (a[0] * b[1] - a[1] * b[0]).atan2(a[0] * b[0] + a[1] * b[1]).abs().to_degrees() >= JOINT_LOCK_DEG
    });
    let fixed_bridge = sweeps && locked(s);
    let turn = |node: usize, dataref: &'static str, axis: [f32; 3], keys: &[(f32, f32)]| RigPart {
        node: name_of(node),
        parent: None,
        dataref,
        axis,
        slides: false,
        keys: keys.to_vec(),
    };
    let slide = |node: usize, dataref: &'static str, axis: [f32; 3], keys: Vec<(f32, f32)>| RigPart {
        slides: true,
        keys,
        ..turn(node, dataref, axis, &[])
    };
    // Laminar's axes and keys, mapped back through the vertex map: an
    // object axis (x, y, z) is the model's (-x, y, -z).
    const SWING: [(f32, f32); 3] = [(-60.0, 60.0), (0.0, 0.0), (60.0, -60.0)];
    // A fixed bridge keeps its base part, turning by nothing, so every
    // other part still rides on it as on a swinging one.
    let swing: &[(f32, f32)] = if fixed_bridge { &[(-60.0, 0.0), (60.0, 0.0)] } else { &SWING };
    let mut parts: Vec<(usize, RigPart)> = vec![
        (s, turn(s, JW_BASE, [0.0, 1.0, 0.0], swing)),
        (pitch, turn(pitch, JW_PITCH, [-1.0, 0.0, 0.0], &TUNNEL_PITCH_KEYS)),
    ];
    // The keys sit at the ends of the range the `1500` row's size code gives
    // the sim, as Laminar's own do; the motion is one straight line, so the
    // model's own reach lies on it too.
    let (from, to) = crate::convert::ramps::tunnel_range(rest, hi);
    // A reach that ends short of the range's shortest length (5 mm of
    // rounding allowed) never meets the sim's own: the sim cannot dock it
    // and parks it at that shortest length, which the model can only show
    // in its rest pose. Each section then starts from the shortest length
    // and goes no further than its own travel; the keys of a reach that
    // meets the range are measured from the model's rest as before.
    let short_of_range = from > hi + PARKED_HOLD_M as f32;
    let slid_from = if short_of_range { from } else { rest };
    if short_of_range && !slides.is_empty() {
        notes.push(format!(
            "its longest reach {hi:.2} m is short of the sim's shortest length {from:.2} m: it parks in its MSFS rest pose"
        ));
    }
    for &(bone, length) in &slides {
        // Each section takes its share of the change from the parked length:
        // zero at rest, the shares summing to one.
        let share = (length / total) as f32;
        let at = |l: f32| match short_of_range {
            true => (l, ((l - from) * share).clamp(0.0, length as f32)),
            false => (l, (l - rest) * share),
        };
        parts.push((bone, slide(bone, JW_EXTENSION, [0.0, 0.0, 1.0], vec![at(from), at(to)])));
    }
    // A cross slide: for every length the sim may ask, the travel that
    // keeps the docking point (the chain end) at that length, clamped to
    // the section's own travel; and, keyed by the same length, the turn
    // about the rotunda that takes the point back onto the line the sim
    // swings the jetway to. For doors MSFS's own model reaches, the sim's
    // swing and that turn cancel: the bridge holds still and the box
    // slides, as in MSFS; past the travel the box stops at its limit.
    let (sin, cos) = f64::from(angle).to_radians().sin_cos();
    let turned = |v: [f64; 2]| [v[0] * cos - v[1] * sin, v[0] * sin + v[1] * cos];
    let mut back_keys: Vec<(f32, f32)> = Vec::new();
    // The shortest length the cross slide's travel reaches (set in its block
    // below): a fixed bridge's bend by the length is whole short of it.
    let mut min_reach: Option<f64> = None;
    if let Some((bone, u, (t_lo, t_hi), _)) = &cross {
        let uh = [u[0], u[2]];
        let (pu, uu, pp) = (p[0] * uh[0] + p[1] * uh[1], uh[0] * uh[0] + uh[1] * uh[1], p[0] * p[0] + p[1] * p[1]);
        let reach = |t: f64| (p[0] + t * uh[0]).hypot(p[1] + t * uh[1]);
        let rest_m = pp.sqrt();
        // The root continuous with rest moves the travel towards the sign
        // of `pu`. A slide straight across the tunnel has `pu` zero up to
        // float noise (a micrometre in real models), whose sign would pick a
        // root that never leaves rest: there the end that reaches farther
        // chooses, as `measure`'s reach does, at the cost of a jump of
        // 2|pu|/uu at rest, under a millimetre. Past that the continuous
        // root is kept: a travel that reaches farther only beyond the foot
        // of the perpendicular would otherwise jump metres at rest.
        let sign = if 2.0 * pu.abs() / uu >= 1e-3 {
            pu.signum()
        } else if reach(*t_hi) >= reach(*t_lo) {
            1.0
        } else {
            -1.0
        };
        // Held at rest within the row's rounding of the parked length.
        let travel = |l: f64| match (l - rest_m).abs() <= PARKED_HOLD_M {
            true => 0.0,
            false => ((-pu + sign * (pu * pu - uu * (pp - l * l)).max(0.0).sqrt()) / uu).clamp(*t_lo, *t_hi),
        };
        // Sampled every 2 cm over the size code's range plus the exact
        // rest, hold and reach lengths (the travel is a square root, steep
        // where the slide starts), thinned to 3 mm and 0.01 degrees: within
        // a centimetre on the line at every length. Exact: from the chain's
        // own vectors, not `measure`'s lengths rounded to f32, since 0.2 um
        // past rest the square root already asks a 2.7 mm slide.
        let (from_m, to_m) = (f64::from(from), f64::from(to));
        let foot = (-pu / uu).clamp(*t_lo, *t_hi);
        min_reach = Some(reach(*t_lo).min(reach(*t_hi)).min(reach(foot)));
        let mut lengths: Vec<f64> = (0u32..).map(|i| from_m + 0.02 * f64::from(i)).take_while(|&l| l < to_m).collect();
        lengths.extend([to_m, rest_m, rest_m - PARKED_HOLD_M, rest_m + PARKED_HOLD_M, reach(*t_lo), reach(*t_hi), reach(foot)]);
        lengths.retain(|l| (from_m..=to_m).contains(l));
        lengths.sort_by(f64::total_cmp);
        lengths.dedup_by(|a, b| (*a - *b).abs() < 1e-6);
        let slid: Vec<(f64, f64)> = lengths.iter().map(|&l| (l, travel(l))).collect();
        // The heading the slide gives the docking point, from its parked
        // heading (zero up to float noise), so nothing turns where nothing
        // slides.
        let heading = |t: f64| {
            let d = turned([p[0] + t * uh[0], p[1] + t * uh[1]]);
            d[0].atan2(d[1])
        };
        let back: Vec<(f64, f64)> = lengths.iter().map(|&l| (l, -(heading(travel(l)) - heading(0.0)).to_degrees())).collect();
        let axis = [(u[0] * cos - u[2] * sin) as f32, u[1] as f32, (u[0] * sin + u[2] * cos) as f32];
        if fixed_bridge {
            // The sim's jw_base_rotation S would turn a free base by -S
            // (Laminar's keys), so the point T, 2.8 m outside the door, lies at
            // bearing -S from the parked line. The box slides until its docking point lies on
            // that bearing: its travel sampled every 2 cm, keyed by the
            // bearing it gives the point (zero for no slide), thinned to
            // 3 mm, and held at its ends out to Laminar's 60 degrees either
            // way. Doors off its travel line get the nearest end, as in MSFS.
            let n = ((t_hi - t_lo) / 0.02).ceil().max(1.0) as u32;
            let mut at: Vec<(f64, f64)> = (0..=n)
                .map(|i| t_lo + (t_hi - t_lo) * f64::from(i) / f64::from(n))
                .chain([0.0])
                .map(|t| ((heading(0.0) - heading(t)).to_degrees(), t))
                .filter(|&(b, _)| b.abs() < 60.0)
                .collect();
            at.sort_by(|a, b| a.0.total_cmp(&b.0));
            at.dedup_by(|a, b| (a.0 - b.0).abs() < 1e-6);
            let mut keys: Vec<(f32, f32)> = thin(&at, 0.003).into_iter().map(|(b, t)| (b as f32, t as f32)).collect();
            let (first, last) = (keys[0].1, keys[keys.len() - 1].1);
            keys.insert(0, (-60.0, first));
            keys.push((60.0, last));
            parts.push((*bone, slide(*bone, JW_BASE, axis, keys)));
        } else {
            let keys = thin(&slid, 0.003).into_iter().map(|(l, t)| (l as f32, t as f32)).collect();
            parts.push((*bone, slide(*bone, JW_EXTENSION, axis, keys)));
            if back.iter().any(|&(_, d)| d.abs() >= 0.01) {
                back_keys = thin(&back, 0.01).into_iter().map(|(l, d)| (l as f32, d as f32)).collect();
            }
        }
    }
    // Nodes off the chain that the model's own extension clip slides with
    // the sections (a second skeleton carrying the wheel leg), keyed by the
    // tunnel's length.
    // A fixed bridge's slide follows the bearing to T, not the length the
    // clip is keyed by: what the clip slides stays on the bridge.
    if let (Some(bin), true) = (bin, fixed_bridge) {
        let bones: Vec<usize> = cross.iter().map(|c| c.0).collect();
        let moved = clip_slides(gltf, bin, &chain, &bones, &parent, angle, &mut Vec::new());
        if !moved.is_empty() {
            notes.push(format!(
                "its extension clip slides {} parts off the chain with its end section; on a fixed bridge they stay on the bridge",
                moved.len()
            ));
        }
    } else if let Some(bin) = bin {
        let bones: Vec<usize> = slides.iter().map(|s| s.0).chain(cross.as_ref().map(|c| c.0)).collect();
        for (node, axis, keys) in clip_slides(gltf, bin, &chain, &bones, &parent, angle, notes) {
            parts.push((node, slide(node, JW_EXTENSION, axis, keys)));
        }
    }
    // A level cab first turns back by the sim's pitch on its own pivot,
    // about the pitch part's axis (nested in the pitch part and the
    // sections, the same physical axis), before any turn about the
    // vertical; a bend the tunnel adds is undone on it too (below). A
    // locked cab gets it as its own part, riding where the cab part would.
    // An upright ground support gets the same turns on its joint, before
    // the leg's slide, which rides on them and so slides plumb.
    let clamped = |keys: Vec<(f32, f32)>, limits: Option<(f64, f64)>| match limits {
        Some(limits) => clamp_keys(&keys, limits),
        None => keys,
    };
    let unpitch = |limits: Option<(f64, f64)>| clamped(TUNNEL_PITCH_KEYS.iter().map(|&(p, d)| (p, -d + 0.0)).collect(), limits);
    if let Some(limits) = level {
        parts.push((cab, turn(cab, JW_PITCH, [-1.0, 0.0, 0.0], &unpitch(limits))));
        // The sim pitches the tunnel until the floor of its own cab, which
        // pitches with the tunnel and turns by the sim's cab rotation r,
        // meets the sill: a point 2.8 cos r past the length less 1.27 m out
        // on its lever. A level cab's point comes down only as its joint
        // does, on the tunnel's end, on a lever as long as the length less
        // the hinge's distance out from the rotunda axis (a_h): it stood
        // above the sill by (2.8 cos r - 1.27 + a_h) sin p, 0.13 m at 5
        // degrees for Istanbul's jetways at r = 0, hinged on the rotunda
        // (a_h 0). The sim's-point chain on the joint, riding on this level
        // turn, lowers it the rest at every r and p (see
        // [`add_sims_point_chain`], built once the bends are known, below).
    }
    if !cab_locked {
        parts.push((cab, turn(cab, JW_CABIN, [0.0, 1.0, 0.0], &CAB_TURN_KEYS)));
    }
    // The wheel leg, as far as it can be named: the ground lock's first node
    // below its start with an X constraint, limited or free.
    if let Some(top) = top {
        if let Some(limits) = upright {
            parts.push((top, turn(top, JW_PITCH, [-1.0, 0.0, 0.0], &unpitch(limits))));
        }
        // The sim's elevation lifts Laminar's wheel for the tunnel's pitch,
        // one for one here; the last pass adds what this leg's own place on
        // the tunnel needs.
        if let Some(leg) = descendants(nodes, top).into_iter().find(|&i| has(i, "X")) {
            parts.push((leg, slide(leg, JW_BOGIE_ELEVATION, [0.0, 1.0, 0.0], vec![(-2.0, -2.0), (0.0, 0.0), (2.0, 2.0)])));
        }
    }
    // A clip moving a node past the node list names no part.
    let animated = |template: &str| {
        template_anim(xml, template)
            .and_then(|clip| animated_node(gltf, &clip))
            .filter(|&n| n < nodes.len())
    };
    if let Some(steer) = animated("ASOBO_Jetway_Wheel_Orientation") {
        parts.push((steer, turn(steer, JW_BOGIE_ROTATION, [0.0, 1.0, 0.0], &[(-90.0, 90.0), (0.0, 0.0), (90.0, -90.0)])));
    }
    if let Some(roll) = animated("ASOBO_Jetway_Wheel_Roll") {
        parts.push((roll, turn(roll, JW_WHEEL, [-1.0, 0.0, 0.0], &[(0.0, 0.0), (180.0, -180.0)])));
    }
    // Each part rides on the part before it on its own node, else on the
    // last part of the nearest node above it that has one; a wheel-leg part
    // with no part above it is left out.
    let mut rigged: Vec<(usize, RigPart)> = Vec::new();
    for (node, mut part) in parts {
        let (mut at, mut up, mut depth) = (Some(node), None, 0);
        while let (Some(n), None) = (at, up) {
            up = rigged.iter().rposition(|(m, _)| *m == n);
            at = parent.get(&n).copied();
            depth += 1;
            if depth > 64 {
                break;
            }
        }
        if up.is_none() && !rigged.is_empty() {
            continue;
        }
        part.parent = up;
        rigged.push((node, part));
    }
    // A cross slide's turn back onto the sim's line, between the base and
    // the pitch part, as the turn by the length is (below); the sim's own
    // swing adds to it. Everything else on the base rides on it too (a
    // second skeleton under the rotunda that the extension clip slides):
    // it holds still with the bridge, as in MSFS.
    if !back_keys.is_empty() {
        if let Some(k) = rigged.iter().position(|(_, p)| p.dataref == JW_PITCH) {
            let counter: Vec<(f32, f32)> = back_keys.iter().map(|&(l, d)| (l, -d)).collect();
            let back = RigPart { node: name_of(s), parent: None, dataref: JW_EXTENSION, axis: [0.0, 1.0, 0.0], slides: false, keys: back_keys };
            insert_part(&mut rigged, k, (s, back));
            let base = rigged[k].1.parent;
            for (_, p) in rigged.iter_mut().skip(k + 1).filter(|(_, p)| base.is_some() && p.parent == base) {
                p.parent = Some(k);
            }
            // The sim turns the cab by `jw_cabin_rotation` from the line it
            // swung the tunnel to, but the turn back moved our tunnel off
            // that line by its own angle: the cab turns back by the same
            // angle the other way on its own pivot, so it faces the door as
            // the sim set it (8 degrees at 18.86 m). A locked cab has no
            // cab part (see `cab_locked`), so nothing is inserted: it holds
            // still on the slide (ESSA's T5AB).
            if let Some(c) = rigged.iter().position(|(_, p)| p.dataref == JW_CABIN) {
                let node = rigged[c].0;
                let turn = RigPart { node: name_of(node), parent: None, dataref: JW_EXTENSION, axis: [0.0, 1.0, 0.0], slides: false, keys: counter };
                insert_part(&mut rigged, c, (node, turn));
            }
        }
    }
    // The sim turns the cab by `jw_cabin_rotation` from the line it swung
    // the tunnel to, but a fixed bridge stayed on its own: a free cab on it
    // first turns by the sim's swing, Laminar's base keys on its own pivot.
    // None is installed (T5AB's cab is locked).
    if fixed_bridge {
        if let Some(c) = rigged.iter().position(|(_, p)| p.dataref == JW_CABIN) {
            let node = rigged[c].0;
            insert_part(&mut rigged, c, (node, turn(node, JW_BASE, [0.0, 1.0, 0.0], &SWING)));
        }
    }
    // The bends the tunnel gets, each with its dataref, for a level cab to
    // undo.
    let mut bent: Vec<(&'static str, Vec<(f32, f32)>)> = Vec::new();
    // Whether a fixed bridge's bend is keyed from the size code's shortest
    // length, where its row parks it (see below).
    let mut parks_short = false;
    // The sim pitches the tunnel so that Laminar's cab floor, level with its
    // pitch pivot (4 m), meets the door sill; ours stands at the point MSFS
    // brings to the door (the end of `IK_SecondaryHandle`, else the main
    // chain's end). A turn about the tunnel's own hinge, driven by the
    // tunnel's length, takes that point to Laminar's floor height at every
    // length the sim may ask for a metre or more from the parked length:
    // the rotunda end stays on the rotunda and everything on the pitch part
    // follows; the sim's pitch adds to it. The turn eases in from the parked
    // length (no turn there, the whole turn [`PARK_RAMP_M`] away, see
    // [`park_ramp`]), so the jetway parks as MSFS parks it, level, and docks
    // by the sim's own pitch plus this turn once it has travelled a metre;
    // the blind spot: a door within a metre of the parked length docks with
    // the cab partly at its own height. The wheel leg is lifted, by the
    // same length, by what that turn takes its foot down, so that it stays
    // on the ground (a leg kept upright: by what it takes its joint down),
    // so it stands where the sim's bogie elevation (zero at
    // pitch 0, for Laminar's wheels) keeps it: on the ground; with no turn,
    // parked, it is not lifted. For the sim's pitch the elevation is not
    // enough for a leg that is not Laminar's wheel: it is lifted again for
    // its own place on the tunnel (the last pass, below).
    let dock = ends("IK_SecondaryHandle").and_then(|(_, end)| find(&end)).unwrap_or(e);
    if let Some(k) = rigged.iter().position(|(_, p)| p.dataref == JW_PITCH) {
        let hinge = world_position(nodes, &parent, rigged[k].0);
        // A point's (distance down the tunnel, height) from the hinge.
        let (sin_a, cos_a) = f64::from(angle).to_radians().sin_cos();
        let from_hinge = |p: [f64; 3]| ((p[0] - hinge[0]) * sin_a + (p[2] - hinge[2]) * cos_a, p[1] - hinge[1]);
        let (along, up) = from_hinge(world_position(nodes, &parent, dock));
        let target = LAMINAR_CAB_FLOOR_M - hinge[1];
        // A level cab (see `level`) hangs off its joint: the joint rides on
        // the tunnel's end, the docking point at its rest offset from it
        // whatever the tunnel's tilt, as MSFS's IK holds it. So the bend is
        // solved for the joint, its target lowered by the point's height
        // above it (c), and the point still reaches the floor. Solved for
        // the point, the cab levelled about its joint would leave the point
        // off the floor by the offset times the bend: Istanbul's
        // Scenerytr_JetwayL, its door 3.47 m ahead of the joint, 0.15 m at
        // its 2.5 degree bend.
        // Pitched, the joint rides on the tunnel's end, moved by the
        // sim's-point chain (see [`add_sims_point_chain`]): the sim's
        // `jw_tunnel_pitch` is worked out for Laminar's floor 2.8 m ahead of
        // a cab that pitches with the tunnel and turns by r, on a lever
        // 2.8 cos r past the length less 1.27 m from a pivot 1.3 m out, so
        // the joint, on a lever a_h short of the length from our hinge,
        // comes down (2.8 cos r - 1.27 + a_h) sin p too little, and the
        // chain gives the rest; the level cab carries its point with it, c
        // above the joint. Addendum 2's reading, that the sim's floor is
        // level with the cab pivot at the tunnel's end, left the point 0.13
        // m above the sill at 5 degrees for Istanbul's jetways (the sim's
        // solver, read 2026-10-12). A rigid cab, its point d ahead of the
        // joint, turns it on a lever L + d - a_h from the hinge against the
        // sim's L - 1.27 + 2.8 cos r, and its own turn brings the point
        // nearer the joint's line, where the tunnel's whole tilt (the bend
        // with the pitch) puts it higher; the chain takes both, and the
        // lever the bend takes off, to the sim's floor.
        // A joint whose limits stop the levelling leaves the rest of the
        // tilt on the cab, and the point off by that much (none installed
        // has limits).
        let (bend_along, bend_up, bend_target) = match level.is_some() {
            true => {
                let (a, u) = from_hinge(world_position(nodes, &parent, cab));
                (a, u, target - (up - u))
            }
            false => (along, up, target),
        };
        let lengths =(f64::from(from.min(rest)), f64::from(to.max(rest)));
        // The docking point moves out with the cab by the whole change of
        // length (the slide shares sum to one). A fixed bridge bends by its
        // own rule (below).
        let table = match !fixed_bridge && (up - target).abs() >= 0.01 {
            true => {
                let table = tilt_table(lengths, f64::from(rest), bend_along, bend_up, bend_target);
                if table.is_none() {
                    notes.push(format!(
                        "no turn by length holds the docking point ({:.2} m up at rest) at Laminar's {LAMINAR_CAB_FLOOR_M} m floor over {:.2}..{:.2} m: the cab docks at its own height",
                        up + hinge[1],
                        lengths.0,
                        lengths.1
                    ));
                }
                table
            }
            false => None,
        };
        if let Some(table) = table {
            // The sim parks the tunnel at the `1500` row's length, the rest
            // length clamped into the size code's range (as the row is
            // written, convert::ramps); the turn eases in from there.
            let parked = f64::from(rest).clamp(f64::from(from), f64::from(to));
            let table = park_ramp(&table, parked);
            // Turned about the model's -X (the object's +X), a negative
            // angle takes the far end down.
            let keys: Vec<(f32, f32)> = table.iter().map(|&(r, t)| (r as f32, -t.to_degrees() as f32)).collect();
            bent.push((JW_EXTENSION, keys.clone()));
            let bend = RigPart { dataref: JW_EXTENSION, keys, ..rigged[k].1.clone() };
            let node = rigged[k].0;
            insert_part(&mut rigged, k, (node, bend));
            let k = k + 1;
            // Every topmost wheel-leg part the pitch part is above, inserted
            // from the highest index down so the lower ones stay put (a
            // part's parent always comes before it).
            let wheel = |p: &RigPart| [JW_BOGIE_ELEVATION, JW_BOGIE_ROTATION, JW_WHEEL].contains(&p.dataref);
            let legs: Vec<usize> = (0..rigged.len())
                .filter(|&w| {
                    wheel(&rigged[w].1)
                        && !rigged[w].1.parent.is_some_and(|q| wheel(&rigged[q].1))
                        && ancestors(&rigged, rigged[w].1.parent).contains(&k)
                })
                .collect();
            for &w in legs.iter().rev() {
                // Its top's distance down the tunnel grows by the slide
                // shares of the sections it rides on (see [`length_share`]).
                let above = ancestors(&rigged, rigged[w].1.parent);
                let share = length_share(&rigged, &above);
                // A leg below an upright joint (see `upright`) hangs plumb
                // from it whatever the tunnel's tilt, and so moves as the
                // joint's pivot does: it is lifted by the joint's own drop,
                // along the vertical. Lifted by its own top's drop instead
                // it would sink into the ground by its hang below the joint
                // times (1 - cos t), and move by its offset along the tunnel
                // times sin t: 2.8 cm at Arlanda T4's 10.5 degree bend at
                // 6.1 m, its leg's top 1.65 m below the joint. Any other leg
                // turns with its section and is lifted along it, so that
                // its foot, which hangs N below its node along the tilted
                // leg, stands on the ground (y = 0, the hinge `hinge[1]`
                // above it) as it did: the node at (b, u) from the hinge
                // turned by t puts the foot at hinge_y + u cos t - b sin t
                // - N cos t, and a slide s along the tilted +Y adds
                // s cos t, so s cos t = (u - N)(1 - cos t) + b sin t with
                // u - N = -hinge_y. (Lifting the node back to its rest
                // height instead left the foot N (1 - cos t) high: 0.25 m
                // docked at 21.8 m on Doha's tallest jetway, bent 13.9
                // degrees.) The lift and the sim's pitch are two
                // one-dataref tables, and the exact lift for a tunnel tilted
                // by t + p is b tan(t + p) - H (sec(t + p) - 1): their sum
                // misses it by the cross term: about 1.4 cm at 5 degrees of
                // pitch on bends of 0.7 to 1.6 degrees (the test jetway;
                // about 2.4 cm on a bend of 3), -0.25 to +0.21 m at 18 m on
                // the steepest (bent 15 to 18 degrees; known).
                let plumb = upright.is_some()
                    && above
                        .iter()
                        .any(|&q| Some(rigged[q].0) == top && rigged[q].1.dataref == JW_PITCH && rigged[q].1.axis == [-1.0, 0.0, 0.0]);
                let hang = match (plumb, top) {
                    (true, Some(top)) => top,
                    _ => rigged[w].0,
                };
                let (top_along, top_up) = from_hinge(world_position(nodes, &parent, hang));
                let keys = table
                    .iter()
                    .map(|&(r, t)| {
                        // Turned by t the hung point comes down by `up - up'`
                        // (a plumb leg's joint), and a tilted leg's foot, on
                        // the ground, by b sin t - hinge_y (1 - cos t); a
                        // lift along the turned section's +Y rises by its
                        // cos, a plumb one by all of it.
                        let b = top_along + share * (r - f64::from(rest));
                        let down = match plumb {
                            true => top_up - (top_up * t.cos() - b * t.sin()),
                            false => b * t.sin() - hinge[1] * (1.0 - t.cos()),
                        };
                        (r as f32, (if plumb { down } else { down / t.cos() }) as f32)
                    })
                    .collect();
                let lift = RigPart {
                    node: rigged[w].1.node.clone(),
                    parent: rigged[w].1.parent,
                    dataref: JW_EXTENSION,
                    axis: [0.0, 1.0, 0.0],
                    slides: true,
                    keys,
                };
                let node = rigged[w].0;
                insert_part(&mut rigged, w, (node, lift));
            }
        }
        // A fixed bridge. The sim drives a docking jetway's cab pivot,
        // (ext + 0.03) cos p from the rotunda, to D_T, the distance from the
        // rotunda to a point T 2.8 m outside the door on the door's side
        // ([`SIM_DOCK_AHEAD_M`]): D_T = D - 2.8 cos r for a door D out and a
        // cab turned r from the tunnel's line, between D - 2.8 and D, and
        // docks at ext = D_T / cos p - 0.03 (its solver, read 2026-10-12).
        // Our box docks at the door where its docking point stands, at its
        // reach from the rotunda, so for every door it serves the sim's
        // length is at least its shortest reach less 2.8 m, and spans the
        // range of the box's reach (0.78 m for ESSA's T5AB, of its 2.7 m of
        // travel) plus 2.8 (1 - cos r), r the cab's turn. So the bend is
        // keyed from the shortest length `lo`, where the row parks the
        // bridge and the sim holds it exactly: nothing there and whole from
        // `whole` on, over metres of travel, instead of a ramp round the old
        // parked length (18.08 m) that half the dockings (T5AB: 15.3 to
        // 18.9 m) would have crossed. The bridge rises and falls as the real
        // one does on its lift column. X-Plane gives every jetway a random
        // pitch of
        // -1..3 degrees at load and keeps it while parked (its solver, read
        // from X-Plane.exe on 2026-10-12), so the bend keyed by the pitch
        // that stood here showed on every parked T5AB bridge. Instead:
        // - the bend b0 that takes our docking point to Laminar's 4 m floor
        //   unpitched is keyed by the length. The row parks the bridge at
        //   the size code's shortest length (`ramps::build` reads
        //   `Rig::fixed_bridge`), where the sim holds it from the airport's
        //   load until it first docks and the bend is nothing; the sim then
        //   drives its length to the door's, at 1 m/s, and the bend comes in
        //   over the metres between, whole [`FIXED_WHOLE_SHORT_OF_REACH_M`]
        //   short of the shortest docking length (the box's shortest reach
        //   less [`SIM_DOCK_AHEAD_M`]) and out to the size code's end: the
        //   bridge parks as MSFS parks it, whatever pitch the sim gives it,
        //   until it first docks, and docked it stands at the door's
        //   height. Brought back, the sim stops within about 0.1 m of the
        //   shortest length: a few per cent of the bend, not all of it.
        //   Where the whole is not [`FIXED_PARK_ROOM_M`] above the shortest
        //   length (the box reaches almost no further, or the bridge parks
        //   at the size code's end) there is no travel to bend over: the
        //   row keeps the parked length and the bend is nothing within
        //   [`FIXED_PARK_HOLD_M`] of it and whole from [`FIXED_PARK_WHOLE_M`]
        //   off, eased in over 2 cm;
        // - the residual, keyed by the pitch p, is what the pitch changes in
        //   the whole turn that takes the point to the sim's floor at the
        //   door. The sim's floor, a point 2.8 m ahead of its cab pivot,
        //   stands at 4 m - (ext - 1.27 + 2.8 cos r) sin p
        //   ([`SIM_PIVOT_BACK_M`]); docked, ext + 2.8 cos r is the door's
        //   distance D, where our docking point stands, so the sim's floor
        //   is 4 m - (D - 1.27) sin p, with no r in it to first order (the
        //   sim docks at D_T / cos p - 0.03: D_T (1/cos p - 1) sin p is
        //   left, 0.6 cm at 5 degrees and 4.6 cm at 10, and up to 2 cm at 5
        //   degrees with the cab turned near 90). D is taken as the
        //   docking point's distance at rest. The box slides along the
        //   pitch part's frame (T5AB: [-0.975, 0, -0.221] over -2.7..0 m,
        //   0.6 of its 0.78 m of reach along the tunnel), so the lever it
        //   carries already follows its travel: the floor is met, to first
        //   order, at the near end of the travel, and the box stands up to
        //   about 8 cm above it at the far end at 5 degrees (the bend,
        //   solved for the box at rest, lifts the slid box about 6 cm of
        //   that). b(p) - b0,
        //   b(p) the turn less the pitch part's p, nothing at 0 and under a
        //   degree for T5AB.
        // Docked, the two put the point at the sim's floor; parked since the
        // load, the bridge pitches by the sim's pitch and the residual
        // alone. The wheel leg gets no lift by the length: T5AB's leg part
        // moves no mesh, and its box, not its length, reaches the door.
        if fixed_bridge {
            let length = f64::from(rest);
            let parked = f64::from(rest).clamp(f64::from(from), f64::from(to));
            // The door's distance from the rotunda axis: where our docking
            // point stands at rest, its distance along the tunnel from the
            // hinge and the hinge's out from the axis (ESSA's T5AB docks at
            // its chain end, the parked length; a rigid cab ahead of it docks
            // further out). Not moved to the middle of the box's reach: the
            // box slides along the pitch part's frame, so most of its travel
            // along the tunnel (0.6 of T5AB's 0.78 m) is already in its own
            // lever.
            let door = (hinge[0] - ps[0]) * sin_a + (hinge[2] - ps[2]) * cos_a + along;
            let mut short = None;
            let b0 = tilt_to(bend_along, bend_up, bend_target).unwrap_or_else(|| {
                short = Some(0.0);
                0.0
            });
            // The residual at each pitch, far end down positive, in
            // radians, every 0.1 degree over the sim's +-10 (see
            // [`TUNNEL_PITCH_KEYS`]); out of reach the bend holds the value
            // nearer zero pitch.
            let mut residual: Vec<(f64, f64)> = vec![(0.0, 0.0)];
            for side in [-1.0, 1.0] {
                let mut last = b0;
                for i in 1..=100u32 {
                    let p = side * 0.1 * f64::from(i);
                    match tilt_to(bend_along, bend_up, bend_target - (door - SIM_PIVOT_BACK_M) * p.to_radians().sin()) {
                        Some(t) => last = t - p.to_radians(),
                        None => short = short.or(Some(p)),
                    }
                    residual.push((p, last - b0));
                }
            }
            if let Some(p) = short {
                notes.push(format!(
                    "no turn holds the docking point at Laminar's floor at a pitch of {p:.1} degrees: the bend holds its last value beyond"
                ));
            }
            residual.sort_by(|a, b| a.0.total_cmp(&b.0));
            // Turned about the model's -X, a negative angle takes the far
            // end down (as the bend by length).
            let d0 = -b0.to_degrees();
            let residual: Vec<(f64, f64)> = residual.into_iter().map(|(p, t)| (p, -t.to_degrees() + 0.0)).collect();
            let node = rigged[k].0;
            let mut at = k;
            if d0.abs() >= 0.01 {
                // The bend by the length: from nothing at the shortest
                // length to whole short of the box's reach, when the row
                // can park the bridge there; else round the parked length.
                // A fixed bridge has a cross slide, so its reach is known.
                let (shortest, longest) = (f64::from(from), f64::from(to));
                let reach = min_reach.unwrap_or(length);
                // The bend is whole short of the shortest length the sim docks
                // at, the box's shortest reach less its cab's 2.8 m (a dock
                // point ahead of the box's chain end docks further out: the
                // bend is whole earlier than it need be).
                let whole = reach - SIM_DOCK_AHEAD_M - FIXED_WHOLE_SHORT_OF_REACH_M;
                let keys: Vec<(f64, f64)> = if whole - shortest >= FIXED_PARK_ROOM_M && whole < longest {
                    parks_short = true;
                    vec![(shortest, 0.0), (whole, d0), (longest, d0)]
                } else {
                    // Either the whole bend comes less than 0.5 m above the
                    // size code's shortest length, or at or past its longest.
                    notes.push(if whole < longest {
                        format!(
                            "its box reaches {reach:.2} m at the least, so the sim docks it from {:.2} m: no room above the size code's {shortest} m for the bend to come in over the travel, so it comes in round the parked length, {parked:.2} m",
                            reach - SIM_DOCK_AHEAD_M
                        )
                    } else {
                        format!(
                            "its box reaches {reach:.2} m at the least, so the sim docks it from {:.2} m, at or past the size code's longest {longest} m: the bend cannot come in over the travel, so it comes in round the parked length, {parked:.2} m",
                            reach - SIM_DOCK_AHEAD_M
                        )
                    });
                    let mut keys: Vec<(f64, f64)> = Vec::new();
                    if lengths.0 < parked - FIXED_PARK_WHOLE_M {
                        keys.push((lengths.0, d0));
                    }
                    let ramp = [(-FIXED_PARK_WHOLE_M, d0), (-FIXED_PARK_HOLD_M, 0.0), (FIXED_PARK_HOLD_M, 0.0), (FIXED_PARK_WHOLE_M, d0)];
                    keys.extend(ramp.map(|(o, d)| (parked + o, d)).into_iter().filter(|(l, _)| (lengths.0..=lengths.1).contains(l)));
                    if lengths.1 > parked + FIXED_PARK_WHOLE_M {
                        keys.push((lengths.1, d0));
                    }
                    keys
                };
                let keys: Vec<(f32, f32)> = keys.into_iter().map(|(l, d)| (l as f32, d as f32)).collect();
                bent.push((JW_EXTENSION, keys.clone()));
                let bend = RigPart { dataref: JW_EXTENSION, keys, ..rigged[at].1.clone() };
                insert_part(&mut rigged, at, (node, bend));
                at += 1;
            }
            if residual.iter().any(|&(_, d)| d.abs() >= 0.01) {
                // Each side thinned on its own, so the key at pitch 0 stays
                // and the bridge parked unpitched has no residual: thinned
                // whole, a near-straight residual loses it (the test rig's
                // did, T5AB's would keep it by 0.02 degrees).
                let zero = residual.iter().position(|k| k.0 == 0.0).unwrap_or(0);
                let mut sides = thin(&residual[..=zero], 0.01);
                sides.extend(thin(&residual[zero..], 0.01).into_iter().skip(1));
                let keys: Vec<(f32, f32)> = sides.into_iter().map(|(p, d)| (p as f32, d as f32)).collect();
                bent.push((JW_PITCH, keys.clone()));
                let bend = RigPart { dataref: JW_PITCH, keys, ..rigged[at].1.clone() };
                insert_part(&mut rigged, at, (node, bend));
            }
        }
    }
    // A level cab undoes the bends as well as the sim's pitch: a bend by
    // length by a turn keyed by the length, the bend's keys negated; a
    // fixed bridge's residual by the pitch folded with the pitch into the
    // one level part, at the breakpoints of both tables (the sum of two
    // straight-line tables is exact there). The cab's tilt is then nothing
    // at every length and pitch the sim asks, as far as the joint's limits
    // allow. Each level part is clamped into the limits on its own, so the
    // two together may turn past the joint's range: their sum, keyed by two
    // datarefs, is no table OBJ8 can hold (none installed has limits). An
    // upright ground support's joint undoes them the same way.
    for (node, limits) in [(Some(cab), level), (top, upright)] {
        let (Some(node), Some(limits)) = (node, limits) else { continue };
        for &(dataref, ref keys) in &bent {
            let at = rigged.iter().rposition(|(n, p)| *n == node && p.dataref == JW_PITCH && p.axis == [-1.0, 0.0, 0.0]);
            let Some(at) = at else { continue };
            if dataref == JW_PITCH {
                let mut points: Vec<f32> = keys.iter().chain(&TUNNEL_PITCH_KEYS).map(|k| k.0).collect();
                points.sort_by(f32::total_cmp);
                points.dedup();
                let folded = points.into_iter().map(|p| (p, -(key_at(&TUNNEL_PITCH_KEYS, p) + key_at(keys, p)) + 0.0)).collect();
                rigged[at].1.keys = clamped(folded, limits);
            } else {
                let keys = clamped(keys.iter().map(|&(l, d)| (l, -d + 0.0)).collect(), limits);
                let by_length = RigPart { dataref, keys, ..rigged[at].1.clone() };
                insert_part(&mut rigged, at, (node, by_length));
            }
        }
    }
    // The sim's-point chain on every cab but a fixed bridge's (see
    // [`add_sims_point_chain`]), built last, so the turns above, found by
    // their datarefs and axes, never see its own. A fixed bridge's bends
    // take the sim's lever themselves: the sim docks it with its own cab
    // pivot about 2.8 cos r short of the door, so its point there has no r
    // in it.
    if !fixed_bridge {
        let spot = ChainSpot { cab, pitch, dock, level: level.is_some(), rest: f64::from(rest), tunnel: (sin_a, cos_a), bends: &bent };
        add_sims_point_chain(&mut rigged, nodes, &parent, &spot);
    }
    // The wheel leg is lifted for its own place on the tunnel. The sim lifts
    // `jw_bogie_elevation` for Laminar's wheel, B ([`SIM_WHEEL_BEHIND_CAB_M`])
    // behind its cab pivot and moving with the whole length:
    // (L - 1.3 - B) sin p sqrt(1 + sin^2 p), tan-like to the third order, a
    // lever from a pitch pivot [`SIM_PITCH_PIVOT_OUT_M`] out (its solver,
    // read 2026-10-12). This leg hangs from the point `hang`, b_w
    // behind our cab pivot at rest, and moves with the sections it rides on
    // by `share` of any change of length (see [`length_share`]); our hinge
    // is a_h out. Tilted with the tunnel by p, its foot (on the ground, H
    // under the hinge) comes back to the ground with a lift of D tan p less
    // H (1/cos p - 1), D = (rest - a_h - b_w) + share (L - rest) its lever
    // from our hinge; plumb under an upright joint (h over the hinge), of
    // D sin p + h (1 - cos p). The sim's lift is short of the first part by
    //   lever = (B - b_w) + (1.3 - a_h) + (share - 1)(L - rest)
    // times tan p (sin p). Two parts make up the rest:
    // - a slide along the leg's Y keyed by `jw_tunnel_pitch`: the constant
    //   part of the lever, (B - b_w) + (1.3 - a_h), and the second-order
    //   rise of the foot;
    // - for a leg that does not move with the whole length, a nest of eight
    //   parts on the leg's node that lifts it by e sin p along its Y,
    //   e = (share - 1)(L - rest): slides along the tunnel by +-e/2, keyed
    //   by the length at the size code's ends, between turns by +-p that
    //   cancel in pairs, each the pitch part's own keys or their negation, so
    //   that no joint's limits touch them. For a tilted leg the need is
    //   e tan p, and e sin p (1/cos p - 1) is left: 1.3 cm at 10 degrees for
    //   e = -5 m (known).
    // Both ride on the leg's elevation (and so on its lift by the length),
    // the steer and the wheel on them. A leg not below the pitch part does
    // not tilt with the tunnel and gets nothing. The terrain term of the
    // sim's elevation stays in the dataref. The pass comes last: the folds
    // above find the pitch and cab turns by dataref and axis, which the nest
    // would show them.
    {
        let behind = SIM_WHEEL_BEHIND_CAB_M[usize::from(crate::convert::ramps::tunnel_size(rest, hi)).min(3)];
        let hinge = world_position(nodes, &parent, pitch);
        let a_h = (hinge[0] - ps[0]) * sin_a + (hinge[2] - ps[2]) * cos_a;
        // The sim's ranges: the pitch, and the length the row's size code
        // lets it drive.
        let (length_lo, length_hi) = (f64::from(from), f64::from(to));
        let pitch_keys = TUNNEL_PITCH_KEYS.to_vec();
        let pitch_back: Vec<(f32, f32)> = TUNNEL_PITCH_KEYS.iter().map(|&(p, d)| (p, -d + 0.0)).collect();
        // From the highest index down, so the lower ones stay put.
        for w in (0..rigged.len()).rev() {
            if !(rigged[w].1.dataref == JW_BOGIE_ELEVATION && rigged[w].1.slides) {
                continue;
            }
            let above = ancestors(&rigged, rigged[w].1.parent);
            if !above.iter().any(|&q| rigged[q].0 == pitch && rigged[q].1.dataref == JW_PITCH) {
                continue;
            }
            let plumb = upright.is_some()
                && above.iter().any(|&q| Some(rigged[q].0) == top && rigged[q].1.dataref == JW_PITCH && rigged[q].1.axis == [-1.0, 0.0, 0.0]);
            let hang = match (plumb, top) {
                (true, Some(top)) => top,
                _ => rigged[w].0,
            };
            let node = rigged[w].0;
            let (along, high) = {
                let at = world_position(nodes, &parent, hang);
                ((at[0] - hinge[0]) * sin_a + (at[2] - hinge[2]) * cos_a, at[1] - hinge[1])
            };
            let share = length_share(&rigged, &above);
            // The lever the leg's lift is short by at the parked length.
            let lever = (behind - (f64::from(rest) - a_h - along)) + (SIM_PITCH_PIVOT_OUT_M - a_h);
            // Keyed every degree: the foot's rise is quadratic in p, which
            // straight lines between keys 5 degrees apart would miss by
            // 5 mm (H/2 (2.5 degrees)^2 for H = 5.3 m).
            let by_pitch: Vec<(f32, f32)> = (-10..=10)
                .map(f64::from)
                .map(|p| {
                    let r = p.to_radians();
                    let lift = match plumb {
                        true => lever * r.sin() + high * (1.0 - r.cos()),
                        false => lever * r.tan() - hinge[1] * (1.0 / r.cos() - 1.0),
                    };
                    (p as f32, lift as f32 + 0.0)
                })
                .collect();
            let mut at = w;
            if by_pitch.iter().any(|k| k.1.abs() >= 0.01) {
                let lift = RigPart { node: name_of(node), parent: None, dataref: JW_PITCH, axis: [0.0, 1.0, 0.0], slides: true, keys: by_pitch };
                insert_below(&mut rigged, at, (node, lift));
                at += 1;
            }
            // The most the chain lifts, over the sim's whole range. The
            // sections slide from `slid_from`: the rest, or the shortest
            // length when the reach ends short of the range.
            let missing = |l: f64| (share - 1.0) * (l - f64::from(rest)) + share * (f64::from(rest) - f64::from(slid_from));
            let most = missing(length_lo).abs().max(missing(length_hi).abs()) * 10f64.to_radians().sin();
            if (share - 1.0).abs() >= 0.01 && most >= 0.01 {
                // T(x) of the spec: a slide along the tunnel by x(L) =
                // missing(L) / 2 times `sign`, keyed at the size code's ends.
                let slide_by = |sign: f64| {
                    let keys = [length_lo, length_hi].map(|l| (l as f32, (sign * missing(l) / 2.0) as f32 + 0.0)).to_vec();
                    RigPart { node: name_of(node), parent: None, dataref: JW_EXTENSION, axis: [0.0, 0.0, 1.0], slides: true, keys }
                };
                let turn = |keys: &Vec<(f32, f32)>| RigPart {
                    node: name_of(node),
                    parent: None,
                    dataref: JW_PITCH,
                    axis: [-1.0, 0.0, 0.0],
                    slides: false,
                    keys: keys.clone(),
                };
                // R_-p, T(e/2), R_p, T(-e/2), R_p, T(-e/2), R_-p, T(e/2).
                let nest = [
                    turn(&pitch_back),
                    slide_by(1.0),
                    turn(&pitch_keys),
                    slide_by(-1.0),
                    turn(&pitch_keys),
                    slide_by(-1.0),
                    turn(&pitch_back),
                    slide_by(1.0),
                ];
                for part in nest {
                    insert_below(&mut rigged, at, (node, part));
                    at += 1;
                }
            }
        }
    }
    // Turned by -angle about +Y the parked tunnel runs along +Z; shifted, the
    // rotunda stands on the origin.
    let p = world_position(nodes, &parent, s);
    let (sin, cos) = f64::from(angle).to_radians().sin_cos();
    let turned = [p[0] * cos - p[2] * sin, p[0] * sin + p[2] * cos];
    let rig = Rig {
        turn_deg: -angle,
        shift: [-turned[0] as f32, 0.0, -turned[1] as f32],
        parts: rigged.into_iter().map(|(_, p)| p).collect(),
        fixed_bridge: parks_short,
    };
    Some((rig, [p[0] as f32, p[2] as f32]))
}

/// One channel of a glTF animation: its node, its path ("translation",
/// "rotation", ...), its key times and its values.
type ClipChannel = (usize, String, Vec<f64>, Vec<Vec<f64>>);

/// A node the extension clip slides off the chain: the node, its axis in the
/// turned model and its keys (tunnel length, travel); see [`clip_slides`].
type ClipSlide = (usize, [f32; 3], Vec<(f32, f32)>);

/// An accessor's rows, `n` numbers each: floats, or normalized integers as
/// glTF reads them; `None` when it reaches past `bin`.
fn accessor_rows(gltf: &Value, bin: &[u8], idx: usize, n: usize) -> Option<Vec<Vec<f64>>> {
    let acc = &gltf["accessors"][idx];
    let view = &gltf["bufferViews"][acc["bufferView"].as_u64()? as usize];
    let kind = acc["componentType"].as_u64()?;
    let size = match kind {
        5126 => 4,
        5122 | 5123 => 2,
        5120 | 5121 => 1,
        _ => return None,
    };
    let start = view["byteOffset"].as_u64().unwrap_or(0) as usize + acc["byteOffset"].as_u64().unwrap_or(0) as usize;
    let stride = view["byteStride"].as_u64().map_or(size * n, |s| s as usize);
    let count = acc["count"].as_u64()? as usize;
    (0..count)
        .map(|r| {
            (0..n)
                .map(|k| {
                    let at = start + r * stride + k * size;
                    let b = bin.get(at..at + size)?;
                    Some(match kind {
                        5126 => f64::from(f32::from_le_bytes([b[0], b[1], b[2], b[3]])),
                        5122 => (f64::from(i16::from_le_bytes([b[0], b[1]])) / 32767.0).max(-1.0),
                        5123 => f64::from(u16::from_le_bytes([b[0], b[1]])) / 65535.0,
                        5120 => (f64::from(b[0] as i8) / 127.0).max(-1.0),
                        _ => f64::from(b[0]) / 255.0,
                    })
                })
                .collect()
        })
        .collect()
}

/// A clip's translation and rotation channels, `None` when one cannot be
/// read or does not move straight between its keys.
fn clip_channels(gltf: &Value, bin: &[u8], clip: &Value) -> Option<Vec<ClipChannel>> {
    let mut out = Vec::new();
    for c in clip["channels"].as_array()? {
        let node = c["target"]["node"].as_u64()? as usize;
        let path = c["target"]["path"].as_str()?;
        let n = match path {
            "translation" => 3,
            "rotation" => 4,
            _ => continue,
        };
        let sampler = &clip["samplers"][c["sampler"].as_u64()? as usize];
        if sampler["interpolation"].as_str().is_some_and(|i| i != "LINEAR") {
            return None;
        }
        let times: Vec<f64> = accessor_rows(gltf, bin, sampler["input"].as_u64()? as usize, 1)?.into_iter().map(|r| r[0]).collect();
        let values = accessor_rows(gltf, bin, sampler["output"].as_u64()? as usize, n)?;
        let ascending = times.windows(2).all(|w| w[1] > w[0]);
        if times.is_empty() || times.len() != values.len() || !ascending || values.iter().flatten().any(|v| !v.is_finite()) {
            return None;
        }
        out.push((node, path.to_string(), times, values));
    }
    Some(out)
}

/// A translation channel's value at `t`, straight between its keys and held
/// past its ends.
fn translation_at(times: &[f64], values: &[Vec<f64>], t: f64) -> [f64; 3] {
    let i = times.partition_point(|&k| k <= t);
    let v = |j: usize| [values[j][0], values[j][1], values[j][2]];
    match i {
        0 => v(0),
        i if i >= times.len() => v(times.len() - 1),
        i => {
            let f = (t - times[i - 1]) / (times[i] - times[i - 1]);
            let (a, b) = (v(i - 1), v(i));
            [a[0] + (b[0] - a[0]) * f, a[1] + (b[1] - a[1]) * f, a[2] + (b[2] - a[2]) * f]
        }
    }
}

/// A node's place, turn and scale in model space, its own translation and
/// its ancestors' replaced by `moved` where it names them.
fn posed_world(nodes: &[Value], parent: &HashMap<usize, usize>, i: usize, moved: &HashMap<usize, [f64; 3]>) -> ([f64; 3], [f64; 4], [f64; 3]) {
    let mut path = vec![i];
    while let Some(&p) = parent.get(&path[path.len() - 1]) {
        if path.len() > 64 {
            break;
        }
        path.push(p);
    }
    let (mut pos, mut rot, mut scale) = ([0.0; 3], [0.0, 0.0, 0.0, 1.0], [1.0; 3]);
    for &j in path.iter().rev() {
        let n = &nodes[j];
        let t = moved.get(&j).copied().unwrap_or_else(|| vec3(&n["translation"], 0.0));
        let r = n["rotation"].as_array().map_or([0.0, 0.0, 0.0, 1.0], |_| {
            let g = |k: usize| n["rotation"][k].as_f64().unwrap_or(if k == 3 { 1.0 } else { 0.0 });
            [g(0), g(1), g(2), g(3)]
        });
        let s = vec3(&n["scale"], 1.0);
        let v = rotate(rot, [t[0] * scale[0], t[1] * scale[1], t[2] * scale[2]]);
        pos = [pos[0] + v[0], pos[1] + v[1], pos[2] + v[2]];
        rot = qmul(rot, r);
        scale = [scale[0] * s[0], scale[1] * s[1], scale[2] * s[2]];
    }
    (pos, rot, scale)
}

/// The fewest of `points` (ascending in their first number) whose straight
/// lines stay within `tol` of every point, the first and last kept.
fn thin(points: &[(f64, f64)], tol: f64) -> Vec<(f64, f64)> {
    let mut out = vec![points[0]];
    let mut a = 0;
    while a + 1 < points.len() {
        let mut b = a + 1;
        while b + 1 < points.len() {
            let (p, q) = (points[a], points[b + 1]);
            let fits = points[a + 1..=b].iter().all(|m| (p.1 + (q.1 - p.1) * (m.0 - p.0) / (q.0 - p.0) - m.1).abs() <= tol);
            if !fits {
                break;
            }
            b += 1;
        }
        out.push(points[b]);
        a = b;
    }
    out
}

/// A key table's value at `v`, straight between its keys and held past its
/// ends, as OBJ8 reads it.
fn key_at(keys: &[(f32, f32)], v: f32) -> f32 {
    match keys.iter().position(|k| k.0 >= v) {
        _ if keys.is_empty() => 0.0,
        Some(0) => keys[0].1,
        None => keys[keys.len() - 1].1,
        Some(i) => {
            let ((v0, a), (v1, b)) = (keys[i - 1], keys[i]);
            a + (b - a) * (v - v0) / (v1 - v0)
        }
    }
}

/// `keys` with their values clamped into `lo..=hi`, a key added where the
/// line between two keys crosses a bound: the table follows its line up to
/// the bound and holds it beyond (a joint that turns only so far).
fn clamp_keys(keys: &[(f32, f32)], (lo, hi): (f64, f64)) -> Vec<(f32, f32)> {
    let (lo, hi) = (lo.min(hi) as f32, lo.max(hi) as f32);
    let mut out: Vec<(f32, f32)> = Vec::new();
    for (i, &(v, d)) in keys.iter().enumerate() {
        if let Some(&(v0, d0)) = i.checked_sub(1).and_then(|j| keys.get(j)) {
            let mut cross: Vec<(f32, f32)> = [lo, hi]
                .into_iter()
                .filter(|&b| (d0 - b) * (d - b) < 0.0)
                .map(|b| (v0 + (v - v0) * (b - d0) / (d - d0), b))
                .collect();
            cross.sort_by(|a, b| a.0.total_cmp(&b.0));
            out.extend(cross);
        }
        out.push((v, d.clamp(lo, hi)));
    }
    out.dedup_by(|a, b| a.0 == b.0);
    out
}

/// How far a node may stray from the straight line of its travel, in
/// metres, for it to be written as a slide.
const CLIP_LINE_M: f64 = 0.01;

/// A turn the extension clip gives a node smaller than this, in degrees, is
/// not a turn: Dubai's 01_long_ini and 01_Xlong_ini turn their wheel
/// skeleton by 0.097 degrees over the whole clip, 1.3 cm at the end of a
/// 7.4 m rod.
const CLIP_TURN_DEG: f64 = 0.2;

/// The nodes off the main chain (`chain`, rotunda to cab pivot) that the
/// model's extension clip translates, each as a slide along its line of
/// travel: (node, axis in the turned model, keys of (tunnel length, travel
/// from its rest place)). The extension clip is the one glTF animation that
/// translates a sliding bone (`bones`); the tunnel's length at each of its
/// key times is the chain's, posed by the clip. iniBuilds' "_ini" jetways
/// carry their wheel leg on a second skeleton under the rotunda that only
/// this clip moves (Heathrow, Dubai, Gatwick). A node whose travel is not one
/// straight line is left on the part above it, and `notes` says so; so is
/// everything when several clips slide the sections, the clip turns a node,
/// or the tunnel does not lengthen through it.
fn clip_slides(
    gltf: &Value,
    bin: &[u8],
    chain: &[usize],
    bones: &[usize],
    parent: &HashMap<usize, usize>,
    angle: f32,
    notes: &mut Vec<String>,
) -> Vec<ClipSlide> {
    let Some(nodes) = gltf["nodes"].as_array() else { return Vec::new() };
    let name_of = |i: usize| nodes.get(i).and_then(|n| n["name"].as_str()).unwrap_or_default().to_string();
    let rest = |i: usize| vec3(&nodes[i]["translation"], 0.0);
    let moves = |c: &ClipChannel| match c.1.as_str() {
        "translation" => c.3.iter().any(|v| (0..3).any(|k| (v[k] - c.3[0][k]).abs() > 1e-4)),
        _ => c.3.iter().any(|v| {
            let dot: f64 = (0..4).map(|k| v[k] * c.3[0][k]).sum();
            let norms = (0..4).map(|k| v[k] * v[k]).sum::<f64>().sqrt() * (0..4).map(|k| c.3[0][k] * c.3[0][k]).sum::<f64>().sqrt();
            2.0 * (dot.abs() / norms.max(1e-12)).min(1.0).acos().to_degrees() > CLIP_TURN_DEG
        }),
    };
    let mut found: Vec<(String, Vec<ClipChannel>)> = Vec::new();
    for clip in gltf["animations"].as_array().into_iter().flatten() {
        let Some(channels) = clip_channels(gltf, bin, clip) else { continue };
        if channels.iter().any(|c| c.1 == "translation" && bones.contains(&c.0) && moves(c)) {
            found.push((clip["name"].as_str().unwrap_or("?").to_string(), channels));
        }
    }
    let (clip, channels) = match found.len() {
        0 => return Vec::new(),
        1 => found.remove(0),
        n => {
            notes.push(format!("{n} clips slide the tunnel's sections: the parts off the chain they move stay on the part above them"));
            return Vec::new();
        }
    };
    if channels.iter().any(|c| c.1 == "rotation" && moves(c)) {
        notes.push(format!("the extension clip {clip} also turns parts: the parts off the chain it moves stay on the part above them"));
        return Vec::new();
    }
    let slides: Vec<&ClipChannel> = channels.iter().filter(|c| c.1 == "translation" && moves(c)).collect();
    let mut times: Vec<f64> = slides.iter().flat_map(|c| c.2.iter().copied()).collect();
    times.sort_by(f64::total_cmp);
    times.dedup_by(|a, b| (*a - *b).abs() < 1e-6);
    let pose = |t: f64| -> HashMap<usize, [f64; 3]> { slides.iter().map(|c| (c.0, translation_at(&c.2, &c.3, t))).collect() };
    let (s, e) = (chain[0], chain[chain.len() - 1]);
    let lengths: Vec<f64> = times
        .iter()
        .map(|&t| {
            let moved = pose(t);
            let (ps, pe) = (posed_world(nodes, parent, s, &moved).0, posed_world(nodes, parent, e, &moved).0);
            (pe[0] - ps[0]).hypot(pe[2] - ps[2])
        })
        .collect();
    let steady = lengths.windows(2).all(|w| w[1] > w[0] - 1e-6);
    if !steady || lengths[lengths.len() - 1] - lengths[0] < 0.01 {
        notes.push(format!("the extension clip {clip} does not lengthen the tunnel steadily: the parts off the chain it moves stay on the part above them"));
        return Vec::new();
    }
    // Parents before children, so each nests on the one above it.
    let depth = |mut i: usize| {
        let mut d = 0;
        while let Some(&p) = parent.get(&i).filter(|_| d < 64) {
            (i, d) = (p, d + 1);
        }
        d
    };
    let mut off: Vec<&ClipChannel> = slides.iter().copied().filter(|c| !chain.contains(&c.0)).collect();
    off.sort_by_key(|c| (depth(c.0), c.0));
    let (sin, cos) = f64::from(angle).to_radians().sin_cos();
    let mut out = Vec::new();
    for c in off {
        let (rot, scale) = parent.get(&c.0).map_or(([0.0, 0.0, 0.0, 1.0], [1.0; 3]), |&p| {
            let (_, r, s) = posed_world(nodes, parent, p, &HashMap::new());
            (r, s)
        });
        let r0 = rest(c.0);
        let travel: Vec<[f64; 3]> = times
            .iter()
            .map(|&t| {
                let v = translation_at(&c.2, &c.3, t);
                rotate(rot, [(v[0] - r0[0]) * scale[0], (v[1] - r0[1]) * scale[1], (v[2] - r0[2]) * scale[2]])
            })
            .collect();
        let norm = |d: &[f64; 3]| d.iter().map(|x| x * x).sum::<f64>().sqrt();
        let far = travel.iter().copied().max_by(|a, b| norm(a).total_cmp(&norm(b))).unwrap_or([0.0; 3]);
        if norm(&far) < 1e-3 {
            continue;
        }
        let u = far.map(|x| x / norm(&far));
        let along: Vec<f64> = travel.iter().map(|d| d[0] * u[0] + d[1] * u[1] + d[2] * u[2]).collect();
        let off_line = travel.iter().zip(&along).any(|(d, a)| norm(&[d[0] - a * u[0], d[1] - a * u[1], d[2] - a * u[2]]) > CLIP_LINE_M);
        if off_line {
            notes.push(format!("{}: the extension clip {clip} moves it off a straight line; it stays on the part above it", name_of(c.0)));
            continue;
        }
        // A length the clip holds while the node moves cannot key it: keep
        // the first sample of each length.
        let mut points: Vec<(f64, f64)> = Vec::new();
        for (&l, &a) in lengths.iter().zip(&along) {
            if points.last().is_none_or(|p| l > p.0 + 1e-4) {
                points.push((l, a));
            }
        }
        if points.len() < 2 {
            continue;
        }
        let keys = thin(&points, 1e-3).into_iter().map(|(l, a)| (l as f32, a as f32)).collect();
        let axis = [(u[0] * cos - u[2] * sin) as f32, u[1] as f32, (u[0] * sin + u[2] * cos) as f32];
        out.push((c.0, axis, keys));
    }
    out
}

/// The turn, in radians, that takes a point `along` metres down a tunnel
/// and `up` metres above its hinge to `target` metres above it, the far end
/// going down for a positive turn (`up cos t - along sin t = target`), the
/// smaller of the two; `None` out of reach.
fn tilt_to(along: f64, up: f64, target: f64) -> Option<f64> {
    let reach = along.hypot(up);
    if reach <= target.abs() {
        return None;
    }
    let (spread, phase) = ((target / reach).acos(), along.atan2(up));
    let wrap = |t: f64| (t + std::f64::consts::PI).rem_euclid(std::f64::consts::TAU) - std::f64::consts::PI;
    [wrap(spread - phase), wrap(-spread - phase)].into_iter().min_by(|a, b| a.abs().total_cmp(&b.abs()))
}

/// The most a docking point may stand off its target height between two
/// keys of [`tilt_table`], in metres.
const TILT_TABLE_ERROR_M: f64 = 0.005;

/// (tunnel length, turn in radians) at evenly spaced lengths over `lengths`
/// that keep a docking point `along + (length - rest)` metres down the
/// tunnel and `up` above its hinge at `target` (see [`tilt_to`]), the
/// fewest keys (at most 64) whose straight lines between them stay within
/// [`TILT_TABLE_ERROR_M`]; `None` when a length is out of reach or no table
/// is close enough.
fn tilt_table((lo, hi): (f64, f64), rest: f64, along: f64, up: f64, target: f64) -> Option<Vec<(f64, f64)>> {
    let height = |r: f64, t: f64| up * t.cos() - (along + r - rest) * t.sin();
    for n in 2..=64usize {
        let at = |i: usize| lo + (hi - lo) * i as f64 / (n - 1) as f64;
        let table: Vec<(f64, f64)> = (0..n).map(|i| Some((at(i), tilt_to(along + at(i) - rest, up, target)?))).collect::<Option<_>>()?;
        let worst = table
            .windows(2)
            .flat_map(|w| (1..8).map(move |j| (w[0], w[1], f64::from(j) / 8.0)))
            .map(|((r0, t0), (r1, t1), f)| (height(r0 + (r1 - r0) * f, t0 + (t1 - t0) * f) - target).abs())
            .fold(0.0f64, f64::max);
        if worst <= TILT_TABLE_ERROR_M {
            return Some(table);
        }
    }
    None
}

/// How far, in metres of tunnel length either side of the parked length,
/// the turn of [`tilt_table`] eases in (see [`park_ramp`]).
const PARK_RAMP_M: f64 = 1.0;

/// `table` (tunnel length, turn; ascending lengths, see [`tilt_table`])
/// with each turn weighted by a smoothstep of its length's distance from
/// `parked` over [`PARK_RAMP_M`]: no turn at the parked length, the whole
/// turn a ramp's width or more away, either way. Keys are added at
/// `parked`, `parked` +- half a ramp and +- a ramp (those within the
/// table's lengths), their turns read straight between the table's keys;
/// every original key is kept, unless the keys would pass 64, when the
/// originals strictly inside the ramp make room first.
fn park_ramp(table: &[(f64, f64)], parked: f64) -> Vec<(f64, f64)> {
    let (Some(&(lo, _)), Some(&(hi, _))) = (table.first(), table.last()) else {
        return Vec::new();
    };
    // The table's own turn at `r`, straight between its keys.
    let own = |r: f64| {
        let i = table.windows(2).position(|w| r <= w[1].0).unwrap_or(table.len().saturating_sub(2));
        match table.get(i..i + 2) {
            Some(&[(r0, t0), (r1, t1)]) if r1 > r0 => t0 + (t1 - t0) * (r - r0) / (r1 - r0),
            _ => table[i].1,
        }
    };
    let weight = |r: f64| {
        let t = ((r - parked).abs() / PARK_RAMP_M).min(1.0);
        t * t * (3.0 - 2.0 * t)
    };
    let same = |a: f64, b: f64| (a - b).abs() < 1e-6;
    let ramp: Vec<f64> = [0.0, -0.5, 0.5, -1.0, 1.0]
        .iter()
        .map(|f| parked + f * PARK_RAMP_M)
        .filter(|&r| r >= lo - 1e-6 && r <= hi + 1e-6)
        .collect();
    let on_ramp = |r: f64| ramp.iter().any(|&q| same(q, r));
    // (length, the table's own turn when it is one of its keys).
    let mut keys: Vec<(f64, Option<f64>)> = table.iter().map(|&(r, t)| (r, Some(t))).collect();
    let mut added: Vec<f64> = ramp.iter().copied().filter(|&r| !table.iter().any(|k| same(k.0, r))).collect();
    // Over 64 keys: the originals strictly inside the ramp and off its own
    // lengths go first, nearest the parked length first; then the half-ramp
    // keys.
    let mut inside: Vec<usize> = (0..keys.len())
        .filter(|&i| (keys[i].0 - parked).abs() < PARK_RAMP_M - 1e-6 && !on_ramp(keys[i].0))
        .collect();
    inside.sort_by(|&a, &b| (keys[a].0 - parked).abs().total_cmp(&(keys[b].0 - parked).abs()));
    let mut drop: Vec<usize> = inside.into_iter().take((keys.len() + added.len()).saturating_sub(64)).collect();
    drop.sort_unstable();
    for &i in drop.iter().rev() {
        keys.remove(i);
    }
    while keys.len() + added.len() > 64 {
        let Some(half) = added.iter().position(|&r| same((r - parked).abs(), 0.5 * PARK_RAMP_M)) else { break };
        added.remove(half);
    }
    keys.extend(added.into_iter().map(|r| (r, None)));
    keys.sort_by(|a, b| a.0.total_cmp(&b.0));
    keys.into_iter().map(|(r, t)| (r, t.unwrap_or_else(|| own(r)) * weight(r))).collect()
}

/// How far behind its cab pivot the sim works out the lift of the wheel for
/// the tunnel's pitch (`jw_bogie_elevation`, B in its solver), by size code
/// 0..3, in metres (its solver, read 2026-10-12,
/// as measured).
const SIM_WHEEL_BEHIND_CAB_M: [f64; 4] = [3.0, 4.5, 6.0, 7.5];

/// How far out from the rotunda axis the sim's pitch pivot stands: the lever
/// of its wheel lift, ext - 1.3 - B, runs from it.
const SIM_PITCH_PIVOT_OUT_M: f64 = 1.3;

/// The parts that `at` rides on, `at` first and the root last (at most 64).
fn ancestors(rigged: &[(usize, RigPart)], mut at: Option<usize>) -> Vec<usize> {
    let mut up = Vec::new();
    while let Some(q) = at.filter(|_| up.len() < 64) {
        up.push(q);
        at = rigged[q].1.parent;
    }
    up
}

/// How much of a change of the tunnel's length moves a part that rides on
/// the parts `above`, in the metres it moves down the tunnel per metre of
/// length: the sum of the slide shares of the sections it rides on, each by
/// its travel down the tunnel (+Z): all of it for a section sliding along
/// the tunnel, a part for a cross slide (ESSA's T5AB), none for a fixed
/// bridge's, which the bearing slides.
fn length_share(rigged: &[(usize, RigPart)], above: &[usize]) -> f64 {
    above
        .iter()
        .map(|&q| &rigged[q].1)
        .filter(|p| p.slides && p.dataref == JW_EXTENSION)
        .filter_map(|p| match p.keys.as_slice() {
            [(l0, d0), .., (l1, d1)] if l1 > l0 => Some(f64::from((d1 - d0) / (l1 - l0)) * f64::from(p.axis[2])),
            _ => None,
        })
        .sum()
}

/// Put `entry` into `rigged` below the part at `at`: it rides on that part,
/// and everything that rode on that part rides on it; every index after it
/// shifts. (Where [`insert_part`] puts one above.)
fn insert_below(rigged: &mut Vec<(usize, RigPart)>, at: usize, mut entry: (usize, RigPart)) {
    entry.1.parent = Some(at);
    rigged.insert(at + 1, entry);
    for (_, p) in rigged.iter_mut().skip(at + 2) {
        p.parent = p.parent.map(|q| if q == at { at + 1 } else if q > at { q + 1 } else { q });
    }
}

/// Put `entry` into `rigged` at `at`, between the part there and its
/// parent: the part there rides on it, and every index after it shifts.
fn insert_part(rigged: &mut Vec<(usize, RigPart)>, at: usize, mut entry: (usize, RigPart)) {
    entry.1.parent = rigged[at].1.parent;
    rigged.insert(at, entry);
    for (_, p) in rigged.iter_mut().skip(at + 1) {
        p.parent = p.parent.map(|q| if q >= at { q + 1 } else { q });
    }
    rigged[at + 1].1.parent = Some(at);
}

/// Put `chain` (each part riding on the one before) on node `node` into
/// `rigged` at `at`, its first part riding on part `up` (before `at`), and
/// every part of `riders` (at `at` or after) on its last part; every index
/// from `at` on shifts by the chain's length.
fn splice_chain(rigged: &mut Vec<(usize, RigPart)>, at: usize, up: usize, node: usize, chain: Vec<RigPart>, riders: &[usize]) {
    let n = chain.len();
    for (_, p) in rigged.iter_mut() {
        p.parent = p.parent.map(|q| if q >= at { q + n } else { q });
    }
    let parts = chain.into_iter().enumerate().map(|(i, mut p)| {
        p.parent = Some(if i == 0 { up } else { at + i - 1 });
        (node, p)
    });
    rigged.splice(at..at, parts);
    for &r in riders {
        rigged[r + n].1.parent = Some(at + n - 1);
    }
}

/// Where a cab's sim's-point chain is built (see [`add_sims_point_chain`]).
#[derive(Clone, Copy)]
struct ChainSpot<'a> {
    /// The cab node, the pitch node and the docking point's node.
    cab: usize,
    pitch: usize,
    dock: usize,
    /// Whether MSFS keeps the cab level (see [`read_rig_noting`]).
    level: bool,
    /// The parked length, `measure`'s rest.
    rest: f64,
    /// The sine and cosine of the angle that lays the parked tunnel along
    /// the rig's +Z.
    tunnel: (f64, f64),
    /// The tunnel's bends, each by its dataref and its keys about the pitch
    /// part's axis, as on the pitch node.
    bends: &'a [(&'static str, Vec<(f32, f32)>)],
}

/// Build the sim's-point chain ([`sims_point_chain`]) on the cab node of
/// `spot` into `rigged`. X-Plane 12 steers its pitch p until its own
/// docking point, 2.8 m ahead of a cab pivot `ext` - 1.27 m out from its
/// pitch pivot, in a cab that pitches with the tunnel and turns by r about
/// the tunnel's local vertical, meets the door: at
/// 4 m - (L - 1.27 + 2.8 cos r) sin p, L = `ext` (its solver, read
/// 2026-10-12, [`SIM_DOCK_AHEAD_M`]).
///
/// The chain carries a point: a level cab's joint, its docking point level
/// with it whatever the cab's turn; any other cab's docking point, taken as
/// unturned once the chain has taken back what the cab's own turn does to
/// its height (below). Bent by the length t(L) (the bend solved for that
/// point), the point stands X(L) out from the hinge and B below it
/// unpitched, at Laminar's floor (a level cab's joint at the floor less the
/// docking point's height above it), so the sim's pitch about the hinge
/// brings it to 4 + B (1 - cos p) - X(L) sin p. With k how far short of the
/// parked length the point stands out from the hinge at rest (L - k its
/// lever unbent; a_h - d for a docking point d ahead of a joint at the
/// chain's end, a_h the hinge's distance out), the chain moves the cab by
/// s(p) = (1.27 - k) sin p - B (1 - cos p) straight up (the sim's point is
/// level with its pitch pivot; keyed every degree of the sim's pitch), by
/// 2.8 cos r sin p down through its turns, and, where the tunnel bends, by
/// f(L) sin p down, f(L) = (L - k) - X(L) the lever the bend takes off
/// (keyed at the bend's own lengths): the point meets the sim's at every
/// length, pitch and turn, up to the tables' straight lines between keys.
///
/// A cab that pitches with the tunnel turns, as in MSFS, about the tunnel's
/// tilted vertical, its orientation MSFS's (no kink at its junction with
/// the tunnel, MSFS's roll): turned r, its docking point, d ahead of its
/// pivot, comes nearer the joint's line and stands higher by
/// d (1 - cos r) sin tau (tau the tunnel's whole tilt, the bend with the
/// sim's pitch), which the chain takes back. Its pivot then stands off the
/// tunnel's end by the chain's vertical: (d - a_h + 1.27 - 2.8 cos r) sin p
/// less d (1 - cos r) sin tau, and less f(L) sin p and B (1 - cos p) where
/// the tunnel bends much. Measured on Heathrow's Jetway1 at 22 m (bent 1.2
/// degrees) and 5 degrees of pitch: 4 cm up in line, 3 cm up turned 30
/// degrees, 2 cm down turned 60, 9 cm down turned 90; on the tallest
/// installed jetways, bent about 14 degrees, about half a metre down turned
/// 60 degrees. A level cab's pivot stands off it by
/// (1.27 - a_h - 2.8 cos r) sin p, less f(L) sin p and B (1 - cos p).
///
/// The cab part turns by [`CAB_TURN_KEYS`], as the chain's own turns do, so
/// where it alone rides right on the chain's place (on a level cab's level
/// turn, or first on any other cab's node) the chain's last turn back and
/// the cab part cancel and merge (see [`sims_point_chain`]): the chain then
/// comes in two pieces, one before the cab part and one after it. The level cab's
/// chain rides on its level turn; any other cab's is its node's first
/// parts, from where the node's first part rode (on the tunnel's frame,
/// ahead of any turn about the vertical: a cross slide's turn back, where
/// the chain is not merged). What rode where a piece of it now rides, from
/// the cab node or below it, rides on that piece's last part.
fn add_sims_point_chain(rigged: &mut Vec<(usize, RigPart)>, nodes: &[Value], parent: &HashMap<usize, usize>, spot: &ChainSpot) {
    const ACROSS: [f32; 3] = [-1.0, 0.0, 0.0];
    let ChainSpot { cab, pitch, dock, level, rest, tunnel: (sin_a, cos_a), bends } = *spot;
    // A cab on the pitch node itself has no frame pitched with the tunnel
    // to start in (none installed).
    if cab == pitch {
        return;
    }
    let hinge = world_position(nodes, parent, pitch);
    let (point, joint, dock_at) = (
        world_position(nodes, parent, if level { cab } else { dock }),
        world_position(nodes, parent, cab),
        world_position(nodes, parent, dock),
    );
    // The point's distance down the tunnel from the hinge and its height
    // above it, at rest; `short` is k in the formulas, how far short of the
    // parked length the point stands out from the hinge.
    let (along, above) = ((point[0] - hinge[0]) * sin_a + (point[2] - hinge[2]) * cos_a, point[1] - hinge[1]);
    let short = rest - along;
    let bend = bends.iter().find(|(dataref, _)| *dataref == JW_EXTENSION).map(|(_, keys)| keys.as_slice());
    let height = match bend {
        Some(_) => LAMINAR_CAB_FLOOR_M - (dock_at[1] - point[1]),
        None => point[1],
    };
    let lift: Vec<(f32, f32)> = (-10..=10)
        .map(|p: i32| {
            let (sin_p, cos_p) = f64::from(p).to_radians().sin_cos();
            (p as f32, ((SIM_PIVOT_BACK_M - short) * sin_p - (hinge[1] - height) * (1.0 - cos_p)) as f32 + 0.0)
        })
        .collect();
    // The point, L - k down the tunnel and `above` metres above the hinge,
    // turned far end down by t stands (L - k) cos t + above sin t out;
    // nothing is written for a lever that changes the height by under a
    // millimetre at 10 degrees.
    let by_length: Option<Vec<(f32, f32)>> = bend
        .map(|keys| {
            keys.iter()
                .map(|&(l, deg)| {
                    let (lever, t) = (f64::from(l) - short, -f64::from(deg).to_radians());
                    (l, (lever - (lever * t.cos() + above * t.sin())) as f32 + 0.0)
                })
                .collect::<Vec<_>>()
        })
        .filter(|keys| keys.iter().any(|&(_, f)| f64::from(f.abs()) * 10f64.to_radians().sin() >= 0.001));
    let below: Vec<usize> = std::iter::once(cab).chain(descendants(nodes, cab)).collect();
    let up = match level {
        true => rigged.iter().rposition(|(n, p)| *n == cab && p.dataref == JW_PITCH && p.axis == ACROSS && !p.slides),
        false => match rigged.iter().position(|(n, _)| *n == cab) {
            Some(first) => rigged[first].1.parent,
            None => {
                let (mut at, mut found) = (parent.get(&cab).copied(), None);
                for _ in 0..64 {
                    let Some(n) = at.filter(|_| found.is_none()) else { break };
                    found = rigged.iter().rposition(|(m, _)| *m == n);
                    at = parent.get(&n).copied();
                }
                found
            }
        },
    };
    let Some(up) = up else { return };
    let riding = |rigged: &[(usize, RigPart)], up: usize| -> Vec<usize> {
        (0..rigged.len()).filter(|&j| rigged[j].1.parent == Some(up) && below.contains(&rigged[j].0)).collect()
    };
    let riders = riding(rigged, up);
    // The cab part, and whether it rides right where the chain goes, the
    // only part from the cab node or below that does, so the two merge.
    // Another rider there (a node the extension clip slides under the cab,
    // its part pushed before the cab part's) would ride on the head's last
    // part, T(o) on a cab that pitches with the tunnel, with no T(-o) after
    // it: then the chain is not merged.
    let cab_part = rigged.iter().position(|(n, p)| *n == cab && p.dataref == JW_CABIN && !p.slides && p.keys == CAB_TURN_KEYS);
    let merged = cab_part.is_some_and(|c| riders == [c]);
    // A cab that pitches with the tunnel and turns its docking point round
    // by its own part: the point's horizontal offset from the joint, in the
    // rig's axes (x across, z down the tunnel).
    let (dx, dz) = (dock_at[0] - joint[0], dock_at[2] - joint[2]);
    let offset = [dx * cos_a - dz * sin_a, dx * sin_a + dz * cos_a];
    let turned = (!level && cab_part.is_some()).then_some(offset).filter(|o| o[0].hypot(o[1]) >= 1e-3);
    let frame = if level { CabFrame::Level } else { CabFrame::Pitched { bends, turned } };
    let name = nodes.get(cab).and_then(|n| n["name"].as_str()).unwrap_or_default();
    let (head, tail) = sims_point_chain(name, lift, by_length, &frame, merged);
    let at = riders.iter().copied().min().unwrap_or(up + 1);
    let n = head.len();
    splice_chain(rigged, at, up, cab, head, &riders);
    // A merged cab part rode on `up`, so it was one of the riders and moved
    // up by the head's length.
    if let (false, Some(c)) = (tail.is_empty(), cab_part.filter(|_| merged)) {
        let c = c + n;
        let riders = riding(rigged, c);
        let at = riders.iter().copied().min().unwrap_or(c + 1);
        splice_chain(rigged, at, c, cab, tail, &riders);
    }
}

/// The frame a cab node's sim's-point chain starts in (see
/// [`sims_point_chain`]).
enum CabFrame<'a> {
    /// Level: a level cab's chain, riding on its level turn.
    Level,
    /// Pitched with the tunnel, by the sim's pitch and `bends` (each turn
    /// about the pitch part's axis on the pitch node, by its dataref and
    /// keys): any other cab's; `turned`, when its cab part turns it by the
    /// sim's cab rotation with its docking point off its pivot, the point's
    /// horizontal offset (x across, z down the tunnel, in the rig's axes).
    Pitched { bends: &'a [(&'static str, Vec<(f32, f32)>)], turned: Option<[f64; 2]> },
}

/// The sim's-point chain on the cab node `node`, outermost first, each part
/// riding on the one before, as the piece before the cab part and the piece
/// after it (empty unless `merged`): turns that cancel in pairs and slides
/// between them, which move the cab without turning it by products of
/// datarefs no single OBJ8 table can hold (see [`add_sims_point_chain`] for
/// what it carries where). R_r turns about +Y by the sim's cab rotation
/// over its whole range ([`CAB_TURN_KEYS`], the cab part's own), T(v)
/// slides by a constant v (x across, z down the tunnel; keyed by the cab
/// rotation), R_p turns by the sim's pitch ([`TUNNEL_PITCH_KEYS`]), F(L)
/// slides f(L) down the tunnel keyed by `jw_tunnel_extension` (`by_length`,
/// when the tunnel bends), S(p) slides s(p) up (`lift`); a turn or slide
/// with a minus sign is the same keys negated, and R_r T(v) R_-r is N(v),
/// the slide v turned by r. Inside a frame pitched by p, N(2.8 z) with F,
/// then in the level frame their mirror N(-2.8 z) with -F, move the cab by
/// (R_p - I) (R_r (0, 0, 2.8) + (0, 0, f)): (2.8 cos r + f) sin p down,
/// nothing across, (2.8 cos r + f)(cos p - 1) along the tunnel (under 7 cm;
/// 4 cm at 10 degrees for the 2.8, 6 cm with the bends of the tallest
/// jetways). Each turn's keys are straight lines in
/// its dataref, so cos r sin p is exact at every r and p.
///
/// A level frame ([`CabFrame::Level`]): S(p), R_p, N(2.8 z), F, R_-p,
/// N(-2.8 z), -F (9 parts, 11 with F). Merged with the cab part, which is
/// R_r itself, N(-2.8 z) moves past -F (both are slides in the level frame)
/// and its R_-r cancels the cab part's turn: S(p), R_p, N(2.8 z), F, R_-p,
/// -F before the cab part, T(-2.8 z) after it (7 parts, 9 with F).
///
/// A frame pitched with the tunnel by tau: the bends undone (R_-b) to the
/// frame pitched by p alone, N(2.8 z), F, R_-p, S(p), N(-2.8 z), -F, R_p
/// and the bends again (9 parts, 11 with F, and two per bend). A cab turned
/// by its own part about the tunnel's tilted vertical, its docking point o
/// off its pivot, also gets T(o) N(-o) in the pitched frame and N(o) T(-o)
/// in the level frame, merged with N(-2.8 z) into N(o - 2.8 z) T(-o): they
/// move the cab by (R_tau - I)(I - R_r) o, nothing across, down by what its
/// turn raises the point, d (1 - cos r) sin tau for a point straight ahead.
/// Unmerged, T(o) N(-o) comes first (5 parts more). Merged, it moves to the
/// end, after the bends again (it is a slide in the pitched frame and the
/// rest nets a slide there too), where its R_-r cancels the cab part's
/// turn: T(o) before the cab part and T(-o) after it, so the cab turns
/// about the vertical through its docking point and the level frame's
/// N(o - 2.8 z) T(-o) carries it back (3 parts more than without o). None
/// of the turns is clamped by a joint's limits: they cancel in pairs.
fn sims_point_chain(node: &str, lift: Vec<(f32, f32)>, by_length: Option<Vec<(f32, f32)>>, frame: &CabFrame, merged: bool) -> (Vec<RigPart>, Vec<RigPart>) {
    const UP: [f32; 3] = [0.0, 1.0, 0.0];
    const ACROSS: [f32; 3] = [-1.0, 0.0, 0.0];
    const DOWN_THE_TUNNEL: [f32; 3] = [0.0, 0.0, 1.0];
    let part = |dataref: &'static str, axis: [f32; 3], slides: bool, keys: Vec<(f32, f32)>| RigPart {
        node: node.to_string(),
        parent: None,
        dataref,
        axis,
        slides,
        keys,
    };
    let turn = |dataref: &'static str, axis: [f32; 3], keys: &[(f32, f32)]| part(dataref, axis, false, keys.to_vec());
    let back = |dataref: &'static str, axis: [f32; 3], keys: &[(f32, f32)]| part(dataref, axis, false, keys.iter().map(|&(v, d)| (v, -d + 0.0)).collect());
    // T(v): a constant slide by v, along the unit axis down the tunnel's
    // side of v (signed length), none for a vector under a micrometre.
    let shift = |v: [f64; 2]| {
        let length = v[0].hypot(v[1]);
        let sign = if v[1] < 0.0 || (v[1] == 0.0 && v[0] < 0.0) { -1.0 } else { 1.0 };
        (length >= 1e-6).then(|| {
            let by = (sign * length) as f32;
            part(JW_CABIN, [(sign * v[0] / length) as f32 + 0.0, 0.0, (sign * v[1] / length) as f32 + 0.0], true, vec![(-90.0, by), (30.0, by)])
        })
    };
    // N(v) = R_r T(v) R_-r: the slide v turned by the sim's cab rotation.
    let nest = |v: [f64; 2]| match shift(v) {
        Some(slide) => vec![turn(JW_CABIN, UP, &CAB_TURN_KEYS), slide, back(JW_CABIN, UP, &CAB_TURN_KEYS)],
        None => Vec::new(),
    };
    // F(L), or -F(L).
    let lever = |sign: f32| by_length.as_ref().map(|keys| part(JW_EXTENSION, DOWN_THE_TUNNEL, true, keys.iter().map(|&(l, f)| (l, sign * f + 0.0)).collect()));
    let ahead = [0.0, SIM_DOCK_AHEAD_M];
    let lift = part(JW_PITCH, UP, true, lift);
    let (mut chain, mut tail) = (Vec::new(), Vec::new());
    match frame {
        CabFrame::Level => {
            chain.push(lift);
            chain.push(turn(JW_PITCH, ACROSS, &TUNNEL_PITCH_KEYS));
            chain.extend(nest(ahead));
            chain.extend(lever(1.0));
            chain.push(back(JW_PITCH, ACROSS, &TUNNEL_PITCH_KEYS));
            match merged {
                true => {
                    chain.extend(lever(-1.0));
                    tail.extend(shift([0.0, -SIM_DOCK_AHEAD_M]));
                }
                false => {
                    chain.extend(nest([0.0, -SIM_DOCK_AHEAD_M]));
                    chain.extend(lever(-1.0));
                }
            }
        }
        CabFrame::Pitched { bends, turned } => {
            let o = turned.unwrap_or([0.0, 0.0]);
            if !merged {
                chain.extend(shift(o));
                chain.extend(nest([-o[0], -o[1]]));
            }
            chain.extend(bends.iter().map(|&(dataref, ref keys)| back(dataref, ACROSS, keys)));
            chain.extend(nest(ahead));
            chain.extend(lever(1.0));
            chain.push(back(JW_PITCH, ACROSS, &TUNNEL_PITCH_KEYS));
            chain.push(lift);
            chain.extend(nest([o[0], o[1] - SIM_DOCK_AHEAD_M]));
            chain.extend(shift([-o[0], -o[1]]));
            chain.extend(lever(-1.0));
            chain.push(turn(JW_PITCH, ACROSS, &TUNNEL_PITCH_KEYS));
            chain.extend(bends.iter().map(|&(dataref, ref keys)| turn(dataref, ACROSS, keys)));
            if merged {
                chain.extend(shift(o));
                tail.extend(shift([-o[0], -o[1]]));
            }
        }
    }
    (chain, tail)
}

/// A SimObject jetway model's files: its levels of detail (file, minSize),
/// most detailed first, its rig, and the stem of its first level's file.
#[derive(Debug, Clone)]
pub struct JetwayFiles {
    pub folder: PathBuf,
    pub lods: Vec<(PathBuf, Option<f32>)>,
    pub rig: Rig,
    pub stem: String,
}

/// Geometry and travel limits written into the SAM scenery jetway description.
/// Distances are metres and angles are degrees, as SAM expects them.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SamJetwayMetrics {
    pub height: f32,
    pub wheel_pos: f32,
    pub cabin_pos: f32,
    pub cabin_length: f32,
    pub wheel_diameter: f32,
    pub wheel_distance: f32,
    pub min_rot1: f32,
    pub max_rot1: f32,
    pub min_rot2: f32,
    pub max_rot2: f32,
    pub min_rot3: f32,
    pub max_rot3: f32,
    pub min_extent: f32,
    pub max_extent: f32,
    pub stair_pos: f32,
    pub stair_length: f32,
}

/// The files of the jetway model in a SimObject model folder, with its rig
/// read from its first level; `None` when the folder has none (see
/// [`read_rig`]).
/// What the rig left out is logged as a warning naming the folder.
pub fn jetway_files(dir: &Path) -> Option<JetwayFiles> {
    let mut notes = Vec::new();
    let files = jetway_files_noting(dir, &mut notes);
    for note in notes {
        tracing::warn!("jetway model {}: {note}", dir.display());
    }
    if files.as_ref().is_some_and(|f| never_swings(&f.rig)) {
        tracing::info!(
            "jetway model {}: fixed bridge (its heading is locked in MSFS): it never swings; its end section extends toward the door",
            dir.display()
        );
    }
    files
}

/// Whether `rig` is a fixed bridge's (see [`read_rig_noting`]): its base
/// part turns by nothing at every key.
fn never_swings(rig: &Rig) -> bool {
    rig.parts.first().is_some_and(|p| p.dataref == JW_BASE && p.keys.iter().all(|k| k.1 == 0.0))
}

/// [`jetway_files`], adding what the rig left out to `notes` (see
/// [`read_rig_noting`]).
fn jetway_files_noting(dir: &Path, notes: &mut Vec<String>) -> Option<JetwayFiles> {
    let xml = model_xml(dir)?;
    let xml = xml.trim_start_matches('\u{feff}');
    // Its levels read leniently, as its rig (see [`lenient_xml`]); the
    // shared reader stays strict for every other model: of the 46 installed
    // SimObject model XMLs that fail to parse (2026-10-12), 41 are no
    // jetways, among them Dusseldorf's trees, one node per season, and
    // snowdrifts that MSFS shows only in snow, by visibility code the
    // converter does not read.
    let info = crate::bgl::modellib::parse_model_info(&lenient_xml(xml));
    let first = info.lods.first()?;
    let bytes = std::fs::read(dir.join(&first.file)).ok()?;
    let gltf = gltf_json(&bytes)?;
    // The binary buffer, for the extension clip's keys (see `clip_slides`).
    let bin = gltf_bin(&bytes, &gltf, dir);
    // The bend keys of a fixed bridge are read here with the buffer, the
    // parked length its row takes from the read without it
    // (`measure_folder_noting`): they agree only while a fixed bridge's
    // bend does not depend on the buffer.
    let (rig, _) = read_rig_noting(xml, &gltf, bin.as_deref(), notes)?;
    Some(JetwayFiles {
        folder: dir.to_path_buf(),
        lods: info.lods.iter().map(|l| (dir.join(&l.file), l.min_size)).collect(),
        rig,
        stem: lod_stem(&first.file)?,
    })
}

/// Measure the geometry SAM needs from the same rest-pose glTF used to read
/// the moving rig. The wheel-ground-lock chain identifies the axle position;
/// mesh vertices under the cabin and wheel nodes give the cabin overhang and
/// wheel diameter, rather than borrowing dimensions from a stock jetway.
fn measure_sam_jetway_metrics(
    xml: &str,
    gltf: &Value,
    bin: Option<&[u8]>,
    spec: &JetwaySpec,
    rig: &Rig,
) -> SamJetwayMetrics {
    let nodes = gltf["nodes"].as_array().map(|nodes| nodes.as_slice()).unwrap_or(&[]);
    let parents = parent_map(nodes);
    let find = |name: &str| nodes.iter().position(|n| n["name"].as_str() == Some(name));
    let child_text = |node: roxmltree::Node<'_, '_>, tag: &str| {
        node.children().find(|c| c.has_tag_name(tag)).and_then(|c| c.text()).map(str::trim).map(str::to_string)
    };
    let xml_text = lenient_xml(xml);
    let parsed = roxmltree::Document::parse(&xml_text).ok();
    let chain = |name: &str| -> Option<(usize, usize)> {
        let chain = parsed.as_ref()?.descendants().find(|n| n.has_tag_name("IKChain") && n.attribute("Name") == Some(name))?;
        Some((find(&child_text(chain, "Start")?)?, find(&child_text(chain, "End")?)?))
    };
    let (root, cabin) = chain("IK_MainHandle").or_else(|| Some((find("SKEL_ROTUNDA")?, find("SKEL_CABIN")?))).unwrap_or((0, 0));
    let root_pos = nodes.get(root).map(|_| world_position(nodes, &parents, root)).unwrap_or([0.0; 3]);
    let cabin_pos = nodes.get(cabin).map(|_| world_position(nodes, &parents, cabin)).unwrap_or([0.0; 3]);
    let axis_len = (cabin_pos[0] - root_pos[0]).hypot(cabin_pos[2] - root_pos[2]).max(1e-6);
    let axis = [(cabin_pos[0] - root_pos[0]) / axis_len, (cabin_pos[2] - root_pos[2]) / axis_len];
    let lateral = [-axis[1], axis[0]];

    let bounds_for = |roots: &[usize], include: &dyn Fn(&str) -> bool| -> Option<([f64; 3], [f64; 3])> {
        let bin = bin?;
        let mut lo = [f64::INFINITY; 3];
        let mut hi = [f64::NEG_INFINITY; 3];
        let mut found = false;
        for &root_node in roots {
            for i in std::iter::once(root_node).chain(descendants(nodes, root_node)) {
                let name = nodes[i]["name"].as_str().unwrap_or("");
                if !include(name) || nodes[i]["mesh"].as_u64().is_none() { continue; }
                let mesh = &gltf["meshes"][nodes[i]["mesh"].as_u64()? as usize];
                let (pos, rot, scale) = posed_world(nodes, &parents, i, &HashMap::new());
                for primitive in mesh["primitives"].as_array().into_iter().flatten() {
                    let accessor = primitive["attributes"]["POSITION"].as_u64()? as usize;
                    for row in accessor_rows(gltf, bin, accessor, 3)? {
                        let local = [row[0] * scale[0], row[1] * scale[1], row[2] * scale[2]];
                        let rotated = rotate(rot, local);
                        let world = [pos[0] + rotated[0], pos[1] + rotated[1], pos[2] + rotated[2]];
                        for k in 0..3 { lo[k] = lo[k].min(world[k]); hi[k] = hi[k].max(world[k]); }
                        found = true;
                    }
                }
            }
        }
        found.then_some((lo, hi))
    };

    let wheel_start = chain("IK_WheelsGroundLock").map(|(start, _)| start);
    let wheel_pos = wheel_start.map(|i| {
        let p = world_position(nodes, &parents, i);
        (p[0] - root_pos[0]).hypot(p[2] - root_pos[2]) as f32
    }).filter(|v| v.is_finite() && *v > 0.1).unwrap_or(spec.rest_m * 0.65);

    let wheel_part_names: HashSet<&str> = rig.parts.iter()
        .filter(|part| part.dataref == JW_WHEEL)
        .map(|part| part.node.as_str())
        .collect();
    let wheel_roots: Vec<usize> = nodes.iter().enumerate().filter_map(|(i, n)| {
        let name = n["name"].as_str().unwrap_or("");
        let lower = name.to_ascii_lowercase();
        let named_wheel = (lower.contains("wheel") || lower.contains("tire") || lower.contains("tyre"))
            && !lower.contains("ctrl") && !lower.contains("control") && !lower.contains("orient") && !lower.contains("rotate");
        (named_wheel || wheel_part_names.contains(name)).then_some(i)
    }).collect();
    let wheel_bounds = bounds_for(&wheel_roots, &|_| true);
    let wheel_diameter = wheel_bounds.map(|(lo, hi)| {
        (hi[1] - lo[1]).clamp(0.05, 2.5) as f32
    }).unwrap_or(0.6);
    // SAM's wheel_distance is the lateral wheel offset from the tunnel
    // centreline (the lever arm used to calculate wheel roll while rotate1
    // turns), not the wheel's longitudinal position along the bridge.
    let wheel_distance = if wheel_roots.is_empty() {
        0.5
    } else {
        wheel_roots.iter().map(|&i| {
            let p = world_position(nodes, &parents, i);
            ((p[0] - root_pos[0]) * lateral[0] + (p[2] - root_pos[2]) * lateral[1]).abs()
        }).fold(0.0f64, f64::max).clamp(0.05, 3.0) as f32
    };
    if wheel_roots.is_empty() || wheel_bounds.is_none() {
        tracing::warn!("SAM jetway geometry: wheel mesh/pivot could not be identified by name or MSFS wheel animation; using conservative wheel dimensions");
    }
    if wheel_start.is_none() {
        tracing::warn!("SAM jetway geometry: IK_WheelsGroundLock is missing; wheel_pos uses a conservative fraction of the parked tunnel length");
    }

    // Project the whole axis-aligned mesh bounds onto the tunnel axis. Using
    // only the two opposite AABB corners underestimates a rotated cabin.
    let projected_bounds = |lo: [f64; 3], hi: [f64; 3], origin: [f64; 3]| {
        let min_x = if axis[0] >= 0.0 { lo[0] } else { hi[0] };
        let max_x = if axis[0] >= 0.0 { hi[0] } else { lo[0] };
        let min_z = if axis[1] >= 0.0 { lo[2] } else { hi[2] };
        let max_z = if axis[1] >= 0.0 { hi[2] } else { lo[2] };
        let min = (min_x - origin[0]) * axis[0] + (min_z - origin[2]) * axis[1];
        let max = (max_x - origin[0]) * axis[0] + (max_z - origin[2]) * axis[1];
        (min, max)
    };
    let cabin_bounds = bounds_for(&[cabin], &|_| true);
    let cabin_length = cabin_bounds.map(|(lo, hi)| {
        projected_bounds(lo, hi, cabin_pos).1.max(0.5).clamp(0.5, 8.0) as f32
    }).unwrap_or_else(|| {
        tracing::warn!("SAM jetway geometry: cabin mesh bounds are unavailable; using a 2.8 m cabin overhang estimate");
        2.8
    });

    let stair_roots: Vec<usize> = nodes.iter().enumerate().filter_map(|(i, n)| {
        let name = n["name"].as_str()?.to_ascii_lowercase();
        (name.contains("stair") && n["mesh"].is_number()).then_some(i)
    }).collect();
    let stair_bounds = bounds_for(&stair_roots, &|name| name.to_ascii_lowercase().contains("stair"));
    let (stair_pos, stair_length) = stair_bounds.map(|(lo, hi)| {
        let (near, far) = projected_bounds(lo, hi, root_pos);
        let near = near.max(0.0);
        let far = far.max(near);
        (near as f32, (far - near).max(0.0) as f32)
    }).unwrap_or((0.0, 0.0));

    let range = |dataref: &str, fallback: (f32, f32)| {
        let values: Vec<f32> = rig.parts.iter().filter(|part| part.dataref == dataref)
            .flat_map(|part| part.keys.iter().map(|key| key.0))
            .filter(|value| value.is_finite()).collect();
        if values.is_empty() { fallback } else {
            let min = values.iter().copied().fold(f32::INFINITY, f32::min);
            let max = values.iter().copied().fold(f32::NEG_INFINITY, f32::max);
            (min, max)
        }
    };
    let (min_rot1, max_rot1) = if spec.fixed_bridge { (0.0, 0.0) } else { range(JW_BASE, (-60.0, 60.0)) };
    let (min_rot2, max_rot2) = range(JW_CABIN, (0.0, 0.0));
    let (min_rot3_raw, max_rot3_raw) = range(JW_PITCH, (-6.0, 6.0));
    let (min_rot3, max_rot3) = (min_rot3_raw.clamp(-6.0, 6.0), max_rot3_raw.clamp(-6.0, 6.0));
    // SAM's `extent` is measured from the minimum tunnel length (`cabinPos`),
    // not from the source model's parked/rest length. That keeps the SAM
    // control range non-negative and matches the plugin's XzToSamDref logic.
    let extent_origin = spec.reach_m.0;
    let min_extent = 0.0;
    let max_extent = (spec.reach_m.1 - extent_origin).max(0.0);

    SamJetwayMetrics {
        height: root_pos[1].max(0.0) as f32,
        wheel_pos,
        cabin_pos: extent_origin,
        cabin_length,
        wheel_diameter,
        wheel_distance,
        min_rot1,
        max_rot1,
        min_rot2,
        max_rot2,
        min_rot3,
        max_rot3,
        min_extent,
        max_extent,
        stair_pos,
        stair_length,
    }
}

/// Measure the extra geometry and movement limits required only by the SAM3
/// backend. Kept separate from `jetway_files`: selecting native X-Plane
/// jetways therefore follows the pre-SAM model-discovery and export path and
/// cannot fail because an optional SAM measurement was unavailable.
pub fn sam_jetway_data(dir: &Path) -> Option<(JetwaySpec, SamJetwayMetrics)> {
    let xml = model_xml(dir)?;
    let xml = xml.trim_start_matches('\u{feff}');
    let info = crate::bgl::modellib::parse_model_info(&lenient_xml(xml));
    let first = info.lods.first()?;
    let bytes = std::fs::read(dir.join(&first.file)).ok()?;
    let gltf = gltf_json(&bytes)?;
    let bin = gltf_bin(&bytes, &gltf, dir);
    let (rig, _) = read_rig_noting(xml, &gltf, bin.as_deref(), &mut Vec::new())?;
    let (rest_m, reach_m, angle_deg) = measure(xml, &gltf)?;
    let folder_name = dir.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let (glass, second_design) = looks(folder_name.trim_start_matches("model."));
    let spec = JetwaySpec {
        rest_m,
        reach_m,
        angle_deg,
        glass,
        second_design,
        fixed_bridge: rig.fixed_bridge,
    };
    let metrics = measure_sam_jetway_metrics(xml, &gltf, bin.as_deref(), &spec, &rig);
    Some((spec, metrics))
}

/// The one binary buffer of a glTF file's `bytes` (`json` its document): a
/// GLB's own chunk, or the file its `uri` names in `dir`.
fn gltf_bin(bytes: &[u8], json: &Value, dir: &Path) -> Option<Vec<u8>> {
    if bytes.starts_with(b"glTF") {
        let len = u32::from_le_bytes(bytes.get(12..16)?.try_into().ok()?) as usize;
        let at = 20 + len;
        let bin_len = u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?) as usize;
        return bytes.get(at + 8..at + 8 + bin_len).map(<[u8]>::to_vec);
    }
    std::fs::read(dir.join(json["buffers"][0]["uri"].as_str()?)).ok()
}

/// Level `level` of a jetway model, loaded with its rig (see
/// [`load_glb_rigged`]).
pub fn load_level(files: &JetwayFiles, level: usize) -> Result<Model, String> {
    let (path, _) = files.lods.get(level).ok_or_else(|| format!("no level {level}"))?;
    let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let glb = if bytes.starts_with(b"glTF") {
        bytes
    } else {
        gltf_to_glb(&bytes, path.parent().unwrap_or(Path::new(".")))?
    };
    load_glb_rigged(&glb, &files.rig).map_err(|e| e.to_string())
}

/// A `.gltf` file with one external buffer as GLB bytes, the buffer read
/// from the folder `dir` beside it: the model loaders read GLB only, and
/// SimObject models on disk are `.gltf` and `.bin`.
pub fn gltf_to_glb(gltf: &[u8], dir: &Path) -> Result<Vec<u8>, String> {
    let mut json: Value =
        serde_json::from_slice(gltf.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(gltf)).map_err(|e| e.to_string())?;
    let buffers = json["buffers"].as_array().map_or(0, Vec::len);
    if buffers != 1 {
        return Err(format!("{buffers} buffers; one is read"));
    }
    let uri = json["buffers"][0]["uri"].as_str().ok_or("its buffer names no file")?.to_string();
    let bin = std::fs::read(dir.join(&uri)).map_err(|e| format!("{uri}: {e}"))?;
    if let Some(b) = json["buffers"][0].as_object_mut() {
        b.remove("uri");
    }
    Ok(pack_glb(&json, &bin))
}

/// GLB bytes of a glTF document and its one binary buffer.
pub fn pack_glb(json: &Value, bin: &[u8]) -> Vec<u8> {
    let mut js = json.to_string().into_bytes();
    while js.len() % 4 != 0 {
        js.push(b' ');
    }
    let mut bn = bin.to_vec();
    while bn.len() % 4 != 0 {
        bn.push(0);
    }
    let total = 12 + 8 + js.len() + 8 + bn.len();
    let mut glb = Vec::with_capacity(total);
    glb.extend_from_slice(b"glTF");
    glb.extend_from_slice(&2u32.to_le_bytes());
    glb.extend_from_slice(&(total as u32).to_le_bytes());
    glb.extend_from_slice(&(js.len() as u32).to_le_bytes());
    glb.extend_from_slice(b"JSON");
    glb.extend_from_slice(&js);
    glb.extend_from_slice(&(bn.len() as u32).to_le_bytes());
    glb.extend_from_slice(b"BIN\0");
    glb.extend_from_slice(&bn);
    glb
}

/// What the object pass wrote for one custom jetway model.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct JetwayObjects {
    /// The SimObject model folder.
    pub folder: PathBuf,
    /// Its object path (`objects/<stem>.obj`): one object, its texture sets
    /// packed into one atlas (see `texture::atlas`); none when the model
    /// draws nothing.
    pub objects: Vec<String>,
    /// The near level's triangles.
    pub triangles: usize,
    /// The atlas sheets' side in pixels, 0 without one.
    pub atlas_side: u32,
    /// The texture sets packed into the atlas.
    pub sets: usize,
    /// The near level's triangles whose texture spans more than one repeat,
    /// squashed into one on the atlas (see `texture::atlas::remap`).
    pub squashed: usize,
}

/// Whether any jetway record carries a model of its own to write (see
/// [`JetwayArt`]).
pub fn has_art(airports: &[Airport]) -> bool {
    airports.iter().flat_map(|a| &a.parkings).flat_map(|p| &p.jetways).any(|j| j.art.is_some())
}

/// Hand the object written for each jetway model to its records. X-Plane
/// draws one `1501` object per `1500` row and docks each `1500` row on its
/// own (seen at Heathrow, 2026-10-03), so a model is one object, its texture
/// sets on one atlas, under one row. Returns the conversion notes: per
/// model its object, atlas and squashed triangles.
pub fn name_objects(airports: &mut [Airport], written: &[JetwayObjects]) -> Vec<String> {
    for j in airports.iter_mut().flat_map(|a| &mut a.parkings).flat_map(|p| &mut p.jetways) {
        let Some(art) = j.art.as_mut() else { continue };
        if let Some(w) = written.iter().find(|w| w.folder == art.folder) {
            art.objects = w.objects.clone();
        }
    }
    written
        .iter()
        .map(|w| {
            let n = w.objects.len();
            format!(
                "jetway model {}: {n} object{}, atlas {s}×{s} from {} texture sets, {} triangles squashed",
                w.folder.display(),
                if n == 1 { "" } else { "s" },
                w.sets,
                w.squashed,
                s = w.atlas_side
            )
        })
        .collect()
}

/// Whether every local OBJ named by a jetway record was actually written to
/// this scenery pack. `JetwayArt::objects` is populated from the object pass,
/// but checking the files here prevents an incomplete/failed object write from
/// leaving an apt.dat 1500 fallback with no matching SAM3 custom instance.
fn sam_objects_exist(scenery_dir: &Path, objects: &[String]) -> bool {
    use std::path::Component;
    !objects.is_empty() && objects.iter().all(|object| {
        let relative = Path::new(object);
        if relative.is_absolute()
            || !matches!(relative.components().next(), Some(Component::Normal(first)) if first.to_str() == Some("objects"))
            || relative.components().any(|part| matches!(part, Component::ParentDir | Component::RootDir | Component::Prefix(_)))
        {
            return false;
        }
        scenery_dir.join(relative).is_file()
    })
}

/// Remove apt.dat jetway placements that cannot be represented by the selected
/// SAM3 backend. This is deliberately applied after the object pass has named
/// its exported OBJ: otherwise `convert::ramps` falls back to a generic native
/// XP12 `1500` row for an unmeasured MSFS rig, even though SAM3 was selected.
/// The criteria match `write_sam_xml`: a measured spec, readable SAM rig/model,
/// and every referenced local OBJ actually present in the scenery pack.
pub fn suppress_unexportable_sam_jetways(airports: &mut [Airport], scenery_dir: &Path) -> usize {
    let mut model_status: HashMap<PathBuf, bool> = HashMap::new();
    let mut suppressed = 0usize;
    for jetway in airports.iter_mut().flat_map(|a| &mut a.parkings).flat_map(|p| &mut p.jetways) {
        if jetway.base.is_none() {
            continue;
        }
        let exportable = match (jetway.spec, jetway.art.as_ref()) {
            (Some(_), Some(art)) if sam_objects_exist(scenery_dir, &art.objects) => {
                *model_status
                    .entry(art.folder.clone())
                    .or_insert_with(|| sam_jetway_data(&art.folder).is_some())
            }
            _ => false,
        };
        if !exportable {
            jetway.base = None;
            suppressed += 1;
        }
    }
    suppressed
}

/// SAM3 cannot work in layout-only mode because its custom OBJ and SAM.xml are
/// written by the object pass. Suppress every jetway row rather than silently
/// writing the native X-Plane fallback when `--no-objects` or `--merge` is set.
pub fn suppress_all_jetways(airports: &mut [Airport]) -> usize {
    let mut suppressed = 0usize;
    for jetway in airports.iter_mut().flat_map(|a| &mut a.parkings).flat_map(|p| &mut p.jetways) {
        if jetway.base.take().is_some() {
            suppressed += 1;
        }
    }
    suppressed
}

/// Retarget the already reconstructed MSFS jetway rig from Laminar's native
/// 1500/1501 jetway animation variables to Stairport SAM's custom-jetway API.
/// MSFS extension keys are absolute rotunda-to-cabin lengths; SAM's `extent`
/// is measured from `cabinPos`, the minimum tunnel length. Shift the input
/// key values by that same minimum while keeping every authored displacement.
pub fn adapt_model_for_sam(model: &mut Model, spec: &JetwaySpec) {
    const SAM_ROTATE1: &str = "sam/jetway/rotate1";
    const SAM_ROTATE2: &str = "sam/jetway/rotate2";
    const SAM_ROTATE3: &str = "sam/jetway/rotate3";
    const SAM_EXTENT: &str = "sam/jetway/extent";
    const SAM_WHEELS: &str = "sam/jetway/wheels";
    const SAM_WHEEL_STEER: &str = "sam/jetway/wheelrotatec";
    const SAM_WHEEL_ROLL_LEFT: &str = "sam/jetway/wheelrotatel";

    // SAM controls are authored for the actual bridge hierarchy, not as a
    // renamed copy of Laminar's native jetway solver. In particular SAM's
    // pitch sign is opposite to the reconstructed Laminar pitch, and its
    // extension axis runs out along model -Z. Resolve the native rotate3 key
    // domain once for every pitch-driven part so every animation channel uses
    // the same mapping as the min/max range written to SAM.xml.
    let (pitch_key_min, pitch_key_max) = model.parts.iter()
        .filter(|part| part.dataref == Some(JW_PITCH))
        .flat_map(|part| {
            part.turn.iter().map(|(value, _)| *value)
                .chain(part.slide.iter().map(|(value, _)| *value))
        })
        .filter(|value| value.is_finite())
        .fold((f32::INFINITY, f32::NEG_INFINITY), |(lo, hi), value| {
            (lo.min(value), hi.max(value))
        });
    let map_pitch_key = |value: f32| {
        if pitch_key_min.is_finite() && pitch_key_max.is_finite() {
            let target_min = pitch_key_min.clamp(-6.0, 6.0);
            let target_max = pitch_key_max.clamp(-6.0, 6.0);
            let source_span = pitch_key_max - pitch_key_min;
            if source_span.abs() > 1e-5 {
                target_min + (value - pitch_key_min) * ((target_max - target_min) / source_span)
            } else {
                target_min
            }
        } else {
            value.clamp(-6.0, 6.0)
        }
    };
    for part in &mut model.parts {
        match part.dataref {
            Some(JW_BASE) => part.dataref = Some(SAM_ROTATE1),
            Some(JW_CABIN) => part.dataref = Some(SAM_ROTATE2),
            Some(JW_PITCH) => {
                part.dataref = Some(SAM_ROTATE3);
                // SAM's rotate3 control is limited to [-6, 6]. Map the full
                // native driver domain to the same clamped interval declared
                // in SAM.xml; scale authored turn angles only when they exceed
                // the six-degree range. Slide geometry itself remains unchanged.
                let max_angle = part.turn.iter().map(|(_, angle)| angle.abs())
                    .filter(|angle| angle.is_finite())
                    .fold(0.0f32, f32::max);
                let angle_scale = if max_angle > 6.0 { 6.0 / max_angle } else { 1.0 };
                for (value, angle) in &mut part.turn {
                    *value = map_pitch_key(*value);
                    *angle = -*angle * angle_scale;
                }
                for (value, position) in &mut part.slide {
                    *value = map_pitch_key(*value);
                    position[1] = 2.0 * part.pivot[1] - position[1];
                }
                part.turn.sort_by(|a, b| a.0.total_cmp(&b.0));
                part.slide.sort_by(|a, b| a.0.total_cmp(&b.0));
                part.turn.dedup_by(|a, b| (a.0 - b.0).abs() < 1e-5);
                part.slide.dedup_by(|a, b| (a.0 - b.0).abs() < 1e-5);
            }
            Some(JW_EXTENSION) => {
                part.dataref = Some(SAM_EXTENT);
                let extent_origin = spec.reach_m.0;
                for (value, position) in &mut part.slide {
                    *value -= extent_origin;
                    // The MSFS rig is reconstructed in +Z; SAM's extent
                    // animation translates the telescoping sections along -Z.
                    position[2] = 2.0 * part.pivot[2] - position[2];
                }
                for (value, _) in &mut part.turn { *value -= extent_origin; }
                part.turn.sort_by(|a, b| a.0.total_cmp(&b.0));
                part.slide.sort_by(|a, b| a.0.total_cmp(&b.0));
                part.turn.dedup_by(|a, b| (a.0 - b.0).abs() < 1e-5);
                part.slide.dedup_by(|a, b| (a.0 - b.0).abs() < 1e-5);
            }
            Some(JW_BOGIE_ELEVATION) => part.dataref = Some(SAM_WHEELS),
            Some(JW_BOGIE_ROTATION) => part.dataref = Some(SAM_WHEEL_STEER),
            Some(JW_WHEEL) => {
                part.dataref = Some(SAM_WHEEL_ROLL_LEFT);
                // The sample SAM rig rolls its wheels around +X.
                part.axis = [-part.axis[0], -part.axis[1], -part.axis[2]];
            }
            _ => {}
        }
    }
}


fn xml_escape(value: &str) -> String {
    value.replace('&', "&amp;").replace('"', "&quot;").replace('<', "&lt;").replace('>', "&gt;").replace('\'', "&apos;")
}

fn sam_model_id(folder: &Path) -> String {
    // Stable FNV-1a identifier: safe for XML IDs and repeatable between runs.
    let mut hash = 0xcbf29ce484222325u64;
    for byte in folder.to_string_lossy().bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("msfs2xp_{hash:016x}")
}

/// Write the SAM3 scenery configuration next to the airport's apt.dat and OBJ
/// files. Each distinct exported SimObject contributes one measured model
/// description; each placed custom jetway contributes one instance at the
/// same rotunda coordinate and heading as its local OBJ placement in the DSF.
pub fn write_sam_xml(airports: &[Airport], scenery_dir: &Path, scenery_name: &str) -> anyhow::Result<usize> {
    use std::collections::BTreeMap;
    let mut instances = Vec::new();
    let mut descriptions: BTreeMap<String, (String, SamJetwayMetrics)> = BTreeMap::new();
    let mut placed_jetways = 0usize;
    for airport in airports {
        for parking in &airport.parkings {
            for (index, jetway) in parking.jetways.iter().enumerate() {
                let Some((base, placed_heading)) = jetway.base else { continue };
                placed_jetways += 1;
                let (Some(spec), Some(art)) = (jetway.spec, jetway.art.as_ref()) else { continue };
                if !sam_objects_exist(scenery_dir, &art.objects) { continue; }
                let id = sam_model_id(&art.folder);
                let metrics = if let Some((_, metrics)) = descriptions.get(&id) {
                    *metrics
                } else {
                    let Some((_, metrics)) = sam_jetway_data(&art.folder) else { continue };
                    let model_name = art.folder.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| "MSFS jetway".to_string());
                    descriptions.insert(id, (model_name, metrics));
                    metrics
                };
                let heading = (placed_heading - spec.angle_deg).rem_euclid(360.0);
                let position = crate::convert::ramps::rotunda_position(base, placed_heading, art.rotunda);
                // SAM places a local OBJ, not an X-Plane 1500 facade. Keep
                // its initial pose at the source model's own rest length,
                // clamped only to the physical range measured from its rig;
                // native apt.dat tunnel-size bands must not affect SAM's
                // direct-OBJ branch.
                let parked_length = spec.rest_m.clamp(spec.reach_m.0, spec.reach_m.1);
                // SAM measures extent from the shortest tunnel length in
                // cabinPos, not from the source model's parked length.
                let initial_extent = parked_length - spec.reach_m.0;
                instances.push((
                    format!("{} {} {}", airport.icao, parking.name, index + 1),
                    position.lat,
                    position.lon,
                    heading,
                    metrics,
                    initial_extent,
                ));
            }
        }
    }
    if placed_jetways > instances.len() {
        tracing::warn!(
            "SAM export: {} of {} placed MSFS jetway instance(s) could not be converted to custom SAM jetways because a measured rig and written OBJ were not both available",
            placed_jetways - instances.len(),
            placed_jetways,
        );
    }
    if instances.is_empty() {
        // A second conversion of the same output folder must not leave a
        // stale SAM definition from an earlier package revision.
        let stale = scenery_dir.join("SAM.xml");
        if stale.exists() {
            std::fs::remove_file(stale)?;
        }
        return Ok(0);
    }
    let mut xml = String::new();
    xml.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    xml.push_str(&format!("<scenery name=\"{}\" locked=\"true\">\n", xml_escape(scenery_name)));
    // SAM3's scenery-level SAM.xml uses the legacy <sets>/<set> schema.
    // The newer <jetwayDescriptions> spelling belongs to openSAM's
    // opensam.xml conversion format, so do not emit it here.
    xml.push_str("  <sets>\n");
    for (id, (name, m)) in &descriptions {
        xml.push_str(&format!(
            "    <set id=\"{}\" name=\"{}\" height=\"{:.3}\" wheelPos=\"{:.3}\" cabinPos=\"{:.3}\" cabinLength=\"{:.3}\" wheelDiameter=\"{:.3}\" wheelDistance=\"{:.3}\" minRot2=\"{:.3}\" maxRot2=\"{:.3}\" minRot3=\"{:.3}\" maxRot3=\"{:.3}\" minExtent=\"{:.3}\" maxExtent=\"{:.3}\" stairPos=\"{:.3}\" stairLength=\"{:.3}\"/>\n",
            xml_escape(id), xml_escape(name), m.height, m.wheel_pos, m.cabin_pos, m.cabin_length,
            m.wheel_diameter, m.wheel_distance, m.min_rot2, m.max_rot2, m.min_rot3, m.max_rot3,
            m.min_extent, m.max_extent, m.stair_pos, m.stair_length,
        ));
    }
    xml.push_str("  </sets>\n  <jetways>\n");
    for (name, lat, lon, heading, m, initial_extent) in &instances {
        // `libraryInstance=false` makes SAM bind this local model to the
        // matching custom OBJ placed directly in the airport's DSF.
        xml.push_str(&format!(
            "    <jetway libraryInstance=\"false\" name=\"{}\" latitude=\"{:.8}\" longitude=\"{:.8}\" heading=\"{:.3}\" height=\"{:.3}\" wheelPos=\"{:.3}\" cabinPos=\"{:.3}\" cabinLength=\"{:.3}\" wheelDiameter=\"{:.3}\" wheelDistance=\"{:.3}\" minRot1=\"{:.3}\" maxRot1=\"{:.3}\" minRot2=\"{:.3}\" maxRot2=\"{:.3}\" minRot3=\"{:.3}\" maxRot3=\"{:.3}\" minExtent=\"{:.3}\" maxExtent=\"{:.3}\" initialRot1=\"0\" initialRot2=\"0\" initialRot3=\"0\" initialExtent=\"{:.3}\" stairPos=\"{:.3}\" stairLength=\"{:.3}\" />\n",
            xml_escape(name), lat, lon, heading, m.height, m.wheel_pos, m.cabin_pos, m.cabin_length,
            m.wheel_diameter, m.wheel_distance, m.min_rot1, m.max_rot1, m.min_rot2, m.max_rot2,
            m.min_rot3, m.max_rot3, m.min_extent, m.max_extent, initial_extent, m.stair_pos, m.stair_length,
        ));
    }
    xml.push_str("  </jetways>\n</scenery>\n");
    std::fs::create_dir_all(scenery_dir)?;
    std::fs::write(scenery_dir.join("SAM.xml"), xml)?;
    Ok(instances.len())
}

/// Glass tunnel and second cab design, from a model or title name: `_g` or
/// "glass" for glass; `jetway2`, `jetway_02` or a leading `02` for the
/// second design.
fn looks(name: &str) -> (bool, bool) {
    let n = name.to_ascii_lowercase();
    let words: Vec<&str> = n
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();
    let glass = words.iter().any(|w| *w == "g" || w.contains("glass"));
    let second = n.contains("jetway2") || n.contains("jetway_02") || words.first() == Some(&"02");
    (glass, second)
}

/// Parked length, (shortest, longest) reach and parked direction of a
/// jetway's main IK chain. The direction is in degrees from the model's +Z
/// (forward) towards +X (its left).
fn measure(xml: &str, gltf: &Value) -> Option<(f32, (f32, f32), f32)> {
    let text = lenient_xml(xml);
    let doc = roxmltree::Document::parse(&text).ok()?;
    let child_text = |node: roxmltree::Node, tag: &str| {
        node.children()
            .find(|c| c.has_tag_name(tag))
            .and_then(|c| c.text())
            .map(|t| t.trim().to_string())
    };
    let (start, end) = doc
        .descendants()
        .find(|n| n.has_tag_name("IKChain") && n.attribute("Name") == Some("IK_MainHandle"))
        .and_then(|c| Some((child_text(c, "Start")?, child_text(c, "End")?)))
        .unwrap_or_default();
    // Telescoping bones: node name, shortest and longest offset along X;
    // and bones limited along Y or Z (1, 2), which may slide across the
    // tunnel (see `read_rig_noting`).
    let mut limits: Vec<(String, f64, f64)> = Vec::new();
    let mut others: Vec<(String, usize, f64, f64)> = Vec::new();
    for c in doc.descendants().filter(|n| n.has_tag_name("IKConstraint")) {
        let Some(node) = child_text(c, "Node") else { continue };
        for (k, tag) in ["X", "Y", "Z"].into_iter().enumerate() {
            let Some(x) = c.children().find(|n| n.has_tag_name(tag)) else { continue };
            let num = |a: &str| x.attribute(a).and_then(|v| v.parse::<f64>().ok());
            if let (Some(lo), Some(hi)) = (num("min"), num("max")) {
                match k {
                    0 => limits.push((node.clone(), lo, hi)),
                    // A min above its max, or not a number, names no travel
                    // (as `read_rig_noting` reads it).
                    _ if lo <= hi => others.push((node.clone(), k, lo, hi)),
                    _ => {}
                }
            }
        }
    }

    let nodes = gltf["nodes"].as_array()?;
    let find = |name: &str| nodes.iter().position(|n| n["name"].as_str() == Some(name));
    let (s, e) = match (find(&start), find(&end)) {
        (Some(s), Some(e)) => (s, e),
        _ => (find("SKEL_ROTUNDA")?, find("SKEL_CABIN")?),
    };
    let mut parent: HashMap<usize, usize> = HashMap::new();
    for (i, n) in nodes.iter().enumerate() {
        for c in n["children"].as_array().into_iter().flatten().filter_map(Value::as_u64) {
            parent.insert(c as usize, i);
        }
    }
    // The chain from the rotunda down to the cab.
    let mut chain = vec![e];
    let mut at = e;
    while at != s {
        at = *parent.get(&at)?;
        chain.push(at);
        if chain.len() > 64 {
            return None;
        }
    }
    chain.reverse();

    let (ps, pe) = (world_position(nodes, &parent, s), world_position(nodes, &parent, e));
    let (dx, dz) = (pe[0] - ps[0], pe[2] - ps[2]);
    let rest = dx.hypot(dz);
    if rest < 1.0 {
        return None;
    }
    let angle = dx.atan2(dz).to_degrees();
    let (mut lo, mut hi) = (rest, rest);
    let bone = |name: &str| {
        find(name).filter(|i| chain.contains(i)).or_else(|| {
            let n: usize = name.strip_prefix("Bone")?.parse().ok()?;
            chain.get(n).copied().filter(|&i| i != e)
        })
    };
    let mut any_x = false;
    for (name, min, max) in &limits {
        let Some(i) = bone(name) else { continue };
        any_x = true;
        let x = nodes[i]["translation"][0].as_f64().unwrap_or(0.0);
        lo += min - x;
        hi += max - x;
    }
    // A chain bone limited along Y or Z (no X slide): the reach over its
    // travel in its parent's frame (see `cross_reach`). The first in chain
    // order, as `read_rig_noting` reads it; one that only lifts adds
    // nothing.
    if !any_x {
        let mut on: Vec<(usize, usize, f64, f64)> = others.iter().filter_map(|(name, k, min, max)| Some((bone(name)?, *k, *min, *max))).collect();
        on.sort_by_key(|c| chain.iter().position(|&n| n == c.0));
        if let Some(&(i, k, min, max)) = on.first() {
            let r = nodes[i]["translation"][k].as_f64().unwrap_or(0.0);
            if let Some((short, long)) = cross_reach([dx, dz], slide_direction(nodes, &parent, i, k), (min - r, max - r)) {
                lo = lo.min(short);
                hi = hi.max(long);
            }
        }
    }
    Some((rest as f32, (lo.min(rest) as f32, hi.max(rest) as f32), angle as f32))
}

fn vec3(v: &Value, default: f64) -> [f64; 3] {
    let g = |i: usize| v[i].as_f64().unwrap_or(default);
    [g(0), g(1), g(2)]
}

fn qmul(a: [f64; 4], b: [f64; 4]) -> [f64; 4] {
    let [ax, ay, az, aw] = a;
    let [bx, by, bz, bw] = b;
    [
        aw * bx + ax * bw + ay * bz - az * by,
        aw * by - ax * bz + ay * bw + az * bx,
        aw * bz + ax * by - ay * bx + az * bw,
        aw * bw - ax * bx - ay * by - az * bz,
    ]
}

fn rotate(q: [f64; 4], v: [f64; 3]) -> [f64; 3] {
    let r = qmul(qmul(q, [v[0], v[1], v[2], 0.0]), [-q[0], -q[1], -q[2], q[3]]);
    [r[0], r[1], r[2]]
}

/// The direction, in model space, of node `i`'s parent-frame axis `k`
/// (0 = X, 1 = Y, 2 = Z): what a limit on that axis of its translation
/// slides it along. A node without a parent slides along the model's own
/// axis.
fn slide_direction(nodes: &[Value], parent: &HashMap<usize, usize>, i: usize, k: usize) -> [f64; 3] {
    let mut e = [0.0; 3];
    e[k] = 1.0;
    let rot = parent.get(&i).map_or([0.0, 0.0, 0.0, 1.0], |&p| posed_world(nodes, parent, p, &HashMap::new()).1);
    let d = rotate(rot, e);
    let n = d.iter().map(|x| x * x).sum::<f64>().sqrt().max(1e-12);
    d.map(|x| x / n)
}

/// How far either side of a cross slide's rest length it holds still, in
/// metres: the `1500` row writes the parked length to the centimetre
/// (`xplane::write`), and the slide's square root is steep at rest (5 mm
/// past it, 0.41 m of slide on a 16.5 m jetway), so the parked jetway would
/// otherwise stand slid and turned.
const PARKED_HOLD_M: f64 = 0.005;

/// The (shortest, longest) reach of the docking point `p` (horizontal, from
/// the rotunda) when its section slides along `u` (model space, unit) by
/// `travel` either side of rest: at both ends, and at the foot of the
/// perpendicular when the travel crosses it. `None` for a lift: a slide
/// that moves the section more up or down than across, or changes the
/// reach by less than a centimetre. A slide near vertical would otherwise
/// read as one across the tunnel: 0.5 degrees off vertical, 2.7 m of travel
/// moves the docking point 2.4 cm, and a sim length a few centimetres past
/// rest would drop the section metres.
fn cross_reach(p: [f64; 2], u: [f64; 3], (t_lo, t_hi): (f64, f64)) -> Option<(f64, f64)> {
    let uh = [u[0], u[2]];
    let uu = uh[0] * uh[0] + uh[1] * uh[1];
    let reach = |t: f64| (p[0] + t * uh[0]).hypot(p[1] + t * uh[1]);
    let rest = reach(0.0);
    let mut at = vec![t_lo, t_hi];
    let foot = -(p[0] * uh[0] + p[1] * uh[1]) / uu.max(1e-12);
    if (t_lo..=t_hi).contains(&foot) {
        at.push(foot);
    }
    let reaches: Vec<f64> = at.into_iter().map(reach).collect();
    if u[1].abs() > uu.sqrt() || reaches.iter().all(|r| (r - rest).abs() < 0.01) {
        return None;
    }
    Some(reaches.iter().fold((rest, rest), |(a, b), &r| (a.min(r), b.max(r))))
}

/// A node's position in model space, from the translation, rotation and
/// scale of it and its ancestors.
fn world_position(nodes: &[Value], parent: &HashMap<usize, usize>, i: usize) -> [f64; 3] {
    let mut path = vec![i];
    let mut at = i;
    while let Some(&p) = parent.get(&at) {
        if path.len() > 64 {
            break;
        }
        path.push(p);
        at = p;
    }
    let (mut pos, mut rot, mut scale) = ([0.0; 3], [0.0, 0.0, 0.0, 1.0], [1.0; 3]);
    for &j in path.iter().rev() {
        let n = &nodes[j];
        let t = vec3(&n["translation"], 0.0);
        let r = n["rotation"].as_array().map_or([0.0, 0.0, 0.0, 1.0], |_| {
            let g = |k: usize| n["rotation"][k].as_f64().unwrap_or(if k == 3 { 1.0 } else { 0.0 });
            [g(0), g(1), g(2), g(3)]
        });
        let s = vec3(&n["scale"], 1.0);
        let v = rotate(rot, [t[0] * scale[0], t[1] * scale[1], t[2] * scale[2]]);
        pos = [pos[0] + v[0], pos[1] + v[1], pos[2] + v[2]];
        rot = qmul(rot, r);
        scale = [scale[0] * s[0], scale[1] * s[1], scale[2] * s[2]];
    }
    pos
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::geo::LatLon;
    use crate::model::{Airport, JetwayArt, JetwaySpec, Parking, ParkingKind, StandJetway};
    use crate::model3d::glb::MovingPart;
    use crate::model3d::obj8::{write_obj8_lods, LodPart, ObjOptions};

    #[test]
    fn sam_jetway_retarget_maps_msfs_joints_and_converts_absolute_extension_to_travel() {
        let part = |dataref, turn, slide| MovingPart {
            parent: None,
            pivot: [0.0; 3],
            axis: [0.0, 1.0, 0.0],
            turn,
            slide,
            loop_s: 0.0,
            dataref: Some(dataref),
            hidden: Vec::new(),
        };
        let mut model = Model::default();
        model.parts = vec![
            part(JW_BASE, vec![(-60.0, -60.0), (0.0, 0.0), (60.0, 60.0)], Vec::new()),
            part(JW_CABIN, vec![(-90.0, -90.0), (90.0, 90.0)], Vec::new()),
            part(JW_PITCH, vec![(-10.0, -10.0), (0.0, 0.0), (10.0, 10.0)], Vec::new()),
            part(JW_EXTENSION, Vec::new(), vec![(14.5, [0.0, 0.0, -2.0]), (16.5, [0.0, 0.0, 0.0]), (32.5, [0.0, 0.0, 16.0])]),
            part(JW_BOGIE_ELEVATION, Vec::new(), vec![(-2.0, [0.0, -2.0, 0.0]), (2.0, [0.0, 2.0, 0.0])]),
            part(JW_WHEEL, vec![(0.0, 0.0), (360.0, 360.0)], Vec::new()),
            part(JW_BOGIE_ROTATION, vec![(-1.0, -30.0), (1.0, 50.0)], Vec::new()),
        ];
        let spec = JetwaySpec {
            rest_m: 16.5,
            reach_m: (14.5, 32.5),
            angle_deg: 90.0,
            glass: false,
            second_design: false,
            fixed_bridge: false,
        };
        adapt_model_for_sam(&mut model, &spec);
        assert_eq!(model.parts[0].dataref, Some("sam/jetway/rotate1"));
        assert_eq!(model.parts[1].dataref, Some("sam/jetway/rotate2"));
        assert_eq!(model.parts[2].dataref, Some("sam/jetway/rotate3"));
        assert_eq!(model.parts[2].turn, vec![(-6.0, 6.0), (0.0, 0.0), (6.0, -6.0)], "SAM rotate3 uses the opposite pitch sign to the native X-Plane reconstruction");
        assert_eq!(model.parts[3].dataref, Some("sam/jetway/extent"));
        assert_eq!(model.parts[3].slide, vec![(0.0, [0.0, 0.0, 2.0]), (2.0, [0.0, 0.0, 0.0]), (18.0, [0.0, 0.0, -16.0])], "SAM extent is measured from the minimum cabinPos and translates out along -Z");
        assert_eq!(model.parts[4].dataref, Some("sam/jetway/wheels"));
        assert_eq!(model.parts[5].dataref, Some("sam/jetway/wheelrotatel"));
        assert_eq!(model.parts[6].dataref, Some("sam/jetway/wheelrotatec"), "SAM wheel steering must remain independently animated");
        assert_eq!(model.parts[6].turn, vec![(-1.0, -30.0), (1.0, 50.0)]);
        assert!(model.parts.iter().all(|part| part.dataref != Some("sim/graphics/animation/jetways/jw_bogie_rotation")));
        assert!(model.parts.iter().all(|part| {
            !part.dataref.is_some_and(|dataref| dataref.starts_with("sim/graphics/animation/jetways/"))
        }), "a SAM model must not retain Laminar's native jetway animation drivers");
    }

    #[test]
    fn sam_jetway_geometry_uses_wheel_axle_position_and_lateral_wheel_offset() {
        let xml = r#"<ModelInfo>
          <IKChain Name="IK_MainHandle"><Start>Rotation_Base</Start><End>Pivot</End></IKChain>
          <IKChain Name="IK_WheelsGroundLock"><Start>Bone07</Start><End>Wheel_L</End></IKChain>
        </ModelInfo>"#;
        let gltf = serde_json::json!({"nodes": [
          {"name":"Rotation_Base", "translation":[0.0, 5.0, 0.0], "children":[1,2]},
          {"name":"Pivot", "translation":[0.0, 0.0, 16.5]},
          {"name":"Bone07", "translation":[0.0, 0.0, 5.0], "children":[3]},
          {"name":"Wheel_L", "translation":[2.0, 0.0, 0.0], "mesh":0}
        ], "meshes":[{"primitives":[]}]});
        let spec = JetwaySpec {
            rest_m: 16.5,
            reach_m: (14.5, 32.5),
            angle_deg: 0.0,
            glass: false,
            second_design: false,
            fixed_bridge: false,
        };
        let rig = Rig { turn_deg: 0.0, shift: [0.0; 3], parts: Vec::new(), fixed_bridge: false };
        let measured = measure_sam_jetway_metrics(xml, &gltf, None, &spec, &rig);
        assert!((measured.height - 5.0).abs() < 1e-4);
        assert!((measured.wheel_pos - 5.0).abs() < 1e-4);
        assert!((measured.wheel_distance - 2.0).abs() < 1e-4);
        assert!((measured.cabin_pos - spec.reach_m.0).abs() < 1e-4,
            "SAM cabinPos is the minimum rotunda-to-cabin length, not the model's parked length");
        assert!((measured.min_extent).abs() < 1e-4);
        assert!((measured.max_extent - (spec.reach_m.1 - spec.reach_m.0)).abs() < 1e-4);
    }

    const TEMPLATE_XML: &str = r#"<ModelInfo>
        <IKChain Name="IK_MainHandle"><Start>Rotation_Base</Start><End>Pivot</End></IKChain>
        <IKConstraint><Node>Bone01</Node><Bank min="-6" max="6"/></IKConstraint>
        <IKConstraint><Node>Bone02</Node><X min="0.6" max="9.0"/></IKConstraint>
        <IKConstraint><Node>Bone03</Node><X min="0.4" max="9.9"/></IKConstraint>
        <IKConstraint><Node>Bone08</Node><X/></IKConstraint>
    </ModelInfo>"#;

    /// O'Hare's jetway1_b chain, under the given node names.
    fn chain(names: [&str; 5]) -> Value {
        serde_json::json!({ "nodes": [
            { "name": "ROOT", "children": [1] },
            { "name": names[0], "translation": [0.0, 5.3, 0.0], "children": [2] },
            { "name": names[1], "translation": [1.32, 0.0, 0.0], "children": [3] },
            { "name": names[2], "translation": [0.97, 0.0, 0.0], "children": [4] },
            { "name": names[3], "translation": [1.98, 0.0, 0.0], "children": [5] },
            { "name": names[4], "translation": [12.24, -1.38, 0.0] }
        ]})
    }

    fn assert_jetway1(m: (f32, (f32, f32), f32)) {
        let (rest, (lo, hi), angle) = m;
        assert!((rest - 16.51).abs() < 0.01, "rest {rest}");
        assert!((lo - 14.56).abs() < 0.01 && (hi - 32.46).abs() < 0.01, "reach {lo}-{hi}");
        assert!((angle - 90.0).abs() < 0.01, "the tunnel lies along +X");
    }

    #[test]
    fn measures_the_template_chain() {
        let g = chain(["Rotation_Base", "Bone01", "Bone02", "Bone03", "Pivot"]);
        assert_jetway1(measure(TEMPLATE_XML, &g).unwrap());
    }

    #[test]
    fn renamed_skeletons_map_template_bones_by_position() {
        let g = chain(["SKEL_ROTUNDA", "SKEL_TUNNEL_01", "SKEL_TUNNEL_02", "SKEL_TUNNEL_03", "SKEL_CABIN"]);
        assert_jetway1(measure(TEMPLATE_XML, &g).unwrap());
    }

    #[test]
    fn a_turned_rotunda_turns_the_tunnel() {
        let mut g = chain(["Rotation_Base", "Bone01", "Bone02", "Bone03", "Pivot"]);
        // 90 degrees about +Y turns +X into -Z.
        let h = std::f64::consts::FRAC_1_SQRT_2;
        g["nodes"][1]["rotation"] = serde_json::json!([0.0, h, 0.0, h]);
        let (rest, _, angle) = measure(TEMPLATE_XML, &g).unwrap();
        assert!((rest - 16.51).abs() < 0.01);
        assert!((angle.abs() - 180.0).abs() < 0.01, "angle {angle}");
    }

    #[test]
    #[ignore = "needs the O'Hare and Dubai test packages"]
    fn measures_the_real_packages() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("Test Airports");
        for dir in [
            "inibuilds-airport-kord-chicago/SimObjects/Landmarks/kord-jetways/model.jetway1_b",
            "inibuilds-airport-kord-chicago/SimObjects/Landmarks/kord-jetways/model.jetway1_b_ini",
            "inibuilds-airport-omdb-dubai/SimObjects/Landmarks/OMDB_jetways/model.01",
            "inibuilds-airport-omdb-dubai/SimObjects/Landmarks/OMDB_jetways/model.02_ini",
        ] {
            let d = root.join(dir);
            let cfg = std::fs::read_to_string(d.join("model.cfg")).map(|c| c.len());
            println!("{dir}: cfg {cfg:?} -> {:?}", measure_folder(&d));
        }
        let titles = simobject_titles(&root.join("inibuilds-airport-omdb-dubai"));
        println!("OMDB titles: {}", titles.len());
    }

    #[test]
    fn names_say_glass_and_cab_design() {
        assert_eq!(looks("jetway1_g_short_nologo"), (true, false));
        assert_eq!(looks("jetway2_b"), (false, true));
        assert_eq!(looks("02_long_ini"), (false, true));
        assert_eq!(looks("INI_OMDB_JETWAY_01_static"), (false, false));
    }

    #[test]
    fn sim_cfg_sections_give_titles_and_models() {
        let cfg = "[fltsim.0]\ntitle=KORD Jetway B1x\nmodel=jetway1_b\ntexture=B1x\n\n[fltsim.1]\ntitle=\"Plain\" // quoted\n\n[General]\ncategory=StaticObject\n";
        assert_eq!(
            sim_cfg_entries(cfg),
            vec![
                ("KORD Jetway B1x".to_string(), "jetway1_b".to_string(), "B1x".to_string()),
                ("Plain".to_string(), String::new(), String::new())
            ]
        );
    }

    #[test]
    fn a_sim_cfg_gives_its_category_to_every_title() {
        // Heathrow's VDGS sim.cfg: [General] after the [fltsim.N] sections.
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("SimObjects").join("Landmarks").join("vdgs");
        let b = dir.path().join("SimObjects").join("GroundVehicles").join("bus");
        let c = dir.path().join("SimObjects").join("Misc").join("x");
        for d in [&a, &b, &c] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(
            a.join("sim.cfg"),
            "[fltsim.0]\ntitle=EGLL GATE 330\nmodel=double\n[fltsim.1]\ntitle=EGLL GATE 216\nmodel=vdgs\n\n[General]\ncategory = \"StaticObject\" // a comment\n",
        )
        .unwrap();
        std::fs::write(b.join("SIM.CFG"), "[GENERAL]\nCategory=GroundVehicle\n[fltsim.0]\ntitle=Bus\n").unwrap();
        std::fs::write(c.join("sim.cfg"), "[fltsim.0]\ntitle=Bare\n[other]\ncategory=Ignored\n").unwrap();
        let folders = simobject_folders(dir.path());
        assert_eq!(folders.len(), 4);
        let title = |dir: PathBuf, category: &str| SimTitle { dir, category: category.into(), texture: String::new() };
        assert_eq!(folders["egll gate 330"], title(a.join("model.double"), "StaticObject"));
        assert_eq!(folders["egll gate 216"], title(a.join("model.vdgs"), "StaticObject"));
        assert_eq!(folders["bus"], title(b.join("model"), "GroundVehicle"));
        assert_eq!(folders["bare"].category, "", "only [General] gives a category");
    }

    /// `TEMPLATE_XML` with a cab turning joint, a wheel leg and Asobo's two
    /// wheel templates, as Heathrow's EGLL_Jetway1.xml writes them.
    pub(crate) const RIG_XML: &str = r#"<ModelInfo>
        <IKChain Name="IK_MainHandle"><Start>Rotation_Base</Start><End>Pivot</End></IKChain>
        <IKChain Name="IK_WheelsGroundLock"><Start>Bone07</Start><End>Bone09</End></IKChain>
        <IKConstraint><Node>Rotation_Base</Node><Heading/></IKConstraint>
        <IKConstraint><Node>Bone01</Node><Bank min="-6" max="6"/></IKConstraint>
        <IKConstraint><Node>Bone02</Node><X min="0.6" max="9.0"/></IKConstraint>
        <IKConstraint><Node>Bone03</Node><X min="0.4" max="9.9"/></IKConstraint>
        <IKConstraint><Node>RotationEndBone</Node><Heading/></IKConstraint>
        <IKConstraint><Node>Bone07</Node></IKConstraint>
        <IKConstraint><Node>Bone08</Node><X/></IKConstraint>
        <Component ID="Hood">
            <UseTemplate Name="ASOBO_Jetway_Wheel_Roll"><ANIM_NAME>Wheel_Rotation</ANIM_NAME></UseTemplate>
            <UseTemplate Name="ASOBO_Jetway_Wheel_Orientation"><ANIM_NAME>Wheel_Orientation</ANIM_NAME></UseTemplate>
        </Component>
    </ModelInfo>"#;

    /// A jetway cut down from Heathrow's Jetway1 node tree: the chain of
    /// `chain()`, a cab turning joint, a wheel leg under the last section, a
    /// pedestal, a hood skinned to the cab and a wire skinned across the
    /// rotunda and the tunnel; every mesh node one triangle (mesh 0). With
    /// its binary buffer.
    pub(crate) fn rig_gltf() -> (Value, Vec<u8>) {
        let mut bin = Vec::new();
        for c in [0.0f32, 0.0, 0.0, 0.5, 0.0, 0.0, 0.0, 0.0, -0.5] {
            bin.extend_from_slice(&c.to_le_bytes());
        }
        for i in [0u16, 1, 2, 0] {
            bin.extend_from_slice(&i.to_le_bytes());
        }
        let json = serde_json::from_str(
            r#"{"asset":{"version":"2.0"},"scene":0,"scenes":[{"nodes":[0]}],
            "nodes":[
              {"name":"ROOT","children":[1,12,13,14]},
              {"name":"Rotation_Base","translation":[0.0,5.3,0.0],"children":[2,15]},
              {"name":"Bone01","translation":[1.32,0.0,0.0],"children":[3,16]},
              {"name":"Bone02","translation":[0.97,0.0,0.0],"children":[4,17]},
              {"name":"Bone03","translation":[1.98,0.0,0.0],"children":[5,7,18]},
              {"name":"Pivot","translation":[12.24,-1.3,0.0],"children":[6]},
              {"name":"RotationEndBone","translation":[0.0,1.41,0.0],"children":[19,20,21]},
              {"name":"Bone07","translation":[5.0,1.6,0.0],"rotation":[0.0,0.0,-0.70710678,0.70710678],"children":[8,22]},
              {"name":"Bone08","translation":[3.37,0.0,0.0],"children":[9,23]},
              {"name":"Bone09","translation":[4.07,0.0,0.0],"children":[10]},
              {"name":"Wheel_Ctrl_Orient","translation":[-0.66,0.0,0.0],"children":[11,24]},
              {"name":"Wheel_Ctrl_Rotate","children":[25]},
              {"name":"Pedestal","mesh":0,"translation":[-3.0,0.0,0.0]},
              {"name":"Hood","mesh":0,"skin":0,"translation":[0.0,0.0,3.0]},
              {"name":"Wire","mesh":0,"skin":1,"translation":[0.0,0.0,-3.0]},
              {"name":"Drum","mesh":0},
              {"name":"Ext1","mesh":0},
              {"name":"Ext2","mesh":0},
              {"name":"Ext3","mesh":0},
              {"name":"Cab","mesh":0},
              {"name":"DoorCtrl"},
              {"name":"Lamp","translation":[1.0,0.0,0.0],"extensions":{"ASOBO_macro_light":{"cone_angle":360,"intensity":100}}},
              {"name":"LegBase","mesh":0},
              {"name":"LegExt","mesh":0},
              {"name":"WheelsBase","mesh":0},
              {"name":"Wheel","mesh":0,"translation":[0.0,0.0,1.0]}
            ],
            "meshes":[{"primitives":[{"attributes":{"POSITION":0},"indices":1}]}],
            "skins":[{"joints":[6,20]},{"joints":[1,2]}],
            "animations":[
              {"name":"Wheel_Orientation","channels":[{"sampler":0,"target":{"node":10,"path":"rotation"}}],"samplers":[{"input":0,"output":0}]},
              {"name":"Wheel_Rotation","channels":[{"sampler":0,"target":{"node":11,"path":"rotation"}}],"samplers":[{"input":0,"output":0}]}
            ],
            "buffers":[{"byteLength":44}],
            "bufferViews":[{"buffer":0,"byteOffset":0,"byteLength":36},{"buffer":0,"byteOffset":36,"byteLength":6}],
            "accessors":[
              {"bufferView":0,"componentType":5126,"count":3,"type":"VEC3"},
              {"bufferView":1,"componentType":5123,"count":3,"type":"SCALAR"}]}"#,
        )
        .unwrap();
        (json, bin)
    }

    /// A SimObject "Test Jetway" under `root` whose model `model.A` is
    /// [`rig_gltf`] as a `.gltf` and a `.bin`; returns the model folder.
    pub(crate) fn write_simobject(root: &Path) -> PathBuf {
        let sim = root.join("SimObjects").join("Landmarks").join("jw");
        let dir = sim.join("model.A");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(sim.join("sim.cfg"), "[fltsim.0]\ntitle=Test Jetway\nmodel=A\n").unwrap();
        std::fs::write(dir.join("model.cfg"), "[models]\nnormal=jw.xml\n").unwrap();
        let xml = RIG_XML.replace("<ModelInfo>", r#"<ModelInfo><LODS><LOD minSize="10" ModelFile="JW_LOD0.gltf"/></LODS>"#);
        std::fs::write(dir.join("jw.xml"), xml).unwrap();
        let (mut json, bin) = rig_gltf();
        json["buffers"][0]["uri"] = Value::from("JW_LOD0.bin");
        std::fs::write(dir.join("JW_LOD0.gltf"), serde_json::to_vec(&json).unwrap()).unwrap();
        std::fs::write(dir.join("JW_LOD0.bin"), bin).unwrap();
        dir
    }

    /// [`write_simobject`] laid out as Aerosoft lays out Frankfurt's
    /// jetways: the model XML holds only its levels and two includes, the IK
    /// chain and its constraints in `..\anim.xml` (`AnimationInclude`) and
    /// the wheel templates in `..\beh.xml` (`IncludeBase`), both in the
    /// SimObject folder above `model.A`. Returns the model folder.
    fn write_simobject_with_includes(root: &Path) -> PathBuf {
        let dir = write_simobject(root);
        let sim = dir.parent().unwrap();
        // RIG_XML split by element: its IK lines, then its templates.
        let ik: Vec<&str> = RIG_XML.lines().filter(|l| l.trim_start().starts_with("<IK")).collect();
        let templates = &RIG_XML[RIG_XML.find("<Component").unwrap()..RIG_XML.find("</ModelInfo>").unwrap()];
        let anim = format!(
            "\u{feff}<?xml version=\"1.0\" encoding=\"utf-8\" ?>\r\n<ModelInfo version=\"1.1\">\r\n{}\r\n\
             <Animation name=\"Wheel_Orientation\" type=\"Standard\"/>\r\n\
             <Animation name=\"Wheel_Rotation\" type=\"Standard\"/>\r\n</ModelInfo>\r\n",
            ik.join("\r\n")
        );
        std::fs::write(sim.join("anim.xml"), anim).unwrap();
        let beh = format!(
            "<?xml version=\"1.0\" ?>\n<ModelInfo version=\"1.1\">\n<Behaviors>\n{templates}</Behaviors>\n</ModelInfo>\n"
        );
        std::fs::write(sim.join("beh.xml"), beh).unwrap();
        let xml = r#"<?xml version="1.0" encoding="utf-8"?>
<ModelInfo version="1.1">
    <LODS><LOD minSize="10" ModelFile="JW_LOD0.gltf"/></LODS>
    <AnimationInclude><Include File=".\..\anim.xml"/></AnimationInclude>
    <Behaviors><IncludeBase File=".\..\beh.xml"/></Behaviors>
</ModelInfo>"#;
        std::fs::write(dir.join("jw.xml"), xml).unwrap();
        dir
    }

    #[test]
    fn an_included_animation_file_supplies_the_rig() {
        let root = tempfile::tempdir().unwrap();
        let dir = write_simobject_with_includes(root.path());
        let plain_root = tempfile::tempdir().unwrap();
        let plain = write_simobject(plain_root.path());
        let (spec, _, rotunda) = measure_folder(&dir).expect("the included chain measures");
        assert_eq!(rotunda, Some([0.0, 0.0]));
        assert_eq!(Some(spec), measure_folder(&plain).map(|m| m.0));
        let files = jetway_files(&dir).expect("the included rig reads");
        let drivers: Vec<&str> = files.rig.parts.iter().map(|p| p.dataref.rsplit('/').next().unwrap()).collect();
        assert!(drivers.contains(&"jw_bogie_rotation") && drivers.contains(&"jw_wheel_left"), "{drivers:?}");
        assert_eq!(Some(files.rig), jetway_files(&plain).map(|f| f.rig), "the same rig as from one file");
    }

    #[test]
    fn behaviour_library_and_relative_includes_are_left_alone() {
        // `ModelBehaviorFile` names Asobo's library inside the simulator,
        // `RelativeFile` a behaviour template library (ESSA's
        // JetwaysV210.xml): neither is read, even with a rig lying there.
        let root = tempfile::tempdir().unwrap();
        let dir = write_simobject_with_includes(root.path());
        let sim = dir.parent().unwrap();
        let rig = std::fs::read_to_string(sim.join("anim.xml")).unwrap();
        std::fs::write(sim.join("lib.xml"), &rig).unwrap();
        std::fs::create_dir_all(dir.join("Asobo").join("Generic")).unwrap();
        std::fs::write(dir.join("Asobo").join("Generic").join("x.xml"), &rig).unwrap();
        let xml = std::fs::read_to_string(dir.join("jw.xml"))
            .unwrap()
            .replace(r#"<Include File=".\..\anim.xml"/>"#, r#"<Include RelativeFile="..\lib.xml"/>"#)
            .replace(
                r#"<IncludeBase File=".\..\beh.xml"/>"#,
                r#"<Include ModelBehaviorFile="Asobo\Generic\x.xml"/><Include RelativeFile="..\lib.xml"/>"#,
            );
        std::fs::write(dir.join("jw.xml"), &xml).unwrap();
        let text = model_xml(&dir).unwrap();
        assert!(!text.contains("IKChain"), "{text}");
        assert_eq!(text, xml);
        assert!(measure_folder(&dir).is_none());
    }

    #[test]
    fn a_missing_include_leaves_the_xml_as_it_is() {
        let root = tempfile::tempdir().unwrap();
        let dir = write_simobject(root.path());
        let xml = std::fs::read_to_string(dir.join("jw.xml")).unwrap().replace(
            "</ModelInfo>",
            r#"<AnimationInclude><Include File=".\..\nothere.xml"/></AnimationInclude></ModelInfo>"#,
        );
        std::fs::write(dir.join("jw.xml"), &xml).unwrap();
        assert_eq!(model_xml(&dir), Some(xml));
        assert!(measure_folder(&dir).is_some_and(|m| m.2.is_some()), "its own rig still reads");
    }

    #[test]
    fn includes_are_read_from_the_xmls_own_folder() {
        // model.cfg may name an XML in another folder (Sheremetyevo:
        // `normal=..\model.3\x.xml`): its includes are read from that
        // folder, here shared\model.B, not from the model folder model.A.
        let root = tempfile::tempdir().unwrap();
        let dir = write_simobject_with_includes(root.path());
        let sim = dir.parent().unwrap();
        let shared = sim.join("shared");
        std::fs::create_dir_all(shared.join("model.B")).unwrap();
        for f in ["anim.xml", "beh.xml"] {
            std::fs::rename(sim.join(f), shared.join(f)).unwrap();
        }
        std::fs::rename(dir.join("jw.xml"), shared.join("model.B").join("jw.xml")).unwrap();
        std::fs::write(dir.join("model.cfg"), "[models]\nnormal=..\\shared\\model.B\\jw.xml\n").unwrap();
        let plain_root = tempfile::tempdir().unwrap();
        let plain = write_simobject(plain_root.path());
        let (spec, _, rotunda) = measure_folder(&dir).expect("its includes read from model.B's folder");
        assert_eq!((Some(spec), rotunda), (measure_folder(&plain).map(|m| m.0), Some([0.0, 0.0])));
        assert_eq!(jetway_files(&dir).map(|f| f.rig), jetway_files(&plain).map(|f| f.rig));
    }

    #[test]
    fn an_included_file_is_spliced_once_and_without_its_levels() {
        // Once: `measure` adds up every X limit it reads, so a file named
        // twice would double the reach. Without its levels: their paths are
        // relative to the included file's own folder (ESSA's
        // still_service.xml includes ..\model\still.xml with five levels).
        let root = tempfile::tempdir().unwrap();
        let dir = write_simobject_with_includes(root.path());
        let sim = dir.parent().unwrap();
        let beh = std::fs::read_to_string(sim.join("beh.xml"))
            .unwrap()
            .replace("<Behaviors>", r#"<LODS><LOD minSize="5" ModelFile="still_LOD1.gltf"/></LODS><Behaviors>"#);
        std::fs::write(sim.join("beh.xml"), beh).unwrap();
        let xml = std::fs::read_to_string(dir.join("jw.xml")).unwrap().replace(
            "</AnimationInclude>",
            r#"<Include File="..\anim.xml"/><Include File=".\..\..\jw\anim.xml"/></AnimationInclude>"#,
        );
        std::fs::write(dir.join("jw.xml"), xml).unwrap();
        let text = model_xml(&dir).unwrap();
        assert_eq!(text.matches("IK_MainHandle").count(), 1, "{text}");
        assert_eq!(text.matches("<LOD ").count(), 1, "{text}");
        let plain_root = tempfile::tempdir().unwrap();
        let plain = write_simobject(plain_root.path());
        assert_eq!(measure_folder(&dir).map(|m| m.0), measure_folder(&plain).map(|m| m.0), "the reach once");
        assert_eq!(jetway_files(&dir).map(|f| f.lods.len()), Some(1));
    }

    fn about(a: [f32; 3], b: [f32; 3]) -> bool {
        (0..3).all(|k| (a[k] - b[k]).abs() < 1e-3)
    }

    #[test]
    fn a_rig_reads_laminars_parts() {
        let (json, _) = rig_gltf();
        let (rig, rotunda) = read_rig(RIG_XML, &json).unwrap();
        let nodes: Vec<&str> = rig.parts.iter().map(|p| p.node.as_str()).collect();
        // The cab: the sim's-point chain (nine parts, see
        // `a_rigid_cab_meets_the_sims_point_whatever_its_turn`; the tunnel
        // is not bent and the docking point, the chain's end, stands on the
        // cab's pivot), then the cab turn; then the leg's elevation and its
        // slide for its own place.
        let cab = ["RotationEndBone"; 10];
        assert_eq!(
            nodes,
            [&["Rotation_Base", "Bone01", "Bone02", "Bone03"][..], &cab, &["Bone08", "Bone08", "Wheel_Ctrl_Orient", "Wheel_Ctrl_Rotate"]].concat()
        );
        let drivers: Vec<&str> = rig.parts.iter().map(|p| p.dataref.rsplit('/').next().unwrap()).collect();
        let (turn, pitch) = ("jw_cabin_rotation", "jw_tunnel_pitch");
        assert_eq!(
            drivers,
            [
                &["jw_base_rotation", "jw_tunnel_pitch", "jw_tunnel_extension", "jw_tunnel_extension"][..],
                &[turn, turn, turn, pitch, pitch, turn, turn, turn, pitch, turn],
                &["jw_bogie_elevation", "jw_tunnel_pitch", "jw_bogie_rotation", "jw_wheel_left"]
            ]
            .concat()
        );
        let parents: Vec<Option<usize>> = rig.parts.iter().map(|p| p.parent).collect();
        let on_cab: Vec<Option<usize>> = (3..13).map(Some).collect();
        assert_eq!(
            parents,
            [&[None, Some(0), Some(1), Some(2)][..], &on_cab, &[Some(3), Some(14), Some(15), Some(16)]].concat(),
            "the leg rides on the section above its top, the slide for its own place on the leg"
        );
        assert_eq!(rig.parts[1].axis, [-1.0, 0.0, 0.0], "the object's +X is the model's -X");
        assert_eq!(rig.parts[1].keys, vec![(-10.0, 10.0), (0.0, 0.0), (10.0, -10.0)]);
        assert_eq!((rig.parts[12].axis, rig.parts[12].keys.as_slice()), ([-1.0, 0.0, 0.0], LAMINAR_PITCH.as_slice()));
        assert_eq!(rig.parts[13].keys, CAB_TURN_KEYS);
        assert_eq!(rig.parts[17].keys, vec![(0.0, 0.0), (180.0, -180.0)]);
        assert!((rig.turn_deg + 90.0).abs() < 1e-3, "the tunnel lies along +X: {}", rig.turn_deg);
        assert!(rig.shift.iter().all(|c| c.abs() < 1e-5), "{:?}", rig.shift);
        assert_eq!(rotunda, [0.0, 0.0]);
    }

    #[test]
    fn the_slide_shares_sum_to_one_and_are_zero_at_rest() {
        let (json, _) = rig_gltf();
        let (rig, _) = read_rig(RIG_XML, &json).unwrap();
        let sections: Vec<&RigPart> = rig.parts.iter().filter(|p| p.dataref.ends_with("jw_tunnel_extension")).collect();
        assert_eq!(sections.len(), 2);
        let mut slope = 0.0f32;
        for p in &sections {
            assert!(p.slides && p.axis == [0.0, 0.0, 1.0], "slides along the tunnel: {p:?}");
            assert_eq!(p.keys.len(), 2, "{:?}", p.keys);
            let ((l0, d0), (l1, d1)) = (p.keys[0], p.keys[1]);
            // Reach 14.56..32.46 m, parked 16.51: the row's size code 2
            // (17..38 m); its keys sit at the code's ends, as Laminar's do.
            assert!((l0 - 17.0).abs() < 0.01 && (l1 - 38.0).abs() < 0.01, "keys at the size code's range: {:?}", p.keys);
            slope += (d1 - d0) / (l1 - l0);
            let at_rest = d0 + (16.51 - l0) * (d1 - d0) / (l1 - l0);
            assert!(at_rest.abs() < 1e-3, "zero at rest: {at_rest}");
        }
        assert!((slope - 1.0).abs() < 1e-4, "the sections together move as far as the length changes: {slope}");
    }

    #[test]
    fn a_jetway_whose_reach_ends_short_of_the_sim_shortest_length_parks_in_its_rest_pose() {
        // The pivot 1.74 m out puts the rest at 6.01 m and the sections'
        // limits (1.5 m and 2.0 m of travel) end the reach near 8.2 m, under
        // the 11 m the shortest size code starts at: the sim parks it at
        // 11 m, which the model can only show in its rest pose, and no
        // section is pushed past its own travel at any length of the range.
        let (mut json, _) = rig_gltf();
        json["nodes"][5]["translation"][0] = serde_json::json!(1.74);
        let xml = RIG_XML.replace(r#"<X min="0.6" max="9.0"/>"#, r#"<X min="0.6" max="2.1"/>"#).replace(r#"<X min="0.4" max="9.9"/>"#, r#"<X min="1.0" max="3.0"/>"#);
        let mut notes = Vec::new();
        let (rig, _) = read_rig_noting(&xml, &json, None, &mut notes).unwrap();
        let (rest, (_, hi), _) = measure(&xml, &json).unwrap();
        assert!((rest - 6.01).abs() < 1e-3 && hi < 11.0 - 0.005, "rest {rest}, reach {hi}");
        let sections: Vec<&RigPart> = rig.parts.iter().filter(|p| p.dataref.ends_with("jw_tunnel_extension") && ["Bone02", "Bone03"].contains(&p.node.as_str())).collect();
        assert_eq!(sections.len(), 2, "{sections:?}");
        for (p, travel) in sections.iter().zip([1.5f32, 2.0]) {
            let ((l0, d0), (l1, d1)) = (p.keys[0], p.keys[1]);
            assert!((l0 - 11.0).abs() < 0.01 && (l1 - 23.0).abs() < 0.01, "keys at the size code's range: {:?}", p.keys);
            assert!(d0.abs() < 1e-6, "parked at the shortest length, in its rest pose: {:?}", p.keys);
            assert!(d1 <= travel + 1e-6 && d1 >= 0.0, "never past the section's own travel {travel}: {:?}", p.keys);
        }
        assert!(notes.iter().any(|n| n.contains("rest pose")), "the case is noted: {notes:?}");
        // The wheel leg's pitch nest makes up the sim's longer tunnel
        // (11 m) against the rest pose's 6.01 m: slides of half the
        // difference at the shortest length.
        let nest: Vec<&RigPart> = rig.parts.iter().filter(|p| p.node == "Bone08" && p.dataref.ends_with("jw_tunnel_extension")).collect();
        assert_eq!(nest.len(), 4, "{nest:?}");
        for p in nest {
            assert!((p.keys[0].1.abs() - (11.0 - 6.01) / 2.0).abs() < 1e-3, "{:?}", p.keys);
        }
    }

    #[test]
    fn the_extension_keys_follow_the_rows_size_code() {
        // Bone03 sliding 10.1 m further reaches 42.56 m: size code 3
        // (20..47 m) covers the most of 16.51..42.56, so the keys sit at 20
        // and 47, and the slides stay one straight line through rest.
        let (json, _) = rig_gltf();
        let xml = RIG_XML.replace(r#"<X min="0.4" max="9.9"/>"#, r#"<X min="0.4" max="20.0"/>"#);
        let (rig, _) = read_rig(&xml, &json).unwrap();
        for p in rig.parts.iter().filter(|p| p.dataref.ends_with("jw_tunnel_extension")) {
            let ((l0, d0), (l1, d1)) = (p.keys[0], p.keys[1]);
            assert!((l0 - 20.0).abs() < 1e-3 && (l1 - 47.0).abs() < 1e-3, "{:?}", p.keys);
            assert!((d0 + (16.51 - l0) * (d1 - d0) / (l1 - l0)).abs() < 1e-3, "zero at rest: {:?}", p.keys);
        }
    }

    #[test]
    fn a_model_without_a_sliding_bone_gets_no_rig() {
        let (json, _) = rig_gltf();
        let xml = RIG_XML.replace(r#"<X min="0.6" max="9.0"/>"#, "<X/>").replace(r#"<X min="0.4" max="9.9"/>"#, "<X/>");
        assert!(read_rig(&xml, &json).is_none());
        let mut notes = Vec::new();
        assert!(read_rig_noting(&xml, &json, None, &mut notes).is_none());
        assert!(notes.is_empty(), "no slide on another axis either: {notes:?}");
    }

    #[test]
    fn a_model_folder_whose_section_only_lifts_notes_it_once() {
        // The folder still measures as a jetway, without a rotunda (X-Plane's
        // default jetway stands at its gates), and the note comes with it.
        let root = tempfile::tempdir().unwrap();
        let dir = write_simobject(root.path());
        let xml = std::fs::read_to_string(dir.join("jw.xml"))
            .unwrap()
            .replace(r#"<X min="0.6" max="9.0"/>"#, r#"<Y min="-2.7" max="0.0"/>"#)
            .replace(r#"<X min="0.4" max="9.9"/>"#, "<X/>");
        std::fs::write(dir.join("jw.xml"), xml).unwrap();
        let mut notes = Vec::new();
        let (_, _, rotunda) = measure_folder_noting(&dir, &mut notes).expect("still a jetway");
        assert_eq!(rotunda, None);
        assert_eq!(notes.len(), 1, "{notes:?}");
        assert!(notes[0].contains("lifts along Y"), "{notes:?}");
        // A rig that reads leaves its notes to the object pass.
        let other = tempfile::tempdir().unwrap();
        let fine = write_simobject(other.path());
        let mut notes = Vec::new();
        assert!(measure_folder_noting(&fine, &mut notes).is_some_and(|m| m.2.is_some()));
        assert!(notes.is_empty(), "{notes:?}");
    }

    /// `xml` followed, as Mombasa's, Sharjah's and Islamabad's jetway XMLs
    /// are, by a second top-level element after its root.
    fn with_trailing(xml: &str) -> String {
        format!("{xml}\r\n\r\n\r\n<ModelBehaviors>\r\n\t<Include Path=\"Asobo\\Misc\\SimObjects.xml\"/>\r\n</ModelBehaviors>\r\n")
    }

    #[test]
    fn a_model_xml_with_a_second_top_level_element_reads_leniently() {
        // MSFS reads the jetway XMLs that follow `</ModelInfo>` with a
        // `<ModelBehaviors>` element; roxmltree stops at it.
        let trailing = with_trailing(RIG_XML);
        assert!(roxmltree::Document::parse(&trailing).is_err(), "not well-formed");
        assert!(matches!(lenient_xml(RIG_XML), Cow::Borrowed(_)), "a well-formed XML is read as it is");
        let read = lenient_xml(&trailing);
        assert!(matches!(read, Cow::Owned(_)));
        let doc = roxmltree::Document::parse(&read).expect("read leniently");
        assert!(["ModelInfo", "ModelBehaviors", "IKChain"].iter().all(|t| doc.descendants().any(|n| n.has_tag_name(*t))));
        let (json, _) = rig_gltf();
        let plain = read_rig(RIG_XML, &json).unwrap();
        assert_eq!(read_rig(&trailing, &json), Some(plain.clone()), "the same rig");
        assert_eq!(measure(&trailing, &json), measure(RIG_XML, &json));
        // With an XML declaration in front, and a byte-order mark before it.
        for declared in [format!("<?xml version=\"1.0\"?>\r\n{trailing}"), format!("\u{feff}<?xml version=\"1.0\" encoding=\"utf-8\" ?>\n{trailing}")] {
            assert!(matches!(lenient_xml(&declared), Cow::Owned(ref x) if x.starts_with("<?xml")), "{declared}");
            assert_eq!(read_rig(&declared, &json), Some(plain.clone()), "{declared}");
        }
        // The wheel templates in the trailing element still name the wheel
        // parts (`template_anim` reads text).
        let component = &RIG_XML[RIG_XML.find("<Component").unwrap()..RIG_XML.find("</ModelInfo>").unwrap()];
        let moved = format!("{}\n<ModelBehaviors>{component}</ModelBehaviors>", RIG_XML.replace(component, ""));
        assert!(roxmltree::Document::parse(&moved).is_err());
        assert_eq!(read_rig(&moved, &json), Some(plain), "the wheels found in the trailing element");
    }

    #[test]
    fn an_element_with_a_nameless_attribute_is_cut_and_the_rest_reads() {
        // Bahrain's bahrainjetway.xml (line 56) and Madinah's
        // madinajetway.xml (line 51) write a nameless attribute inside an
        // <IKConstraint>, `<Z="90.0"/>`. MSFS reads past it; so does
        // `lenient_xml`, which cuts that one element out.
        let (json, _) = rig_gltf();
        let plain = read_rig(RIG_XML, &json).unwrap();
        let bad = RIG_XML.replace("<Node>Bone08</Node><X/>", r#"<Node>Bone08</Node><Z="90.0"/><X/>"#);
        assert!(roxmltree::Document::parse(&bad).is_err());
        let read = lenient_xml(&bad);
        assert!(matches!(read, Cow::Owned(ref x) if !x.contains("<Z=") && x.contains("<Node>Bone08</Node><X/>")), "{read}");
        assert_eq!(read_rig(&bad, &json), Some(plain.clone()), "the same rig");
        // Other shapes: a quoted '>' in the value, a second attribute, an
        // element that closes with its own end tag, single quotes.
        for cut in [r#"<Z="a>b"/>"#, r#"<Z="90.0" Y="1"/>"#, r#"<Z="90.0"></Z>"#, "<Z='90.0'/>"] {
            let bad = RIG_XML.replace("<Node>Bone08</Node><X/>", &format!("<Node>Bone08</Node>{cut}<X/>"));
            assert!(matches!(lenient_xml(&bad), Cow::Owned(ref x) if x == &RIG_XML.to_string()), "{cut}");
        }
        // Both faults in one file: the nameless attribute inside the root
        // and a second top-level element after it, even one with its own.
        let both = with_trailing(&bad).replace("<Include Path", r#"<Y="2"/><Include Path"#);
        assert!(roxmltree::Document::parse(&both).is_err());
        let read = lenient_xml(&both);
        let doc = roxmltree::Document::parse(&read).expect("both repairs applied");
        assert!(["ModelInfo", "ModelBehaviors", "IKChain"].iter().all(|t| doc.descendants().any(|n| n.has_tag_name(*t))));
        assert!(!read.contains("<Z=") && !read.contains("<Y="), "{read}");
        assert_eq!(read_rig(&both, &json), Some(plain), "the same rig");
        // At most eight elements are cut; a ninth leaves the text to report.
        let many = RIG_XML.replace("<Node>Bone08</Node><X/>", &format!("<Node>Bone08</Node>{}<X/>", r#"<Z="1"/>"#.repeat(9)));
        assert!(matches!(lenient_xml(&many), Cow::Borrowed(_)));
        let eight = RIG_XML.replace("<Node>Bone08</Node><X/>", &format!("<Node>Bone08</Node>{}<X/>", r#"<Z="1"/>"#.repeat(8)));
        assert!(matches!(lenient_xml(&eight), Cow::Owned(_)));
    }

    #[test]
    fn a_model_folder_whose_xml_has_a_nameless_attribute_reads_and_is_logged_as_lenient() {
        let plain_root = tempfile::tempdir().unwrap();
        let plain = write_simobject(plain_root.path());
        let root = tempfile::tempdir().unwrap();
        let dir = write_simobject(root.path());
        let xml = std::fs::read_to_string(dir.join("jw.xml")).unwrap().replace("<Node>Bone08</Node><X/>", r#"<Node>Bone08</Node><Z="90.0"/><X/>"#);
        std::fs::write(dir.join("jw.xml"), xml).unwrap();
        assert!(read_leniently(&dir) && !read_leniently(&plain));
        let mut notes = Vec::new();
        assert_eq!(measure_folder_noting(&dir, &mut notes), measure_folder(&plain));
        assert!(measure_folder_noting(&dir, &mut notes).is_some() && notes.is_empty(), "{notes:?}");
    }

    #[test]
    fn a_model_xml_that_is_not_well_formed_still_does_not_read_and_says_where() {
        // A fault no leniency reads (a mismatched end tag). Its folder,
        // which names a jetway chain, is noted with the line; a model
        // without one (a vehicle, a tree) is not.
        let bad = RIG_XML.replace("<Node>Bone08</Node><X/>", "<Node>Bone08</Nod><X/>");
        assert!(matches!(lenient_xml(&bad), Cow::Borrowed(_)));
        let (json, _) = rig_gltf();
        assert!(read_rig(&with_trailing(&bad), &json).is_none());
        let root = tempfile::tempdir().unwrap();
        let dir = write_simobject(root.path());
        let xml = std::fs::read_to_string(dir.join("jw.xml")).unwrap().replace("<Node>Bone08</Node><X/>", "<Node>Bone08</Nod><X/>");
        let line = xml.lines().position(|l| l.contains("</Nod>")).unwrap() + 1;
        std::fs::write(dir.join("jw.xml"), &xml).unwrap();
        let mut notes = Vec::new();
        assert!(measure_folder_noting(&dir, &mut notes).is_none());
        assert_eq!(notes.len(), 1, "{notes:?}");
        assert!(notes[0].contains("not well-formed") && notes[0].contains("jw.xml") && notes[0].contains(&format!("at {line}:")), "{notes:?}");
        let chainless = xml.replace("IK_MainHandle", "IK_Other");
        std::fs::write(dir.join("jw.xml"), chainless).unwrap();
        let mut notes = Vec::new();
        assert!(measure_folder_noting(&dir, &mut notes).is_none());
        assert!(notes.is_empty(), "{notes:?}");
    }

    #[test]
    fn a_model_folder_whose_xml_has_a_second_top_level_element_gets_its_rig_and_levels() {
        let plain_root = tempfile::tempdir().unwrap();
        let plain = write_simobject(plain_root.path());
        let root = tempfile::tempdir().unwrap();
        let dir = write_simobject(root.path());
        let xml = with_trailing(&std::fs::read_to_string(dir.join("jw.xml")).unwrap());
        std::fs::write(dir.join("jw.xml"), xml).unwrap();
        assert!(read_leniently(&dir) && !read_leniently(&plain));
        assert_eq!(measure_folder(&dir), measure_folder(&plain));
        let (files, want) = (jetway_files(&dir).expect("the rig reads"), jetway_files(&plain).unwrap());
        assert_eq!((files.rig, files.lods.len(), files.stem), (want.rig.clone(), want.lods.len(), want.stem));
        // Included files read leniently too: the animation file followed by
        // a second element, and the model XML's behaviour include moved to
        // the element after its root.
        let root = tempfile::tempdir().unwrap();
        let dir = write_simobject_with_includes(root.path());
        let sim = dir.parent().unwrap();
        let anim = with_trailing(&std::fs::read_to_string(sim.join("anim.xml")).unwrap());
        std::fs::write(sim.join("anim.xml"), anim).unwrap();
        let behaviours = r#"<Behaviors><IncludeBase File=".\..\beh.xml"/></Behaviors>"#;
        let xml = std::fs::read_to_string(dir.join("jw.xml")).unwrap().replace(behaviours, "");
        std::fs::write(dir.join("jw.xml"), format!("{xml}\n<ModelBehaviors>{behaviours}</ModelBehaviors>\n")).unwrap();
        assert_eq!(jetway_files(&dir).map(|f| f.rig), Some(want.rig), "the same rig as from one file");
    }

    /// `p` turned by `deg` about +Y through `pivot`, right-handed: a
    /// positive turn takes +Z towards +X, as the writer turns a part.
    fn yawed(p: [f32; 3], pivot: [f32; 3], deg: f32) -> [f32; 3] {
        let (s, c) = deg.to_radians().sin_cos();
        let (x, z) = (p[0] - pivot[0], p[2] - pivot[2]);
        [pivot[0] + x * c + z * s, p[1], pivot[2] - x * s + z * c]
    }

    /// `RIG_XML` with Bone02 limited 2.7 m along its parent's Z (across
    /// the tunnel, which runs along model +X) and Bone03 free: ESSA's T5AB
    /// pattern, one end box sliding along its own length on a bridge.
    fn cross_xml() -> String {
        RIG_XML
            .replace(r#"<X min="0.6" max="9.0"/>"#, r#"<Z min="-2.7" max="0.0"/>"#)
            .replace(r#"<X min="0.4" max="9.9"/>"#, "<X/>")
    }

    #[test]
    fn a_section_limited_across_the_tunnel_slides_across_and_turns_the_bridge_back() {
        let (json, _) = rig_gltf();
        let mut notes = Vec::new();
        let (rig, rotunda) = read_rig_noting(&cross_xml(), &json, None, &mut notes).expect("read as a cross slide");
        assert!(notes.is_empty(), "{notes:?}");
        assert_eq!(rotunda, [0.0, 0.0]);
        let nodes: Vec<&str> = rig.parts.iter().map(|p| p.node.as_str()).collect();
        // The cab: the sim's-point chain (nine parts, on the slide, ahead of
        // the turn back), the turn back and the cab turn.
        assert_eq!(
            nodes,
            // Then the leg's elevation, its slide for its own place and its
            // nest for the length it does not follow (the box slides across
            // the tunnel).
            [
                &["Rotation_Base", "Rotation_Base", "Bone01", "Bone02"][..],
                &["RotationEndBone"; 11],
                &["Bone08"; 10],
                &["Wheel_Ctrl_Orient", "Wheel_Ctrl_Rotate"]
            ]
            .concat()
        );
        let (back, pitch, slide) = (&rig.parts[1], &rig.parts[2], &rig.parts[3]);
        assert_eq!((back.dataref, back.slides, back.axis, back.parent), (JW_EXTENSION, false, [0.0, 1.0, 0.0], Some(0)));
        assert_eq!((pitch.dataref, pitch.parent), (JW_PITCH, Some(1)));
        assert_eq!((slide.dataref, slide.slides, slide.parent), (JW_EXTENSION, true, Some(2)));
        assert!(about(slide.axis, [-1.0, 0.0, 0.0]), "the parent's Z, turned into rig space: {:?}", slide.axis);
        // The cab turns back the other way on its own pivot, so it faces the
        // door at the sim's cab rotation from the sim's line.
        let c = cab_turn(&rig);
        let counter = &rig.parts[c - 1];
        assert_eq!(
            (counter.node.as_str(), counter.dataref, counter.slides, counter.axis, counter.parent),
            ("RotationEndBone", JW_EXTENSION, false, [0.0, 1.0, 0.0], Some(c - 2))
        );
        assert_eq!((rig.parts[c - 10].parent, rig.parts.iter().rposition(|p| p.node == "RotationEndBone")), (Some(3), Some(c)), "the chain rides on the slide, the cab turn last");
        assert_eq!(counter.keys, back.keys.iter().map(|&(l, d)| (l, -d)).collect::<Vec<_>>());
        assert_eq!(rig.parts[c].parent, Some(c - 1));
        for keys in [&back.keys, &slide.keys] {
            assert!(keys.len() >= 2 && keys.len() <= 64, "{keys:?}");
            assert!(keys.windows(2).all(|w| w[1].0 > w[0].0), "ascending lengths: {keys:?}");
            assert!((keys[0].0 - 11.0).abs() < 1e-3 && (keys.last().unwrap().0 - 23.0).abs() < 1e-3, "the size code's range: {keys:?}");
        }
        assert!((keyed(&slide.keys, 16.51)).abs() < 1e-3 && keyed(&back.keys, 16.51).abs() < 1e-3, "nothing moves at rest");
        // The docking point (the chain end, rig (0, 4, 16.51)) slid along the
        // part's axis and turned back about the rotunda lies on the sim's
        // line, +Z, at the sim's length, clamped to the model's reach
        // 16.51..16.7294 m.
        for l in [11.0f32, 16.51, 16.6, 16.7, 16.7294, 20.0, 23.0] {
            let t = keyed(&slide.keys, l);
            let slid = [slide.axis[0] * t, 4.0 + slide.axis[1] * t, 16.51 + slide.axis[2] * t];
            let d = yawed(slid, [0.0, 0.0, 0.0], keyed(&back.keys, l));
            let want = l.clamp(16.51, 16.7294);
            assert!(d[0].abs() < 0.01 && (d[2] - want).abs() < 0.01, "{l} m: {d:?}, want (0, 4, {want})");
        }
    }

    #[test]
    fn a_cross_slide_measures_its_reach() {
        let (json, _) = rig_gltf();
        let (rest, (lo, hi), angle) = measure(&cross_xml(), &json).unwrap();
        assert!((rest - 16.51).abs() < 1e-3 && (lo - 16.51).abs() < 1e-3 && (hi - 16.7294).abs() < 1e-3, "{rest} {lo} {hi}");
        assert!((angle - 90.0).abs() < 1e-3);
        // Limited towards +Z instead, the same reach the other way round.
        let xml = cross_xml().replace(r#"<Z min="-2.7" max="0.0"/>"#, r#"<Z min="0.0" max="2.7"/>"#);
        let (_, (lo, hi), _) = measure(&xml, &json).unwrap();
        assert!((lo - 16.51).abs() < 1e-3 && (hi - 16.7294).abs() < 1e-3, "{lo} {hi}");
    }

    #[test]
    fn a_cross_slide_keeps_the_sim_from_swinging_the_bridge_for_doors_msfs_reaches() {
        // A door MSFS reaches lies on the box's own travel: at 16.7 m it is
        // at heading atan2(sqrt(16.7² - 16.51²), 16.51) = 8.69° off the
        // parked line. The sim swings the jetway there by jw_base_rotation,
        // and the turn back by the length cancels it.
        let (json, _) = rig_gltf();
        let (rig, _) = read_rig(&cross_xml(), &json).unwrap();
        let back = &rig.parts[1];
        let door = (16.7f32.powi(2) - 16.51f32.powi(2)).sqrt().atan2(16.51).to_degrees();
        assert!((keyed(&back.keys, 16.7) + door).abs() < 0.05, "turn back {} for a door at {door}", keyed(&back.keys, 16.7));
    }

    /// `xml` with the cab joint's free heading limited to `limit`.
    fn cab_heading(xml: &str, limit: &str) -> String {
        xml.replace("<Node>RotationEndBone</Node><Heading/>", &format!("<Node>RotationEndBone</Node>{limit}"))
    }

    #[test]
    fn a_cab_joint_whose_heading_is_locked_does_not_turn() {
        // ESSA's T5AB: the end box, its signs and hood hang under the cab
        // joint, whose heading MSFS locks to a hundredth of a degree. No cab
        // part, so no counter-turn either; the rest is the free cab's rig.
        let (json, _) = rig_gltf();
        let xml = cab_heading(&cross_xml(), r#"<Heading min="-0.01" max="0.01"/>"#);
        let mut notes = Vec::new();
        let (rig, _) = read_rig_noting(&xml, &json, None, &mut notes).expect("still a cross slide");
        assert!(notes.is_empty(), "{notes:?}");
        // No cab turn and no counter-turn: on the cab node only the
        // sim's-point chain, which the sim's cab rotation still steers (see
        // `a_locked_cab_meets_the_sims_point_by_the_sims_turn`).
        assert!(cab_part(&rig).is_none(), "{:?}", rig.parts);
        assert!(rig.parts.iter().all(|p| p.dataref != JW_EXTENSION || p.node != "RotationEndBone"), "{:?}", rig.parts);
        let nodes: Vec<&str> = rig.parts.iter().map(|p| p.node.as_str()).collect();
        // And the leg's elevation, its slide for its own place and its nest.
        assert_eq!(
            nodes,
            [&["Rotation_Base", "Rotation_Base", "Bone01", "Bone02"][..], &["RotationEndBone"; 9], &["Bone08"; 10], &["Wheel_Ctrl_Orient", "Wheel_Ctrl_Rotate"]].concat()
        );
        assert_eq!((rig.parts[4].parent, rig.parts[13].parent), (Some(3), Some(3)), "the chain and the leg ride on the slide");
        let (free, _) = read_rig(&cross_xml(), &json).unwrap();
        assert_eq!(rig.parts[1].keys, free.parts[1].keys, "the same turn back");
        assert_eq!(rig.parts[3].keys, free.parts[3].keys, "the same slide");
        assert_eq!(rig.parts[3].axis, free.parts[3].axis);
    }

    #[test]
    fn a_locked_cab_on_an_ordinary_jetway_does_not_turn_either() {
        let (json, _) = rig_gltf();
        let xml = cab_heading(RIG_XML, r#"<Heading min="-0.01" max="0.01"/>"#);
        let (rig, _) = read_rig(&xml, &json).unwrap();
        let nodes: Vec<&str> = rig.parts.iter().map(|p| p.node.as_str()).collect();
        // No cab turn: on the cab node only the sim's-point chain; then the
        // leg's elevation and its slide for its own place.
        assert_eq!(
            nodes,
            [&["Rotation_Base", "Bone01", "Bone02", "Bone03"][..], &["RotationEndBone"; 9], &["Bone08", "Bone08", "Wheel_Ctrl_Orient", "Wheel_Ctrl_Rotate"]].concat()
        );
        let drivers: Vec<&str> = rig.parts.iter().map(|p| p.dataref.rsplit('/').next().unwrap()).collect();
        let (turn, pitch) = ("jw_cabin_rotation", "jw_tunnel_pitch");
        assert_eq!(
            drivers,
            [
                &["jw_base_rotation", "jw_tunnel_pitch", "jw_tunnel_extension", "jw_tunnel_extension"][..],
                &[turn, turn, turn, pitch, pitch, turn, turn, turn, pitch],
                &["jw_bogie_elevation", "jw_tunnel_pitch", "jw_bogie_rotation", "jw_wheel_left"]
            ]
            .concat()
        );
        assert!(cab_part(&rig).is_none(), "no cab turn: {:?}", rig.parts);
        let parents: Vec<Option<usize>> = rig.parts.iter().map(|p| p.parent).collect();
        let chain: Vec<Option<usize>> = (3..12).map(Some).collect();
        assert_eq!(
            parents,
            [&[None, Some(0), Some(1), Some(2)][..], &chain, &[Some(3), Some(13), Some(14), Some(15)]].concat(),
            "the leg rides on Bone03, its slide on the leg"
        );
    }

    #[test]
    fn a_cab_heading_limit_of_a_degree_or_more_still_turns() {
        let (json, _) = rig_gltf();
        let xml = cab_heading(RIG_XML, r#"<Heading min="-45" max="45"/>"#);
        let (rig, _) = read_rig(&xml, &json).unwrap();
        let cab = &rig.parts[cab_turn(&rig)];
        assert_eq!(cab.node, "RotationEndBone");
        assert_eq!(cab.keys, CAB_TURN_KEYS);
    }

    #[test]
    fn a_section_that_only_lifts_is_still_not_read_and_says_so() {
        // A Y limit on an unrotated bone lifts the tunnel: no horizontal
        // travel, no rig, one note.
        let (json, _) = rig_gltf();
        let xml = RIG_XML
            .replace(r#"<X min="0.6" max="9.0"/>"#, r#"<Y min="-2.7" max="0.0"/>"#)
            .replace(r#"<X min="0.4" max="9.9"/>"#, "<X/>");
        let mut notes = Vec::new();
        assert!(read_rig_noting(&xml, &json, None, &mut notes).is_none());
        assert_eq!(notes.len(), 1, "{notes:?}");
        assert!(notes[0].contains("lifts along Y"), "{notes:?}");
        assert!(measure(&xml, &json).is_some_and(|(_, (lo, hi), _)| (lo - 16.51).abs() < 1e-3 && (hi - 16.51).abs() < 1e-3));
    }

    /// A cross rig's docking point, `end` in rig space at rest, slid by its
    /// slide part and turned by its turn back, lies on the sim's line (+Z)
    /// at each of `lengths`, clamped to `reach`.
    fn assert_docks_on_line(rig: &Rig, end: [f32; 3], lengths: &[f32], reach: (f32, f32)) {
        let slide = rig.parts.iter().find(|p| p.dataref == JW_EXTENSION && p.slides).expect("a slide");
        let back = rig.parts.iter().find(|p| p.dataref == JW_EXTENSION && !p.slides).expect("a turn back");
        for &l in lengths {
            let t = keyed(&slide.keys, l);
            let slid = [end[0] + slide.axis[0] * t, end[1] + slide.axis[1] * t, end[2] + slide.axis[2] * t];
            let d = yawed(slid, [0.0; 3], keyed(&back.keys, l));
            let want = l.clamp(reach.0, reach.1);
            assert!(d[0].abs() < 0.01 && (d[2] - want).abs() < 0.01, "{l} m: {d:?}, want (0, {}, {want})", end[1]);
        }
    }

    #[test]
    fn an_inverted_limit_is_no_slide() {
        // A limit whose min lies above its max, or is not a number, names no
        // travel: no rig and the parked reach, not a panic that fails the
        // whole airport.
        let (json, _) = rig_gltf();
        for z in [r#"<Z min="0.0" max="-2.7"/>"#, r#"<Z min="NaN" max="0.0"/>"#] {
            let xml = cross_xml().replace(r#"<Z min="-2.7" max="0.0"/>"#, z);
            assert!(read_rig_noting(&xml, &json, None, &mut Vec::new()).is_none(), "{z}");
            let (rest, (lo, hi), _) = measure(&xml, &json).unwrap();
            assert!((rest - 16.51).abs() < 1e-3 && lo == rest && hi == rest, "{z}: {rest} {lo} {hi}");
        }
    }

    #[test]
    fn an_oblique_cross_slide_keeps_the_docking_point_on_the_line() {
        // ESSA's T5AB shape: the chain end 4 m off the line the box slides
        // along (Pivot at model z -4), so the slide lengthens the jetway from
        // 16.988 m to sqrt(16.51² + 6.7²) = 17.818 m.
        let (mut json, _) = rig_gltf();
        json["nodes"][5]["translation"][2] = Value::from(-4.0);
        let (rig, _) = read_rig(&cross_xml(), &json).expect("a cross slide");
        let (rest, far) = (16.51f32.hypot(4.0), 16.51f32.hypot(6.7));
        let slide = rig.parts.iter().find(|p| p.dataref == JW_EXTENSION && p.slides).unwrap();
        assert!(keyed(&slide.keys, rest).abs() < 1e-3 && keyed(&slide.keys, 17.5) < 0.0, "{:?}", slide.keys);
        assert_docks_on_line(&rig, [0.0, 4.0, rest], &[11.0, rest, 17.2, 17.5, far, 20.0, 23.0], (rest, far));
    }

    #[test]
    fn a_cross_slide_straight_across_is_not_lost_to_float_noise() {
        // The chain end a micrometre off the line the box slides along (real
        // models carry such noise): the box still slides and the turn back
        // is written.
        let (mut json, _) = rig_gltf();
        json["nodes"][5]["translation"][2] = Value::from(1e-6);
        let (rig, _) = read_rig(&cross_xml(), &json).expect("a cross slide");
        let slide = rig.parts.iter().find(|p| p.dataref == JW_EXTENSION && p.slides).unwrap();
        let want = -(16.7f32.powi(2) - 16.51f32.powi(2)).sqrt();
        assert!((keyed(&slide.keys, 16.7) - want).abs() < 0.01, "{} against {want}: {:?}", keyed(&slide.keys, 16.7), slide.keys);
        assert_eq!((rig.parts[1].dataref, rig.parts[1].slides), (JW_EXTENSION, false), "the turn back: {:?}", rig.parts);
        assert_docks_on_line(&rig, [0.0, 4.0, 16.51], &[16.6, 16.7, 20.0], (16.51, 16.7294));
    }

    #[test]
    fn a_cross_slide_whose_travel_passes_the_foot_follows_its_root_through_rest() {
        // The oblique box free from -1 m to +10 m: its far end (+10, 17.566
        // m) reaches farther than its near end (-1, 17.251 m) only by first
        // passing the foot of the perpendicular (+4, 16.51 m). From rest the
        // slide follows the root through rest: a longer tunnel takes it
        // towards -1, not 8 m across in one jump, and a shorter one towards
        // the foot.
        let (mut json, _) = rig_gltf();
        json["nodes"][5]["translation"][2] = Value::from(-4.0);
        let xml = cross_xml().replace(r#"<Z min="-2.7" max="0.0"/>"#, r#"<Z min="-1.0" max="10.0"/>"#);
        let (rig, _) = read_rig(&xml, &json).expect("a cross slide");
        let (rest, near) = (16.51f32.hypot(4.0), 16.51f32.hypot(5.0));
        let slide = rig.parts.iter().find(|p| p.dataref == JW_EXTENSION && p.slides).unwrap();
        let t = keyed(&slide.keys, 17.0);
        assert!(t < 0.0 && t > -0.2, "{t}: {:?}", slide.keys);
        assert_docks_on_line(&rig, [0.0, 4.0, rest], &[16.7, 17.0, 17.1, near], (16.51, near));
    }

    #[test]
    fn a_cross_slide_holds_still_within_the_rows_rounding_of_the_parked_length() {
        // The `1500` row writes the parked length to the centimetre: a sim
        // length up to 5 mm either side of rest leaves the box and the bridge
        // where MSFS parks them (the square root would slide the box 0.41 m
        // at 5 mm past rest).
        let (json, _) = rig_gltf();
        let (rig, _) = read_rig(&cross_xml(), &json).unwrap();
        let (back, slide) = (&rig.parts[1], &rig.parts[3]);
        for l in [16.506f32, 16.51, 16.514] {
            assert_eq!((keyed(&slide.keys, l), keyed(&back.keys, l)), (0.0, 0.0), "{l}: {:?} {:?}", slide.keys, back.keys);
        }
    }

    #[test]
    fn a_lift_under_a_pitched_tunnel_is_still_a_lift() {
        // Bone02 limited along its parent's Y under a tunnel pitched 0.5°:
        // its 2.7 m of travel runs 0.5° off vertical and moves the docking
        // point 2.4 cm along the tunnel. Read as a cross slide, a sim length
        // a few centimetres past rest would drop the section metres; it is a
        // lift.
        let (mut json, _) = rig_gltf();
        let h = 0.25f64.to_radians();
        json["nodes"][2]["rotation"] = serde_json::json!([0.0, 0.0, h.sin(), h.cos()]);
        let xml = cross_xml().replace(r#"<Z min="-2.7" max="0.0"/>"#, r#"<Y min="-2.7" max="0.0"/>"#);
        let mut notes = Vec::new();
        assert!(read_rig_noting(&xml, &json, None, &mut notes).is_none());
        assert!(notes.len() == 1 && notes[0].contains("lifts along Y"), "{notes:?}");
        let (rest, (lo, hi), _) = measure(&xml, &json).unwrap();
        assert!(lo == rest && hi == rest, "{rest} {lo} {hi}");
    }

    #[test]
    fn parts_on_the_rotunda_ride_on_a_cross_slides_turn_back() {
        // A second skeleton under the rotunda that the extension clip slides
        // (iniBuilds' "_ini" wheel arms, `with_extension_clip`) holds still
        // with the bridge: it rides on the turn back, not on the sim's swing.
        let (json, bin) = with_extension_clip([9.0, 0.0, 0.0]);
        let (rig, _) = read_rig_noting(&cross_xml(), &json, Some(&bin), &mut Vec::new()).expect("a cross slide");
        assert_eq!((rig.parts[1].node.as_str(), rig.parts[1].dataref, rig.parts[1].slides), ("Rotation_Base", JW_EXTENSION, false));
        let arm1 = rig.parts.iter().position(|p| p.node == "Arm1").expect("a part on Arm1");
        assert_eq!(rig.parts[arm1].parent, Some(1), "{:?}", rig.parts);
        assert!(rig.parts.iter().skip(2).all(|p| p.parent != Some(0)), "only the turn back rides on the base: {:?}", rig.parts);
    }

    /// `xml` with the base's free heading locked as ESSA's T5AB locks its
    /// bridge (-0.01..0.01): a fixed bridge.
    fn fixed(xml: &str) -> String {
        xml.replace("<Node>Rotation_Base</Node><Heading/>", r#"<Node>Rotation_Base</Node><Heading min="-0.01" max="0.01"/>"#)
    }

    /// The pitch part's own keys, as Laminar's.
    const LAMINAR_PITCH: [(f32, f32); 3] = [(-10.0, 10.0), (0.0, 0.0), (10.0, -10.0)];

    #[test]
    fn a_fixed_bridge_never_swings() {
        // ESSA's T5AB: the bridge's heading locked, the end box sliding
        // across it. The base part stays (everything rides on it) but turns
        // by nothing; no turn back by the length either.
        let (json, _) = rig_gltf();
        let mut notes = Vec::new();
        let (rig, rotunda) = read_rig_noting(&fixed(&cross_xml()), &json, None, &mut notes).expect("a fixed bridge");
        assert!(notes.is_empty(), "{notes:?}");
        assert_eq!(rotunda, [0.0, 0.0]);
        let base = &rig.parts[0];
        assert_eq!((base.node.as_str(), base.dataref, base.axis, base.parent), ("Rotation_Base", JW_BASE, [0.0, 1.0, 0.0], None));
        assert!(base.keys.len() >= 2 && base.keys.iter().all(|k| k.1 == 0.0), "{:?}", base.keys);
        assert!(rig.parts.iter().all(|p| !(p.dataref == JW_EXTENSION && p.axis == [0.0, 1.0, 0.0])), "no turn back, no lift: {:?}", rig.parts);
        assert!(never_swings(&rig));
        assert!(!never_swings(&read_rig(&cross_xml(), &json).unwrap().0));
        assert!(!never_swings(&read_rig(RIG_XML, &json).unwrap().0));
    }

    #[test]
    fn a_fixed_bridges_end_section_follows_the_bearing_to_the_sims_target_point() {
        // The sim turns a free base by -S for jw_base_rotation S, so the door
        // lies at heading -S: the box slides until the docking point (rig
        // (0, 4, 16.51) at rest) lies on that bearing, up to 9.29 degrees
        // (atan2(2.7, 16.51)) on the side its -2.7..0 travel reaches, and
        // stays at its end beyond; the other side leaves it parked.
        let (json, _) = rig_gltf();
        let (rig, _) = read_rig(&fixed(&cross_xml()), &json).unwrap();
        let slide = rig.parts.iter().find(|p| p.node == "Bone02").expect("the slide");
        assert_eq!((slide.dataref, slide.slides), (JW_BASE, true));
        assert!(about(slide.axis, [-1.0, 0.0, 0.0]), "{:?}", slide.axis);
        assert!(slide.keys.windows(2).all(|w| w[1].0 > w[0].0), "ascending bearings: {:?}", slide.keys);
        assert_eq!((slide.keys[0].0, slide.keys.last().unwrap().0), (-60.0, 60.0), "{:?}", slide.keys);
        let reach = 2.7f32.atan2(16.51).to_degrees();
        for s in [-30.0f32, -9.0, -6.0, -3.0, 0.0, 3.0, 30.0] {
            let t = keyed(&slide.keys, s);
            let d = [slide.axis[0] * t, 4.0 + slide.axis[1] * t, 16.51 + slide.axis[2] * t];
            let heading = d[0].atan2(d[2]).to_degrees();
            if s <= 0.0 && -s <= reach {
                assert!((heading + s).abs() < 0.05, "S {s}: travel {t}, heading {heading}");
            } else if s < 0.0 {
                assert!((t + 2.7).abs() < 1e-4, "S {s}: the end travel, not {t}");
            } else {
                assert!(t.abs() < 1e-6, "S {s}: parked, not {t}");
            }
        }
    }

    /// [`with_contact`] at `height` as a fixed bridge: Bone02 sliding 2.7 m
    /// across the tunnel, Bone03 free, the base's heading locked.
    fn fixed_with_contact(height: f64) -> (Value, Vec<u8>, String) {
        let (json, bin, xml) = with_contact(height);
        let xml = xml.replace(r#"<X min="0.6" max="9.0"/>"#, r#"<Z min="-2.7" max="0.0"/>"#).replace(r#"<X min="0.4" max="9.9"/>"#, "<X/>");
        (json, bin, fixed(&xml))
    }

    /// A fixed bridge's three parts on its pitch node, Bone01, in order:
    /// the bend by the length, the residual by the pitch, Laminar's pitch.
    fn hinge_parts(rig: &Rig) -> [usize; 3] {
        let at: Vec<usize> = (0..rig.parts.len()).filter(|&i| rig.parts[i].node == "Bone01").collect();
        at.try_into().unwrap_or_else(|at| panic!("three parts on the hinge, not {at:?}: {:?}", rig.parts))
    }

    #[test]
    fn a_fixed_bridge_bends_over_the_travel_to_the_door_and_meets_the_sims_floor_on_its_lever() {
        // The docking point 0.5 m above Laminar's 4 m floor, 3.3 m ahead of
        // the cab pivot, so the door stands 19.81 m from the rotunda axis.
        // X-Plane parks every jetway at a random pitch of -1..3 degrees and
        // holds it at its row's length until it first docks. A fixed
        // bridge's row parks it at its size code's shortest length (11 m for
        // size 0), where the sim holds it unbent; the sim then drives its
        // length to D_T / cos p - 0.03, D_T the door's distance less the
        // cab's 2.8 m (2.8 cos r with the cab turned r), and brings it back
        // only to within about 0.1 m of the parked length. So the bend b0
        // that takes the point to 4 m unpitched is keyed by
        // jw_tunnel_extension: none at the shortest length, all of it from
        // 0.1 m short of the shortest length the sim can dock at, the box's
        // shortest reach less 2.8 m (16.51 - 2.8 - 0.1 = 13.61 m), to the
        // size code's end; and a residual keyed by the pitch takes it on to
        // the sim's floor at the door, 4 - (D - 1.27) sin p, D = 19.81 m.
        let (json, _, xml) = fixed_with_contact(4.5);
        let mut notes = Vec::new();
        let (rig, _) = read_rig_noting(&xml, &json, None, &mut notes).expect("a fixed bridge");
        assert!(notes.is_empty(), "{notes:?}");
        assert!(rig.fixed_bridge, "its row parks it at the shortest length");
        let [b, r, q] = hinge_parts(&rig);
        let (bend, residual, pitch) = (&rig.parts[b], &rig.parts[r], &rig.parts[q]);
        assert_eq!((bend.dataref, bend.parent, bend.axis, bend.slides), (JW_EXTENSION, Some(0), [-1.0, 0.0, 0.0], false));
        assert_eq!((residual.dataref, residual.parent, residual.axis, residual.slides), (JW_PITCH, Some(b), [-1.0, 0.0, 0.0], false));
        assert_eq!((pitch.dataref, pitch.parent, pitch.keys.as_slice()), (JW_PITCH, Some(r), LAMINAR_PITCH.as_slice()));
        // b0, far end down: the point 18.49 m down the tunnel and 0.8 m
        // below the hinge (5.3 m) to 1.3 m below it.
        let b0 = -tilt_to(18.49, -0.8, -1.3).unwrap().to_degrees() as f32;
        assert!(b0 < -1.0, "{b0}");
        let (rest, (reach_lo, hi), _) = measure(&xml, &json).unwrap();
        let (from, to) = crate::convert::ramps::tunnel_range(rest, hi);
        // The box slides 2.7 m across the tunnel 16.51 m out: its reach,
        // hypot(16.51, t), is least at rest.
        assert_eq!((from, to), (11.0, 23.0));
        assert!((reach_lo - 16.51).abs() < 1e-3, "{reach_lo}");
        let whole = reach_lo - 2.8 - 0.1;
        assert!((whole - 13.61).abs() < 1e-3, "{whole}");
        let want = [(from, 0.0), (whole, b0), (to, b0)];
        assert_eq!(bend.keys.len(), want.len(), "{:?}", bend.keys);
        for (k, w) in bend.keys.iter().zip(want) {
            assert!((k.0 - w.0).abs() < 1e-4 && (k.1 - w.1).abs() < 1e-3, "{:?} against {want:?}", bend.keys);
        }
        assert_eq!(keyed(&residual.keys, 0.0), 0.0, "{:?}", residual.keys);
        for i in -20..=20 {
            let p = 0.5 * i as f32;
            assert!(keyed(&residual.keys, p).abs() < 1.0, "pitch {p}: {:?}", residual.keys);
        }
        assert!(residual.keys.first().unwrap().0 == -10.0 && residual.keys.last().unwrap().0 == 10.0, "{:?}", residual.keys);
        // Docked at a length the sim docks at (13.61 m on: a cab in line
        // docks 2.8 m short of the door, a cab turned 90 degrees at it; the
        // parked length and 0.3 m past it among them): the whole bend and
        // the residual put the point on the sim's floor at the door, 4 m -
        // (D - 1.27) sin p: no r in it, to first order. D is the docking point's distance at
        // rest, 19.81 m: the point at rest meets the floor exactly (the box
        // slid along its travel stands a little off it, see the spec).
        let (dock, hinge) = ([0.0, 4.5, 19.81], [0.0, 5.3, 1.32]);
        let door = 19.81;
        let turn = |l: f32, p: f32| keyed(&bend.keys, l) + keyed(&residual.keys, p) + keyed(&pitch.keys, p);
        for l in [whole, 14.0, rest, rest + 0.3] {
            for p in [-10.0f32, -5.0, 0.0, 3.0, 10.0] {
                let y = pitched(dock, hinge, turn(l, p))[1];
                let want = 4.0 - (door - 1.27) * p.to_radians().sin();
                assert!((y - want).abs() < 0.01, "{l} m, pitch {p}: {y}, want {want}");
            }
        }
        // Parked at the shortest length, from the airport's load until it
        // first docks: no bend, the point where the sim's pitch puts it
        // (the residual moves it by 1.5 cm at 2 degrees).
        assert_eq!(keyed(&bend.keys, from), 0.0, "{:?}", bend.keys);
        let (parked, pitched_only) = (pitched(dock, hinge, turn(from, 2.0)), pitched(dock, hinge, keyed(&pitch.keys, 2.0)));
        assert!(apart(parked, pitched_only) < 0.02, "{parked:?} against {pitched_only:?}");
        // Brought back after docking, the sim stops within 0.1 m of that
        // length: a few per cent of the bend (3.8 % at 0.1 m, over 2.61 m),
        // not all of it.
        for l in [from + 0.05, from + 0.1] {
            assert!(keyed(&bend.keys, l).abs() < 0.04 * b0.abs(), "{l} m: {:?}", bend.keys);
        }
        // The bend comes in over metres of travel, not centimetres.
        assert!(keyed(&bend.keys, from + 1.3).abs() < 0.6 * b0.abs(), "{:?}", bend.keys);
        assert!(keyed(&bend.keys, from + 0.3).abs() < 0.2 * b0.abs(), "{:?}", bend.keys);
    }

    #[test]
    fn a_fixed_bridge_that_docks_at_its_chain_end_meets_the_sims_floor_at_that_distance() {
        // ESSA's T5AB has its docking point at the chain end: the door stands
        // at the box's reach, 16.51 m from the rotunda axis at rest, and the
        // sim's floor there is 4 m - (16.51 - 1.27) sin p, not the 2.8 sin p
        // lower that a point 2.8 m ahead of the cab pivot would give.
        let (mut json, _) = rig_gltf();
        json["nodes"][5]["translation"] = serde_json::json!([12.24, -0.8, 0.0]);
        let xml = fixed(&cross_xml());
        let mut notes = Vec::new();
        let (rig, _) = read_rig_noting(&xml, &json, None, &mut notes).expect("a fixed bridge");
        assert!(notes.is_empty() && rig.fixed_bridge, "{notes:?}");
        let [b, r, q] = hinge_parts(&rig);
        let (bend, residual, pitch) = (&rig.parts[b], &rig.parts[r], &rig.parts[q]);
        let (dock, hinge) = ([0.0, 4.5, 16.51], [0.0, 5.3, 1.32]);
        let turn = |l: f32, p: f32| keyed(&bend.keys, l) + keyed(&residual.keys, p) + keyed(&pitch.keys, p);
        for l in [13.61f32, 16.51, 16.7] {
            for p in [-10.0f32, -5.0, 0.0, 3.0, 5.0, 10.0] {
                let y = pitched(dock, hinge, turn(l, p))[1];
                let want = 4.0 - (16.51 - 1.27) * p.to_radians().sin();
                assert!((y - want).abs() < 0.01, "{l} m, pitch {p}: {y}, want {want}");
            }
        }
    }

    #[test]
    fn a_fixed_bridge_with_no_room_below_its_bend_keeps_the_ramp_at_its_parked_length() {
        // The same bridge 5.2 m shorter, parked at 11.3 m: the box's
        // shortest reach, less the cab's 2.8 m and 0.1 m, is below the size
        // code's 11 m, too near for the bend to come in over the travel. It
        // keeps the 2 cm ramp round the parked length, and its row keeps
        // that length.
        let (mut json, _, xml) = fixed_with_contact(4.5);
        json["nodes"][5]["translation"] = serde_json::json!([7.03, -1.3, 0.0]);
        let mut notes = Vec::new();
        let (rig, _) = read_rig_noting(&xml, &json, None, &mut notes).expect("a fixed bridge");
        assert!(!rig.fixed_bridge);
        assert!(notes.iter().any(|n| n.contains("no room")), "{notes:?}");
        let [b, ..] = hinge_parts(&rig);
        let bend = &rig.parts[b];
        let (rest, _, _) = measure(&xml, &json).unwrap();
        assert!((rest - 11.3).abs() < 1e-3, "{rest}");
        assert_eq!((keyed(&bend.keys, rest - 0.005), keyed(&bend.keys, rest + 0.005)), (0.0, 0.0), "{:?}", bend.keys);
        assert!(keyed(&bend.keys, rest - 0.1) < -1.0 && keyed(&bend.keys, rest + 0.1) < -1.0, "{:?}", bend.keys);
        assert!(keyed(&bend.keys, 11.0) < -1.0, "{:?}", bend.keys);
    }

    #[test]
    fn a_fixed_bridge_whose_dock_lies_past_its_size_codes_longest_length_says_so() {
        // The same bridge 40 m longer, parked at 56.5 m: past every size
        // code (47 m is the longest), so the first, 11-23 m, is the row's,
        // and the shortest length the sim docks it at (the box's shortest
        // reach 56.5 less the cab's 2.8 m and 0.1 m) is past the size
        // code's longest. The bend keeps the 2 cm ramp round the parked
        // length, its row that length, and the note says which of the two
        // rooms is missing.
        let (mut json, _, xml) = fixed_with_contact(4.5);
        json["nodes"][5]["translation"] = serde_json::json!([52.24, -1.3, 0.0]);
        let mut notes = Vec::new();
        let (rig, _) = read_rig_noting(&xml, &json, None, &mut notes).expect("a fixed bridge");
        assert!(!rig.fixed_bridge);
        assert!(notes.iter().any(|n| n.contains("at or past the size code's longest 23")), "{notes:?}");
        assert!(notes.iter().all(|n| !n.contains("no room")), "{notes:?}");
    }

    #[test]
    fn a_folders_measure_says_whether_its_fixed_bridge_parks_at_the_shortest_length() {
        let dir = tempfile::tempdir().unwrap();
        let folder = write_simobject(dir.path());
        let (spec, _, _) = measure_folder(&folder).unwrap();
        assert!(!spec.fixed_bridge, "a swinging jetway parks where MSFS parks it");
        let (mut json, _, xml) = fixed_with_contact(4.5);
        json["buffers"][0]["uri"] = Value::from("JW_LOD0.bin");
        std::fs::write(folder.join("JW_LOD0.gltf"), serde_json::to_vec(&json).unwrap()).unwrap();
        let xml = xml.replace("<ModelInfo>", r#"<ModelInfo><LODS><LOD minSize="10" ModelFile="JW_LOD0.gltf"/></LODS>"#);
        std::fs::write(folder.join("jw.xml"), xml).unwrap();
        let (spec, _, _) = measure_folder(&folder).unwrap();
        assert!(spec.fixed_bridge);
        assert!((spec.rest_m - 16.51).abs() < 1e-3, "{}", spec.rest_m);
    }

    #[test]
    fn a_free_cab_on_a_fixed_bridge_turns_from_the_line_the_sim_swung_to() {
        // The sim turns the cab by jw_cabin_rotation from the line it swung
        // the tunnel to; the bridge did not swing, so the cab first turns by
        // the base's own Laminar keys on its pivot.
        let (json, _) = rig_gltf();
        let (rig, _) = read_rig(&fixed(&cross_xml()), &json).unwrap();
        let c = rig.parts.iter().position(|p| p.dataref == JW_CABIN).expect("a free cab");
        let turn = &rig.parts[c - 1];
        assert_eq!(
            (turn.node.as_str(), turn.dataref, turn.slides, turn.axis),
            ("RotationEndBone", JW_BASE, false, [0.0, 1.0, 0.0])
        );
        assert_eq!(turn.keys, vec![(-60.0, 60.0), (0.0, 0.0), (60.0, -60.0)]);
        assert_eq!(rig.parts[c].parent, Some(c - 1));
        // A locked cab on a fixed bridge (T5AB) has neither.
        let xml = cab_heading(&fixed(&cross_xml()), r#"<Heading min="-0.01" max="0.01"/>"#);
        let (rig, _) = read_rig(&xml, &json).unwrap();
        assert!(rig.parts.iter().all(|p| p.node != "RotationEndBone"), "{:?}", rig.parts);
    }

    #[test]
    fn a_fixed_bridge_leaves_the_extension_clip_and_says_so() {
        // The extension clip is keyed by the tunnel's length, which a fixed
        // bridge's slide no longer follows: what it would slide stays on
        // the bridge, and the note says so.
        let (json, bin) = with_extension_clip([9.0, 0.0, 0.0]);
        let mut notes = Vec::new();
        let (rig, _) = read_rig_noting(&fixed(&cross_xml()), &json, Some(&bin), &mut notes).expect("a fixed bridge");
        assert!(rig.parts.iter().all(|p| p.node != "Arm1"), "{:?}", rig.parts);
        assert!(notes.len() == 1 && notes[0].contains("fixed bridge"), "{notes:?}");
    }


    #[test]
    fn a_fixed_bridge_whose_section_telescopes_along_the_tunnel_keeps_the_swinging_reading() {
        // A locked base whose one sliding section telescopes along the
        // tunnel's own line (a nose-loader whose tunnel only lengthens):
        // the slide sweeps no bearing, so it cannot key one. Bone01 turned
        // 90 degrees about +Y puts its frame's Z along the tunnel (model
        // +X); Bone02 sits where it sat and turns back, so the chain below
        // it stands as before.
        let (mut json, _) = rig_gltf();
        let h = std::f64::consts::FRAC_1_SQRT_2;
        json["nodes"][2]["rotation"] = serde_json::json!([0.0, h, 0.0, h]);
        json["nodes"][3]["translation"] = serde_json::json!([0.0, 0.0, 0.97]);
        json["nodes"][3]["rotation"] = serde_json::json!([0.0, -h, 0.0, h]);
        let nodes = json["nodes"].as_array().unwrap().clone();
        let d = slide_direction(&nodes, &parent_map(&nodes), 3, 2);
        assert!((d[0] - 1.0).abs() < 1e-6, "Bone02's Z runs along the tunnel: {d:?}");
        let xml = fixed(&cross_xml().replace(r#"<Z min="-2.7" max="0.0"/>"#, r#"<Z min="0.0" max="3.67"/>"#));
        let (rest, _, _) = measure(&xml, &json).unwrap();
        assert!((rest - 16.51).abs() < 0.01, "{rest}");
        let mut notes = Vec::new();
        let (rig, _) = read_rig_noting(&xml, &json, None, &mut notes).expect("a telescoping tunnel");
        let base = &rig.parts[0];
        assert_eq!((base.node.as_str(), base.dataref, base.keys.as_slice()), ("Rotation_Base", JW_BASE, [(-60.0, 60.0), (0.0, 0.0), (60.0, -60.0)].as_slice()));
        let slide = rig.parts.iter().find(|p| p.node == "Bone02" && p.slides).expect("the slide");
        assert_eq!(slide.dataref, JW_EXTENSION, "{:?}", rig.parts);
        assert_eq!(keyed(&slide.keys, rest), 0.0, "{:?}", slide.keys);
        assert!(rig.parts.iter().skip(1).all(|p| p.dataref != JW_BASE || p.node == "RotationEndBone"), "{:?}", rig.parts);
        assert!(!never_swings(&rig));
    }

    /// The parts that keep the cab level (see `read_rig_noting`): those on
    /// the cab node turning about the pitch part's axis.
    /// They come first on the node, ahead of the sim's-point chain (a level
    /// cab's starts with its vertical slide), and hold the turn by the
    /// pitch; a rigid cab's chain starts with its bends undone and a turn
    /// by the cab rotation, no level part.
    fn level_parts(rig: &Rig) -> Vec<usize> {
        let lead: Vec<usize> = (0..rig.parts.len())
            .filter(|&i| rig.parts[i].node == "RotationEndBone")
            .take_while(|&i| rig.parts[i].axis == [-1.0, 0.0, 0.0] && !rig.parts[i].slides)
            .collect();
        match lead.iter().any(|&i| rig.parts[i].dataref == JW_PITCH) {
            true => lead,
            false => Vec::new(),
        }
    }

    /// Laminar's pitch keys negated: the level part's own keys.
    const LEVEL: [(f32, f32); 3] = [(-10.0, -10.0), (0.0, 0.0), (10.0, 10.0)];

    #[test]
    fn a_cab_that_pitches_with_the_tunnel_in_msfs_gets_no_level_part() {
        // Heathrow's Jetway1: the cab joint is free about its heading only,
        // so MSFS pitches it with the tunnel, and so does X-Plane.
        let (json, _) = rig_gltf();
        let (rig, _) = read_rig(RIG_XML, &json).unwrap();
        assert!(level_parts(&rig).is_empty(), "{:?}", rig.parts);
        let nodes: Vec<&str> = rig.parts.iter().map(|p| p.node.as_str()).collect();
        // The cab node: the sim's-point chain and the cab turn; then the leg's
        // elevation and its slide for its own place.
        assert_eq!(
            nodes,
            [&["Rotation_Base", "Bone01", "Bone02", "Bone03"][..], &["RotationEndBone"; 10], &["Bone08", "Bone08", "Wheel_Ctrl_Orient", "Wheel_Ctrl_Rotate"]].concat()
        );
        assert!(drop_slide(&rig).is_some_and(|d| rig.parts[d].parent.is_some_and(|q| rig.parts[q].dataref == JW_PITCH)), "inside the chain's turn back: {:?}", rig.parts);
        // Free about the tunnel's own line (the cab's X runs along it), or
        // locked about the pitch axis: it pitches with the tunnel too.
        for limit in ["<Heading/><Pitch/>", r#"<Heading/><Bank min="-0.01" max="0.01"/>"#] {
            let (rig, _) = read_rig(&cab_heading(RIG_XML, limit), &json).unwrap();
            assert!(level_parts(&rig).is_empty(), "{limit}: {:?}", rig.parts);
        }
    }

    #[test]
    fn a_cab_msfs_keeps_level_turns_back_by_the_sims_pitch() {
        // A free Bank on the cab joint: the chain runs along the model's +X
        // unturned, so the cab's Z is the tunnel's pitch axis, and MSFS
        // keeps the cab level about it. Right before the cab part, a turn
        // on the cab's pivot undoes the sim's pitch.
        let (json, _) = rig_gltf();
        let (rig, _) = read_rig(&cab_heading(RIG_XML, "<Heading/><Bank/>"), &json).unwrap();
        let level = level_parts(&rig);
        assert_eq!(level.len(), 1, "{:?}", rig.parts);
        let l = level[0];
        let c = cab_turn(&rig);
        // The sim's-point chain (see `a_level_cab_meets_the_sims_point_whatever_its_turn`)
        // between, from its vertical slide, merged with the cab part.
        assert_eq!((drop_slide(&rig), c), (Some(l + 1), l + 7), "{:?}", rig.parts);
        let part = &rig.parts[l];
        assert_eq!((part.dataref, part.slides, part.keys.as_slice()), (JW_PITCH, false, LEVEL.as_slice()));
        assert_eq!(part.parent, Some(3), "on the last section, where the cab part rode");
        assert_eq!((rig.parts[c].parent, rig.parts[l + 1].parent), (Some(c - 1), Some(l)));
        // The same joint turned a quarter about the vertical: its X now lies
        // across the tunnel, so a free Pitch keeps it level.
        let (mut json, _) = rig_gltf();
        let h = std::f64::consts::FRAC_1_SQRT_2;
        json["nodes"][6]["rotation"] = serde_json::json!([0.0, h, 0.0, h]);
        let (rig, _) = read_rig(&cab_heading(RIG_XML, "<Heading/><Pitch/>"), &json).unwrap();
        assert_eq!(level_parts(&rig).len(), 1, "{:?}", rig.parts);
        let (rig, _) = read_rig(&cab_heading(RIG_XML, "<Heading/><Bank/>"), &json).unwrap();
        assert!(level_parts(&rig).is_empty(), "{:?}", rig.parts);
    }

    #[test]
    fn a_level_cab_cancels_the_bend_by_length_and_the_sims_pitch() {
        // The docking point 0.5 m above Laminar's floor: the tunnel bends by
        // its length and pitches by the sim's pitch; the cab undoes both,
        // so its tilt is nothing at every length and pitch.
        let (json, _, xml) = with_contact(4.5);
        let (rig, _) = read_rig(&cab_heading(&xml, "<Heading/><Bank/>"), &json).unwrap();
        let bend = &rig.parts[by_length(&rig).0.expect("a bend by length")];
        let pitch = rig.parts.iter().find(|p| p.dataref == JW_PITCH && p.node == "Bone01").expect("the pitch part");
        let level = level_parts(&rig);
        assert_eq!(level.len(), 2, "{:?}", rig.parts);
        let by = |d: &str| level.iter().map(|&i| &rig.parts[i]).find(|p| p.dataref == d).expect(d);
        let (by_l, by_p) = (by(JW_EXTENSION), by(JW_PITCH));
        assert!(!by_l.slides && !by_p.slides);
        assert_eq!(by_p.keys, LEVEL.to_vec());
        let negated: Vec<(f32, f32)> = bend.keys.iter().map(|&(l, d)| (l, -d)).collect();
        assert_eq!(by_l.keys, negated, "the bend's keys negated");
        for l in [17.0f32, 18.0, 25.0, 38.0] {
            for p in [-10.0f32, -2.0, 0.0, 5.0] {
                let sum = keyed(&bend.keys, l) + keyed(&pitch.keys, p) + keyed(&by_l.keys, l) + keyed(&by_p.keys, p);
                assert!(sum.abs() < 0.01, "{l} m, pitch {p}: the cab tilts {sum}");
            }
        }
        let c = cab_turn(&rig);
        let d = drop_slide(&rig).expect("the chain's vertical slide");
        assert!(rig.parts[c].parent == Some(c - 1) && d == c - 6 && rig.parts[d].parent.is_some_and(|q| level.contains(&q)), "{:?}", rig.parts);
    }

    #[test]
    fn a_level_cab_levels_only_as_far_as_its_joint_turns() {
        let (json, _) = rig_gltf();
        let (rig, _) = read_rig(&cab_heading(RIG_XML, r#"<Heading/><Bank min="-3" max="3"/>"#), &json).unwrap();
        let level = level_parts(&rig);
        assert_eq!(level.len(), 1, "{:?}", rig.parts);
        let keys = &rig.parts[level[0]].keys;
        assert!(keys.iter().all(|k| k.1.abs() <= 3.0), "{keys:?}");
        assert!(keys.windows(2).all(|w| w[1].0 > w[0].0), "{keys:?}");
        for (p, want) in [(-10.0f32, -3.0f32), (-3.0, -3.0), (-1.0, -1.0), (0.0, 0.0), (2.0, 2.0), (10.0, 3.0)] {
            assert!((keyed(keys, p) - want).abs() < 1e-4, "pitch {p}: {} not {want} ({keys:?})", keyed(keys, p));
        }
    }

    #[test]
    fn a_level_cab_on_a_fixed_bridge_cancels_its_bends_and_the_sims_pitch() {
        // A fixed bridge bends by its length and by the pitch's residual:
        // the cab's level parts, one keyed by each as on a swinging jetway,
        // undo both and the sim's pitch: the bend by the length negated, and
        // the pitch and the residual folded into one table at the
        // breakpoints of both (the sum of straight-line tables is exact
        // there).
        let (json, _, xml) = fixed_with_contact(4.5);
        let xml = cab_heading(&xml, "<Heading/><Bank/>");
        let mut notes = Vec::new();
        let (rig, _) = read_rig_noting(&xml, &json, None, &mut notes).expect("a fixed bridge");
        assert!(notes.is_empty(), "{notes:?}");
        let [b, r, q] = hinge_parts(&rig);
        let (bend, residual, pitch) = (&rig.parts[b], &rig.parts[r], &rig.parts[q]);
        let level = level_parts(&rig);
        assert_eq!(level.len(), 2, "{:?}", rig.parts);
        let (by_l, by_p) = (&rig.parts[level[0]], &rig.parts[level[1]]);
        assert_eq!((by_l.dataref, by_p.dataref), (JW_EXTENSION, JW_PITCH), "{:?}", rig.parts);
        let negated: Vec<(f32, f32)> = bend.keys.iter().map(|&(l, d)| (l, -d)).collect();
        assert_eq!(by_l.keys, negated, "the bend's keys negated");
        let lengths: Vec<f32> = bend.keys.iter().map(|k| k.0).chain([16.51, 16.53, 17.0]).collect();
        let pitches: Vec<f32> = [-10.0f32, -3.0, -1.0, -0.5, 0.0, 0.5, 2.0, 10.0]
            .into_iter()
            .chain(residual.keys.iter().chain(&pitch.keys).map(|k| k.0))
            .collect();
        for &l in &lengths {
            for &p in &pitches {
                let sum = keyed(&bend.keys, l) + keyed(&residual.keys, p) + keyed(&pitch.keys, p) + keyed(&by_l.keys, l) + keyed(&by_p.keys, p);
                assert!(sum.abs() < 0.01, "{l} m, pitch {p}: the cab tilts {sum}");
            }
        }
        assert!(keyed(&bend.keys, 17.0).abs() > 0.1, "the bend is there to undo: {:?}", bend.keys);
        // Level first, then the sim's swing and the cab's own turn.
        let c = rig.parts.iter().position(|p| p.dataref == JW_CABIN).expect("a free cab");
        assert_eq!((rig.parts[c - 1].dataref, c - 2), (JW_BASE, level[1]), "{:?}", rig.parts);
    }

    #[test]
    fn a_locked_cab_msfs_keeps_level_gets_the_level_part_as_its_own() {
        // ESSA's T5AB: the end box's joint locked about its heading, free
        // about the tunnel's pitch axis. No cab part, so the level part is
        // the cab node's own, riding where the cab part would have.
        let (json, _) = rig_gltf();
        let (rig, _) = read_rig(&cab_heading(RIG_XML, r#"<Heading min="-0.01" max="0.01"/><Bank/>"#), &json).unwrap();
        assert!(cab_part(&rig).is_none(), "no cab turn: {:?}", rig.parts);
        assert_eq!(level_parts(&rig), vec![4], "{:?}", rig.parts);
        let part = &rig.parts[4];
        assert_eq!((part.dataref, part.parent, part.keys.as_slice()), (JW_PITCH, Some(3), LEVEL.as_slice()));
        // The sim's-point chain rides on it, the node's last nine parts.
        assert_eq!((drop_slide(&rig), rig.parts.iter().rposition(|p| p.node == "RotationEndBone")), (Some(5), Some(13)), "{:?}", rig.parts);
        assert_eq!(rig.parts[5].parent, Some(4));
    }

    /// The sim's-point chain's vertical slide S(p) (see `add_sims_point_chain`;
    /// it replaced the level cab's drop slide, hence the name): the slide on
    /// the cab node keyed by the sim's pitch.
    fn drop_slide(rig: &Rig) -> Option<usize> {
        rig.parts.iter().position(|p| p.node == "RotationEndBone" && p.slides && p.dataref == JW_PITCH)
    }

    /// The cab part: the last `jw_cabin_rotation` turn by the cab keys that
    /// opens no nest of the sim's-point chain (a nest's turn has its turn
    /// back two parts on, on its node); `None` for a locked cab.
    fn cab_part(rig: &Rig) -> Option<usize> {
        let negated: Vec<(f32, f32)> = CAB_TURN_KEYS.iter().map(|&(v, d)| (v, -d + 0.0)).collect();
        (0..rig.parts.len()).rev().find(|&i| {
            let p = &rig.parts[i];
            p.dataref == JW_CABIN && !p.slides && p.keys == CAB_TURN_KEYS && rig.parts.get(i + 2).is_none_or(|q| q.node != p.node || q.keys != negated)
        })
    }

    /// [`cab_part`] of a cab that turns.
    fn cab_turn(rig: &Rig) -> usize {
        cab_part(rig).unwrap_or_else(|| panic!("a cab turn: {:?}", rig.parts))
    }

    /// The height X-Plane steers its own docking point to at length `l`,
    /// pitch `p` and cab turn `r`: 2.8 m ahead of a cab pivot `l` - 1.27 m
    /// out from its pitch pivot, in a cab that pitches with the tunnel (the
    /// research report, `SIM_DOCK_AHEAD_M`).
    fn sims_floor(l: f32, p: f32, r: f32) -> f32 {
        4.0 - (l - 1.27 + 2.8 * r.to_radians().cos()) * p.to_radians().sin()
    }

    #[test]
    fn a_level_cabs_vertical_slide_is_the_hinges_term() {
        // A level cab's joint rides on the tunnel's end, on a lever L - a_h
        // from the model's own hinge (Bone01, a_h = 1.32 m out from the
        // rotunda axis), against the sim's L - 1.27 to its cab pivot; and it
        // stands 0.39 m below the hinge (5.3 m) once the bend takes the
        // point, 0.91 m below the joint, to 4 m, so the pitch about the hinge
        // lifts it by 0.39 (1 - cos p). The chain's vertical slide, on the
        // joint inside the level turn and so vertical, gives
        // (1.27 - a_h) sin p - 0.39 (1 - cos p), keyed every degree (the
        // cosine's straight line between keys within a millimetre for a
        // hinge 7 m above the point); the chain's turns give the sim's
        // -2.8 cos r sin p.
        let (json, _, xml) = with_contact(4.5);
        let (rig, _) = read_rig(&cab_heading(&xml, "<Heading/><Bank/>"), &json).unwrap();
        let d = drop_slide(&rig).expect("a vertical slide");
        let part = &rig.parts[d];
        assert_eq!((part.axis, part.slides), ([0.0, 1.0, 0.0], true));
        let turn = level_parts(&rig).into_iter().find(|&i| rig.parts[i].dataref == JW_PITCH).expect("the level turn");
        assert_eq!(part.parent, Some(turn), "inside the level turn: {:?}", rig.parts);
        assert_eq!(part.keys.iter().map(|k| k.0).collect::<Vec<_>>(), (-10..=10).map(|p| p as f32).collect::<Vec<_>>());
        assert_eq!(keyed(&part.keys, 0.0), 0.0);
        for p in (-10..=10).map(|p| p as f32) {
            let want = (1.27 - 1.32) * p.to_radians().sin() - (5.3 - 4.91) * (1.0 - p.to_radians().cos());
            assert!((keyed(&part.keys, p) - want).abs() < 1e-4, "pitch {p}: {} not {want}", keyed(&part.keys, p));
        }
        // A locked level cab gets it after its own level part.
        let (rig, _) = read_rig(&cab_heading(&xml, r#"<Heading min="-0.01" max="0.01"/><Bank/>"#), &json).unwrap();
        let d = drop_slide(&rig).expect("a vertical slide on the locked cab");
        assert!(rig.parts[d].parent.is_some_and(|q| level_parts(&rig).contains(&q)), "{:?}", rig.parts);
        // A level cab on a fixed bridge: its bends take the sim's lever, so
        // no slide (see `a_fixed_bridges_cab_gets_no_chain`).
        let cross = xml.replace(r#"<X min="0.6" max="9.0"/>"#, r#"<Z min="-2.7" max="0.0"/>"#).replace(r#"<X min="0.4" max="9.9"/>"#, "<X/>");
        let (rig, _) = read_rig(&fixed(&cab_heading(&cross, "<Heading/><Bank/>")), &json).unwrap();
        assert!(drop_slide(&rig).is_none(), "{:?}", rig.parts);
    }

    /// `point`, riding on part `at` of `rig` (`pivots` the loaded model's
    /// part pivots), posed with each dataref at its value in `values`, any
    /// other at zero: each part from `at` up through its parents in turn, a
    /// slide along its axis, a turn right-handed about its axis through its
    /// pivot, as OBJ8 nests them.
    fn pose(rig: &Rig, pivots: &[[f32; 3]], at: usize, point: [f32; 3], values: &[(&str, f32)]) -> [f32; 3] {
        let mut v = point.map(f64::from);
        let mut at = Some(at);
        while let Some(i) = at {
            let part = &rig.parts[i];
            let x = f64::from(key_at(&part.keys, values.iter().find(|d| d.0 == part.dataref).map_or(0.0, |d| d.1)));
            let a = part.axis.map(f64::from);
            if part.slides {
                v = [v[0] + a[0] * x, v[1] + a[1] * x, v[2] + a[2] * x];
            } else {
                let c = pivots[i].map(f64::from);
                let r = [v[0] - c[0], v[1] - c[1], v[2] - c[2]];
                let (s, co) = x.to_radians().sin_cos();
                let ar = a[0] * r[0] + a[1] * r[1] + a[2] * r[2];
                let cross = [a[1] * r[2] - a[2] * r[1], a[2] * r[0] - a[0] * r[2], a[0] * r[1] - a[1] * r[0]];
                v = [0, 1, 2].map(|k| c[k] + r[k] * co + cross[k] * s + a[k] * ar * (1.0 - co));
            }
            at = part.parent;
        }
        v.map(|c| c as f32)
    }

    fn apart(a: [f32; 3], b: [f32; 3]) -> f32 {
        ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt()
    }

    #[test]
    fn a_level_cab_stays_level_moved_off_the_tunnels_end_by_the_chain_and_meets_the_sims_floor() {
        // The docking point 3.3 m ahead of the cab joint and 0.5 m above
        // Laminar's floor (Istanbul's Scenerytr_JetwayL: 3.47 m ahead, 1.30
        // m below). X-Plane pitches the tunnel until the floor of its own
        // jetway, 2.8 m ahead of a cab pivot ext - 1.27 m out from its pitch
        // pivot, meets the sill: at 4 - (L + 1.53) sin p for length L (the
        // research report). The level cab rides on the tunnel's end, moved
        // by the sim's-point chain (nothing unpitched; at cab turn 0 its
        // vertical slide s(p) less 2.8 sin p, and 2.8 (cos p - 1) along the
        // tunnel), stays level, and its point stands at that floor, within
        // the bend's (L - a_h)(1 - cos b) sin p (under 6 mm here at 10
        // degrees).
        let (json, bin, xml) = with_contact(4.5);
        let (rig, _) = read_rig(&cab_heading(&xml, "<Heading/><Bank/>"), &json).unwrap();
        let d = drop_slide(&rig).expect("a vertical slide");
        let m = load_glb_rigged(&pack_glb(&json, &bin), &rig).unwrap();
        assert_eq!(m.parts.len(), rig.parts.len(), "{:?}", m.warnings);
        let pivots: Vec<[f32; 3]> = m.parts.iter().map(|p| p.pivot).collect();
        // Posed through the cab node's last part, after the cab turn.
        let c = rig.parts.iter().rposition(|p| p.node == "RotationEndBone").unwrap();
        let first = rig.parts.iter().position(|p| p.node == "RotationEndBone").unwrap();
        let section = rig.parts[first].parent.unwrap();
        let (dock, joint) = ([0.0, 4.5, 19.81], pivots[first]);
        let ahead = [joint[0], joint[1], joint[2] + 1.0];
        for l in [18.0f32, 20.0, 25.0, 38.0] {
            let at = |point: [f32; 3], p: f32| pose(&rig, &pivots, c, point, &[(JW_EXTENSION, l), (JW_PITCH, p)]);
            let flat = at(dock, 0.0);
            assert!((flat[1] - 4.0).abs() < 0.01, "{l} m: the docking point at {} m", flat[1]);
            for p in [-10.0f32, -8.0, -3.0, 0.0, 3.0, 8.0, 10.0] {
                let end = pose(&rig, &pivots, section, joint, &[(JW_EXTENSION, l), (JW_PITCH, p)]);
                let (s, co) = p.to_radians().sin_cos();
                let moved = [end[0], end[1] + keyed(&rig.parts[d].keys, p) - 2.8 * s, end[2] + 2.8 * (co - 1.0)];
                let (a, b) = (at(joint, p), at(ahead, p));
                assert!(apart(a, moved) < 1e-3, "{l} m, pitch {p}: the joint {a:?} off the tunnel's end {end:?} moved to {moved:?}");
                assert!((b[1] - a[1]).abs() < 1e-3, "{l} m, pitch {p}: the cab tilts ({a:?}, {b:?})");
                let want = 4.0 - (l + 1.53) * p.to_radians().sin();
                let got = at(dock, p)[1];
                assert!((got - want).abs() < 0.02, "{l} m, pitch {p}: the docking point at {got} m, the sim's floor at {want} m");
            }
        }
    }

    #[test]
    fn a_level_cab_on_a_fixed_bridge_brings_its_docking_point_to_the_sims_floor() {
        // Docked, the fixed bridge's bends take the docking point to the
        // sim's floor at the door, 4 m - (D - 1.27) sin p (D the docking
        // point's distance at rest, 19.81 m), from 13.61 m (the box's
        // shortest reach 16.51 less the cab's 2.8 m and 0.1 m, where the
        // bend is whole) on; its level cab hangs off the joint on the
        // tunnel's end, so the bends are solved for the joint and the point
        // still gets there, at every pitch, with the cab level (no drop
        // slide: the bend takes the lever). Parked, at the size code's 11 m,
        // and on the way to the door, the cab is level too.
        let (json, bin, xml) = fixed_with_contact(4.5);
        let (rig, _) = read_rig(&cab_heading(&xml, "<Heading/><Bank/>"), &json).unwrap();
        assert!(drop_slide(&rig).is_none(), "{:?}", rig.parts);
        let m = load_glb_rigged(&pack_glb(&json, &bin), &rig).unwrap();
        assert_eq!(m.parts.len(), rig.parts.len(), "{:?}", m.warnings);
        let pivots: Vec<[f32; 3]> = m.parts.iter().map(|p| p.pivot).collect();
        let c = rig.parts.iter().position(|p| p.dataref == JW_CABIN).unwrap();
        let joint = pivots[rig.parts.iter().position(|p| p.node == "RotationEndBone").unwrap()];
        let ahead = [joint[0], joint[1], joint[2] + 1.0];
        for l in [11.0f32, 12.0, 13.61, 14.0, 16.51, 17.01] {
            for p in [-10.0f32, -8.0, -3.0, -1.0, 0.0, 1.0, 2.0, 5.0, 8.0, 10.0] {
                let at = |point: [f32; 3]| pose(&rig, &pivots, c, point, &[(JW_EXTENSION, l), (JW_PITCH, p)]);
                assert!((at(ahead)[1] - at(joint)[1]).abs() < 1e-3, "{l} m, pitch {p}: the cab tilts");
                if l >= 13.6 {
                    let y = at([0.0, 4.5, 19.81])[1];
                    let want = 4.0 - (19.81 - 1.27) * p.to_radians().sin();
                    assert!((y - want).abs() < 0.01, "{l} m, pitch {p}: the docking point at {y} m, not {want}");
                }
            }
        }
    }

    /// The lengths the sim's-point tests pose at: a metre past the parked
    /// 17 m (size code 2's shortest; rest 16.51 m), where the bend by the
    /// length is whole (nearer the parked length it eases in, see
    /// `park_ramp`: the known blind spot), rest + 5 m and the code's 38 m.
    const POSED_LENGTHS: [f32; 3] = [18.0, 16.51 + 5.0, 38.0];

    /// The sim's pitches and cab turns over their whole ranges.
    const POSED_PITCHES: [f32; 5] = [-10.0, -5.0, 0.0, 5.0, 10.0];
    const POSED_TURNS: [f32; 5] = [-90.0, -60.0, -30.0, 0.0, 30.0];

    #[test]
    fn a_level_cab_meets_the_sims_point_whatever_its_turn() {
        // X-Plane steers the pitch until its own docking point, 2.8 m ahead
        // of a cab pivot in a cab that pitches with the tunnel and turns by
        // r from it, meets the sill: 4 - (L - 1.27 + 2.8 cos r) sin p. A
        // level cab's docking point (3.3 m ahead of its joint, 0.91 m below
        // it) keeps its height whatever the cab's turn; the sim's-point
        // chain on the joint, riding on its level turn, carries it there at
        // every turn. Across the tunnel the point stands where the cab's own
        // turn puts it (the chain moves nothing across), and along it within
        // the chain's 2.8 cos r (1 - cos p) of that.
        let (json, bin, xml) = with_contact(4.5);
        let (rig, _) = read_rig(&cab_heading(&xml, "<Heading/><Bank/>"), &json).unwrap();
        let m = load_glb_rigged(&pack_glb(&json, &bin), &rig).unwrap();
        assert_eq!(m.parts.len(), rig.parts.len(), "{:?}", m.warnings);
        let pivots: Vec<[f32; 3]> = m.parts.iter().map(|p| p.pivot).collect();
        // The chain merges with the cab part, whose turn is the chain's own:
        // six parts on the level turn (the vertical slide, the pitch,
        // R_r T(2.8) R_-r, the pitch undone), then the cab part, then
        // T(-2.8), the node's last part.
        let c = cab_turn(&rig);
        let last = rig.parts.iter().rposition(|p| p.node == "RotationEndBone").unwrap();
        assert_eq!(last, c + 1, "{:?}", rig.parts);
        let level = level_parts(&rig);
        let turn = *level.last().expect("a level turn");
        assert_eq!(c - turn, 7, "six chain parts between the level turn and the cab turn: {:?}", rig.parts);
        assert_eq!(rig.parts[turn + 1].parent, Some(turn), "{:?}", rig.parts);
        assert!((turn + 2..=last).all(|i| rig.parts[i].parent == Some(i - 1)), "{:?}", rig.parts);
        // What hangs on the cab rides on the node's last part: its mesh and
        // lamp.
        let cab = m.meshes.iter().find(|x| x.name == "Cab").expect("the cab");
        assert_eq!((cab.part, m.lights[0].part), (Some(last), Some(last)));
        let joint = pivots[c];
        let section = rig.parts[rig.parts.iter().position(|p| p.node == "RotationEndBone").unwrap()].parent.unwrap();
        let dock = [0.0f32, 4.5, 19.81];
        let (ox, oz) = (dock[0] - joint[0], dock[2] - joint[2]);
        let (rest, (_, hi), _) = measure(&xml, &json).unwrap();
        assert_eq!(crate::convert::ramps::tunnel_range(rest, hi).1, POSED_LENGTHS[2]);
        for l in POSED_LENGTHS {
            for p in POSED_PITCHES {
                let end = pose(&rig, &pivots, section, joint, &[(JW_EXTENSION, l), (JW_PITCH, p)]);
                for r in POSED_TURNS {
                    let got = pose(&rig, &pivots, last, dock, &[(JW_EXTENSION, l), (JW_PITCH, p), (JW_CABIN, r)]);
                    let want = sims_floor(l, p, r);
                    assert!((got[1] - want).abs() < 0.02, "{l} m, pitch {p}, turn {r}: the docking point at {} m, the sim's at {want} m", got[1]);
                    // The cab's own turn, about +Y right-handed.
                    let (s, co) = key_at(&rig.parts[c].keys, r).to_radians().sin_cos();
                    let (x, z) = (ox * co + oz * s, -ox * s + oz * co);
                    assert!((got[0] - x).abs() < 0.002, "{l} m, pitch {p}, turn {r}: {} across, not {x}", got[0]);
                    assert!((got[2] - end[2] - z).abs() < 0.05, "{l} m, pitch {p}, turn {r}: {} along from the joint, not {z}", got[2] - end[2]);
                }
            }
        }
    }

    #[test]
    fn a_rigid_cab_meets_the_sims_point_whatever_its_turn() {
        // A cab that pitches with the tunnel (Heathrow's Heading-only
        // joint): its docking point 3.3 m ahead of the joint (d), the hinge
        // 1.32 m out (a_h), the tunnel bent by its length so the point is at
        // 4 m unpitched. The cab turns about the tunnel's tilted vertical, as
        // in MSFS, its turn the sim's (its part takes the sim's whole range);
        // turned, its point comes nearer the joint's line and stands higher
        // by d (1 - cos r) sin tau (tau the tunnel's whole tilt), which the
        // chain takes back. The point meets the sim's at every turn and
        // length, the cab keeps MSFS's orientation, and its pivot stands off
        // the tunnel's end by the chain's vertical.
        let (json, bin, xml) = with_contact(4.5);
        let (rig, _) = read_rig(&xml, &json).unwrap();
        let c = cab_turn(&rig);
        assert!(level_parts(&rig).is_empty(), "{:?}", rig.parts);
        assert_eq!(rig.parts[c].keys, CAB_TURN_KEYS, "{:?}", rig.parts);
        // The chain merges with the cab part, whose turn is the chain's own:
        // fifteen parts first on the node, on the last section as the cab
        // turn was (the bend undone; N(2.8) and the slide by the length; the
        // pitch undone; the vertical slide; N(o - 2.8) and T(-o) and the
        // slide back; the pitch and the bend again; T(o)), then the cab part,
        // then T(-o), the node's last part, which the cab's mesh rides on.
        let first = rig.parts.iter().position(|p| p.node == "RotationEndBone").unwrap();
        let last = rig.parts.iter().rposition(|p| p.node == "RotationEndBone").unwrap();
        assert_eq!((c - first, last), (15, c + 1), "{:?}", rig.parts);
        assert!(rig.parts[first].parent.is_some_and(|q| rig.parts[q].node == "Bone03"), "{:?}", rig.parts);
        assert!((first + 1..=last).all(|i| rig.parts[i].parent == Some(i - 1)), "{:?}", rig.parts);
        let (pitch, bend, ahead, back) = (&rig.parts[c - 3], &rig.parts[c - 2], &rig.parts[c - 1], &rig.parts[c + 1]);
        assert_eq!((pitch.dataref, pitch.axis, pitch.keys.as_slice()), (JW_PITCH, [-1.0, 0.0, 0.0], LAMINAR_PITCH.as_slice()));
        assert_eq!((bend.dataref, &bend.keys), (JW_EXTENSION, &rig.parts[by_length(&rig).0.unwrap()].keys));
        for (part, by) in [(ahead, 3.3f32), (back, -3.3)] {
            assert!(part.dataref == JW_CABIN && part.slides && about(part.axis, [0.0, 0.0, 1.0]) && (key_at(&part.keys, 0.0) - by).abs() < 1e-4, "T(o) and T(-o) about the cab turn: {part:?}");
        }
        let m = load_glb_rigged(&pack_glb(&json, &bin), &rig).unwrap();
        let cab = m.meshes.iter().find(|x| x.name == "Cab").expect("the cab");
        assert_eq!((cab.part, m.lights[0].part), (Some(last), Some(last)));
        meets_the_sims_point(&json, &bin, &xml, [0.0, 4.5, 19.81], &POSED_LENGTHS);
        // The pivot's step from the tunnel's end, as documented:
        // (d - a_h + 1.27 - 2.8 cos r) sin p - d (1 - cos r) sin tau,
        // within a centimetre at up to 5 degrees (the hinge's lift and the
        // bend's lever add 5 and 2 mm there).
        let pivots: Vec<[f32; 3]> = m.parts.iter().map(|p| p.pivot).collect();
        let joint = pivots[last];
        let bend = &rig.parts[by_length(&rig).0.unwrap()].keys;
        for l in POSED_LENGTHS {
            for p in [-5.0f32, 0.0, 5.0] {
                let end = pose(&rig, &pivots, rig.parts[first].parent.unwrap(), joint, &[(JW_EXTENSION, l), (JW_PITCH, p)]);
                let tilt = (p - key_at(bend, l)).to_radians();
                for r in POSED_TURNS {
                    let at = pose(&rig, &pivots, last, joint, &[(JW_EXTENSION, l), (JW_PITCH, p), (JW_CABIN, r)]);
                    let cos_r = r.to_radians().cos();
                    let step = (3.3 - 1.32 + 1.27 - 2.8 * cos_r) * p.to_radians().sin() - 3.3 * (1.0 - cos_r) * tilt.sin();
                    assert!((at[1] - end[1] - step).abs() < 0.01, "{l} m, pitch {p}, turn {r}: {} not {step}", at[1] - end[1]);
                }
            }
        }
        // A Laminar-like cab: its docking point 2.8 m ahead of the joint at
        // 4 m, on a hinge 1.27 m out at 4 m, unbent: the chain's vertical
        // slide is 2.8 sin p and there is no slide by the length; N(o - 2.8)
        // is nothing, so T(o) N(-o) and T(-o) take back what its turn does
        // and its point comes down 2.8 cos r sin p as the sim's own.
        let (mut json, bin, xml) = with_contact(4.0);
        json["nodes"][1]["translation"] = serde_json::json!([0.0, 4.0, 0.0]);
        json["nodes"][2]["translation"] = serde_json::json!([1.27, 0.0, 0.0]);
        json["nodes"][5]["translation"] = serde_json::json!([12.24, 0.0, 0.0]);
        let contact = json["nodes"].as_array().unwrap().len() - 1;
        json["nodes"][contact]["translation"] = serde_json::json!([2.8, -1.41, 0.0]);
        let (rig, _) = read_rig(&xml, &json).unwrap();
        let lift = &rig.parts[drop_slide(&rig).unwrap()].keys;
        assert!(lift.iter().all(|&(p, s)| (s - 2.8 * p.to_radians().sin()).abs() < 1e-4), "{lift:?}");
        assert!(by_length(&rig).0.is_none() && rig.parts.iter().all(|p| !(p.slides && p.dataref == JW_EXTENSION && p.node == "RotationEndBone")), "{:?}", rig.parts);
        meets_the_sims_point(&json, &bin, &xml, [0.0, 4.0, 19.26], &[17.0, 21.46, 38.0]);
    }

    #[test]
    fn a_locked_cab_meets_the_sims_point_by_the_sims_turn() {
        // A cab joint whose heading MSFS locks never turns, but the sim's
        // cab rotation still steers its lever: the chain carries the docking
        // point to the sim's floor for the sim's turn. Heathrow's cut-down
        // jetway, its point the chain's end (no secondary handle, at 4 m:
        // no bend); and with a docking point 3.3 m ahead of the joint, half
        // a metre up (bent by the length).
        let (json, bin) = rig_gltf();
        let (with, wbin, wxml) = with_contact(4.5);
        for (json, bin, xml, dock) in [
            (json, bin, RIG_XML.to_string(), [0.0f32, 4.0, 16.51]),
            (with, wbin, wxml, [0.0, 4.5, 19.81]),
        ] {
            let (rig, _) = read_rig(&cab_heading(&xml, r#"<Heading min="-0.01" max="0.01"/>"#), &json).unwrap();
            assert!(cab_part(&rig).is_none(), "no cab turn: {:?}", rig.parts);
            let m = load_glb_rigged(&pack_glb(&json, &bin), &rig).unwrap();
            assert_eq!(m.parts.len(), rig.parts.len(), "{:?}", m.warnings);
            let pivots: Vec<[f32; 3]> = m.parts.iter().map(|p| p.pivot).collect();
            // The chain is the cab node's own parts, on the last section; the
            // cab's mesh and lamp ride on its last part.
            let last = rig.parts.iter().rposition(|p| p.node == "RotationEndBone").expect("the chain");
            let first = rig.parts.iter().position(|p| p.node == "RotationEndBone").unwrap();
            assert!(rig.parts[first].parent.is_some_and(|q| rig.parts[q].node == "Bone03"), "{:?}", rig.parts);
            let cab = m.meshes.iter().find(|x| x.name == "Cab").expect("the cab");
            assert_eq!((cab.part, m.lights[0].part), (Some(last), Some(last)));
            // Unbent, from the parked 17 m (the sim holds the length within
            // the size code's 17..38 m, as the sections' keys do).
            let lengths = if dock[1] == 4.0 { [17.0, 16.51 + 5.0, 38.0] } else { POSED_LENGTHS };
            for l in lengths {
                for p in POSED_PITCHES {
                    for r in [-60.0f32, 0.0, 30.0] {
                        let got = pose(&rig, &pivots, last, dock, &[(JW_EXTENSION, l), (JW_PITCH, p), (JW_CABIN, r)])[1];
                        let want = sims_floor(l, p, r);
                        assert!((got - want).abs() < 0.02, "{dock:?}, {l} m, pitch {p}, turn {r}: the docking point at {got} m, the sim's at {want} m");
                    }
                }
            }
        }
    }

    #[test]
    fn a_fixed_bridges_cab_gets_no_chain() {
        // The sim docks a fixed bridge with its own cab pivot about
        // 2.8 cos r short of the door, so its point there has no r in it, to first order:
        // the bridge's bends take the sim's lever themselves, and its cab
        // keeps the parts it had before the sim's-point chain: a level cab
        // its two level parts, the sim's swing and its turn; a free rigid
        // cab the swing and its turn (a locked one nothing, see
        // `a_free_cab_on_a_fixed_bridge_turns_from_the_line_the_sim_swung_to`).
        let (json, _, xml) = fixed_with_contact(4.5);
        for (limit, want) in [("<Heading/><Bank/>", vec![JW_EXTENSION, JW_PITCH, JW_BASE, JW_CABIN]), ("<Heading/>", vec![JW_BASE, JW_CABIN])] {
            let (rig, _) = read_rig(&cab_heading(&xml, limit), &json).unwrap();
            let on_cab: Vec<&str> = rig.parts.iter().filter(|p| p.node == "RotationEndBone").map(|p| p.dataref).collect();
            assert_eq!(on_cab, want, "{limit}: {:?}", rig.parts);
            assert!(rig.parts.iter().all(|p| !(p.slides && p.node == "RotationEndBone")) && cab_part(&rig).is_some_and(|c| rig.parts[c].node == "RotationEndBone"), "{limit}: {:?}", rig.parts);
        }
    }

    /// [`with_contact`] at `height` with its rotunda raised from 5.3 m to
    /// `rotunda`, the whole jetway with it: the bend by the length that
    /// takes the docking point down to Laminar's floor grows steep (at 11 m
    /// 9 to 18 degrees over 18..38 m, as on the tallest installed jetways).
    fn raised(height: f64, rotunda: f64) -> (Value, Vec<u8>, String) {
        let (mut json, bin, xml) = with_contact(height);
        json["nodes"][1]["translation"] = serde_json::json!([0.0, rotunda, 0.0]);
        (json, bin, xml)
    }

    /// Pose a cab's docking point `dock` (rig space at rest) through the cab
    /// node's last part at `lengths`, the sim's pitches -10..10 and cab
    /// turns -90..30 against the sim's floor, and its across position
    /// against its rest offset turned by the cab part's own turn (when it
    /// has one). Pose the cab pivot against the tunnel's end moved by the
    /// chain's vertical, from its own tables: s(p) - (2.8 cos r + f(L)) sin p,
    /// less, for a cab that pitches with the tunnel, what its turn lifts
    /// its point, (o_z - (R o)_z) sin tau (tau the tunnel's whole tilt).
    /// And pose the cab's own axes: a level cab's up is straight up and its
    /// across axis level; any other cab's up is the tunnel end's, turned
    /// about itself, and its across axis rises by sin(turn) sin tau, as
    /// MSFS's cab, turned about the tunnel's tilted vertical. Returns the
    /// worst miss of the point.
    fn meets_the_sims_point(json: &Value, bin: &[u8], xml: &str, dock: [f32; 3], lengths: &[f32]) -> f32 {
        let (rig, _) = read_rig(xml, json).unwrap();
        let m = load_glb_rigged(&pack_glb(json, bin), &rig).unwrap();
        assert_eq!(m.parts.len(), rig.parts.len(), "{:?}", m.warnings);
        let pivots: Vec<[f32; 3]> = m.parts.iter().map(|p| p.pivot).collect();
        let last = rig.parts.iter().rposition(|p| p.node == "RotationEndBone").expect("parts on the cab");
        let first = rig.parts.iter().position(|p| p.node == "RotationEndBone").unwrap();
        let section = rig.parts[first].parent.unwrap();
        let joint = pivots[last];
        let (ox, oz) = (dock[0] - joint[0], dock[2] - joint[2]);
        let level = !level_parts(&rig).is_empty();
        let cab = cab_part(&rig);
        let lift = &rig.parts[drop_slide(&rig).expect("the chain's vertical slide")].keys;
        let lever = rig.parts.iter().find(|p| p.node == "RotationEndBone" && p.slides && p.dataref == JW_EXTENSION).map(|p| p.keys.clone());
        let bend = by_length(&rig).0.map(|b| rig.parts[b].keys.clone());
        let mut worst = 0.0f32;
        for &l in lengths {
            for p in POSED_PITCHES {
                let tunnel = [(JW_EXTENSION, l), (JW_PITCH, p)];
                let end = pose(&rig, &pivots, section, joint, &tunnel);
                let tunnel_up = pose(&rig, &pivots, section, [joint[0], joint[1] + 1.0, joint[2]], &tunnel);
                let tilt = (p - bend.as_ref().map_or(0.0, |keys| key_at(keys, l))).to_radians();
                for r in POSED_TURNS {
                    let values = [(JW_EXTENSION, l), (JW_PITCH, p), (JW_CABIN, r)];
                    let got = pose(&rig, &pivots, last, dock, &values);
                    let want = sims_floor(l, p, r);
                    worst = worst.max((got[1] - want).abs());
                    assert!((got[1] - want).abs() < 0.02, "{l} m, pitch {p}, turn {r}: the docking point at {} m, the sim's at {want} m", got[1]);
                    let turn = cab.map_or(0.0, |c| key_at(&rig.parts[c].keys, r)).to_radians();
                    let (s, co) = turn.sin_cos();
                    let pivot = pose(&rig, &pivots, last, joint, &values);
                    let x = pivot[0] + ox * co + oz * s;
                    assert!(pivot[0].abs() < 0.002 && (got[0] - x).abs() < 0.002, "{l} m, pitch {p}, turn {r}: {} across, not {x}", got[0]);
                    let f = lever.as_ref().map_or(0.0, |keys| key_at(keys, l));
                    let own = if level { 0.0 } else { (oz - (-ox * s + oz * co)) * tilt.sin() };
                    let step = key_at(lift, p) - (2.8 * r.to_radians().cos() + f) * p.to_radians().sin() - own;
                    assert!((pivot[1] - end[1] - step).abs() < 0.01, "{l} m, pitch {p}, turn {r}: the pivot {} m off the tunnel's end, the chain's {step}", pivot[1] - end[1]);
                    let axis = |v: [f32; 3]| {
                        let (a, o) = (pose(&rig, &pivots, last, [joint[0] + v[0], joint[1] + v[1], joint[2] + v[2]], &values), pivot);
                        [a[0] - o[0], a[1] - o[1], a[2] - o[2]]
                    };
                    let (up, across) = (axis([0.0, 1.0, 0.0]), axis([1.0, 0.0, 0.0]));
                    let (want_up, want_rise) = match level {
                        true => ([0.0, 1.0, 0.0], 0.0),
                        false => ([tunnel_up[0] - end[0], tunnel_up[1] - end[1], tunnel_up[2] - end[2]], s * tilt.sin()),
                    };
                    assert!(apart(up, want_up) < 1e-3 && (across[1] - want_rise).abs() < 1e-3, "{l} m, pitch {p}, turn {r}: the cab's up {up:?} across {across:?}, not {want_up:?} rising {want_rise}");
                }
            }
        }
        worst
    }

    #[test]
    fn a_steeply_bent_tunnel_still_meets_the_sims_point() {
        // Raised to 11 m, the fixture's docking point stands 6.2 m above
        // Laminar's floor: the bend by the length takes it down by 9 to 18
        // degrees, and the point's lever shortens by f(L) = (L - k) - X(L)
        // (X the point's distance out from the hinge once bent); the chain's
        // slide by f, keyed by the length, gives it back, and the hinge,
        // 7 m above the point, lifts it by 7 (1 - cos p) as the sim's pitch
        // turns it, which s(p) takes off. A cab that pitches with the tunnel
        // and a level one.
        let (json, bin, xml) = raised(4.5, 11.0);
        let (rig, _) = read_rig(&xml, &json).unwrap();
        let bend = &rig.parts[by_length(&rig).0.expect("a bend by length")];
        for (l, lo, hi) in [(18.0f32, 17.0f32, 19.0f32), (38.0, 8.0, 10.0)] {
            assert!((lo..hi).contains(&-keyed(&bend.keys, l)), "{l} m: {:?}", bend.keys);
        }
        let lengths = [18.0f32, 22.0, 30.0, 38.0];
        let rigid = meets_the_sims_point(&json, &bin, &xml, [0.0, 10.2, 19.81], &lengths);
        let level = meets_the_sims_point(&json, &bin, &cab_heading(&xml, "<Heading/><Bank/>"), [0.0, 10.2, 19.81], &lengths);
        assert!(rigid < 0.02 && level < 0.02, "{rigid} {level}");
    }

    #[test]
    fn a_docking_point_off_the_tunnels_line_meets_the_sims_point() {
        // 29 of the 84 installed cabs that pitch with the tunnel carry their
        // docking point 0.1 m or more to the side of the tunnel's line (2.3
        // to 3.1 m on some). The point's offset across, turned into the
        // rig's axes, feeds the chain's take-back of what the cab's turn does
        // to its height. Moved 1.5 m either way and 2.9 m across, on the
        // ordinary and the raised jetway, the docking point still meets the
        // sim's point, rigid and level.
        for (rotunda, height) in [(5.3, 4.5f32), (11.0, 10.2)] {
            for across in [1.5f64, -1.5, -2.9] {
                let (mut json, bin, xml) = raised(4.5, rotunda);
                let contact = json["nodes"].as_array().unwrap().len() - 1;
                json["nodes"][contact]["translation"][2] = Value::from(across);
                // The tunnel runs along the model's +X, so its +Z is the
                // rig's -X.
                let dock = [-across as f32, height, 19.81];
                for xml in [xml.clone(), cab_heading(&xml, "<Heading/><Bank/>")] {
                    let worst = meets_the_sims_point(&json, &bin, &xml, dock, &[18.0, 22.0, 30.0, 38.0]);
                    assert!(worst < 0.02, "rotunda at {rotunda} m, {across} m across: {worst}");
                }
            }
        }
    }

    /// [`with_contact`] at 4.5 m with a node `Sign` under the cab joint that
    /// the model's extension clip slides 0.5 m along the tunnel while the
    /// two sections slide 8 and 9 m: a part off the chain, under the cab,
    /// riding where the cab part rides. With its binary buffer.
    fn with_cab_clip() -> (Value, Vec<u8>, String) {
        let (mut json, mut bin, xml) = with_contact(4.5);
        let nodes = json["nodes"].as_array_mut().unwrap();
        let sign = nodes.len();
        nodes.push(serde_json::json!({"name": "Sign", "translation": [1.0, 0.5, 0.0]}));
        nodes[6]["children"].as_array_mut().unwrap().push(Value::from(sign));
        let mut floats = |v: &[f32]| {
            let at = bin.len();
            for c in v {
                bin.extend_from_slice(&c.to_le_bytes());
            }
            at
        };
        let times = floats(&[0.0, 1.0]);
        let moves = [(3usize, [0.97f32, 0.0, 0.0], [8.0f32, 0.0, 0.0]), (4, [1.98, 0.0, 0.0], [9.0, 0.0, 0.0]), (sign, [1.0, 0.5, 0.0], [0.5, 0.0, 0.0])];
        let mut views = vec![serde_json::json!({"buffer": 0, "byteOffset": times, "byteLength": 8})];
        let mut accessors = vec![serde_json::json!({"bufferView": 2, "componentType": 5126, "count": 2, "type": "SCALAR"})];
        let (mut channels, mut samplers) = (Vec::new(), Vec::new());
        for (k, (node, rest, travel)) in moves.iter().enumerate() {
            let end = [rest[0] + travel[0], rest[1] + travel[1], rest[2] + travel[2]];
            let at = floats(&[rest[0], rest[1], rest[2], end[0], end[1], end[2]]);
            views.push(serde_json::json!({"buffer": 0, "byteOffset": at, "byteLength": 24}));
            accessors.push(serde_json::json!({"bufferView": 3 + k, "componentType": 5126, "count": 2, "type": "VEC3"}));
            channels.push(serde_json::json!({"sampler": k, "target": {"node": node, "path": "translation"}}));
            samplers.push(serde_json::json!({"input": 2, "output": 3 + k}));
        }
        json["bufferViews"].as_array_mut().unwrap().extend(views);
        json["accessors"].as_array_mut().unwrap().extend(accessors);
        json["animations"].as_array_mut().unwrap().push(serde_json::json!({"name": "Extend", "channels": channels, "samplers": samplers}));
        json["buffers"][0]["byteLength"] = Value::from(bin.len());
        (json, bin, xml)
    }

    #[test]
    fn a_part_the_clip_slides_under_a_cab_is_not_carried_off_by_the_chain() {
        // A cab that pitches with the tunnel merges its chain with the cab
        // part only when the cab part alone rides where the chain goes: the
        // head ends in T(o), which only the cab part's tail T(-o) undoes. With
        // the clip-slid sign riding there too, the chain stays unmerged (the
        // cab part last on its node) and the sign is not moved by the docking
        // point's offset: unpitched, the cab in line, where the sections and
        // its own slide put it. The docking point still meets the sim's.
        let (json, bin, xml) = with_cab_clip();
        let mut notes = Vec::new();
        let (rig, _) = read_rig_noting(&xml, &json, Some(&bin), &mut notes).unwrap();
        assert!(notes.is_empty(), "{notes:?}");
        let sign = rig.parts.iter().position(|p| p.node == "Sign").expect("a part on the sign");
        let (c, last) = (cab_turn(&rig), rig.parts.iter().rposition(|p| p.node == "RotationEndBone").unwrap());
        let m = load_glb_rigged(&pack_glb(&json, &bin), &rig).unwrap();
        assert_eq!(m.parts.len(), rig.parts.len(), "{:?}", m.warnings);
        let pivots: Vec<[f32; 3]> = m.parts.iter().map(|p| p.pivot).collect();
        let section = rig.parts[rig.parts.iter().position(|p| p.node == "RotationEndBone").unwrap()].parent.unwrap();
        let (at, own) = (pivots[sign], &rig.parts[sign]);
        for l in [17.0f32, 22.0, 30.0] {
            let d = key_at(&own.keys, l);
            let got = pose(&rig, &pivots, sign, at, &[(JW_EXTENSION, l), (JW_PITCH, 0.0), (JW_CABIN, 0.0)]);
            let want = pose(&rig, &pivots, section, [at[0] + own.axis[0] * d, at[1] + own.axis[1] * d, at[2] + own.axis[2] * d], &[(JW_EXTENSION, l)]);
            assert!(apart(got, want) < 1e-3, "{l} m: the sign at {got:?}, not {want:?}");
        }
        assert_eq!(last, c, "unmerged, the cab part last on its node: {:?}", rig.parts);
        // From 18 m, where the bend by the length is whole.
        for l in POSED_LENGTHS {
            for (p, r) in [(-5.0f32, -60.0f32), (5.0, 0.0), (10.0, 30.0)] {
                let got = pose(&rig, &pivots, last, [0.0, 4.5, 19.81], &[(JW_EXTENSION, l), (JW_PITCH, p), (JW_CABIN, r)])[1];
                assert!((got - sims_floor(l, p, r)).abs() < 0.02, "{l} m, pitch {p}, turn {r}: the docking point at {got} m");
            }
        }
    }

    /// `xml` with the ground lock's start joint, Bone07, given `axes`. It
    /// rests turned -90 degrees about its Z under the last section, so its
    /// X runs down the leg and its Z across the tunnel, the tunnel's pitch
    /// axis, as Arlanda's IK_actuator1 does.
    fn ground_lock(xml: &str, axes: &str) -> String {
        xml.replace("<Node>Bone07</Node></IKConstraint>", &format!("<Node>Bone07</Node>{axes}</IKConstraint>"))
    }

    /// The parts that keep the ground support upright (see
    /// `read_rig_noting`): those on its start joint turning about the pitch
    /// part's axis.
    fn upright_parts(rig: &Rig) -> Vec<usize> {
        (0..rig.parts.len())
            .filter(|&i| rig.parts[i].node == "Bone07" && rig.parts[i].axis == [-1.0, 0.0, 0.0])
            .collect()
    }

    #[test]
    fn a_ground_support_that_msfs_turns_with_the_tunnel_gets_no_upright_part() {
        // Heathrow's Jetway1: the ground lock's start joint names no axis, so
        // MSFS holds the leg square to the tunnel, and so does X-Plane.
        let (json, _) = rig_gltf();
        let (rig, _) = read_rig(RIG_XML, &json).unwrap();
        assert!(upright_parts(&rig).is_empty(), "{:?}", rig.parts);
        // Free about its own X, which runs down the leg, not across the
        // tunnel; or locked about the pitch axis: the leg tilts with the
        // tunnel too, and the rig is the same.
        for axes in ["<Pitch/>", r#"<Bank min="-90.3" max="-89.7"/>"#] {
            let (other, _) = read_rig(&ground_lock(RIG_XML, axes), &json).unwrap();
            assert_eq!(other, rig, "{axes}");
        }
    }

    #[test]
    fn a_ground_support_msfs_keeps_upright_turns_back_by_the_sims_pitch() {
        // Arlanda's T2 and T4: the ground lock starts at a joint turned a
        // quarter about Z under the tunnel and free in Bank, its Z the
        // tunnel's pitch axis, so MSFS keeps the leg upright. A turn on the
        // joint undoes the sim's pitch; the leg's slide rides on it, plumb.
        let (json, _) = rig_gltf();
        let (rig, _) = read_rig(&ground_lock(RIG_XML, "<Bank/>"), &json).unwrap();
        let up = upright_parts(&rig);
        assert_eq!(up.len(), 1, "{:?}", rig.parts);
        let part = &rig.parts[up[0]];
        assert_eq!((part.dataref, part.slides, part.keys.as_slice()), (JW_PITCH, false, LEVEL.as_slice()));
        assert_eq!(part.parent, Some(3), "on the last section, where the leg rode: {:?}", rig.parts);
        let leg = rig.parts.iter().position(|p| p.dataref == JW_BOGIE_ELEVATION).expect("the leg");
        assert_eq!(rig.parts[leg].parent, Some(up[0]), "{:?}", rig.parts);
        let nodes: Vec<&str> = rig.parts.iter().map(|p| p.node.as_str()).collect();
        assert_eq!(
            nodes,
            [
                &["Rotation_Base", "Bone01", "Bone02", "Bone03"][..],
                &["RotationEndBone"; 10],
                &["Bone07", "Bone08", "Bone08", "Wheel_Ctrl_Orient", "Wheel_Ctrl_Rotate"]
            ]
            .concat(),
            "the cab node: the sim's-point chain and the cab turn; the leg's elevation and its slide"
        );
    }

    #[test]
    fn an_upright_ground_support_cancels_the_bend_and_the_sims_pitch_and_keeps_its_leg_on_the_ground() {
        // The docking point 0.5 m above Laminar's floor: the tunnel bends by
        // its length and pitches by the sim's pitch; the ground support's
        // joint undoes both, so the leg hangs plumb at every length and
        // pitch, and its lift by the length keeps it on the ground.
        let (json, bin, xml) = with_contact(4.5);
        let (rig, _) = read_rig(&ground_lock(&xml, "<Bank/>"), &json).unwrap();
        let bend = &rig.parts[by_length(&rig).0.expect("a bend by length")];
        let pitch = rig.parts.iter().find(|p| p.dataref == JW_PITCH && p.node == "Bone01").expect("the pitch part");
        let up = upright_parts(&rig);
        assert_eq!(up.len(), 2, "{:?}", rig.parts);
        let by = |d: &str| up.iter().map(|&i| &rig.parts[i]).find(|p| p.dataref == d).expect(d);
        let (by_l, by_p) = (by(JW_EXTENSION), by(JW_PITCH));
        assert!(!by_l.slides && !by_p.slides);
        assert_eq!(by_p.keys, LEVEL.to_vec());
        let negated: Vec<(f32, f32)> = bend.keys.iter().map(|&(l, d)| (l, -d)).collect();
        assert_eq!(by_l.keys, negated, "the bend's keys negated");
        for l in [17.0f32, 18.0, 25.0, 38.0] {
            for p in [-10.0f32, -2.0, 0.0, 5.0] {
                let sum = keyed(&bend.keys, l) + keyed(&pitch.keys, p) + keyed(&by_l.keys, l) + keyed(&by_p.keys, p);
                assert!(sum.abs() < 0.01, "{l} m, pitch {p}: the leg tilts {sum}");
            }
        }
        // The lift rides on the upright parts, the leg on the lift.
        let lift = by_length(&rig).1.expect("a lift by the length");
        let leg = rig.parts.iter().position(|p| p.dataref == JW_BOGIE_ELEVATION).unwrap();
        assert_eq!(rig.parts[leg].parent, Some(lift), "{:?}", rig.parts);
        assert!(rig.parts[lift].parent.is_some_and(|q| up.contains(&q)), "{:?}", rig.parts);
        let m = load_glb_rigged(&pack_glb(&json, &bin), &rig).unwrap();
        assert_eq!(m.parts.len(), rig.parts.len(), "{:?}", m.warnings);
        let pivots: Vec<[f32; 3]> = m.parts.iter().map(|p| p.pivot).collect();
        // The leg's top (Bone08's pivot) and its foot (Bone09, 4.07 m below).
        let top = pivots[leg];
        let foot = [top[0], top[1] - 4.07, top[2]];
        for l in [20.0f32, 38.0] {
            let y = pose(&rig, &pivots, leg, top, &[(JW_EXTENSION, l)])[1];
            assert!((y - top[1]).abs() < 0.005, "{l} m: the leg's top at {y}, at rest {}", top[1]);
            for p in [-10.0f32, -3.0, 0.0, 5.0] {
                let at = |point: [f32; 3]| pose(&rig, &pivots, leg, point, &[(JW_EXTENSION, l), (JW_PITCH, p)]);
                let (a, b) = (at(top), at(foot));
                assert!(apart([a[0], a[1] - 4.07, a[2]], b) < 1e-3, "{l} m, pitch {p}: the leg leans ({a:?}, {b:?})");
            }
        }
        // The lift is the joint's own drop under the bend: a leg plumb under
        // its joint moves as the joint does. The tilted leg of the same rig
        // without the free Bank is lifted so that its foot, on the ground,
        // stays there: (b sin(bend) - 5.3 (1 - cos(bend))) / cos(bend), along
        // the turned leg. The joint, 6.9 m up, drops b sin(bend) + 1.6
        // (1 - cos(bend)), which is that lift times cos(bend) plus
        // 6.9 (1 - cos(bend)).
        let (tilted, _) = read_rig(&xml, &json).unwrap();
        let old = &tilted.parts[by_length(&tilted).1.expect("the tilted leg's lift")].keys;
        let new = &rig.parts[lift].keys;
        assert_eq!(old.iter().map(|k| k.0).collect::<Vec<_>>(), new.iter().map(|k| k.0).collect::<Vec<_>>());
        assert!(new.iter().any(|k| k.1.abs() > 0.01), "a lift to check: {new:?}");
        for (&(l, a), &(_, b)) in old.iter().zip(new) {
            let c = keyed(&bend.keys, l).to_radians().cos();
            let want = a * c + 6.9 * (1.0 - c);
            assert!((b - want).abs() < 1e-4, "{l} m: lift {b}, want {want} (tilted {a})");
        }
    }

    #[test]
    fn an_upright_ground_support_turns_only_as_far_as_its_joint_turns_from_rest() {
        // MSFS's limits are the joint's own angle about its axis, its Bank
        // the negative of the right-handed turn about its Z, and Bone07
        // rests at -90 degrees right-handed about its Z, MSFS's Bank 90:
        // 87..93 lets it turn 3 degrees either way from there.
        let (json, _) = rig_gltf();
        let (rig, _) = read_rig(&ground_lock(RIG_XML, r#"<Bank min="87" max="93"/>"#), &json).unwrap();
        let up = upright_parts(&rig);
        assert_eq!(up.len(), 1, "{:?}", rig.parts);
        let keys = &rig.parts[up[0]].keys;
        assert!(keys.iter().all(|k| k.1.abs() <= 3.0 + 1e-4), "{keys:?}");
        assert!(keys.windows(2).all(|w| w[1].0 > w[0].0), "{keys:?}");
        for (p, want) in [(-10.0f32, -3.0f32), (-3.0, -3.0), (-1.0, -1.0), (0.0, 0.0), (2.0, 2.0), (10.0, 3.0)] {
            assert!((keyed(keys, p) - want).abs() < 1e-4, "pitch {p}: {} not {want} ({keys:?})", keyed(keys, p));
        }
    }

    #[test]
    fn an_upright_ground_supports_limits_are_read_from_its_rest_in_the_parts_sense() {
        // MSFS's Bank is the negative of the right-handed turn about the
        // joint's Z (read from the installed packages, 2026-10-12): Bone07,
        // resting at -90 right-handed, is at Bank 90, and 87..95 lets it
        // turn -3..5 in MSFS's sense, -5..3 right-handed. Here its Z runs
        // along the part's axis (the model's +Z, the rig's -X), so the part
        // turns -5..3.
        let (json, _) = rig_gltf();
        let xml = ground_lock(RIG_XML, r#"<Bank min="87" max="95"/>"#);
        let (rig, _) = read_rig(&xml, &json).unwrap();
        let up = upright_parts(&rig);
        assert_eq!(up.len(), 1, "{:?}", rig.parts);
        let keys = &rig.parts[up[0]].keys;
        for (p, want) in [(-10.0f32, -5.0f32), (-5.0, -5.0), (-2.0, -2.0), (0.0, 0.0), (3.0, 3.0), (10.0, 3.0)] {
            assert!((keyed(keys, p) - want).abs() < 1e-4, "pitch {p}: {} not {want} ({keys:?})", keyed(keys, p));
        }
        // The last section turned half a turn about the vertical, its
        // children placed back where they stood: Bone07's Z now runs against
        // the part's axis, and the same limits let the part turn -3..5.
        let (mut json, _) = rig_gltf();
        json["nodes"][4]["rotation"] = serde_json::json!([0.0, 1.0, 0.0, 0.0]);
        json["nodes"][5]["translation"] = serde_json::json!([-12.24, -1.3, 0.0]);
        json["nodes"][7]["translation"] = serde_json::json!([-5.0, 1.6, 0.0]);
        let (rig, _) = read_rig(&xml, &json).unwrap();
        let up = upright_parts(&rig);
        assert_eq!(up.len(), 1, "{:?}", rig.parts);
        let keys = &rig.parts[up[0]].keys;
        for (p, want) in [(-10.0f32, -3.0f32), (-3.0, -3.0), (0.0, 0.0), (5.0, 5.0), (10.0, 5.0)] {
            assert!((keyed(keys, p) - want).abs() < 1e-4, "against, pitch {p}: {} not {want} ({keys:?})", keyed(keys, p));
        }
        // Limits that leave out the rest: an authoring error, read as
        // locked, and the log names the joint. -95..-87 is the range about
        // the right-handed rest (El Calafate's and Sochi's commented-out
        // -104.2..-48.2 are such a range): in MSFS's sense it leaves out
        // Bank 90.
        let (json, _) = rig_gltf();
        for limits in [r#"<Bank min="-95" max="-87"/>"#, r#"<Bank min="-50" max="-40"/>"#] {
            let mut notes = Vec::new();
            let (rig, _) = read_rig_noting(&ground_lock(RIG_XML, limits), &json, None, &mut notes).unwrap();
            assert!(upright_parts(&rig).is_empty(), "{limits}: {:?}", rig.parts);
            assert!(notes.len() == 1 && notes[0].contains("Bone07") && notes[0].contains("90.0"), "{limits}: {notes:?}");
        }
    }

    #[test]
    fn a_level_cabs_pitch_limits_are_read_right_handed() {
        // MSFS's Pitch is the right-handed turn about the joint's X, unlike
        // its Bank and Heading (none installed limits a levelling Pitch; a
        // mirrored glTF X would keep it so). The cab joint turned a quarter
        // about the vertical: its X runs across the tunnel, against the
        // part's axis, so -3..5 about it lets the part turn -5..3.
        let (mut json, _) = rig_gltf();
        let h = std::f64::consts::FRAC_1_SQRT_2;
        json["nodes"][6]["rotation"] = serde_json::json!([0.0, h, 0.0, h]);
        let (rig, _) = read_rig(&cab_heading(RIG_XML, r#"<Heading/><Pitch min="-3" max="5"/>"#), &json).unwrap();
        let level = level_parts(&rig);
        assert_eq!(level.len(), 1, "{:?}", rig.parts);
        let keys = &rig.parts[level[0]].keys;
        for (p, want) in [(-10.0f32, -5.0f32), (-5.0, -5.0), (-2.0, -2.0), (0.0, 0.0), (3.0, 3.0), (10.0, 3.0)] {
            assert!((keyed(keys, p) - want).abs() < 1e-4, "pitch {p}: {} not {want} ({keys:?})", keyed(keys, p));
        }
    }

    #[test]
    fn an_upright_ground_supports_rest_is_read_in_the_turn_of_its_limits() {
        // Bone07 resting half a turn about its Z: 180 degrees, or -180.
        // Limits written about either hold that rest, so the part may turn
        // 10 degrees either way from it and no note is logged.
        let (mut json, _) = rig_gltf();
        json["nodes"][7]["rotation"] = serde_json::json!([0.0, 0.0, 1.0, 0.0]);
        for limits in [r#"<Bank min="170" max="190"/>"#, r#"<Bank min="-190" max="-170"/>"#] {
            let mut notes = Vec::new();
            let (rig, _) = read_rig_noting(&ground_lock(RIG_XML, limits), &json, None, &mut notes).unwrap();
            assert!(notes.is_empty(), "{limits}: {notes:?}");
            let up = upright_parts(&rig);
            assert_eq!(up.len(), 1, "{limits}: {:?}", rig.parts);
            assert_eq!(rig.parts[up[0]].keys, LEVEL.to_vec(), "{limits}");
        }
    }

    #[test]
    fn an_upright_ground_support_on_a_fixed_bridge_cancels_its_bends_and_the_sims_pitch() {
        // ESSA's T5AB: the lift carriage hangs from a joint under the bridge
        // that is free in Bank. A fixed bridge bends by its length and by
        // the pitch's residual, so the upright parts, as the level cab's,
        // undo both and the sim's pitch; nothing lifts the leg by the length.
        let (json, _, xml) = fixed_with_contact(4.5);
        let xml = ground_lock(&xml, "<Bank/>");
        let mut notes = Vec::new();
        let (rig, _) = read_rig_noting(&xml, &json, None, &mut notes).expect("a fixed bridge");
        assert!(notes.is_empty(), "{notes:?}");
        let [b, r, q] = hinge_parts(&rig);
        let (bend, residual, pitch) = (&rig.parts[b], &rig.parts[r], &rig.parts[q]);
        let up = upright_parts(&rig);
        assert_eq!(up.len(), 2, "{:?}", rig.parts);
        let (by_l, by_p) = (&rig.parts[up[0]], &rig.parts[up[1]]);
        assert_eq!((by_l.dataref, by_p.dataref), (JW_EXTENSION, JW_PITCH), "{:?}", rig.parts);
        let lengths: Vec<f32> = bend.keys.iter().map(|k| k.0).chain([16.51, 16.53, 17.0]).collect();
        let pitches: Vec<f32> = [-10.0f32, -3.0, -1.0, -0.5, 0.0, 0.5, 2.0, 10.0]
            .into_iter()
            .chain(residual.keys.iter().chain(&pitch.keys).map(|k| k.0))
            .collect();
        for &l in &lengths {
            for &p in &pitches {
                let sum = keyed(&bend.keys, l) + keyed(&residual.keys, p) + keyed(&pitch.keys, p) + keyed(&by_l.keys, l) + keyed(&by_p.keys, p);
                assert!(sum.abs() < 0.01, "{l} m, pitch {p}: the carriage tilts {sum}");
            }
        }
        assert!(keyed(&bend.keys, 17.0).abs() > 0.1, "the bend is there to undo: {:?}", bend.keys);
        assert!(by_length(&rig).1.is_none(), "no lift by the length: {:?}", rig.parts);
        let leg = rig.parts.iter().position(|p| p.dataref == JW_BOGIE_ELEVATION).unwrap();
        assert_eq!(rig.parts[leg].parent, Some(up[1]), "{:?}", rig.parts);
    }

    #[test]
    fn a_ground_support_hung_from_the_rotunda_or_the_tunnel_itself_gets_no_upright_part() {
        // Hung from the rotunda, the ground lock rides on no pitch to undo.
        let (mut json, _, xml) = with_contact(4.5);
        json["nodes"][1]["children"].as_array_mut().unwrap().push(Value::from(7));
        json["nodes"][4]["children"] = serde_json::json!([5, 18]);
        let (rig, _) = read_rig(&ground_lock(&xml, "<Bank/>"), &json).unwrap();
        assert!(upright_parts(&rig).is_empty(), "{:?}", rig.parts);
        let leg = rig.parts.iter().find(|p| p.dataref == JW_BOGIE_ELEVATION).unwrap();
        assert_eq!(leg.parent, Some(0), "{:?}", rig.parts);
        // Started on a section of the tunnel, a turn on the joint would hold
        // the section itself level, off its tunnel: none is written.
        let (json, _) = rig_gltf();
        let xml = RIG_XML
            .replace("<Start>Bone07</Start>", "<Start>Bone03</Start>")
            .replace(r#"<X min="0.4" max="9.9"/>"#, r#"<X min="0.4" max="9.9"/><Bank/>"#);
        let (rig, _) = read_rig(&xml, &json).unwrap();
        assert!(rig.parts.iter().all(|p| !(p.node == "Bone03" && p.axis == [-1.0, 0.0, 0.0])), "{:?}", rig.parts);
    }

    #[test]
    fn a_ground_support_hung_below_the_cab_gets_no_upright_part() {
        // Hung below the cab joint, the support rides on the cab's turn
        // about the vertical and, under a level cab, on its turn back by the
        // sim's pitch: a turn on its own joint, after both, would undo the
        // pitch a second time under a level cab and turn about an axis the
        // cab has swung under a turning one. None is written; what hangs
        // from the joint keeps the cab's attitude.
        let (mut json, _) = rig_gltf();
        json["nodes"][4]["children"] = serde_json::json!([5, 18]);
        json["nodes"][6]["children"].as_array_mut().unwrap().push(Value::from(7));
        for cab in ["<Heading/>", "<Heading/><Bank/>"] {
            let (rig, _) = read_rig(&cab_heading(&ground_lock(RIG_XML, "<Bank/>"), cab), &json).unwrap();
            assert!(upright_parts(&rig).is_empty(), "{cab}: {:?}", rig.parts);
            assert_eq!(level_parts(&rig).len(), usize::from(cab.contains("Bank")), "{cab}: {:?}", rig.parts);
        }
    }

    #[test]
    fn a_gltf_index_past_the_node_list_is_skipped() {
        // 26 nodes: the cab end and the ground-lock start list a child past
        // them, ahead of their real children, and both wheel clips move one.
        let (mut json, _) = rig_gltf();
        json["nodes"][5]["children"] = serde_json::json!([99, 6]);
        json["nodes"][7]["children"] = serde_json::json!([97, 8, 22]);
        json["animations"][0]["channels"][0]["target"]["node"] = Value::from(98);
        json["animations"][1]["channels"][0]["target"]["node"] = Value::from(96);
        let (rig, _) = read_rig(RIG_XML, &json).expect("the chain and the cab still read");
        let nodes: Vec<&str> = rig.parts.iter().map(|p| p.node.as_str()).collect();
        assert_eq!(
            nodes,
            [&["Rotation_Base", "Bone01", "Bone02", "Bone03"][..], &["RotationEndBone"; 10], &["Bone08", "Bone08"]].concat(),
            "no steer or roll (the cab node: the sim's-point chain and the cab turn)"
        );
    }

    #[test]
    fn the_turn_and_shift_put_the_rotunda_on_the_origin() {
        let (mut json, bin) = rig_gltf();
        json["nodes"][1]["translation"] = serde_json::json!([2.0, 5.3, 1.0]);
        let (rig, rotunda) = read_rig(RIG_XML, &json).unwrap();
        assert_eq!(rotunda, [2.0, 1.0], "the rotunda in the model's own axes");
        assert!(about(rig.shift, [1.0, 0.0, -2.0]), "{:?}", rig.shift);
        let m = load_glb_rigged(&pack_glb(&json, &bin), &rig).unwrap();
        assert!(about(m.parts[0].pivot, [0.0, 5.3, 0.0]), "{:?}", m.parts[0].pivot);
        // The cab turns on the vertical through the cab pivot, rest = 16.51 m
        // down the model's +Z: X-Plane's vertex map puts it at (0, h, -rest).
        let cab = m.parts[4].pivot;
        assert!(cab[0].abs() < 1e-3 && (cab[2] - 16.51).abs() < 1e-3, "{cab:?}");
    }

    /// [`rig_gltf`] with a docking point `Contact` on the cab at `height`,
    /// 19.81 m from the base axis (the cab turning joint stands at 5.41 m),
    /// named by an `IK_SecondaryHandle` in the XML returned with it.
    fn with_contact(height: f64) -> (Value, Vec<u8>, String) {
        let (mut json, bin) = rig_gltf();
        let at = json["nodes"].as_array().unwrap().len();
        json["nodes"].as_array_mut().unwrap().push(serde_json::json!({"name": "Contact", "translation": [3.3, height - 5.41, 0.0]}));
        json["nodes"][6]["children"].as_array_mut().unwrap().push(Value::from(at));
        let xml = RIG_XML.replace(
            "<IKChain Name=\"IK_WheelsGroundLock\">",
            "<IKChain Name=\"IK_SecondaryHandle\"><Start>RotationEndBone</Start><End>Contact</End></IKChain>\n<IKChain Name=\"IK_WheelsGroundLock\">",
        );
        (json, bin, xml)
    }

    /// The parts the tunnel's length drives that are not sections: the turn
    /// about the hinge, and the wheel leg's lift.
    fn by_length(rig: &Rig) -> (Option<usize>, Option<usize>) {
        let turn = rig.parts.iter().position(|p| p.dataref == JW_EXTENSION && !p.slides);
        let lift = rig.parts.iter().position(|p| p.dataref == JW_EXTENSION && p.slides && p.axis == [0.0, 1.0, 0.0]);
        (turn, lift)
    }

    /// A key table's value at `v`, straight between its keys as OBJ8 reads it.
    fn keyed(keys: &[(f32, f32)], v: f32) -> f32 {
        let i = keys.windows(2).position(|w| v <= w[1].0).unwrap_or(keys.len() - 2);
        let ((v0, a), (v1, b)) = (keys[i], keys[i + 1]);
        a + (b - a) * (v - v0) / (v1 - v0)
    }

    /// `p` turned by `deg` about the pitch part's axis, the model's -X,
    /// through `pivot`, right-handed.
    fn pitched(p: [f32; 3], pivot: [f32; 3], deg: f32) -> [f32; 3] {
        let (s, c) = (-deg).to_radians().sin_cos();
        let (y, z) = (p[1] - pivot[1], p[2] - pivot[2]);
        [p[0], pivot[1] + y * c - z * s, pivot[2] + y * s + z * c]
    }

    #[test]
    fn the_tunnels_length_turns_it_so_the_cab_floor_is_laminars_from_a_metre_past_parked() {
        // The docking point 0.5 m above Laminar's 4 m floor: a turn about the
        // hinge driven by `jw_tunnel_extension`, between the base and the
        // pitch part, keeps it at 4 m from a metre past the parked length
        // (size code 2's 17 m, the rest length 16.51 m clamped into 17-38)
        // to 38 m; at 17 m the tunnel is level, as MSFS parks it, and the
        // wheel leg is not lifted. The pitch part keeps Laminar's keys.
        let (json, _, xml) = with_contact(4.5);
        let (rig, _) = read_rig(&xml, &json).unwrap();
        let (t, l) = by_length(&rig);
        let t = t.expect("a turn driven by the length");
        let (bend, pitch) = (&rig.parts[t], &rig.parts[t + 1]);
        assert_eq!((bend.node.as_str(), bend.parent, bend.axis), ("Bone01", Some(0), [-1.0, 0.0, 0.0]));
        assert_eq!((pitch.dataref, pitch.parent), (JW_PITCH, Some(t)));
        assert_eq!(pitch.keys, vec![(-10.0, 10.0), (0.0, 0.0), (10.0, -10.0)]);
        assert!((bend.keys[0].0 - 16.51).abs() < 1e-3 && bend.keys.last().unwrap().0 == 38.0, "{:?}", bend.keys);
        assert!(bend.keys.contains(&(17.0, 0.0)), "level when parked: {:?}", bend.keys);
        for r in [18.0f32, 20.0, 25.0, 38.0] {
            let y = pitched([0.0, 4.5, 19.81 + (r - 16.51)], [0.0, 5.3, 1.32], keyed(&bend.keys, r))[1];
            assert!((y - 4.0).abs() < 0.01, "{r} m: {y}");
        }
        let lift = &rig.parts[l.expect("a lift driven by the length")].keys;
        assert!(lift.contains(&(17.0, 0.0)), "no lift when parked: {lift:?}");
        // Far end down, less so as the tunnel grows.
        let at = |r: f32| keyed(&bend.keys, r);
        assert!(at(18.0) < at(38.0) && at(38.0) < 0.0, "{:?}", bend.keys);
    }

    #[test]
    fn park_ramp_is_zero_at_the_parked_length_and_whole_a_metre_away() {
        let table = [(15.0, -0.3), (17.0, -0.28), (38.0, -0.14)];
        let ramp = park_ramp(&table, 17.0);
        let lengths: Vec<f64> = ramp.iter().map(|k| k.0).collect();
        assert_eq!(lengths, [15.0, 16.0, 16.5, 17.0, 17.5, 18.0, 38.0]);
        // The table's own turn, straight between its keys.
        let own = |r: f64| match r <= 17.0 {
            true => -0.3 + 0.02 * (r - 15.0) / 2.0,
            false => -0.28 + 0.14 * (r - 17.0) / 21.0,
        };
        let turn = |r: f64| ramp.iter().find(|k| k.0 == r).unwrap().1;
        assert_eq!(turn(17.0), 0.0);
        for r in [16.5, 17.5] {
            assert!((turn(r) - 0.5 * own(r)).abs() < 1e-12, "{r}: {ramp:?}");
        }
        for r in [15.0, 16.0, 18.0, 38.0] {
            assert!((turn(r) - own(r)).abs() < 1e-12, "{r}: {ramp:?}");
        }
    }

    #[test]
    fn park_ramp_keeps_the_table_when_the_parked_length_is_at_its_end() {
        let table = [(15.0, -0.3), (17.0, -0.28), (38.0, -0.14)];
        let ramp = park_ramp(&table, 15.0);
        assert_eq!(ramp.iter().map(|k| k.0).collect::<Vec<_>>(), [15.0, 15.5, 16.0, 17.0, 38.0]);
        assert_eq!(ramp[0].1, 0.0);
        assert!((ramp[1].1 - 0.5 * -0.295).abs() < 1e-12, "{ramp:?}");
        assert!((ramp[2].1 - -0.29).abs() < 1e-12, "{ramp:?}");
        assert_eq!(&ramp[3..], &table[1..]);
    }

    #[test]
    fn park_ramp_keeps_at_most_64_keys() {
        // 64 keys 0.25 m apart over 15..30.75: the keys the ramp adds push
        // out originals inside it, never one a metre or more from parked.
        let table: Vec<(f64, f64)> = (0..64).map(|i| (15.0 + 0.25 * f64::from(i), -0.2)).collect();
        let ramp = park_ramp(&table, 20.1);
        assert!(ramp.len() <= 64, "{}", ramp.len());
        assert!(ramp.windows(2).all(|w| w[0].0 < w[1].0), "{ramp:?}");
        for k in table.iter().filter(|k| (k.0 - 20.1).abs() >= 1.0) {
            assert!(ramp.contains(k), "{k:?}");
        }
        for r in [19.1, 19.6, 20.1, 20.6, 21.1] {
            assert!(ramp.iter().any(|k| (k.0 - r).abs() < 1e-9), "{r}: {ramp:?}");
        }
    }

    #[test]
    fn the_wheel_leg_is_lifted_by_the_tunnels_length_onto_the_ground() {
        // The leg's top (Bone08) rides on the last section and moves out by
        // the whole change of length; lifted along the section's up by the
        // lift table and turned with the tunnel, it stands within 5 mm of
        // its rest height (its foot, on the ground, is what the lift keeps
        // there: see the steep jetway below), at two lengths.
        let (json, bin, xml) = with_contact(4.5);
        let (rig, _) = read_rig(&xml, &json).unwrap();
        let (t, l) = (by_length(&rig).0.unwrap(), by_length(&rig).1.expect("a lift driven by the length"));
        let leg = rig.parts.iter().position(|p| p.dataref == JW_BOGIE_ELEVATION).unwrap();
        assert_eq!((rig.parts[l].node.as_str(), rig.parts[leg].parent), ("Bone08", Some(l)));
        assert_eq!(rig.parts[rig.parts[l].parent.unwrap()].node, "Bone03");
        let m = load_glb_rigged(&pack_glb(&json, &bin), &rig).unwrap();
        assert_eq!(m.parts.len(), rig.parts.len(), "{:?}", m.warnings);
        let (hinge, top) = (m.parts[t].pivot, m.parts[leg].pivot);
        for r in [20.0f32, 38.0] {
            let moved = [top[0], top[1] + keyed(&rig.parts[l].keys, r), top[2] + (r - 16.51)];
            let y = pitched(moved, hinge, keyed(&rig.parts[t].keys, r))[1];
            assert!((y - top[1]).abs() < 0.005, "{r} m: {y} against {}", top[1]);
        }
    }

    #[test]
    fn a_tilted_legs_foot_stays_on_the_ground_as_the_tunnel_bends_by_its_length() {
        // The leg node's lift by the length used to return the node to its
        // rest height; the foot hangs N below it along the tilted leg and
        // floated by N (1 - cos t). On the tallest installed jetways (a
        // rotunda 11 m up, the tunnel bent 9 to 18 degrees over 18..38 m) the
        // foot floated by decimetres at pitch 0 (0.46 m at 18 m); lifted for
        // the foot (b sin t - H (1 - cos t), H the hinge's height) it stands
        // on the ground.
        let (json, bin, xml) = raised(4.5, 11.0);
        let (rig, _) = read_rig(&xml, &json).unwrap();
        let (last, pivots, foot) = leg_foot(&json, &bin, &rig, "Bone08");
        for l in [18.0f32, 22.0, 30.0, 38.0] {
            let y = foot_at(&rig, &pivots, last, foot, 6.0, l, 0.0).unwrap();
            assert!(y.abs() < 0.02, "{l} m: the foot at {y} m");
        }
        // The ordinary jetway (bent 1 to 3 degrees) moves by under 2 mm
        // against the lift for the node: N (1 - cos t) is that small there.
        let (json, _, xml) = with_contact(4.5);
        let (rig, _) = read_rig(&xml, &json).unwrap();
        let (t, l) = (by_length(&rig).0.unwrap(), by_length(&rig).1.expect("a lift by the length"));
        for &(r, s) in &rig.parts[l].keys {
            let t = f64::from(-keyed(&rig.parts[t].keys, r)).to_radians();
            // The node, 7.95 m down the tunnel and 1.77 m under the hinge, with
            // the last section carrying it by all of the change of length.
            let b = 7.95 + f64::from(r - 16.51);
            let old = (-1.77 * (1.0 - t.cos()) + b * t.sin()) / t.cos();
            assert!((f64::from(s) - old).abs() < 2e-3, "{r} m: lift {s}, for the node {old}");
        }
    }

    /// Where the sim's `jw_bogie_elevation` puts Laminar's wheel at length
    /// `l` and pitch `p` (degrees) when it stands `b` m behind the cab pivot
    /// (3.0, 4.5, 6.0 or 7.5 by size code), without terrain:
    /// (l - 1.3 - b) sin p sqrt(1 + sin^2 p).
    fn sims_elevation(l: f32, p: f32, b: f32) -> f32 {
        let s = p.to_radians().sin();
        (l - 1.3 - b) * s * (1.0 + s * s).sqrt()
    }

    /// The wheel leg's last part in `rig` (the one on node `leg` that the
    /// steer rides on), every part's pivot, and the ground point under the
    /// leg node at rest (y = 0), which the leg's parts carry along.
    fn leg_foot(json: &Value, bin: &[u8], rig: &Rig, leg: &str) -> (usize, Vec<[f32; 3]>, [f32; 3]) {
        let m = load_glb_rigged(&pack_glb(json, bin), rig).unwrap();
        assert_eq!(m.parts.len(), rig.parts.len(), "{:?}", m.warnings);
        let pivots: Vec<[f32; 3]> = m.parts.iter().map(|p| p.pivot).collect();
        let last = rig.parts.iter().rposition(|p| p.node == leg).expect("a part on the leg node");
        let at = pivots[last];
        (last, pivots, [at[0], 0.0, at[2]])
    }

    /// The height of the foot at length `l` and pitch `p` with the sim's
    /// elevation; `None` where the sim asks past the key table's 2 m (only
    /// at long lengths and steep pitch, which one door does not ask for).
    fn foot_at(rig: &Rig, pivots: &[[f32; 3]], last: usize, foot: [f32; 3], b: f32, l: f32, p: f32) -> Option<f32> {
        let e = sims_elevation(l, p, b);
        (e.abs() <= 2.0).then(|| pose(rig, pivots, last, foot, &[(JW_EXTENSION, l), (JW_PITCH, p), (JW_BOGIE_ELEVATION, e)])[1])
    }

    /// The worst difference, over the lengths and over the pitches of
    /// `pitches` that the elevation table holds, between the foot's height
    /// with the sim's elevation and its height at the same length unpitched
    /// without one: the ground where the tunnel is not bent by its length,
    /// and where its lift by the length puts it elsewhere. And how many
    /// poses were compared.
    fn worst_foot_error(rig: &Rig, pivots: &[[f32; 3]], last: usize, foot: [f32; 3], b: f32, lengths: &[f32], pitches: &[f32]) -> (f32, usize) {
        let (mut worst, mut n) = (0.0f32, 0);
        for &l in lengths {
            let flat = pose(rig, pivots, last, foot, &[(JW_EXTENSION, l)])[1];
            for &p in pitches {
                if let Some(y) = foot_at(rig, pivots, last, foot, b, l, p) {
                    worst = worst.max((y - flat).abs());
                    n += 1;
                }
            }
        }
        (worst, n)
    }

    /// The lift the correction asks of a leg that tilts with its section, at
    /// pitch `p` degrees: `lever` m of lever more than the sim's, times
    /// tan p, and the leg's foot, `drop` m below the hinge, rising as the leg
    /// tilts about it.
    fn tilted_lift(lever: f32, drop: f32, p: f32) -> f32 {
        let r = p.to_radians();
        lever * r.tan() - drop * (1.0 / r.cos() - 1.0)
    }

    const PITCHES: [f32; 5] = [-10.0, -5.0, 0.0, 5.0, 10.0];

    #[test]
    fn a_wheel_leg_is_lifted_for_its_own_place_on_the_tunnel() {
        // The test jetway is Heathrow-like: the tunnel's hinge (Bone01)
        // a_h = 1.32 m out from the rotunda axis, the cab pivot rest = 16.51
        // m out, the leg's top (Bone07, hung under the last section) 9.27 m
        // out, so 7.95 m down the tunnel from the hinge, b_w = 16.51 - 1.32 -
        // 7.95 = 7.24 m behind the cab pivot. Its size code is 2, so
        // Laminar's wheel is B = 6.0 m behind the cab pivot. The sim lifts
        // for a lever of L - 1.3 - 6.0 from a pivot 1.3 m out; this leg's
        // lever from its hinge is L - 1.32 - 7.24 (it rides on both
        // sections, share 1): (B - b_w) + (1.3 - a_h) = -1.24 - 0.02 =
        // -1.26 m short. The foot, 5.3 m below the hinge, also rises as the
        // leg tilts about it: 5.3 (1/cos p - 1), 8.2 cm at 10 degrees.
        let (json, bin, xml) = with_contact(4.5);
        let (rig, _) = read_rig(&xml, &json).unwrap();
        let slide = rig.parts.iter().position(|p| p.node == "Bone08" && p.dataref == JW_PITCH && p.slides).expect("a slide keyed by the pitch");
        let part = &rig.parts[slide];
        assert_eq!((part.node.as_str(), part.axis), ("Bone08", [0.0, 1.0, 0.0]));
        let bogie = rig.parts.iter().position(|p| p.dataref == JW_BOGIE_ELEVATION).unwrap();
        assert_eq!(part.parent, Some(bogie), "it rides on the leg's elevation: {:?}", rig.parts);
        let steer = rig.parts.iter().find(|p| p.node == "Wheel_Ctrl_Orient").unwrap();
        assert_eq!(steer.parent, Some(slide), "and the steer on it: {:?}", rig.parts);
        assert_eq!(part.keys.iter().map(|k| k.0).collect::<Vec<_>>(), (-10..=10).map(|p| p as f32).collect::<Vec<_>>(), "every degree");
        for &(p, s) in &part.keys {
            assert!((s - tilted_lift(-1.26, 5.3, p)).abs() < 2e-3, "pitch {p}: {s}, want {}", tilted_lift(-1.26, 5.3, p));
        }
        assert!(rig.parts.iter().all(|p| !(p.node == "Bone08" && p.dataref == JW_EXTENSION && !p.slides)), "share 1: no chain");
        // The foot stays on the ground at every pitch where the tunnel is
        // not bent by its length (the parked 17 m) ...
        let (last, pivots, foot) = leg_foot(&json, &bin, &rig, "Bone08");
        assert_eq!(last, slide);
        for p in [-10.0f32, -5.0, -2.0, 0.0, 3.0, 5.0, 10.0] {
            let y = foot_at(&rig, &pivots, last, foot, 6.0, 17.0, p).unwrap();
            assert!(y.abs() < 0.02, "17 m, pitch {p}: the foot at {y}");
        }
        // ... and within 2 cm of where the lift by the length puts it at the
        // other lengths the sim drives: 17 m is the size code's shortest, the
        // sim never asks less (the rest, 16.51 m, lies below it); 20.51 m is
        // the rest and 4 m, and 38 m the size code's end, where the sim's
        // elevation fits the table only unpitched.
        let (worst, n) = worst_foot_error(&rig, &pivots, last, foot, 6.0, &[17.0, 20.51, 24.0, 28.0, 38.0], &PITCHES);
        assert!(n >= 10 && worst < 0.02, "{n} poses, the worst foot error {worst}");
        // The same leg without the slide misses the ground.
        let mut bare = rig.clone();
        bare.parts[slide].keys = vec![(-10.0, 0.0), (10.0, 0.0)];
        let (worst, _) = worst_foot_error(&bare, &pivots, last, foot, 6.0, &[17.0], &PITCHES);
        assert!(worst > 0.2, "without the slide the foot misses by {worst}");
    }

    #[test]
    fn a_leg_lifted_for_a_hinge_on_the_rotunda_axis_keeps_the_sims_pivot_out_of_it() {
        // The same jetway hinged on the rotunda axis (a_h = 0; Istanbul's,
        // Wellington's): the leg's lever from its hinge is the whole 9.27 m
        // against the sim's 9.21 (16.51 - 1.3 - 6), a lever 0.06 m long, not
        // the 1.24 m that (B - b_w) alone would say.
        let (mut json, bin, xml) = with_contact(4.5);
        json["nodes"][2]["translation"] = serde_json::json!([0.0, 0.0, 0.0]);
        json["nodes"][3]["translation"] = serde_json::json!([2.29, 0.0, 0.0]);
        let (rig, _) = read_rig(&xml, &json).unwrap();
        let slide = rig.parts.iter().position(|p| p.node == "Bone08" && p.dataref == JW_PITCH && p.slides).expect("a slide keyed by the pitch");
        for &(p, s) in &rig.parts[slide].keys {
            assert!((s - tilted_lift(0.06, 5.3, p)).abs() < 2e-3, "pitch {p}: {s}, want {}", tilted_lift(0.06, 5.3, p));
        }
        let (last, pivots, foot) = leg_foot(&json, &bin, &rig, "Bone08");
        for p in PITCHES {
            let y = foot_at(&rig, &pivots, last, foot, 6.0, 17.0, p).unwrap();
            assert!(y.abs() < 0.02, "17 m, pitch {p}: the foot at {y}");
        }
    }

    /// `with_contact(4.5)` with its leg hung from the first section, Bone02,
    /// and the two sections the same length, so each carries half of any
    /// change of length.
    fn leg_on_the_first_section() -> (Value, Vec<u8>, String) {
        let (mut json, bin, xml) = with_contact(4.5);
        json["nodes"][4]["children"] = serde_json::json!([5, 18]);
        json["nodes"][3]["children"] = serde_json::json!([4, 7, 17]);
        json["nodes"][7]["translation"] = serde_json::json!([6.98, 1.6, 0.0]);
        (json, bin, xml.replace(r#"<X min="0.4" max="9.9"/>"#, r#"<X min="0.6" max="9.0"/>"#))
    }

    /// The parts of the product chain on `node`: those after the leg's slide
    /// keyed by the pitch that stay on the node.
    fn chain_parts<'a>(rig: &'a Rig, node: &str) -> Vec<(usize, &'a RigPart)> {
        let slide = rig.parts.iter().position(|p| p.node == node && p.dataref == JW_PITCH && p.slides).expect("the slide keyed by the pitch");
        rig.parts.iter().enumerate().skip(slide + 1).take_while(|(_, p)| p.node == node).collect()
    }

    #[test]
    fn a_leg_plumb_under_an_upright_joint_is_lifted_by_the_sine() {
        // Arlanda's T2 and T4: the leg hangs plumb from a joint (Bone07,
        // 1.6 m over the hinge), so it does not tilt with the tunnel and the
        // lift it needs is D sin p + h (1 - cos p), not the tilted leg's
        // tangent. The same lever of -1.26 m.
        let (json, bin, xml) = with_contact(4.5);
        let (rig, _) = read_rig(&ground_lock(&xml, "<Bank/>"), &json).unwrap();
        let slide = rig.parts.iter().position(|p| p.node == "Bone08" && p.dataref == JW_PITCH && p.slides).expect("a slide keyed by the pitch");
        for &(p, s) in &rig.parts[slide].keys {
            let r = p.to_radians();
            let want = -1.26 * r.sin() + 1.6 * (1.0 - r.cos());
            assert!((s - want).abs() < 2e-3, "pitch {p}: {s}, want {want}");
        }
        // The foot stays where the lift by the length puts it. The sim's
        // value follows tan p and a plumb leg needs sin p: a lever of 9.7 m
        // is 3 mm off at 5 degrees and 2.6 cm at 10 (known), so the grid
        // stays within 5.
        let (last, pivots, foot) = leg_foot(&json, &bin, &rig, "Bone08");
        let (worst, n) = worst_foot_error(&rig, &pivots, last, foot, 6.0, &[17.0, 20.51, 24.0, 28.0], &[-5.0, -2.0, 0.0, 2.0, 5.0]);
        assert!(n >= 12 && worst < 0.02, "{n} poses, the worst foot error {worst}");
    }

    #[test]
    fn a_plumb_leg_on_an_inner_section_gets_the_chain_too() {
        // The leg of the inner-section jetway under an upright joint: the
        // nest lifts it by e sin p along its plumb Y as well.
        let (json, bin, xml) = leg_on_the_first_section();
        let (rig, _) = read_rig(&ground_lock(&xml, "<Bank/>"), &json).unwrap();
        let chain = chain_parts(&rig, "Bone08");
        assert_eq!(chain.len(), 8, "{:?}", rig.parts);
        let (last, pivots, foot) = leg_foot(&json, &bin, &rig, "Bone08");
        assert_eq!(last, chain[7].0);
        let (worst, n) = worst_foot_error(&rig, &pivots, last, foot, 6.0, &[17.0, 20.51, 24.0, 28.0], &[-5.0, -2.0, 0.0, 2.0, 5.0]);
        assert!(n >= 12 && worst < 0.02, "{n} poses, the worst foot error {worst}");
    }

    #[test]
    fn a_leg_on_an_inner_section_gets_the_product_chain() {
        // The leg hung from the first of two equal sections moves by half
        // the change of length where Laminar's wheel moves by all of it:
        // e = (0.5 - 1)(L - 16.51), 10.7 m between the parked length and the
        // size code's 38 m. Eight parts on the leg node, a nest of turns and
        // slides along the tunnel that cancels in rotation and lifts it by
        // e sin p.
        let (json, bin, xml) = leg_on_the_first_section();
        let (rig, _) = read_rig(&xml, &json).unwrap();
        let chain = chain_parts(&rig, "Bone08");
        assert_eq!(chain.len(), 8, "{:?}", rig.parts);
        let slide = chain[0].0 - 1;
        assert_eq!(chain[0].1.parent, Some(slide));
        for w in chain.windows(2) {
            assert_eq!(w[1].1.parent, Some(w[0].0), "each part rides on the one before");
        }
        let steer = rig.parts.iter().find(|p| p.node == "Wheel_Ctrl_Orient").unwrap();
        assert_eq!(steer.parent, Some(chain[7].0), "the steer rides on the whole: {:?}", rig.parts);
        let kinds: Vec<(&str, bool)> = chain.iter().map(|(_, p)| (p.dataref, p.slides)).collect();
        let (turn, along) = ((JW_PITCH, false), (JW_EXTENSION, true));
        assert_eq!(kinds, [turn, along, turn, along, turn, along, turn, along]);
        // R_-p, T(e/2), R_p, T(-e/2), R_p, T(-e/2), R_-p, T(e/2): the turns
        // are the pitch part's keys or their negation, the slides run along
        // the tunnel, keyed at the size code's ends (17 and 38 m) by half of
        // e or minus it.
        let negated: Vec<(f32, f32)> = TUNNEL_PITCH_KEYS.iter().map(|&(p, d)| (p, -d + 0.0)).collect();
        let half = |l: f32| -0.5 * (l - 16.51) / 2.0;
        let pitch_keys = TUNNEL_PITCH_KEYS.to_vec();
        for (i, (_, p)) in chain.iter().enumerate() {
            if i % 2 == 0 {
                let want = if [0, 6].contains(&i) { &negated } else { &pitch_keys };
                assert_eq!((p.axis, &p.keys), ([-1.0, 0.0, 0.0], want), "part {i}");
            } else {
                let sign = if [1, 7].contains(&i) { 1.0 } else { -1.0 };
                assert_eq!(p.axis, [0.0, 0.0, 1.0], "part {i}");
                assert_eq!(p.keys.iter().map(|k| k.0).collect::<Vec<_>>(), [17.0, 38.0], "part {i}");
                for &(l, s) in &p.keys {
                    assert!((s - sign * half(l)).abs() < 2e-3, "part {i} at {l} m: {s}, want {}", sign * half(l));
                }
            }
        }
        // The leg's foot stays where the lift by the length puts it, at
        // every length and pitch the elevation table holds.
        let (last, pivots, foot) = leg_foot(&json, &bin, &rig, "Bone08");
        assert_eq!(last, chain[7].0);
        let (worst, n) = worst_foot_error(&rig, &pivots, last, foot, 6.0, &[17.0, 20.51, 24.0, 28.0, 38.0], &PITCHES);
        assert!(n >= 12 && worst < 0.02, "{n} poses, the worst foot error {worst}");
        // The same leg with the chain held at nothing sits e sin p too far
        // from the ground.
        let mut bare = rig.clone();
        for i in chain.iter().map(|c| c.0) {
            bare.parts[i].keys = if bare.parts[i].slides { vec![(17.0, 0.0), (38.0, 0.0)] } else { vec![(-10.0, 0.0), (10.0, 0.0)] };
        }
        let (worst, _) = worst_foot_error(&bare, &pivots, last, foot, 6.0, &[28.0], &PITCHES);
        assert!(worst > 0.3, "without the chain the foot misses by {worst}");
    }

    #[test]
    fn a_fixed_bridges_leg_gets_the_chain_for_the_length_it_does_not_follow() {
        // A fixed bridge's legs are not slid by the length at all (the box
        // is slid by the bearing), where Laminar's wheel moves by all of it:
        // share 0, e = -(L - 16.51). The parked 11 m (size code 0, B = 3 m) is
        // 5.5 m short of the 16.51 m the model stands at.
        let (json, bin, xml) = fixed_with_contact(4.5);
        let (rig, _) = read_rig(&xml, &json).unwrap();
        let chain = chain_parts(&rig, "Bone08");
        assert_eq!(chain.len(), 8, "{:?}", rig.parts);
        let first = chain[1].1;
        assert!((first.keys[0].1 - 0.5 * 5.51).abs() < 2e-3 && (first.keys[1].1 + 0.5 * 6.49).abs() < 2e-3, "{:?}", first.keys);
        let (last, pivots, foot) = leg_foot(&json, &bin, &rig, "Bone08");
        assert_eq!(last, chain[7].0);
        // The leg rides on the tunnel's bend and residual, which the fixed
        // bridge's leg has no lift for; the residual alone tilts it by up to
        // 1 degree at 10 degrees of pitch (2 cm of foot at 3), so the grid
        // stays within 2.
        let (worst, n) = worst_foot_error(&rig, &pivots, last, foot, 3.0, &[11.0, 16.51, 17.01], &[-2.0, -1.0, 0.0, 1.0, 2.0]);
        assert!(n >= 12 && worst < 0.02, "{n} poses, the worst foot error {worst}");
    }

    #[test]
    fn the_turned_tunnel_stays_on_its_hinge() {
        // The turn lives in key tables: no vertex moves in the rest pose. At
        // 20 m the tunnel's rotunda end (Ext1, a triangle with a corner on
        // the hinge and the others 0.5 m off) moves by the turn's chord.
        let (json, bin, xml) = with_contact(4.5);
        let (rig, _) = read_rig(&xml, &json).unwrap();
        let (plain, _) = read_rig(RIG_XML, &json).unwrap();
        assert_eq!(by_length(&plain), (None, None), "the chain end at 4 m: nothing to turn");
        let glb = pack_glb(&json, &bin);
        let (a, b) = (load_glb_rigged(&glb, &plain).unwrap(), load_glb_rigged(&glb, &rig).unwrap());
        for mesh in &a.meshes {
            let other = b.meshes.iter().find(|x| x.name == mesh.name).unwrap();
            assert_eq!(mesh.vertices, other.vertices, "{}", mesh.name);
        }
        let t = by_length(&rig).0.unwrap();
        let (hinge, deg) = (b.parts[t].pivot, keyed(&rig.parts[t].keys, 20.0));
        let ext1 = &b.meshes.iter().find(|x| x.name == "Ext1").unwrap().vertices;
        let moved = ext1
            .iter()
            .map(|v| {
                let q = pitched(v.pos, hinge, deg);
                (0..3).map(|i| (q[i] - v.pos[i]).powi(2)).sum::<f32>().sqrt()
            })
            .fold(0.0f32, f32::max);
        let chord = 2.0 * 0.5 * (deg.abs().to_radians() / 2.0).sin();
        assert!((moved - chord).abs() < 1e-4 && moved < 0.015, "{moved} {chord}");
    }

    #[test]
    fn the_wheel_lift_needs_the_pitch_part_above_the_leg() {
        // The ground lock hung from the rotunda instead of the last section:
        // the length's turn does not reach the leg, so nothing lifts it.
        let (mut json, _, xml) = with_contact(4.5);
        json["nodes"][1]["children"].as_array_mut().unwrap().push(Value::from(7));
        json["nodes"][4]["children"] = serde_json::json!([5, 18]);
        let (rig, _) = read_rig(&xml, &json).unwrap();
        let leg = rig.parts.iter().find(|p| p.dataref == JW_BOGIE_ELEVATION).unwrap();
        assert_eq!(leg.parent, Some(0), "{:?}", rig.parts);
        let (turn, lift) = by_length(&rig);
        assert!(turn.is_some() && lift.is_none(), "{:?}", rig.parts);
        // Nor does it tilt with the tunnel, so the sim's elevation needs
        // nothing added for the pitch.
        assert!(rig.parts.iter().all(|p| !(p.node == "Bone08" && p.dataref == JW_PITCH)), "{:?}", rig.parts);
    }

    /// [`rig_gltf`] with a second skeleton under the rotunda, as iniBuilds'
    /// "_ini" jetways have: `Arm1` (on the rotunda) and `Arm2` (on `Arm1`),
    /// the steer node hung from `Arm2`; and a clip `Extend` that slides the
    /// two sections 8.0 and 9.0 m along the tunnel (+X) and `Arm1`, `Arm2`
    /// 8.0 and `arm2` m, in one second. With its binary buffer.
    fn with_extension_clip(arm2: [f32; 3]) -> (Value, Vec<u8>) {
        let (mut json, mut bin) = rig_gltf();
        let nodes = json["nodes"].as_array_mut().unwrap();
        let (a1, a2) = (nodes.len(), nodes.len() + 1);
        nodes.push(serde_json::json!({"name": "Arm1", "translation": [2.29, -4.0, 0.0], "children": [a2]}));
        nodes.push(serde_json::json!({"name": "Arm2", "translation": [1.98, 0.0, 0.0], "children": [10]}));
        nodes[1]["children"].as_array_mut().unwrap().push(Value::from(a1));
        nodes[9]["children"] = serde_json::json!([]);
        let mut floats = |v: &[f32]| {
            let at = bin.len();
            for c in v {
                bin.extend_from_slice(&c.to_le_bytes());
            }
            at
        };
        let times = floats(&[0.0, 1.0]);
        let moves = [
            (3usize, [0.97f32, 0.0, 0.0], [8.0f32, 0.0, 0.0]),
            (4, [1.98, 0.0, 0.0], [9.0, 0.0, 0.0]),
            (a1, [2.29, -4.0, 0.0], [8.0, 0.0, 0.0]),
            (a2, [1.98, 0.0, 0.0], arm2),
        ];
        let mut views = vec![serde_json::json!({"buffer": 0, "byteOffset": times, "byteLength": 8})];
        let mut accessors = vec![serde_json::json!({"bufferView": 2, "componentType": 5126, "count": 2, "type": "SCALAR"})];
        let (mut channels, mut samplers) = (Vec::new(), Vec::new());
        for (k, (node, rest, travel)) in moves.iter().enumerate() {
            let end = [rest[0] + travel[0], rest[1] + travel[1], rest[2] + travel[2]];
            let at = floats(&[rest[0], rest[1], rest[2], end[0], end[1], end[2]]);
            views.push(serde_json::json!({"buffer": 0, "byteOffset": at, "byteLength": 24}));
            accessors.push(serde_json::json!({"bufferView": 3 + k, "componentType": 5126, "count": 2, "type": "VEC3"}));
            channels.push(serde_json::json!({"sampler": k, "target": {"node": node, "path": "translation"}}));
            samplers.push(serde_json::json!({"input": 2, "output": 3 + k}));
        }
        json["bufferViews"].as_array_mut().unwrap().extend(views);
        json["accessors"].as_array_mut().unwrap().extend(accessors);
        json["animations"].as_array_mut().unwrap().push(serde_json::json!({"name": "Extend", "channels": channels, "samplers": samplers}));
        json["buffers"][0]["byteLength"] = Value::from(bin.len());
        (json, bin)
    }

    #[test]
    fn nodes_the_extension_clip_slides_off_the_chain_ride_on_slides_keyed_by_the_tunnels_length() {
        // The clip takes the chain from 16.51 m to 33.51 m; Arm1 moves 8 m
        // and Arm2 9 m more along the tunnel, so the wheels under Arm2 follow
        // the cab as in MSFS. The keys are (tunnel length, travel).
        let (json, bin) = with_extension_clip([9.0, 0.0, 0.0]);
        let mut notes = Vec::new();
        let (rig, _) = read_rig_noting(RIG_XML, &json, Some(&bin), &mut notes).unwrap();
        assert!(notes.is_empty(), "{notes:?}");
        let at = |name: &str| rig.parts.iter().position(|p| p.node == name).unwrap_or_else(|| panic!("no part on {name}: {:?}", rig.parts));
        let (a1, a2, steer) = (at("Arm1"), at("Arm2"), at("Wheel_Ctrl_Orient"));
        for (k, travel) in [(a1, 8.0f32), (a2, 9.0)] {
            let p = &rig.parts[k];
            assert!(p.slides && p.dataref == JW_EXTENSION, "{p:?}");
            assert!(about(p.axis, [0.0, 0.0, 1.0]), "along the turned tunnel: {:?}", p.axis);
            assert_eq!(p.keys.len(), 2, "one straight line: {:?}", p.keys);
            let ((l0, d0), (l1, d1)) = (p.keys[0], p.keys[1]);
            assert!((l0 - 16.51).abs() < 1e-3 && (l1 - 33.51).abs() < 1e-3, "{:?}", p.keys);
            assert!(d0.abs() < 1e-4 && (d1 - travel).abs() < 1e-4, "{:?}", p.keys);
        }
        assert_eq!((rig.parts[a1].parent, rig.parts[a2].parent, rig.parts[steer].parent), (Some(0), Some(a1), Some(a2)));
        // Without the binary buffer the clip cannot be read: no such parts.
        let (plain, _) = read_rig(RIG_XML, &json).unwrap();
        assert!(plain.parts.iter().all(|p| p.node != "Arm1" && p.node != "Arm2"));
    }

    #[test]
    fn a_model_folders_rig_reads_its_extension_clip_from_the_bin() {
        let dir = tempfile::tempdir().unwrap();
        let folder = write_simobject(dir.path());
        let (mut json, bin) = with_extension_clip([9.0, 0.0, 0.0]);
        json["buffers"][0]["uri"] = Value::from("JW_LOD0.bin");
        std::fs::write(folder.join("JW_LOD0.gltf"), serde_json::to_vec(&json).unwrap()).unwrap();
        std::fs::write(folder.join("JW_LOD0.bin"), bin).unwrap();
        let files = jetway_files(&folder).unwrap();
        let steer = files.rig.parts.iter().find(|p| p.node == "Wheel_Ctrl_Orient").unwrap();
        assert_eq!(files.rig.parts[steer.parent.unwrap()].node, "Arm2", "{:?}", files.rig.parts);
        let m = load_level(&files, 0).unwrap();
        assert_eq!(m.parts.len(), files.rig.parts.len(), "{:?}", m.warnings);
    }

    /// `with_extension_clip` whose clip also turns `Arm1` by `deg` about +Y
    /// over its second.
    fn with_turning_arm(deg: f32) -> (Value, Vec<u8>) {
        let (mut json, mut bin) = with_extension_clip([9.0, 0.0, 0.0]);
        let (s, c) = (deg.to_radians() / 2.0).sin_cos();
        let at = bin.len();
        for v in [0.0f32, 0.0, 0.0, 1.0, 0.0, s, 0.0, c] {
            bin.extend_from_slice(&v.to_le_bytes());
        }
        let view = json["bufferViews"].as_array().unwrap().len();
        json["bufferViews"].as_array_mut().unwrap().push(serde_json::json!({"buffer": 0, "byteOffset": at, "byteLength": 32}));
        let acc = json["accessors"].as_array().unwrap().len();
        json["accessors"].as_array_mut().unwrap().push(serde_json::json!({"bufferView": view, "componentType": 5126, "count": 2, "type": "VEC4"}));
        let clip = json["animations"].as_array().unwrap().len() - 1;
        let arm1 = json["nodes"].as_array().unwrap().iter().position(|n| n["name"] == "Arm1").unwrap();
        let sampler = json["animations"][clip]["samplers"].as_array().unwrap().len();
        json["animations"][clip]["samplers"].as_array_mut().unwrap().push(serde_json::json!({"input": 2, "output": acc}));
        json["animations"][clip]["channels"].as_array_mut().unwrap().push(serde_json::json!({"sampler": sampler, "target": {"node": arm1, "path": "rotation"}}));
        json["buffers"][0]["byteLength"] = Value::from(bin.len());
        (json, bin)
    }

    #[test]
    fn a_clip_turning_a_node_by_a_hair_still_slides_it_and_one_turning_it_is_said() {
        // Dubai's 01_long_ini and 01_Xlong_ini turn their wheel skeleton by
        // 0.097 degrees over the whole clip: a rod 7.4 m long moves 1.3 cm.
        let (json, bin) = with_turning_arm(0.1);
        let mut notes = Vec::new();
        let (rig, _) = read_rig_noting(RIG_XML, &json, Some(&bin), &mut notes).unwrap();
        assert!(notes.is_empty(), "{notes:?}");
        assert!(rig.parts.iter().any(|p| p.node == "Arm1") && rig.parts.iter().any(|p| p.node == "Arm2"));
        let (json, bin) = with_turning_arm(5.0);
        let mut notes = Vec::new();
        let (rig, _) = read_rig_noting(RIG_XML, &json, Some(&bin), &mut notes).unwrap();
        assert!(rig.parts.iter().all(|p| p.node != "Arm1"), "{:?}", rig.parts);
        assert!(notes.iter().any(|n| n.contains("also turns parts")), "{notes:?}");
    }

    #[test]
    fn a_node_the_clip_moves_off_a_straight_line_is_left_out_and_said() {
        // A one-second clip whose Arm2 key table is replaced by three keys,
        // the middle one 1 m off the line.
        let (mut json, mut bin) = with_extension_clip([9.0, 0.0, 0.0]);
        // Arm2's path bent: (0,0,0) -> (4.5, 1.0, 0) -> (9, 0, 0).
        let at = bin.len();
        for c in [0.0f32, 0.5, 1.0, 1.98, 0.0, 0.0, 6.48, 1.0, 0.0, 10.98, 0.0, 0.0] {
            bin.extend_from_slice(&c.to_le_bytes());
        }
        let views = json["bufferViews"].as_array().unwrap().len();
        json["bufferViews"].as_array_mut().unwrap().push(serde_json::json!({"buffer": 0, "byteOffset": at, "byteLength": 12}));
        json["bufferViews"].as_array_mut().unwrap().push(serde_json::json!({"buffer": 0, "byteOffset": at + 12, "byteLength": 36}));
        let accs = json["accessors"].as_array().unwrap().len();
        json["accessors"].as_array_mut().unwrap().push(serde_json::json!({"bufferView": views, "componentType": 5126, "count": 3, "type": "SCALAR"}));
        json["accessors"].as_array_mut().unwrap().push(serde_json::json!({"bufferView": views + 1, "componentType": 5126, "count": 3, "type": "VEC3"}));
        let clip = json["animations"].as_array().unwrap().len() - 1;
        json["animations"][clip]["samplers"][3] = serde_json::json!({"input": accs, "output": accs + 1});
        json["buffers"][0]["byteLength"] = Value::from(bin.len());
        let mut notes = Vec::new();
        let (rig, _) = read_rig_noting(RIG_XML, &json, Some(&bin), &mut notes).unwrap();
        assert!(rig.parts.iter().any(|p| p.node == "Arm1"), "{:?}", rig.parts);
        assert!(rig.parts.iter().all(|p| p.node != "Arm2"), "{:?}", rig.parts);
        assert!(notes.iter().any(|n| n.contains("Arm2") && n.contains("straight")), "{notes:?}");
    }

    #[test]
    fn every_topmost_wheel_part_under_the_pitch_part_is_lifted() {
        // No ground-lock slide (Bone08 unconstrained), and the roll node
        // hung from the leg's foot instead of the steer node: two topmost
        // wheel parts, both on the last section. Each rides on a lift.
        let (mut json, _, xml) = with_contact(4.5);
        let xml = xml.replace("<IKConstraint><Node>Bone08</Node><X/></IKConstraint>", "");
        json["nodes"][10]["children"] = serde_json::json!([24]);
        json["nodes"][9]["children"] = serde_json::json!([10, 11]);
        let (rig, _) = read_rig(&xml, &json).unwrap();
        let wheel = |p: &RigPart| [JW_BOGIE_ROTATION, JW_WHEEL].contains(&p.dataref);
        let tops: Vec<usize> = (0..rig.parts.len())
            .filter(|&w| wheel(&rig.parts[w]) && !rig.parts[w].parent.is_some_and(|q| wheel(&rig.parts[q])))
            .collect();
        assert_eq!(tops.len(), 2, "{:?}", rig.parts);
        for w in tops {
            let lift = &rig.parts[rig.parts[w].parent.unwrap()];
            assert!(lift.dataref == JW_EXTENSION && lift.slides && lift.axis == [0.0, 1.0, 0.0], "{} rides on {lift:?}", rig.parts[w].node);
            assert_eq!(rig.parts[lift.parent.unwrap()].node, "Bone03");
            // No lift when parked (17 m, level), a lift at every other key.
            assert!(lift.keys.iter().all(|k| (k.0 == 17.0) == (k.1 == 0.0) && k.1 >= 0.0), "{:?}", lift.keys);
        }
    }

    #[test]
    fn a_rig_whose_cab_height_cannot_be_held_says_so() {
        // The rotunda 40 m up: at the shortest lengths no turn brings the
        // chain's end down to 4 m, so tilt_table gives up; the rig is
        // written without the length's turn, and a note says why.
        let (mut json, _) = rig_gltf();
        json["nodes"][1]["translation"] = serde_json::json!([0.0, 40.0, 0.0]);
        let mut notes = Vec::new();
        let (rig, _) = read_rig_noting(RIG_XML, &json, None, &mut notes).expect("the rig still reads");
        assert_eq!(by_length(&rig), (None, None));
        assert_eq!(notes.len(), 1, "{notes:?}");
        assert!(notes[0].contains("4 m") && notes[0].contains("no turn by length"), "{notes:?}");
        let (json, _) = rig_gltf();
        let mut notes = Vec::new();
        read_rig_noting(RIG_XML, &json, None, &mut notes).unwrap();
        assert!(notes.is_empty(), "{notes:?}");
    }

    #[test]
    fn without_a_docking_point_the_chain_end_is_the_cab_floor() {
        // `Pivot` put at 3.92 m: the length's turn raises it to 4 m.
        let (mut json, _) = rig_gltf();
        json["nodes"][5]["translation"] = serde_json::json!([12.24, -1.38, 0.0]);
        let (rig, _) = read_rig(RIG_XML, &json).unwrap();
        let t = by_length(&rig).0.expect("a turn driven by the length");
        for r in [18.0f32, 30.0] {
            let y = pitched([0.0, 3.92, r], [0.0, 5.3, 1.32], keyed(&rig.parts[t].keys, r))[1];
            assert!((y - 4.0).abs() < 0.01, "{r} m: {y}");
        }
        assert!(keyed(&rig.parts[t].keys, 18.0) > 0.0, "far end up");
        // Within a centimetre of Laminar's floor nothing is added.
        let (json, _, xml) = with_contact(4.005);
        assert_eq!(by_length(&read_rig(&xml, &json).unwrap().0), (None, None));
    }

    #[test]
    fn every_mesh_rides_on_its_part() {
        let (json, bin) = rig_gltf();
        let (rig, _) = read_rig(RIG_XML, &json).unwrap();
        let m = load_glb_rigged(&pack_glb(&json, &bin), &rig).unwrap();
        assert_eq!(m.parts.len(), 18, "the cab node: the sim's-point chain and the cab turn: {:?}", m.warnings);
        let part = |name: &str| m.meshes.iter().find(|x| x.name == name).unwrap_or_else(|| panic!("{name}")).part;
        for (name, want) in [
            ("Pedestal", None),
            ("Drum", Some(0)),
            ("Ext1", Some(1)),
            ("Ext2", Some(2)),
            ("Ext3", Some(3)),
            ("LegBase", Some(3)),
            ("Cab", Some(13)),
            ("LegExt", Some(15)),
            ("WheelsBase", Some(16)),
            ("Wheel", Some(17)),
        ] {
            assert_eq!(part(name), want, "{name}");
        }
        assert_eq!(m.lights.len(), 1);
        assert_eq!(m.lights[0].part, Some(13), "the cab's lamp turns with the cab");
        assert!(m.parts.iter().all(|p| p.dataref.is_some() && p.loop_s == 0.0));
    }

    #[test]
    fn a_rigged_jetway_leaves_its_skinned_hood_and_wire_out() {
        // Measured 2026-10-03: a skinned mesh placed by its node floats
        // beyond the cab (Heathrow's hood, door, wire and pins).
        let (json, bin) = rig_gltf();
        let (rig, _) = read_rig(RIG_XML, &json).unwrap();
        let m = load_glb_rigged(&pack_glb(&json, &bin), &rig).unwrap();
        let names: Vec<&str> = m.meshes.iter().map(|x| x.name.as_str()).collect();
        assert!(!names.contains(&"Hood") && !names.contains(&"Wire"), "{names:?}");
        let cab = m.meshes.iter().find(|x| x.name == "Cab").expect("the rigid cab stays");
        assert_eq!(cab.part, Some(13), "on the cab turn, after the sim's-point chain");
        assert!(m.warnings.iter().any(|w| w == "2 skinned mesh(es) left out: their place cannot be read"), "{:?}", m.warnings);
        let plain = crate::model3d::load_glb(&pack_glb(&json, &bin)).unwrap();
        assert!(plain.meshes.iter().any(|x| x.name == "Hood"), "without a rig the hood is written as before");
    }

    #[test]
    fn a_rigged_jetway_is_written_in_laminars_nesting() {
        let (json, bin) = rig_gltf();
        let (rig, _) = read_rig(RIG_XML, &json).unwrap();
        let m = load_glb_rigged(&pack_glb(&json, &bin), &rig).unwrap();
        let all: Vec<usize> = (0..m.meshes.len()).collect();
        let lod = |near: f32, far: f32| LodPart { model: &m, meshes: all.clone(), near, far };
        let options = ObjOptions { scale: 1.0, lights: true, ..Default::default() };
        let s = write_obj8_lods(&[lod(0.0, 400.0), lod(400.0, 2500.0)], &options);
        assert!(!s.contains("ANIM_keyframe_loop"), "the sim drives every part: {s}");
        assert!(!s.contains("sim/time/total_running_time_sec"), "{s}");
        let levels: Vec<&str> = s.split("ATTR_LOD").skip(1).collect();
        assert_eq!(levels.len(), 2);
        for level in levels {
            assert_eq!(level.matches("ANIM_begin").count(), level.matches("ANIM_end").count(), "balanced: {level}");
            assert!(level.contains("jw_wheel_left"), "every level gets the whole rig");
        }
        assert!(
            s.contains(
                "ANIM_begin\nANIM_trans 0.0000 5.3000 0.0000 0.0000 5.3000 0.0000 0 0 no_ref\n\
                 ANIM_rotate_begin 0.00000 1.00000 0.00000 sim/graphics/animation/jetways/jw_base_rotation\n\
                 ANIM_rotate_key -60.0000 60.0000\nANIM_rotate_key 0.0000 0.0000\nANIM_rotate_key 60.0000 -60.0000\n\
                 ANIM_rotate_end\nANIM_trans 0.0000 -5.3000 0.0000 0.0000 -5.3000 0.0000 0 0 no_ref\n"
            ),
            "{s}"
        );
        assert!(
            s.contains(
                "ANIM_rotate_begin 1.00000 0.00000 0.00000 sim/graphics/animation/jetways/jw_tunnel_pitch\n\
                 ANIM_rotate_key -10.0000 10.0000\nANIM_rotate_key 0.0000 0.0000\nANIM_rotate_key 10.0000 -10.0000\nANIM_rotate_end\n"
            ),
            "{s}"
        );
        // The first section slides 8.4 of the two sections' 17.9 m, along the
        // object's -Z, keyed at size code 2's 17 and 38 m.
        assert!(
            s.contains(
                "ANIM_trans_begin sim/graphics/animation/jetways/jw_tunnel_extension\n\
                 ANIM_trans_key 17.0000 0.0000 0.0000 -0.2299\nANIM_trans_key 38.0000 0.0000 0.0000 -10.0847\nANIM_trans_end\n"
            ),
            "{s}"
        );
        assert!(
            s.contains(
                "ANIM_rotate_begin 0.00000 1.00000 0.00000 sim/graphics/animation/jetways/jw_cabin_rotation\n\
                 ANIM_rotate_key -90.0000 90.0000\nANIM_rotate_key 0.0000 0.0000\nANIM_rotate_key 30.0000 -30.0000\nANIM_rotate_end\n"
            ),
            "{s}"
        );
        assert!(
            s.contains(
                "ANIM_trans_begin sim/graphics/animation/jetways/jw_bogie_elevation\n\
                 ANIM_trans_key -2.0000 0.0000 -2.0000 0.0000\nANIM_trans_key 0.0000 0.0000 0.0000 0.0000\n\
                 ANIM_trans_key 2.0000 0.0000 2.0000 0.0000\nANIM_trans_end\n"
            ),
            "{s}"
        );
        // The groups around the wheel, innermost first: steer, the leg's
        // slide for its own place (ours), leg, two sections, pitch, base, the
        // order Laminar nests them in (`jetway_1g_3t_11-23.obj:9414-9479`).
        // `open_chain` writes a chain's openings back to back, so the seven
        // `ANIM_begin` before the wheel's own are its ancestors'.
        let wheel = s.find("jw_wheel_left").unwrap();
        let chain: Vec<&str> = s[..wheel]
            .rsplit("ANIM_begin\n")
            .skip(1)
            .take(7)
            .map(|g| g.split("sim/graphics/animation/jetways/").nth(1).and_then(|d| d.split('\n').next()).unwrap_or(""))
            .collect();
        assert_eq!(
            chain,
            [
                "jw_bogie_rotation",
                "jw_tunnel_pitch",
                "jw_bogie_elevation",
                "jw_tunnel_extension",
                "jw_tunnel_extension",
                "jw_tunnel_pitch",
                "jw_base_rotation"
            ]
        );
    }

    #[test]
    fn a_level_without_the_chain_loads_without_parts() {
        let (mut json, bin) = rig_gltf();
        let (rig, _) = read_rig(RIG_XML, &json).unwrap();
        json["nodes"][3]["name"] = Value::from("Renamed");
        let m = load_glb_rigged(&pack_glb(&json, &bin), &rig).unwrap();
        assert!(m.parts.is_empty() && m.meshes.iter().all(|x| x.part.is_none()));
        assert!(m.warnings.iter().any(|w| w.starts_with("jetway rig not written")), "{:?}", m.warnings);
    }

    #[test]
    fn a_gltf_and_its_bin_load_as_one_glb() {
        let dir = tempfile::tempdir().unwrap();
        let folder = write_simobject(dir.path());
        let files = jetway_files(&folder).unwrap();
        assert_eq!(files.stem, "jw");
        assert_eq!(files.lods, vec![(folder.join("JW_LOD0.gltf"), Some(10.0))]);
        let m = load_level(&files, 0).unwrap();
        assert_eq!(m.parts.len(), 18, "with the sim's-point chain: {:?}", m.warnings);
        assert_eq!(m.triangle_count(), 10, "12 less the skinned hood and wire");
    }

    #[test]
    fn a_measured_simobject_jetway_gets_its_own_art() {
        let dir = tempfile::tempdir().unwrap();
        let folder = write_simobject(dir.path());
        let jetway = |title: &str| StandJetway { model: JetwayModel::SimObject(title.into()), ..Default::default() };
        let mut airports = vec![Airport {
            parkings: vec![Parking { jetways: vec![jetway("Test Jetway"), jetway("Elsewhere")], ..Default::default() }],
            ..Default::default()
        }];
        let st = resolve_airports(&mut airports, dir.path(), &[]);
        assert_eq!((st.jetways, st.measured), (2, 1));
        let js = &airports[0].parkings[0].jetways;
        assert_eq!(js[0].art, Some(JetwayArt { folder, rotunda: [0.0, 0.0], objects: vec![] }));
        assert_eq!(js[1].art, None);
    }

    #[test]
    fn a_record_whose_model_xml_is_not_well_formed_is_named_once_for_it() {
        // A record whose model XML stays unreadable (Bahrain's nameless
        // attribute once did, and is cut now; here a mismatched end tag): the
        // note that it is not well-formed
        // (see `measure_folder_noting`) says why its gates keep X-Plane's
        // default jetway, and the record's own warning, that the XML gives
        // no jetway chain, followed it and contradicted it. A folder whose
        // XML names no chain still gets the record's warning, once.
        #[derive(Clone, Default)]
        struct Log(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);
        impl std::io::Write for Log {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(bytes);
                Ok(bytes.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let folder = write_simobject(dir.path());
        let xml = std::fs::read_to_string(folder.join("jw.xml")).unwrap();
        let bad = xml.replace("<Node>Bone08</Node><X/>", "<Node>Bone08</Nod><X/>");
        let warnings = |xml: &str| {
            std::fs::write(folder.join("jw.xml"), xml).unwrap();
            let jetway = || StandJetway { model: JetwayModel::SimObject("Test Jetway".into()), ..Default::default() };
            let mut airports = vec![Airport {
                parkings: vec![Parking { jetways: vec![jetway(), jetway()], ..Default::default() }],
                ..Default::default()
            }];
            let log = Log::default();
            let writer = log.clone();
            let subscriber = tracing_subscriber::fmt()
                .with_writer(move || writer.clone())
                .with_ansi(false)
                .with_max_level(tracing::Level::WARN)
                .finish();
            let st = tracing::subscriber::with_default(subscriber, || resolve_airports(&mut airports, dir.path(), &[]));
            assert_eq!((st.jetways, st.measured), (2, 0));
            let text = String::from_utf8(log.0.lock().unwrap().clone()).unwrap();
            text.lines().map(str::to_string).collect::<Vec<String>>()
        };
        let said = warnings(&bad);
        assert!(said.len() == 1 && said[0].contains("not well-formed"), "{said:?}");
        let said = warnings(&bad.replace("IK_MainHandle", "IK_Other"));
        assert!(said.len() == 1 && said[0].contains("no IK_MainHandle or SKEL_ROTUNDA chain"), "{said:?}");
    }

    /// A SimObject named `title` placed in a scenery section at `at`.
    fn placed(title: &str, at: LatLon, heading: f32) -> RawSimObject {
        RawSimObject {
            title: title.into(),
            placement: crate::bgl::records::scenery::RawPlacement {
                lat: at.lat,
                lon: at.lon,
                alt_m: 0.0,
                agl: true,
                pitch: 0.0,
                bank: 0.0,
                heading,
                scale: 1.0,
                guid: Guid::NIL,
            },
        }
    }

    fn at(s: &RawSimObject) -> LatLon {
        LatLon::new(s.placement.lat, s.placement.lon)
    }

    #[test]
    fn a_simobject_that_measures_as_a_jetway_is_taken_without_stands() {
        // No jetway record and no stand: the jetway pass places nothing, but
        // a jetway is still never a static object (see `place_static`).
        let dir = tempfile::tempdir().unwrap();
        write_simobject(dir.path());
        let sims = vec![placed("Test Jetway", LatLon::new(51.47, -0.45), 0.0), placed("Elsewhere", LatLon::new(51.47, -0.45), 0.0)];
        let (st, taken) = resolve_scenery(&mut [], dir.path(), &[], &sims);
        assert_eq!(taken, vec![true, false]);
        assert_eq!(st.jetways + st.added + st.off_stand, 0);
    }

    #[test]
    fn a_jetway_whose_rig_does_not_read_is_taken_but_not_placed() {
        // The chain measures, but with no sliding bone the rig does not
        // read: no docking object, and no static one.
        let dir = tempfile::tempdir().unwrap();
        let folder = write_simobject(dir.path());
        let xml = r#"<ModelInfo><LODS><LOD minSize="10" ModelFile="JW_LOD0.gltf"/></LODS>
            <IKChain Name="IK_MainHandle"><Start>Rotation_Base</Start><End>Pivot</End></IKChain></ModelInfo>"#;
        std::fs::write(folder.join("jw.xml"), xml).unwrap();
        assert!(matches!(measure_folder(&folder), Some((_, _, None))), "{:?}", measure_folder(&folder));
        let stand = LatLon::new(51.47, -0.45);
        let mut airports = vec![Airport { parkings: vec![gate(stand, vec![])], ..Default::default() }];
        let sims = vec![placed("Test Jetway", crate::geo::destination(stand, 90.0, 18.0), 180.0)];
        let (st, taken) = resolve_scenery(&mut airports, dir.path(), &[], &sims);
        assert_eq!(taken, vec![true]);
        assert!(airports[0].parkings[0].jetways.is_empty());
        assert_eq!(st.added + st.off_stand, 0);
    }

    fn gate(pos: LatLon, jetways: Vec<StandJetway>) -> Parking {
        Parking { kind: ParkingKind::GateHeavy, pos, jetways, ..Default::default() }
    }

    fn record(base: LatLon, model: JetwayModel) -> StandJetway {
        StandJetway { base: Some((base, 0.0)), model, ..Default::default() }
    }

    #[test]
    fn standalone_simobject_package_root_is_discovered_without_a_simobjects_parent() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("sim.cfg"),
            "[General]\ncategory=StaticObject\n[fltsim.0]\ntitle=WF VHHH Jetway Mid\nmodel=WF_VHHH_Jetway_Mid\ntexture=\n",
        )
        .unwrap();
        let folders = simobject_folders(dir.path());
        let source = folders.get("wf vhhh jetway mid").expect("root sim.cfg title is indexed");
        assert_eq!(source.dir, dir.path().join("model.WF_VHHH_Jetway_Mid"));
        assert_eq!(source.category, "StaticObject");
    }

    #[test]
    fn standalone_jetway_pack_inside_package_root_is_discovered() {
        let dir = tempfile::tempdir().unwrap();
        let pack = dir.path().join("WF_VHHH_Jetways");
        std::fs::create_dir_all(pack.join("model.WF_VHHH_Jetway_Mid")).unwrap();
        std::fs::write(
            pack.join("sim.cfg"),
            "[fltsim.0]\ntitle=WF_VHHH_Jetway_Mid\nmodel=WF_VHHH_Jetway_Mid\n",
        )
        .unwrap();
        let folders = simobject_folders(dir.path());
        let source = folders.get("wf_vhhh_jetway_mid").expect("nested standalone pack is indexed");
        assert_eq!(source.dir, pack.join("model.WF_VHHH_Jetway_Mid"));
    }

    #[test]
    fn library_jetway_name_matches_its_animated_simobject_stem() {
        let source = JetwaySource {
            folder: PathBuf::from("/package/SimObjects/Landmarks/Jetways/model.WF_VHHH_Jetway_Mid"),
            spec: JetwaySpec {
                rest_m: 16.5,
                reach_m: (10.0, 25.0),
                angle_deg: 90.0,
                glass: false,
                second_design: false,
                fixed_bridge: false,
            },
            rotunda: [0.0, 0.0],
        };
        let sources = HashMap::from([("wf_vhhh_jetway_mid".to_string(), source)]);
        assert!(rigged_library_source("WF_VHHH_Jetway_Mid_Static", &sources).is_some());
        assert!(rigged_library_source("wf_vhhh_jetway_mid", &sources).is_some());
        assert!(rigged_library_source("WF_VHHH_Jetway_Mid_Static_Alt", &sources).is_none());
        assert!(rigged_library_source("WF_VHHH_Terminal_Static", &sources).is_none());
        for (library, animated) in [
            ("WF_VHHH_Jetway_T1_G_R_Static", "wf_vhhh_jetway_t1_g_r"),
            ("WF_VHHH_Jetway_T1_L_Static", "wf_vhhh_jetway_t1_l"),
            ("WF_VHHH_Jetway_Mid_R_Static", "wf_vhhh_jetway_mid_r"),
            ("WF_VHHH_Jetway_T1_L_R_Static", "wf_vhhh_jetway_t1_l_r"),
            ("WF_VHHH_Jetway_Mid_Static", "wf_vhhh_jetway_mid"),
            ("WF_VHHH_Jetway_Mid_S_Static", "wf_vhhh_jetway_mid_s"),
            ("WF_VHHH_Jetway_T1_G_M_Static", "wf_vhhh_jetway_t1_g_m"),
            ("WF_VHHH_Jetway_Mid_SL_Static", "wf_vhhh_jetway_mid_sl"),
        ] {
            assert_eq!(library_jetway_stem(library).as_deref(), Some(animated));
        }
    }

    #[test]
    fn a_loose_library_jetway_must_be_level_full_size_and_ground_relative() {
        let placement = |agl, alt_m, pitch, bank, scale| RawPlacement {
            lat: 22.3,
            lon: 114.2,
            alt_m,
            agl,
            pitch,
            bank,
            heading: 180.0,
            scale,
            guid: Guid::NIL,
        };
        assert!(library_jetway_placement_allowed(&placement(true, 0.0, 0.0, -0.005, 1.0)));
        assert!(!library_jetway_placement_allowed(&placement(false, 0.0, 0.0, 0.0, 1.0)));
        assert!(!library_jetway_placement_allowed(&placement(true, 1.0, 0.0, 0.0, 1.0)));
        assert!(!library_jetway_placement_allowed(&placement(true, 0.0, 1.0, 0.0, 1.0)));
        assert!(!library_jetway_placement_allowed(&placement(true, 0.0, 0.0, 1.0, 1.0)));
        assert!(!library_jetway_placement_allowed(&placement(true, 0.0, 0.0, 0.0, 1.1)));
    }

    #[test]
    fn a_loose_static_copy_of_an_existing_library_jetway_is_consumed_not_duplicated() {
        let dir = tempfile::tempdir().unwrap();
        let base = LatLon::new(22.3, 114.2);
        let model = JetwayModel::Library(Guid([7; 16]));
        let art = JetwayArt { folder: dir.path().to_path_buf(), rotunda: [0.0, 0.0], objects: vec![] };
        let mut airports = vec![Airport {
            parkings: vec![gate(base, vec![StandJetway {
                base: Some((base, 180.0)),
                model: model.clone(),
                spec: None,
                art: Some(art),
                off_stand: false,
            }])],
            ..Default::default()
        }];
        let jetway = SceneryJetway {
            model,
            pos: crate::geo::destination(base, 90.0, 8.0),
            heading: 180.0,
            folder: dir.path().to_path_buf(),
            spec: JetwaySpec {
                rest_m: 16.5,
                reach_m: (10.0, 25.0),
                angle_deg: 90.0,
                glass: false,
                second_design: false,
                fixed_bridge: false,
            },
            rotunda: [0.0, 0.0],
        };
        let mut stats = JetwayStats::default();
        let used = attach_scenery(&mut airports, &[jetway], &mut stats);
        assert_eq!(used, vec![true]);
        assert_eq!(airports[0].parkings[0].jetways.len(), 1, "no second jetway is added");
        assert_eq!((stats.added, stats.off_stand), (0, 0));
    }

    #[test]
    fn a_loose_library_jetway_supplies_the_custom_object_for_a_record_without_art() {
        let dir = tempfile::tempdir().unwrap();
        let base = LatLon::new(22.3, 114.2);
        let model = JetwayModel::Library(Guid([8; 16]));
        let mut airports = vec![Airport {
            parkings: vec![gate(base, vec![record(base, model.clone())])],
            ..Default::default()
        }];
        let placement = crate::geo::destination(base, 90.0, 7.0);
        let jetway = SceneryJetway {
            model,
            pos: placement,
            heading: 180.0,
            folder: dir.path().to_path_buf(),
            spec: JetwaySpec {
                rest_m: 16.5,
                reach_m: (10.0, 25.0),
                angle_deg: 90.0,
                glass: false,
                second_design: false,
                fixed_bridge: false,
            },
            rotunda: [0.0, 0.0],
        };
        let mut stats = JetwayStats::default();
        let used = attach_scenery(&mut airports, &[jetway], &mut stats);
        let row = &airports[0].parkings[0].jetways[0];
        assert_eq!(used, vec![true]);
        assert_eq!(airports[0].parkings[0].jetways.len(), 1);
        assert_eq!(row.base, Some((placement, 180.0)));
        assert_eq!(row.model, JetwayModel::Library(Guid([8; 16])));
        assert_eq!(row.art.as_ref().map(|a| a.folder.clone()), Some(dir.path().to_path_buf()));
        assert_eq!(stats.near, 1);
    }

    #[test]
    fn a_record_without_art_takes_the_rigged_simobject_on_its_spot() {
        // Heathrow: 63 stock records each with the airport's own rigged
        // jetway placed as a SimObject on the same spot, 7 with it 12.8 m
        // away; a SimObject on the spot of a record with art is that
        // record's jetway.
        let dir = tempfile::tempdir().unwrap();
        let folder = write_simobject(dir.path());
        let stand = LatLon::new(51.47, -0.45);
        let (p, q, r) = (
            crate::geo::destination(stand, 90.0, 40.0),
            crate::geo::destination(stand, 270.0, 500.0),
            crate::geo::destination(stand, 0.0, 400.0),
        );
        let mut airports = vec![Airport {
            parkings: vec![gate(
                stand,
                vec![record(p, JetwayModel::Unknown), record(q, JetwayModel::Unknown), record(r, JetwayModel::SimObject("Test Jetway".into()))],
            )],
            ..Default::default()
        }];
        let sims = vec![
            placed("Test Jetway", crate::geo::destination(p, 0.0, 0.2), 181.0),
            placed("Test Jetway", crate::geo::destination(q, 0.0, 12.8), 90.0),
            placed("Test Jetway", crate::geo::destination(r, 0.0, 0.3), 5.0),
            placed("Elsewhere", crate::geo::destination(p, 0.0, 5.0), 0.0),
        ];
        let st = resolve_with_scenery(&mut airports, dir.path(), &[], &sims);
        let js = &airports[0].parkings[0].jetways;
        assert_eq!(js.len(), 3, "nothing added: {js:?}");
        let art = Some(JetwayArt { folder, rotunda: [0.0, 0.0], objects: vec![] });
        for (j, s) in [(&js[0], &sims[0]), (&js[1], &sims[1])] {
            assert_eq!(j.base, Some((at(s), s.placement.heading)), "placed where MSFS draws it");
            assert_eq!(j.art, art);
            assert!(j.spec.is_some_and(|s| (s.rest_m - 16.51).abs() < 0.01 && (s.angle_deg - 90.0).abs() < 0.01), "{:?}", j.spec);
            assert_eq!(j.model, JetwayModel::SimObject("Test Jetway".into()));
        }
        assert_eq!(js[2].base, Some((r, 0.0)), "the record with its own art keeps its placement");
        assert_eq!((st.on_spot, st.near, st.added, st.off_stand), (1, 1, 0, 0));
    }

    #[test]
    fn a_simobject_nearer_a_record_with_art_is_not_taken_by_one_without() {
        // 8 m from a record with its own art, 12 m from one without: it is
        // a jetway of its own.
        let dir = tempfile::tempdir().unwrap();
        write_simobject(dir.path());
        let stand = LatLon::new(51.47, -0.45);
        let (a, b) = (crate::geo::destination(stand, 90.0, 30.0), crate::geo::destination(stand, 90.0, 50.0));
        // The stand faces south, so its jetways' cabs east of it are on the
        // aircraft's left.
        let mut parking = gate(stand, vec![record(a, JetwayModel::SimObject("Test Jetway".into())), record(b, JetwayModel::Unknown)]);
        parking.heading = 180.0;
        let mut airports = vec![Airport { parkings: vec![parking], ..Default::default() }];
        let sims = vec![placed("Test Jetway", crate::geo::destination(stand, 90.0, 38.0), 0.0)];
        let st = resolve_with_scenery(&mut airports, dir.path(), &[], &sims);
        let js = &airports[0].parkings[0].jetways;
        assert_eq!(js.len(), 3);
        assert_eq!((js[1].base, js[1].art.is_none()), (Some((b, 0.0)), true), "the record without art is as today");
        assert_eq!(js[2].base, Some((at(&sims[0]), 0.0)));
        assert_eq!((st.on_spot, st.near, st.added), (0, 0, 1));
    }

    #[test]
    fn a_rigged_simobject_with_no_record_is_a_jetway_of_the_stand_nearest_its_parked_cab() {
        // Placed 18 m from the first stand, its tunnel parks 16.51 m east
        // (placed facing south, the model's +X is east): the cab stands
        // 5.5 m from the second. One 300 m from every stand is still
        // drawn, at its own spot, outside any stand's door order.
        let dir = tempfile::tempdir().unwrap();
        let folder = write_simobject(dir.path());
        let s1 = LatLon::new(51.47, -0.45);
        let s2 = crate::geo::destination(s1, 90.0, 40.0);
        let mut airports = vec![Airport { parkings: vec![gate(s1, vec![]), gate(s2, vec![])], ..Default::default() }];
        let sims = vec![
            placed("Test Jetway", crate::geo::destination(s1, 90.0, 18.0), 180.0),
            placed("Test Jetway", crate::geo::destination(s1, 0.0, 300.0), 0.0),
        ];
        let st = resolve_with_scenery(&mut airports, dir.path(), &[], &sims);
        let (j1, j2) = (&airports[0].parkings[0].jetways, &airports[0].parkings[1].jetways);
        assert_eq!(j2.len(), 1, "{j1:?}");
        assert_eq!(j2[0].base, Some((at(&sims[0]), 180.0)));
        assert_eq!(j2[0].art, Some(JetwayArt { folder, rotunda: [0.0, 0.0], objects: vec![] }));
        assert!(j2[0].spec.is_some() && !j2[0].off_stand);
        assert_eq!(j1.len(), 1, "the far one rides on the nearest stand");
        assert!(j1[0].off_stand && j1[0].art.is_some());
        assert_eq!((st.on_spot, st.near, st.added, st.off_stand), (0, 0, 1, 1));
    }

    #[test]
    fn a_jetway_parked_right_of_a_stands_centre_line_does_not_join_it() {
        // X-Plane boards on the left. Placed facing south 6.51 m west of a
        // north-facing stand, the tunnel parks 16.51 m east: the cab stands
        // 10 m right of the stand's centre line.
        let dir = tempfile::tempdir().unwrap();
        write_simobject(dir.path());
        let x = LatLon::new(51.47, -0.45);
        let sims = vec![placed("Test Jetway", crate::geo::destination(x, 270.0, 6.51), 180.0)];
        // Alone: written at its own spot, outside any door order.
        let mut airports = vec![Airport { parkings: vec![gate(x, vec![])], ..Default::default() }];
        let st = resolve_with_scenery(&mut airports, dir.path(), &[], &sims);
        let js = &airports[0].parkings[0].jetways;
        assert_eq!((js.len(), js[0].off_stand, st.added, st.off_stand), (1, true, 0, 1));
        // A second north-facing stand 25 m east has the cab 15 m on its left,
        // but the first is nearer: the jetway still joins no stand.
        let s2 = crate::geo::destination(x, 90.0, 25.0);
        let mut airports = vec![Airport { parkings: vec![gate(x, vec![]), gate(s2, vec![])], ..Default::default() }];
        let st = resolve_with_scenery(&mut airports, dir.path(), &[], &sims);
        assert!(airports[0].parkings[1].jetways.is_empty());
        let js = &airports[0].parkings[0].jetways;
        assert_eq!((js.len(), js[0].off_stand, st.added, st.off_stand), (1, true, 0, 1));
    }

    #[test]
    fn sam_xml_writes_one_measured_set_and_every_custom_instance() {
        let dir = tempfile::tempdir().unwrap();
        let folder = write_simobject(dir.path());
        let spec = sam_jetway_data(&folder).expect("test SimObject has a measurable SAM jetway rig").0;
        let art = JetwayArt {
            folder: folder.clone(),
            rotunda: [0.0, 0.0],
            objects: vec!["objects/test-jetway.obj".into()],
        };
        let jetway = || StandJetway {
            base: Some((LatLon::new(51.4700, -0.4540), 180.0)),
            spec: Some(spec),
            art: Some(art.clone()),
            ..Default::default()
        };
        let airport = Airport {
            icao: "EGLL".into(),
            parkings: vec![Parking {
                name: "A12 & A13".into(),
                kind: ParkingKind::GateHeavy,
                pos: LatLon::new(51.4700, -0.4540),
                jetways: vec![jetway(), jetway()],
                ..Default::default()
            }],
            ..Default::default()
        };
        let out = dir.path().join("output");
        std::fs::create_dir_all(out.join("objects")).unwrap();
        std::fs::write(out.join("objects/test-jetway.obj"), "I
800
").unwrap();
        let count = write_sam_xml(&[airport], &out, "Test & Scenery").unwrap();
        assert_eq!(count, 2);
        let xml = std::fs::read_to_string(out.join("SAM.xml")).unwrap();
        assert!(xml.contains("<scenery name=\"Test &amp; Scenery\" locked=\"true\">"));
        assert_eq!(xml.matches("<set id=").count(), 1, "shared model folders get one measured SAM description");
        assert_eq!(xml.matches("<jetway libraryInstance=\"false\"").count(), 2, "every custom placement gets its own SAM jetway instance");
        assert!(xml.contains("A12 &amp; A13"));
        assert!(xml.contains("wheelDistance="));
        assert!(xml.contains("cabinLength="));
        assert!(xml.contains("minExtent=\"0.000\""), "SAM extent starts at the shortest supported tunnel length");
        assert!(xml.contains(&format!("cabinPos=\"{:.3}\"", spec.reach_m.0)));
        let parked = spec.rest_m.clamp(spec.reach_m.0, spec.reach_m.1);
        assert!(xml.contains(&format!("initialExtent=\"{:.3}\"", parked - spec.reach_m.0)),
            "SAM initial extent must place the model at its MSFS rest pose, independent of native apt.dat size bands");
    }

    #[test]
    fn every_record_names_its_models_one_object_and_the_notes_its_atlas() {
        let jetway = |folder: &str, placed: bool| StandJetway {
            base: placed.then(|| (LatLon::new(51.47, -0.45), 90.0)),
            art: Some(JetwayArt { folder: PathBuf::from(folder), ..Default::default() }),
            ..Default::default()
        };
        let stand = |name: &str, jetways: Vec<StandJetway>| Parking {
            name: name.into(),
            kind: ParkingKind::GateHeavy,
            pos: LatLon::new(51.47, -0.45),
            jetways,
            ..Default::default()
        };
        let mut airports = vec![Airport {
            icao: "EGLL".into(),
            parkings: vec![
                stand("501", vec![jetway("a", false), jetway("b", true)]),
                stand("502", vec![jetway("a", true), jetway("b", true)]),
            ],
            ..Default::default()
        }];
        let written = vec![
            JetwayObjects {
                folder: "a".into(),
                objects: vec!["objects/a.obj".into()],
                triangles: 100,
                atlas_side: 2048,
                sets: 9,
                squashed: 1050,
            },
            JetwayObjects {
                folder: "b".into(),
                objects: vec!["objects/b.obj".into()],
                triangles: 50,
                atlas_side: 4096,
                sets: 8,
                squashed: 0,
            },
        ];
        let notes = name_objects(&mut airports, &written);
        let objects = |p: usize, j: usize| airports[0].parkings[p].jetways[j].art.as_ref().unwrap().objects.clone();
        // Every record names its model's one object.
        assert_eq!(objects(0, 0), ["objects/a.obj"], "a record without a position is named too; it writes no row");
        assert_eq!(objects(0, 1), ["objects/b.obj"]);
        assert_eq!(objects(1, 0), ["objects/a.obj"]);
        assert_eq!(objects(1, 1), ["objects/b.obj"]);
        assert_eq!(
            notes,
            [
                "jetway model a: 1 object, atlas 2048×2048 from 9 texture sets, 1050 triangles squashed",
                "jetway model b: 1 object, atlas 4096×4096 from 8 texture sets, 0 triangles squashed"
            ]
        );
        assert!(has_art(&airports));
    }

    #[test]
    fn sam_selection_suppresses_unmeasured_native_jetway_fallbacks() {
        let dir = tempfile::tempdir().unwrap();
        let jetway = StandJetway {
            base: Some((LatLon::new(25.0, 55.0), 90.0)),
            ..Default::default()
        };
        let mut airports = vec![Airport {
            parkings: vec![Parking { jetways: vec![jetway], ..Default::default() }],
            ..Default::default()
        }];
        assert_eq!(suppress_unexportable_sam_jetways(&mut airports, dir.path()), 1);
        assert!(airports[0].parkings[0].jetways[0].base.is_none());
    }

    #[test]
    fn sam_selection_suppresses_jetways_without_a_readable_art_rig() {
        let dir = tempfile::tempdir().unwrap();
        let jetway = StandJetway {
            base: Some((LatLon::new(25.0, 55.0), 90.0)),
            spec: Some(JetwaySpec { rest_m: 15.0, reach_m: (14.0, 30.0), angle_deg: 90.0, glass: false, second_design: false, fixed_bridge: false }),
            art: Some(JetwayArt { folder: PathBuf::from("/this/path/does/not/contain/a/jetway/model"), rotunda: [0.0, 0.0], objects: vec!["objects/jetway.obj".into()] }),
            ..Default::default()
        };
        let mut airports = vec![Airport {
            parkings: vec![Parking { jetways: vec![jetway], ..Default::default() }],
            ..Default::default()
        }];
        assert_eq!(suppress_unexportable_sam_jetways(&mut airports, dir.path()), 1);
        assert!(airports[0].parkings[0].jetways[0].base.is_none());
    }


    #[test]
    fn sam_selection_requires_the_exported_obj_to_exist_in_the_pack() {
        let dir = tempfile::tempdir().unwrap();
        let folder = write_simobject(dir.path());
        let spec = sam_jetway_data(&folder).expect("test SimObject has a measurable SAM jetway rig").0;
        let make_jetway = || StandJetway {
            base: Some((LatLon::new(51.4700, -0.4540), 180.0)),
            spec: Some(spec),
            art: Some(JetwayArt {
                folder: folder.clone(),
                rotunda: [0.0, 0.0],
                objects: vec!["objects/test-jetway.obj".into()],
            }),
            ..Default::default()
        };
        let mut airports = vec![Airport {
            parkings: vec![Parking { jetways: vec![make_jetway()], ..Default::default() }],
            ..Default::default()
        }];
        assert_eq!(suppress_unexportable_sam_jetways(&mut airports, dir.path()), 1,
            "a name in memory is not enough: an absent OBJ must not leave the native fallback row");
        assert!(airports[0].parkings[0].jetways[0].base.is_none());

        std::fs::create_dir_all(dir.path().join("objects")).unwrap();
        std::fs::write(dir.path().join("objects/test-jetway.obj"), b"I\n800\n").unwrap();
        airports[0].parkings[0].jetways[0] = make_jetway();
        assert_eq!(suppress_unexportable_sam_jetways(&mut airports, dir.path()), 0,
            "a measured rig with its exported local OBJ remains eligible for SAM");
        assert!(airports[0].parkings[0].jetways[0].base.is_some());
    }

    #[test]
    fn sam_layout_only_mode_suppresses_every_jetway_row() {
        let mut airports = vec![Airport {
            parkings: vec![Parking {
                jetways: vec![
                    StandJetway { base: Some((LatLon::new(25.0, 55.0), 90.0)), ..Default::default() },
                    StandJetway { base: Some((LatLon::new(25.0, 55.001), 90.0)), ..Default::default() },
                ],
                ..Default::default()
            }],
            ..Default::default()
        }];
        assert_eq!(suppress_all_jetways(&mut airports), 2);
        assert!(airports[0].parkings[0].jetways.iter().all(|j| j.base.is_none()));
    }

}
