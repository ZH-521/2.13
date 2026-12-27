//! Finding MSFS scenery packages and loading what they contain.
//!
//! A package can be several gigabytes, most of it textures and one or two huge
//! model libraries. Only the section table of each BGL is read up front, so the
//! loader can tell an airport file from a model library without pulling a
//! gigabyte into memory; only files with airport or placement sections are read
//! whole.

use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context};
use walkdir::WalkDir;

use crate::bgl::file::{SECTION_AIRPORT, SECTION_AIRPORT_ALT, SECTION_SCENERY_OBJECT};
use crate::bgl::modellib::SECTION_MODEL_DATA;
use crate::bgl::guid::Guid;
use crate::bgl::records::scenery::{self, RawContainerPlacement, RawPlacement, RawSimObject};
use crate::bgl::spb::{self, ContainerChild};
use crate::bgl::records::{parse_airport, Variant};
use crate::bgl::{classify, BglFile, FileClass};
use crate::geo::{inverse, LatLon, Plane};
use crate::materials::{self, MaterialCatalog};
use crate::model::{self, Airport, SimKind, Windsock};

/// One input unit: a package, or a loose set of BGL files.
#[derive(Debug, Clone)]
pub struct Source {
    /// Folder or file name, used for the output pack name.
    pub name: String,
    pub root: PathBuf,
    /// The manifest title, when there is one.
    pub title: Option<String>,
    pub files: Vec<PathBuf>,
    pub sim: SimKind,
}

impl Source {
    /// A human-friendly name for the output pack.
    pub fn display_name(&self) -> String {
        self.title.clone().unwrap_or_else(|| self.name.clone())
    }
}

/// Everything read out of one source.
#[derive(Debug, Clone)]
pub struct Loaded {
    pub source: Source,
    pub airports: Vec<Airport>,
    pub placements: Vec<RawPlacement>,
    pub model_libraries: Vec<PathBuf>,
    /// Static SimObject models drawn from their own model folders (see
    /// `crate::simobjects::place_static`), which `placements` name by GUID.
    pub sim_models: Vec<crate::simobjects::SimModel>,
    pub problems: Vec<String>,
    /// Informational messages about how the source was interpreted.
    pub notes: Vec<String>,
}

fn is_bgl(p: &Path) -> bool {
    p.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("bgl"))
}

fn has_ext(p: &Path, ext: &str) -> bool {
    p.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case(ext))
}

fn manifest_title(dir: &Path) -> Option<String> {
    let text = std::fs::read_to_string(dir.join("manifest.json")).ok()?;
    let json: serde_json::Value = serde_json::from_str(&text).ok()?;
    json.get("title")?
        .as_str()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn package(dir: &Path) -> Source {
    let mut files = Vec::new();
    let mut sim = SimKind::Msfs2020;
    for entry in WalkDir::new(dir).into_iter().filter_map(Result::ok) {
        let p = entry.path();
        crate::watchdog::activity(format!("package discovery: scanning {}", p.display()));
        if !entry.file_type().is_file() {
            continue;
        }
        // KTX2 textures and SimProp containers only exist in MSFS 2024 packages.
        if has_ext(p, "ktx2") || has_ext(p, "spb") {
            sim = SimKind::Msfs2024;
        }
        let in_temp = p.components().any(|c| c.as_os_str().eq_ignore_ascii_case("_temp"));
        if is_bgl(p) && !in_temp {
            files.push(p.to_path_buf());
        }
    }
    files.sort();
    crate::watchdog::activity(format!("package discovery: reading manifest {}", dir.join("manifest.json").display()));
    Source {
        name: dir
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default(),
        root: dir.to_path_buf(),
        title: manifest_title(dir),
        files,
        sim,
    }
}

/// Where an installed simulator keeps its packages, from its UserCfg.opt.
fn installed_community(which: &str) -> anyhow::Result<PathBuf> {
    let local = std::env::var("LOCALAPPDATA").unwrap_or_default();
    let roaming = std::env::var("APPDATA").unwrap_or_default();
    let candidates: Vec<PathBuf> = match which {
        "2020" => vec![
            Path::new(&local).join("Packages/Microsoft.FlightSimulator_8wekyb3d8bbwe/LocalCache/UserCfg.opt"),
            Path::new(&roaming).join("Microsoft Flight Simulator/UserCfg.opt"),
        ],
        "2024" => vec![
            Path::new(&local).join("Packages/Microsoft.Limitless_8wekyb3d8bbwe/LocalCache/UserCfg.opt"),
            Path::new(&roaming).join("Microsoft Flight Simulator 2024/UserCfg.opt"),
        ],
        other => bail!("unknown simulator {other:?}; use auto:2020 or auto:2024"),
    };
    for cfg in candidates {
        let Ok(text) = std::fs::read_to_string(&cfg) else {
            continue;
        };
        for line in text.lines() {
            if let Some(rest) = line.trim().strip_prefix("InstalledPackagesPath") {
                let path = rest.trim().trim_matches('"');
                return Ok(Path::new(path).join("Community"));
            }
        }
    }
    bail!("could not find an installed MSFS {which}")
}

/// Expand one command-line input into sources.
pub fn discover(input: &str) -> anyhow::Result<Vec<Source>> {
    if let Some(which) = input.strip_prefix("auto:") {
        let community = installed_community(which)?;
        return discover(&community.to_string_lossy());
    }
    let path = Path::new(input);
    if path.is_file() {
        if is_bgl(path) {
            return Ok(vec![Source {
                name: path
                    .file_stem()
                    .map(|s| s.to_string_lossy().to_string())
                    .unwrap_or_default(),
                root: path.parent().unwrap_or(Path::new(".")).to_path_buf(),
                title: None,
                files: vec![path.to_path_buf()],
                sim: SimKind::Unknown,
            }]);
        }
        bail!(
            "{} is not a BGL file (SDK XML input is not supported yet)",
            path.display()
        );
    }
    if !path.is_dir() {
        bail!("{} does not exist", path.display());
    }
    if path.join("manifest.json").is_file() {
        return Ok(vec![package(path)]);
    }
    // A Community or OneStore folder: every child with a manifest is a package.
    let mut children: Vec<PathBuf> = std::fs::read_dir(path)
        .with_context(|| format!("reading {}", path.display()))?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.join("manifest.json").is_file())
        .collect();
    children.sort();
    if !children.is_empty() {
        return Ok(children.iter().map(|c| package(c)).collect());
    }
    // Otherwise treat the folder as a loose collection of BGL files.
    let mut src = package(path);
    src.sim = SimKind::Unknown;
    if src.files.is_empty() {
        bail!("no BGL files under {}", path.display());
    }
    Ok(vec![src])
}

/// The section types in a BGL, read from its header without loading the file.
fn section_kinds(path: &Path) -> Result<Vec<u32>, String> {
    let mut f = File::open(path).map_err(|e| e.to_string())?;
    let mut head = vec![0u8; 0x38];
    f.read_exact(&mut head).map_err(|_| "file too short".to_string())?;
    if classify(&head) != FileClass::Bgl {
        let mut sample = vec![0u8; 4096];
        let n = std::fs::File::open(path)
            .and_then(|mut g| g.read(&mut sample))
            .unwrap_or(0);
        return Err(match classify(&sample[..n]) {
            FileClass::Encrypted => "encrypted (marketplace DRM) - cannot be converted".into(),
            _ => "not a BGL file".into(),
        });
    }
    let count = u32::from_le_bytes([head[0x14], head[0x15], head[0x16], head[0x17]]) as usize;
    if count > 4096 {
        return Err(format!("implausible section count {count}"));
    }
    let mut table = vec![0u8; count * 20];
    f.read_exact(&mut table)
        .map_err(|_| "truncated section table".to_string())?;
    Ok(table
        .chunks_exact(20)
        .map(|t| u32::from_le_bytes([t[0], t[1], t[2], t[3]]))
        .collect())
}

/// The simulator's stock material libraries, read once per run.
fn stock_materials() -> &'static MaterialCatalog {
    static STOCK: std::sync::OnceLock<MaterialCatalog> = std::sync::OnceLock::new();
    STOCK.get_or_init(|| {
        let mut c = MaterialCatalog::default();
        c.load_stock();
        c
    })
}

/// Read every airport and placement in a source.
pub fn load(source: &Source, hint: Option<Variant>) -> Loaded {
    let mut loaded = Loaded {
        source: source.clone(),
        airports: Vec::new(),
        placements: Vec::new(),
        model_libraries: Vec::new(),
        sim_models: Vec::new(),
        problems: Vec::new(),
        notes: Vec::new(),
    };
    let mut windsocks: Vec<LatLon> = Vec::new();
    let mut containers: Vec<RawContainerPlacement> = Vec::new();
    // SimObjects placed in the scenery; the jetway resolver keeps the
    // airport's own rigged jetways among them, `simobjects` the static
    // models.
    let mut sim_objects: Vec<RawSimObject> = Vec::new();

    for (file_index, path) in source.files.iter().enumerate() {
        let rel = path.strip_prefix(&source.root).unwrap_or(path).display().to_string();
        crate::watchdog::activity(format!(
            "package load: scanning BGL {}/{} ({rel})",
            file_index + 1,
            source.files.len(),
        ));
        let kinds = match section_kinds(path) {
            Ok(k) => k,
            Err(e) => {
                loaded.problems.push(format!("{rel}: {e}"));
                continue;
            }
        };
        if kinds.contains(&SECTION_MODEL_DATA) {
            loaded.model_libraries.push(path.clone());
        }
        let wanted = kinds
            .iter()
            .any(|k| matches!(*k, SECTION_AIRPORT | SECTION_AIRPORT_ALT | SECTION_SCENERY_OBJECT));
        if !wanted {
            continue;
        }
        crate::watchdog::activity(format!("package load: reading BGL {rel}"));
        let data = match std::fs::read(path) {
            Ok(d) => d,
            Err(e) => {
                loaded.problems.push(format!("{rel}: {e}"));
                continue;
            }
        };
        crate::watchdog::activity(format!("package load: parsing BGL {rel}"));
        let file = match BglFile::parse(&data) {
            Ok(f) => f,
            Err(e) => {
                loaded.problems.push(format!("{rel}: {e}"));
                continue;
            }
        };
        for (record_index, rec) in file.airport_records().into_iter().enumerate() {
            crate::watchdog::activity(format!("package load: parsing airport record {} in {rel}", record_index + 1));
            match parse_airport(&rec, hint) {
                Ok(raw) if !raw.ident.is_empty() => {
                    let mut ap = model::from_bgl::airport_from_raw(raw, &rel, &source.name);
                    if source.sim == SimKind::Msfs2024 {
                        ap.source.sim = SimKind::Msfs2024;
                    }
                    loaded.airports.push(ap);
                }
                Ok(_) => loaded
                    .problems
                    .push(format!("{rel}: airport record without an identifier skipped")),
                Err(e) => loaded.problems.push(format!("{rel}: airport record unreadable: {e}")),
            }
        }
        crate::watchdog::activity(format!("package load: extracting scenery placements from {rel}"));
        let scan = scenery::parse_placements(&file);
        loaded.placements.extend(scan.placements);
        containers.extend(scan.containers);
        sim_objects.extend(scan.sim_objects);
        windsocks.extend(scan.windsocks.into_iter().map(|(lat, lon)| LatLon::new(lat, lon)));
    }

    if !containers.is_empty() {
        crate::watchdog::activity(format!("package load: expanding {} container placements from scenery packages", containers.len()));
        expand_containers(&source.root, &containers, &mut loaded);
    }

    crate::watchdog::activity("package load: merging airport records");
    loaded.airports = model::merge::merge_by_ident(std::mem::take(&mut loaded.airports));

    // Name every material the package or the simulator's stock libraries know.
    // Include a scan summary in the report: otherwise an incorrect Packages
    // root and a missing GUID in the source library look identical.
    crate::watchdog::activity("package load: scanning MaterialLib definitions");
    let packages_root = materials::stock_package_root();
    let stock_library_dirs = materials::stock_material_library_dirs();
    let stock_library_files = materials::stock_material_library_files();
    let stock_guid_count = stock_materials().len();
    let mut catalog = stock_materials().clone();
    let source_material_definitions = catalog.load_package(&source.root);
    let library_examples = stock_library_dirs.iter().take(8)
        .map(|p| p.display().to_string()).collect::<Vec<_>>().join("; ");
    loaded.notes.push(format!(
        "MaterialLib scan: MSFS Packages root {}; MaterialLibs directories discovered {}; Library.xml files discovered {}; stock catalog GUIDs loaded {}; source package root {}; source-package definitions parsed {}; total unique GUIDs available {}; library path examples: {}.",
        packages_root.as_deref().map(|p| p.display().to_string()).unwrap_or_else(|| "(not configured / not found)".to_string()),
        stock_library_dirs.len(), stock_library_files.len(), stock_guid_count,
        source.root.display(), source_material_definitions, catalog.len(),
        if library_examples.is_empty() { "(none)" } else { library_examples.as_str() }
    ));
    if packages_root.is_some() && stock_library_dirs.is_empty() {
        loaded.notes.push("MaterialLib scan warning: the configured Packages root exists, but no MaterialLibs directories were found within 10 directory levels. Check that the selected folder is the actual Packages root and that the copied package folders retain their MaterialLibs directories.".to_string());
    }
    if catalog.is_empty() && !loaded.airports.is_empty() {
        loaded.notes.push(
            "No MSFS MaterialLib definitions were found. Conversion can still proceed: the converter scans the source airport package for decodable ground albedos, but only assigns one when a material name identifies the family, or neutral-grey tint evidence agrees across at least 75% of placements sharing the GUID, and an image of that same family exists. These package-local matches remain approximate because they do not recover the missing MaterialLib GUID-to-texture mapping. Unclassified apron GUIDs are left unresolved rather than assigned an arbitrary asphalt/concrete image or an X-Plane stock texture.".to_string(),
        );
    }
    // Scan the package's named ground albedos once; a package can contain
    // several airport records but all of them share the same texture assets.
    crate::watchdog::activity("package load: indexing package ground textures");
    let package_ground_images = materials::PackageGroundTextureCatalog::scan(&source.root);
    for ap in &mut loaded.airports {
        crate::watchdog::activity(format!("package load: resolving materials for airport {}", ap.icao));
        let st = materials::resolve_airport(ap, &catalog);
        // Missing MaterialLib XML must not prevent use of images already shipped
        // with the airport package. Exact MaterialLib references above remain
        // authoritative; this pass fills only aprons that still have no image,
        // and only when a material-name family match or a 75%-consensus tint family vote and same-family image exist.
        let exact_material_images_before_fallback = ap.aprons.iter()
            .filter(|a| a.material_name.is_some() && a.decal_texture_path.as_ref().is_some_and(|p| p.is_file()))
            .count();
        let local_ground = package_ground_images.apply(ap);
        if local_ground.candidates > 0 {
            let examples = if local_ground.examples.is_empty() {
                "(no missing apron needed a local image)".to_string()
            } else {
                local_ground.examples.join(", ")
            };
            let candidates = if local_ground.candidate_examples.is_empty() {
                "(no candidate filenames)".to_string()
            } else {
                local_ground.candidate_examples.join(", ")
            };
            loaded.notes.push(format!(
                "{}: package-local ground scan found {} decodable named albedo(s) (examples: {}); assigned {} missing-image apron(s) using same-family filename fallbacks ({} asphalt, {} concrete, {} brick/paver, {} generic). GUID mappings: {}. These are approximate family matches, not confirmed MaterialLib GUID matches.",
                ap.icao, local_ground.candidates, candidates, local_ground.aprons_assigned,
                local_ground.asphalt, local_ground.concrete, local_ground.pavers, local_ground.generic, examples
            ));
        } else {
            loaded.notes.push(format!(
                "{}: no decodable package-local images with ground-related names were found. Existing MaterialLib references remain usable; any apron still missing an image is reported separately.",
                ap.icao
            ));
        }
        let total = st.aprons_named + st.aprons_from_tint + st.aprons_defaulted;
        if total > 0 {
            loaded.notes.push(format!(
                "{}: ground materials named {} of {total}, high-confidence neutral-grey tint guesses {}, stock stand-in textures {}, unclassified/defaulted {}; {} painted lines named",
                ap.icao, st.aprons_named, st.aprons_from_tint, st.aprons_stand_in_texture, st.aprons_defaulted, st.lines_named
            ));
        }
        if st.aprons_stand_in_texture > 0 {
            let examples = ap.aprons.iter()
                .filter(|a| a.material_guid.is_some() && a.material_name.is_none() && a.decal_texture_path.is_some())
                .filter_map(|a| {
                    let guid = a.material_guid?;
                    let file = a.decal_texture_path.as_deref()?.file_name()?.to_string_lossy();
                    Some(format!("{guid} -> {file}"))
                })
                .take(20)
                .collect::<Vec<_>>();
            loaded.notes.push(format!(
                "{}: conservative stock pavement stand-ins selected for: {}",
                ap.icao,
                if examples.is_empty() { "(no per-material examples available)".to_string() } else { examples.join(", ") }
            ));
        }
        let unresolved_aprons = ap.aprons.iter().filter(|a| a.material_guid.is_some() && a.material_name.is_none()).count();
        let unresolved_lines = ap.painted_lines.iter().filter(|l| l.material_guid.is_some() && l.material_name.is_none()).count();
        let apron_uses_with_exact_material_image = exact_material_images_before_fallback;
        let apron_uses_with_local_family_fallback = local_ground.aprons_assigned;
        let apron_uses_without_source_image = ap.aprons.iter()
            .filter(|a| a.material_guid.is_some() && a.decal_texture_path.as_ref().is_none_or(|p| !p.is_file()))
            .count();
        loaded.notes.push(format!(
            "{}: apron placements with resolved MaterialLib images {}; approximate package-local same-family images {}; material-bearing apron placements without a usable MSFS image {}; X-Plane stock stand-in texture assignments {}.",
            ap.icao, apron_uses_with_exact_material_image, apron_uses_with_local_family_fallback,
            apron_uses_without_source_image, st.aprons_stand_in_texture
        ));
        if unresolved_aprons > 0 {
            let mut by_guid: std::collections::HashMap<Guid, usize> = std::collections::HashMap::new();
            for apron in ap.aprons.iter().filter(|a| a.material_name.is_none()) {
                if let Some(guid) = apron.material_guid { *by_guid.entry(guid).or_default() += 1; }
            }
            let mut common: Vec<_> = by_guid.into_iter().collect();
            let unique_unresolved_guids = common.len();
            common.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
            let examples = common.into_iter().take(20)
                .map(|(guid, count)| format!("{guid} ({count} uses)")).collect::<Vec<_>>().join(", ");
            loaded.notes.push(format!("{}: {unique_unresolved_guids} unique unresolved apron GUIDs; most frequent: {examples}.", ap.icao));
        }
        if unresolved_aprons > 0 || unresolved_lines > 0 {
            loaded.notes.push(format!(
                "{}: {unresolved_aprons} apron material GUID(s) and {unresolved_lines} painted-line material GUID(s) remain unresolved. Missing definitions do not stop conversion; only material-name matches or tint-only family votes with at least 75% GUID-group consensus can use same-family package-local fallbacks. Set MSFS Packages to the Packages root when exact Official/Community MaterialLib mappings are available.",
                ap.icao
            ));
        }
        let resolved_textures: Vec<String> = ap.aprons.iter()
            .filter_map(|a| {
                let name = a.material_name.as_deref()?;
                let path = a.decal_texture_path.as_deref()?;
                Some(format!("{name} -> {}", path.file_name()?.to_string_lossy()))
            })
            .collect();
        if !resolved_textures.is_empty() {
            let examples = resolved_textures.iter().take(6).cloned().collect::<Vec<_>>().join(", ");
            loaded.notes.push(format!(
                "{}: {} apron MaterialLib texture reference(s) resolved to source files (examples: {examples}).",
                ap.icao,
                resolved_textures.len()
            ));
        }
        let unresolved_textures = ap.aprons.iter()
            .filter(|a| a.material_name.is_some() && a.decal_texture.is_some() && a.decal_texture_path.is_none())
            .count();
        if unresolved_textures > 0 {
            loaded.notes.push(format!(
                "{}: {unresolved_textures} resolved apron material(s) reference a decal texture not found beside their MaterialLib. Lookup accepts extensionless names and .PNG.DDS/.PNG.KTX2 variants; check that the package's Texture(s) directory was copied with the library.",
                ap.icao
            ));
        }
        let atlas_decals = ap.aprons.iter().filter(|a| {
            !a.draw && a.material_name.as_deref().is_some_and(|n| n.to_ascii_lowercase().contains("atlas"))
        }).count();
        if atlas_decals > 0 {
            loaded.notes.push(format!(
                "{}: {atlas_decals} apron decal(s) use atlas materials and remain unconverted: the source atlas does not identify which glyph belongs on each polygon. Gate/stand number atlases need their per-polygon glyph/UV mapping before they can be drawn correctly.",
                ap.icao
            ));
        }
        if st.paths_from_stock_table > 0 {
            loaded.notes.push(format!(
                "{}: {} taxi paths classed from the stock material table",
                ap.icao, st.paths_from_stock_table
            ));
        }
        // Outlines that cross themselves are cut into their simple pieces now
        // (decals are known from the materials), before anything reads the aprons.
        let sp = model::rings::split_crossing_aprons(ap);
        if sp.split > 0 {
            loaded.notes.push(format!(
                "{}: {} apron outlines split where they crossed themselves into {} pieces ({} holes dropped, {:.0} m2)",
                ap.icao, sp.split, sp.pieces, sp.holes, sp.hole_m2
            ));
        }
    }

    // Jetways: placed models' parked shape, rigged SimObject placements,
    // and loose `_Static` library objects with an exact rigged source match.
    let (st, taken, loose_jetways) = crate::jetways::resolve_scenery_with_library_placements(
        &mut loaded.airports,
        &source.root,
        &loaded.model_libraries,
        &sim_objects,
        &loaded.placements,
    );
    // Loose MSFS `_Static` library copies are now represented by their
    // rigged SimObject mesh on native X-Plane 1500/1501 jetway records. Keep
    // unmatched or non-jetway library placements for the ordinary object pass.
    if loose_jetways.iter().any(|taken| *taken) {
        loaded.placements = loaded
            .placements
            .drain(..)
            .zip(loose_jetways.iter().copied())
            .filter_map(|(placement, taken)| (!taken).then_some(placement))
            .collect();
    }
    if st.jetways > 0 {
        loaded.notes.push(format!(
            "jetways: {} placed, {} measured from their MSFS models",
            st.jetways, st.measured
        ));
    }
    if st.on_spot + st.near + st.added + st.off_stand > 0 {
        loaded.notes.push(format!(
            "scenery jetways (rigged SimObjects and paired library models): {} taken by a record without art on its spot, {} by one within {} m, {} added to the stand nearest their parked cab, {} written at their own spot (further than {} m from every stand, or right of the nearest one's centre line)",
            st.on_spot,
            st.near,
            crate::jetways::NEAR_RECORD_M,
            st.added,
            st.off_stand,
            crate::jetways::STAND_M
        ));
    }
    if st.loose_library > 0 {
        loaded.notes.push(format!(
            "scenery jetways (loose model-library objects): {} `_Static` placement(s) promoted to native animated jetways; their ordinary static copies were omitted",
            st.loose_library
        ));
    }
    // The other SimObjects: a static model the package's library also holds
    // is placed as that library object (Heathrow's stand gantries), any
    // other drawn from its own model folder.
    let statics = crate::simobjects::place_static(
        &source.root,
        &loaded.model_libraries,
        &sim_objects,
        &taken,
        &mut loaded.placements,
        &mut loaded.sim_models,
    );
    loaded.notes.extend(statics.note());

    // Windsocks are free-standing scenery objects; attach each to the nearest
    // airport within 5 km.
    for w in windsocks {
        let nearest = loaded
            .airports
            .iter_mut()
            .map(|a| (inverse(a.datum, w).0, a))
            .filter(|(d, _)| *d < 5_000.0)
            .min_by(|a, b| a.0.total_cmp(&b.0));
        if let Some((_, ap)) = nearest {
            ap.windsocks.push(Windsock { pos: w, lit: true });
        }
    }
    loaded
}

/// The package's SimProp container index: container GUID to file. MSFS 2024
/// packages keep it as `simPropContainers.json` (paths relative to the package
/// root), in whatever folder the author chose.
fn container_index(root: &Path) -> std::collections::HashMap<Guid, PathBuf> {
    let mut index = std::collections::HashMap::new();
    for e in WalkDir::new(root).max_depth(4).into_iter().filter_map(Result::ok) {
        crate::watchdog::activity(format!("SimProp container index: scanning {}", e.path().display()));
        if !e.file_name().to_string_lossy().eq_ignore_ascii_case("simpropcontainers.json") {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(e.path()) else { continue };
        let Ok(json) = serde_json::from_str::<serde_json::Value>(&text) else { continue };
        for item in json["content"].as_array().into_iter().flatten() {
            let (Some(g), Some(p)) = (item["guid"].as_str(), item["path"].as_str()) else { continue };
            let Ok(g) = g.parse::<Guid>() else { continue };
            let rel = p.replace(char::from(92u8), "/");
            let mut path = root.join(&rel);
            if !path.is_file() {
                if let Some(parent) = e.path().parent() {
                    path = parent.join(&rel);
                }
            }
            index.insert(g, path);
        }
    }
    index
}

/// Where a container child ends up in the world. Its pitch and bank tilt it
/// in its own frame, read as a library object's are (see `RawPlacement`).
/// The container's own tilt is not read (see
/// `scenery::parse_container_placement`).
pub(crate) fn child_placement(c: &RawContainerPlacement, k: &ContainerChild) -> RawPlacement {
    let s = c.scale as f64;
    let (ox, oy, oz) = (k.offset[0] as f64 * s, k.offset[1] as f64 * s, k.offset[2] as f64 * s);
    // Offsets are +X right and +Z forward of the container; heading turns
    // clockwise from north. The child's own heading turns the other way: the
    // world heading is the container's minus the child's (see spb.rs).
    let h = (c.heading as f64).to_radians();
    let east = ox * h.cos() + oz * h.sin();
    let north = -ox * h.sin() + oz * h.cos();
    let p = Plane::new(LatLon::new(c.lat, c.lon)).to_latlon(east, north);
    RawPlacement {
        lat: p.lat,
        lon: p.lon,
        alt_m: c.alt_m + oy,
        agl: c.agl,
        pitch: k.pitch,
        bank: k.bank,
        heading: (c.heading - k.heading).rem_euclid(360.0),
        scale: c.scale * k.scale,
        guid: k.model,
    }
}

/// Replace every container placement with placements of its child models.
fn expand_containers(root: &Path, containers: &[RawContainerPlacement], loaded: &mut Loaded) {
    let index = container_index(root);
    let mut cache: std::collections::HashMap<Guid, Option<Vec<ContainerChild>>> = std::collections::HashMap::new();
    let (mut children, mut own, mut missing, mut unreadable) = (0usize, 0usize, 0usize, 0usize);
    for (container_index, c) in containers.iter().enumerate() {
        crate::watchdog::activity(format!(
            "SimProp container expansion: placement {}/{} ({})",
            container_index + 1,
            containers.len(),
            c.container,
        ));
        let parsed = cache.entry(c.container).or_insert_with(|| {
            let path = index.get(&c.container)?;
            crate::watchdog::activity(format!("SimProp container expansion: reading {}", path.display()));
            let data = std::fs::read(path).ok()?;
            match spb::parse_container(&data) {
                Ok(v) => Some(v),
                Err(e) => {
                    loaded.problems.push(format!("{}: {e}", path.display()));
                    None
                }
            }
        });
        match parsed {
            Some(list) => {
                for k in list.iter() {
                    loaded.placements.push(child_placement(c, k));
                    children += 1;
                    own += usize::from(k.own);
                }
            }
            None if index.contains_key(&c.container) => unreadable += 1,
            None => missing += 1,
        }
    }
    loaded.notes.push(format!(
        "{} SimProp container placements expanded into {children} objects, {own} of them the containers' own models ({} container files indexed; {missing} placements name a container not in the package, {unreadable} unreadable)",
        containers.len(),
        index.len()
    ));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn container_children_are_rotated_by_the_container_heading() {
        let c = RawContainerPlacement {
            lat: 41.975517,
            lon: -87.903277,
            alt_m: 1.0,
            agl: true,
            heading: 180.0,
            scale: 1.0,
            container: Guid::NIL,
        };
        let k = ContainerChild {
            model: Guid([1; 16]),
            offset: [-400.0, 5.0, 100.0], // 400 m left and 100 m ahead
            pitch: 0.0,
            bank: 0.0,
            heading: 90.0,
            scale: 1.0,
            own: false,
        };
        let p = child_placement(&c, &k);
        let plane = Plane::new(LatLon::new(c.lat, c.lon));
        let (east, north) = plane.to_xy(LatLon::new(p.lat, p.lon));
        // Facing south, left is east and ahead is south.
        assert!((east - 400.0).abs() < 0.5, "east {east}");
        assert!((north + 100.0).abs() < 0.5, "north {north}");
        // The child's own heading turns against the container's: 180 - 90.
        assert_eq!(p.heading, 90.0);
        assert_eq!(p.alt_m, 6.0);
        assert!(p.agl);
    }

    #[test]
    fn a_container_child_heading_is_the_container_heading_minus_its_own() {
        // Heathrow, Gate 326: the ini_EGLL_T3_Pier5_m1 module's container at
        // 180.60 holds it at 304.99. Its stand faces 235.42; the container's
        // heading minus the child's gives 235.61, the sum 125.59. Over
        // Heathrow, 699 turned children line up with a stand by the minus
        // reading and none by the sum (g1_align).
        let c = RawContainerPlacement {
            lat: 51.4729,
            lon: -0.4612,
            alt_m: 0.0,
            agl: true,
            heading: 180.60,
            scale: 1.0,
            container: Guid::NIL,
        };
        let k = ContainerChild {
            model: Guid([1; 16]),
            offset: [0.0, 0.0, 0.0],
            pitch: 0.0,
            bank: 0.0,
            heading: 304.99,
            scale: 1.0,
            own: false,
        };
        let p = child_placement(&c, &k);
        assert!((p.heading - 235.61).abs() < 0.01, "heading {}", p.heading);
    }

    #[test]
    fn a_folder_of_packages_expands_to_each_package() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["a-airport", "b-airport"] {
            let p = dir.path().join(name);
            std::fs::create_dir_all(p.join("scenery")).unwrap();
            std::fs::write(p.join("manifest.json"), format!("{{\"title\":\"{name} title\"}}")).unwrap();
            std::fs::write(p.join("scenery/x.bgl"), b"nope").unwrap();
        }
        std::fs::create_dir_all(dir.path().join("not-a-package")).unwrap();
        let sources = discover(&dir.path().to_string_lossy()).unwrap();
        assert_eq!(sources.len(), 2);
        assert_eq!(sources[0].title.as_deref(), Some("a-airport title"));
        assert_eq!(sources[0].files.len(), 1);
        assert_eq!(sources[0].sim, SimKind::Msfs2020);
    }

    #[test]
    fn ktx2_textures_mark_a_2024_package() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("manifest.json"), "{}").unwrap();
        std::fs::write(dir.path().join("t.PNG.KTX2"), b"x").unwrap();
        let sources = discover(&dir.path().to_string_lossy()).unwrap();
        assert_eq!(sources[0].sim, SimKind::Msfs2024);
    }

    #[test]
    fn non_bgl_files_are_reported_not_fatal() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("manifest.json"), "{}").unwrap();
        std::fs::write(dir.path().join("broken.bgl"), vec![7u8; 200]).unwrap();
        let src = &discover(&dir.path().to_string_lossy()).unwrap()[0];
        let loaded = load(src, None);
        assert!(loaded.airports.is_empty());
        assert_eq!(loaded.problems.len(), 1);
        assert!(loaded.problems[0].contains("not a BGL"), "{:?}", loaded.problems);
    }

    #[test]
    fn missing_inputs_are_errors() {
        assert!(discover("Z:/definitely/not/here").is_err());
        assert!(discover("auto:1999").is_err());
    }
}
