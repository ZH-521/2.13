//! MSFS material libraries: what a material GUID looks like.
//!
//! MSFS 2024 ground polygons and painted lines no longer carry a meaningful
//! surface code. They reference a material by GUID, and the material library
//! (`MaterialLibs/*/Library.xml` in the package, plus the simulator's stock
//! libraries) gives it a name such as `INI_Asphalt_1`, `INI_Number_3` or
//! `INI_Lines_Dashed_White`. The name is the best available description of what
//! the polygon looks like, which is what X-Plane needs.
//!
//! The library's `SurfaceType` attribute is the physics surface (for sounds and
//! friction), not the look: iniBuilds' `INI_Asphalt_1` is tagged CONCRETE. So
//! names are consulted first and `SurfaceType` only as a fallback.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use walkdir::WalkDir;

use crate::bgl::guid::Guid;
use crate::model::{Airport, Surface};
#[cfg(test)]
use crate::model::Apron;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MaterialInfo {
    pub name: String,
    pub surface_type: String,
    /// File name of the decal texture (binding MTL_BITMAP_DECAL0), if any.
    pub decal_texture: Option<String>,
    /// Where that texture is on disk, when the library was read from a file.
    pub texture_path: Option<PathBuf>,
}

/// Mean brightness (0..=255) of a material's colour texture, from a small mip
/// level. This is what separates iniBuilds' dark taxiway asphalt from its
/// light concrete tiles, and X-Plane 12 has pavement variants for both.
pub fn brightness(info: &MaterialInfo) -> Option<u8> {
    let (_, _, _, rgba) = crate::texture::read_and_decode_image_file_with_timeout(
        info.texture_path.as_ref()?, 32,
    ).ok()?;
    let (mut sum, mut n) = (0.0f64, 0u32);
    for p in rgba.chunks_exact(4).filter(|p| p[3] >= 8) {
        sum += 0.299 * p[0] as f64 + 0.587 * p[1] as f64 + 0.114 * p[2] as f64;
        n += 1;
    }
    (n > 0).then(|| (sum / n as f64).round() as u8)
}

/// Every material we could find, keyed by GUID.
#[derive(Debug, Default, Clone)]
pub struct MaterialCatalog {
    map: HashMap<Guid, MaterialInfo>,
}

impl MaterialCatalog {
    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    pub fn get(&self, guid: &Guid) -> Option<&MaterialInfo> {
        self.map.get(guid)
    }

    pub fn insert(&mut self, guid: Guid, info: MaterialInfo) {
        // Prefer an entry that resolves to a real image over a name-only
        // duplicate. This matters when stock and add-on libraries repeat GUIDs.
        match self.map.get(&guid) {
            Some(old) if old.texture_path.is_some() || info.texture_path.is_none() => {}
            _ => { self.map.insert(guid, info); }
        }
    }

    /// Add-on/source package definitions take precedence over stock definitions
    /// for the same GUID. Airports commonly override streamed stock materials
    /// with their own asphalt/concrete artwork.
    fn insert_package(&mut self, guid: Guid, info: MaterialInfo) {
        self.map.insert(guid, info);
    }

    /// Every material with this name, ignoring case (stock libraries repeat
    /// names with different textures).
    pub fn find_by_name<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a MaterialInfo> + 'a {
        self.map.values().filter(move |m| m.name.eq_ignore_ascii_case(name))
    }

    /// Parse one `Library.xml`. Returns how many materials it defined.
    pub fn load_library_text(&mut self, xml: &str) -> usize {
        let found = parse_library(xml);
        let n = found.len();
        for (guid, info) in found {
            self.insert(guid, info);
        }
        n
    }

    /// Load a `Library.xml` from disk, locating each material's texture in the
    /// sibling `Texture`/`Textures` folder. MSFS MaterialLib XML frequently
    /// omits the image suffix (`INI_ASPH02_ALB_c5d5e5e`) while the actual file
    /// is named `INI_ASPH02_ALB_c5d5e5e.PNG.DDS` or `.PNG.KTX2`. Resolve exact
    /// names first, then compare normalized image stems and keep the actual
    /// filename so the object texture planner can find it later.
    pub fn load_library_file(&mut self, path: &Path) -> usize {
        self.load_library_file_with_precedence(path, false)
    }

    fn load_library_file_with_precedence(&mut self, path: &Path, package_precedence: bool) -> usize {
        let Some(xml) = read_library_xml(path) else {
            tracing::warn!("MaterialLib XML could not be decoded as UTF-8/UTF-16: {}", path.display());
            return 0;
        };
        let texture_files = path.parent().map(library_texture_files).unwrap_or_default();
        let found = parse_library(&xml);
        let n = found.len();
        for (guid, mut info) in found {
            if let Some(requested) = info.decal_texture.as_deref() {
                if let Some(actual) = find_decodable_library_texture(&texture_files, requested) {
                    info.decal_texture = actual.file_name().map(|n| n.to_string_lossy().into_owned());
                    info.texture_path = Some(actual);
                }
            }
            if package_precedence { self.insert_package(guid, info); }
            else { self.insert(guid, info); }
        }
        n
    }

    /// Load every `Library.xml` below every MaterialLibs directory in a
    /// package. Some MSFS 2024 add-ons nest MaterialLibs below `scenery/` or
    /// another content directory rather than placing it at package root.
    pub fn load_package(&mut self, root: &Path) -> usize {
        let files = material_library_files_under(root);
        files.iter().enumerate().map(|(index, file)| {
            crate::watchdog::activity(format!(
                "MaterialLib parse: package Library.xml {}/{} ({})",
                index + 1, files.len(), file.display(),
            ));
            self.load_library_file_with_precedence(file, true)
        }).sum()
    }

    /// Load material libraries from installed Official and Community packages.
    /// Community is essential for add-ons such as iniBuilds: their apron
    /// materials and custom ground textures are often not in Official.
    pub fn load_stock(&mut self) -> usize {
        let files = stock_material_library_files();
        files.iter().enumerate().map(|(index, file)| {
            crate::watchdog::activity(format!(
                "MaterialLib parse: stock Library.xml {}/{} ({})",
                index + 1, files.len(), file.display(),
            ));
            self.load_library_file_with_precedence(file, false)
        }).sum()
    }
}

/// Every material in a `Library.xml`, read leniently as a model XML is
/// (see [`crate::jetways::lenient_xml`]): an element after the root does
/// not lose the library.
fn parse_library(xml: &str) -> Vec<(Guid, MaterialInfo)> {
    let text = crate::jetways::lenient_xml(xml);
    let Ok(doc) = roxmltree::Document::parse(&text) else {
        return Vec::new();
    };
    doc.descendants()
        // XML names/attributes are normally canonical MSFS casing, but some
        // generated add-on libraries vary that casing or add a namespace.
        .filter(|n| n.tag_name().name().eq_ignore_ascii_case("Material"))
        .filter_map(|node| {
            let attr = |wanted: &str| node.attributes()
                .find(|a| a.name().eq_ignore_ascii_case(wanted))
                .map(|a| a.value());
            let guid = attr("Guid").and_then(|g| g.parse::<Guid>().ok())?;
            let decal_texture = node
                .descendants()
                .filter(|t| t.tag_name().name().eq_ignore_ascii_case("Texture"))
                .find(|t| t.attributes().any(|a| {
                    a.name().eq_ignore_ascii_case("Binding")
                        && a.value().eq_ignore_ascii_case("MTL_BITMAP_DECAL0")
                }))
                .and_then(|t| t.attributes().find(|a| a.name().eq_ignore_ascii_case("FileName")))
                .map(|a| a.value())
                .map(|f| f.rsplit(|c: char| c == '/' || c as u32 == 92).next().unwrap_or(f).to_string());
            Some((
                guid,
                MaterialInfo {
                    name: attr("Name").unwrap_or_default().to_string(),
                    surface_type: attr("SurfaceType").unwrap_or_default().to_string(),
                    decal_texture,
                    texture_path: None,
                },
            ))
        })
        .collect()
}

/// The MSFS 2020 install's official package containers, where shared model
/// libraries are kept. Community packages are handled separately because each
/// add-on is itself a package below `Community`.
pub fn stock_official_dirs() -> Vec<PathBuf> {
    let Some(root) = stock_package_root() else {
        return Vec::new();
    };
    ["OneStore", "Steam"]
        .iter()
        .map(|v| root.join("Official").join(v))
        .filter(|d| d.is_dir())
        .collect()
}

/// Package roots whose MaterialLibs should be loaded. Supports the Packages
/// root, Official, OneStore, Steam, Community, a single package, and nested
/// MaterialLibs directories. The previous one-level scan missed libraries
/// stored below scenery/content subfolders in some MSFS 2024 packages.
pub fn stock_material_packages() -> Vec<PathBuf> {
    let Some(root) = stock_package_root() else { return Vec::new(); };
    material_packages_under(&root)
}

/// A one-time index of stock MaterialLib locations. MaterialLib discovery can
/// visit many package directories, so the GUI's report and the loader share one
/// scan instead of repeatedly walking the entire Packages tree.
fn stock_material_scan() -> &'static (Vec<PathBuf>, Vec<PathBuf>) {
    static SCAN: std::sync::OnceLock<(Vec<PathBuf>, Vec<PathBuf>)> = std::sync::OnceLock::new();
    SCAN.get_or_init(|| {
        let dirs = stock_package_root()
            .map(|root| material_library_dirs_under(&root))
            .unwrap_or_default();
        let files = material_library_files_in_dirs(&dirs);
        (dirs, files)
    })
}

/// Every MaterialLibs directory discovered under the configured Packages root.
pub fn stock_material_library_dirs() -> Vec<PathBuf> {
    stock_material_scan().0.clone()
}

/// Every Library.xml discovered in the configured MSFS Packages root.
pub fn stock_material_library_files() -> Vec<PathBuf> {
    stock_material_scan().1.clone()
}

fn material_library_files_in_dirs(dirs: &[PathBuf]) -> Vec<PathBuf> {
    let mut files = Vec::new();
    for libs in dirs {
        for entry in WalkDir::new(libs).follow_links(false).max_depth(8).into_iter().filter_map(Result::ok) {
            crate::watchdog::activity(format!("MaterialLib scan: indexing {}", entry.path().display()));
            if entry.file_type().is_file() && entry.file_name().eq_ignore_ascii_case("Library.xml") {
                files.push(entry.path().to_path_buf());
            }
        }
    }
    files.sort();
    files.dedup();
    files
}

fn material_library_files_under(root: &Path) -> Vec<PathBuf> {
    material_library_files_in_dirs(&material_library_dirs_under(root))
}

fn material_library_dirs_under(root: &Path) -> Vec<PathBuf> {
    if !root.is_dir() { return Vec::new(); }
    // When the user selected MaterialLibs itself, treat it as the search root
    // rather than pruning all its children as a discovered library subtree.
    if root.file_name().is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case("MaterialLibs")) {
        return vec![root.to_path_buf()];
    }
    let mut dirs = Vec::new();
    // Do not descend into a discovered MaterialLibs directory while finding
    // other libraries: its contents may contain very large texture trees, and
    // are scanned separately when its Library.xml files are loaded.
    for entry in WalkDir::new(root)
        .follow_links(false)
        .max_depth(10)
        .into_iter()
        .filter_entry(|entry| {
            if entry.depth() == 0 { return true; }
            let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
            // These trees can contain hundreds of thousands of model/texture
            // files and are not places where MaterialLibs are stored. Pruning
            // them keeps the broader package scan practical on a copied MSFS
            // installation while still searching scenery/content directories.
            if entry.file_type().is_dir() && matches!(name.as_str(),
                "texture" | "textures" | "simobjects" | "modellibs" | "models" | "model" |
                "effects" | "sound" | "soundai" | "panels" | "fonts" | "vegetation" | "autogen") {
                return false;
            }
            !entry.path().ancestors().skip(1).any(|ancestor| {
                ancestor.file_name().is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case("MaterialLibs"))
            })
        })
        .filter_map(Result::ok)
    {
        crate::watchdog::activity(format!("MaterialLib scan: checking {}", entry.path().display()));
        if entry.file_type().is_dir() && entry.file_name().eq_ignore_ascii_case("MaterialLibs") {
            dirs.push(entry.path().to_path_buf());
        }
    }
    dirs.sort();
    dirs.dedup();
    dirs
}

fn material_packages_under(root: &Path) -> Vec<PathBuf> {
    let mut containers = vec![root.to_path_buf()];
    let name = root.file_name().map(|n| n.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    match name.as_str() {
        "official" => {
            containers.push(root.join("OneStore"));
            containers.push(root.join("Steam"));
        }
        "community" | "onestore" | "steam" => {}
        _ => {
            containers.push(root.join("Official").join("OneStore"));
            containers.push(root.join("Official").join("Steam"));
            containers.push(root.join("Community"));
        }
    }
    containers.sort();
    containers.dedup();

    let mut packages = Vec::new();
    for container in containers {
        for libs in material_library_dirs_under(&container) {
            if let Some(package) = libs.parent() {
                packages.push(package.to_path_buf());
            }
        }
    }
    packages.sort();
    packages.dedup();
    packages
}

/// The configured MSFS Packages location, exposed for the conversion report.
pub fn stock_package_root() -> Option<PathBuf> {
    // macOS users can point at an MSFS Packages folder copied from a Windows
    // installation. The GUI passes this into the conversion child process.
    if let Ok(value) = std::env::var("MSFS_PACKAGES_PATH") {
        let root = PathBuf::from(value.trim().trim_matches('"'));
        if root.is_dir() { return Some(root); }
    }
    let local = std::env::var("LOCALAPPDATA").unwrap_or_default();
    let roaming = std::env::var("APPDATA").unwrap_or_default();
    let candidates = [
        Path::new(&local).join("Packages/Microsoft.FlightSimulator_8wekyb3d8bbwe/LocalCache/UserCfg.opt"),
        Path::new(&roaming).join("Microsoft Flight Simulator/UserCfg.opt"),
    ];
    for cfg in candidates {
        let Ok(text) = std::fs::read_to_string(&cfg) else { continue; };
        for line in text.lines() {
            if let Some(rest) = line.trim().strip_prefix("InstalledPackagesPath") {
                return Some(PathBuf::from(rest.trim().trim_matches('"')));
            }
        }
    }
    None
}

/// Read MaterialLib XML whether MSFS wrote UTF-8 or Windows UTF-16. Some
/// Windows-exported package libraries are UTF-16LE; read_to_string used to
/// silently reject those and turn every GUID in that library into an
/// unresolved material. XML declarations are removed after decoding because
/// the in-memory text is UTF-8 regardless of the source encoding.
fn read_library_xml(path: &Path) -> Option<String> {
    let bytes = std::fs::read(path).ok()?;
    let decoded = if bytes.starts_with(&[0xFF, 0xFE]) {
        let units: Vec<u16> = bytes[2..].chunks_exact(2).map(|p| u16::from_le_bytes([p[0], p[1]])).collect();
        String::from_utf16_lossy(&units)
    } else if bytes.starts_with(&[0xFE, 0xFF]) {
        let units: Vec<u16> = bytes[2..].chunks_exact(2).map(|p| u16::from_be_bytes([p[0], p[1]])).collect();
        String::from_utf16_lossy(&units)
    } else if bytes.len() > 4 && bytes[1] == 0 && (bytes[0] == b'<' || bytes[0] == b' ') {
        let units: Vec<u16> = bytes.chunks_exact(2).map(|p| u16::from_le_bytes([p[0], p[1]])).collect();
        String::from_utf16_lossy(&units)
    } else if bytes.len() > 4 && bytes[0] == 0 && bytes[1] == b'<' {
        let units: Vec<u16> = bytes.chunks_exact(2).map(|p| u16::from_be_bytes([p[0], p[1]])).collect();
        String::from_utf16_lossy(&units)
    } else {
        String::from_utf8_lossy(&bytes).into_owned()
    };
    let trimmed = decoded.trim_start_matches('\u{feff}').trim_start();
    if trimmed.starts_with("<?xml") {
        let end = trimmed.find("?>")? + 2;
        Some(trimmed[end..].to_string())
    } else {
        Some(trimmed.to_string())
    }
}

/// Image suffixes MSFS may append to a texture basename. In particular,
/// `.PNG.DDS` and `.PNG.KTX2` are two-part suffixes.
const TEXTURE_SUFFIXES: &[&str] = &["ktx2", "dds", "png", "jpg", "jpeg", "tif", "tiff", "bmp"];

fn texture_lookup_key(name: &str) -> String {
    let basename = name.rsplit(['/', '\\']).next().unwrap_or(name);
    let mut key = basename.to_ascii_lowercase();
    loop {
        let Some((stem, ext)) = key.rsplit_once('.') else { break };
        if TEXTURE_SUFFIXES.contains(&ext) {
            key = stem.to_string();
        } else {
            break;
        }
    }
    key
}

fn texture_extension_rank(path: &Path) -> u8 {
    let name = path.file_name().unwrap_or_default().to_string_lossy().to_ascii_lowercase();
    // When a MaterialLib omits the extension and the package ships both a
    // legacy DDS and a KTX2 variant of the same image, prefer DDS. Some MSFS
    // add-ons use KTX2 supercompression variants that are not publicly
    // decodable yet; choosing that copy first made a perfectly usable DDS
    // sibling fall back to a generic X-Plane pavement tile. KTX2 remains the
    // choice when it is the only available copy.
    if name.ends_with(".dds") { 0 }
    else if name.ends_with(".png") { 1 }
    else if name.ends_with(".ktx2") { 2 }
    else { 3 }
}

fn library_texture_files(parent: &Path) -> Vec<PathBuf> {
    // Most libraries keep `Textures` beside `Library.xml`; some package the
    // shared texture folder one or two levels above. Search only these nearby
    // ancestors so a single library cannot accidentally index a whole
    // Community directory or another add-on's unrelated textures.
    let mut files = Vec::new();
    let mut ancestor = Some(parent);
    for depth in 0..3 {
        let Some(dir) = ancestor else { break };
        // A few packages place image files directly beside Library.xml rather
        // than in a named Texture(s) child folder. Only include direct files
        // at the library's own level; never sweep every file in a package root.
        if depth == 0 {
            files.extend(
                std::fs::read_dir(dir)
                    .into_iter()
                    .flat_map(|entries| entries.filter_map(Result::ok))
                    .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
                    .filter(|e| {
                        let name = e.file_name().to_string_lossy().to_ascii_lowercase();
                        TEXTURE_SUFFIXES.iter().any(|ext| name.ends_with(&format!(".{ext}")))
                    })
                    .map(|e| e.path()),
            );
        }
        let mut texture_dirs: Vec<PathBuf> = std::fs::read_dir(dir)
            .into_iter()
            .flat_map(|entries| entries.filter_map(Result::ok))
            .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
            .filter(|e| matches!(e.file_name().to_string_lossy().to_ascii_lowercase().as_str(), "texture" | "textures"))
            .map(|e| e.path())
            .collect();
        texture_dirs.sort();
        for texture_dir in texture_dirs {
            let mut in_dir: Vec<PathBuf> = WalkDir::new(texture_dir)
                .into_iter()
                .filter_map(Result::ok)
                .filter(|e| e.file_type().is_file())
                .filter(|e| {
                    let name = e.file_name().to_string_lossy().to_ascii_lowercase();
                    TEXTURE_SUFFIXES.iter().any(|ext| name.ends_with(&format!(".{ext}")))
                })
                .map(|e| e.path().to_path_buf())
                .collect();
            in_dir.sort_by_key(|path| (texture_extension_rank(path), path.to_string_lossy().to_ascii_lowercase()));
            files.extend(in_dir);
        }
        ancestor = dir.parent();
    }
    files
}

fn find_library_texture(files: &[PathBuf], requested: &str) -> Option<PathBuf> {
    let basename = requested.rsplit(['/', '\\']).next().unwrap_or(requested);
    let exact = files.iter().find(|path| {
        path.file_name().is_some_and(|name| name.to_string_lossy().eq_ignore_ascii_case(basename))
    });
    if let Some(path) = exact {
        return Some(path.clone());
    }
    let key = texture_lookup_key(basename);
    if key.is_empty() {
        return None;
    }
    // Choose the most reliable supported sibling if the MaterialLib left the
    // extension off. Keep the first path among equal-ranked formats, which
    // preserves the nearest-library-folder ordering.
    files
        .iter()
        .filter(|path| path.file_name().is_some_and(|name| texture_lookup_key(&name.to_string_lossy()) == key))
        .min_by_key(|path| texture_extension_rank(path))
        .cloned()
}

/// Resolve a MaterialLib image only when the converter can really decode it.
/// A filename match alone is insufficient: some packages ship a broken or
/// proprietary KTX2 beside a perfectly usable DDS/PNG sibling. Try candidates
/// in preferred format order and skip undecodable files before choosing fallback.
fn find_decodable_library_texture(files: &[PathBuf], requested: &str) -> Option<PathBuf> {
    let preferred = find_library_texture(files, requested);
    let basename = requested.rsplit(['/', '\\']).next().unwrap_or(requested);
    let key = texture_lookup_key(basename);
    let mut candidates: Vec<PathBuf> = files.iter().filter(|path| {
        path.file_name().is_some_and(|name| {
            name.to_string_lossy().eq_ignore_ascii_case(basename)
                || (!key.is_empty() && texture_lookup_key(&name.to_string_lossy()) == key)
        })
    }).cloned().collect();
    candidates.sort_by_key(|path| (
        u8::from(preferred.as_ref().is_some_and(|first| first != path)),
        u8::from(!path.file_name().is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case(basename))),
        texture_extension_rank(path),
    ));
    candidates.dedup();
    candidates.into_iter().find(|path| {
        // This lookup runs during MaterialLib resolution, before the normal
        // texture-conversion planner. Keep BOTH the file read and decoder
        // behind one per-image deadline and associate a timeout with its path;
        // otherwise the same bad KTX2 can be reopened on every material lookup.
        match crate::texture::image_file_is_decodable_with_timeout(path, 32) {
            Ok(()) => true,
            Err(error) => {
                tracing::warn!("MaterialLib image candidate {} was skipped: {error}", path.display());
                false
            }
        }
    })
}

fn has_any(name: &str, words: &[&str]) -> bool {
    words.iter().any(|w| name.contains(w))
}

/// Ground materials that are markings or dirt layered over the pavement, not
/// the pavement itself.
const DECAL_WORDS: &[&str] = &[
    "number", "letter", "decal", "zebra", "chevron", "squares", "gp_frame", "grime", "dirt_turn", "runway_dirt", "tirebend", "arrow", "tire", "tyre", "skid", "hatch", "atlas", "stain", "oil", "crack",
    "grunge", "logo", "sign", "gateno", "gatenum", "standno", "standnum", "parkingno", "parkingnum",
    // Abbreviated MSFS ground-number atlas naming.
    "ge_num", "genum",
];

/// Ground-painted stand/gate labels are not pavement. Some add-ons name them
/// `Gate_12`, `Stand_B7`, `Parking_24` or use compact forms such as
/// `GateNo_12`, rather than the word `number`.
fn is_gate_number_label(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    if ["gateno", "gatenum", "standno", "standnum", "parkingno", "parkingnum"]
        .iter().any(|part| lower.contains(part))
    {
        return true;
    }
    let tokens: Vec<&str> = lower.split(|c: char| !c.is_ascii_alphanumeric()).filter(|t| !t.is_empty()).collect();
    let has_location = tokens.iter().any(|t| ["gate", "stand", "parking", "position", "bay"].contains(t));
    let has_number = tokens.iter().any(|t| {
        ["number", "num", "no", "nr", "id"].contains(t)
            || (t.bytes().any(|b| b.is_ascii_digit()) && t.bytes().all(|b| b.is_ascii_alphanumeric()))
    });
    has_location && has_number
}

/// What a ground polygon's material says about it.
///
/// This deliberately is not a whitelist of material families. Names are used
/// only to identify clear overlays (numbers, lettering, tyre marks, etc.) and
/// to improve the X-Plane physics surface where possible. Any other material
/// with a declared `MTL_BITMAP_DECAL0` image is retained as a textured ground
/// polygon, even when its family is unfamiliar (brick, plaster, tile, stone,
/// composite, and future add-on materials). `SurfaceType=PAINT` alone is not
/// enough to discard an image-bearing apron: MaterialLibs also use that
/// physics value for texture-bearing ground artwork.
pub fn classify_ground(info: &MaterialInfo) -> GroundClass {
    let name = info.name.to_ascii_lowercase();
    let hard_surface_name = has_any(&name, &["concrete", "cement", "beton", "asphalt", "asph", "tarmac", "bitum", "macadam"]);

    // Explicit marking/decal families win even when their name mentions a
    // pavement material (e.g. INI_Asphalt_1_gp_frame). Avoid broad `text`
    // substring checks: they accidentally match the word `Texture`.
    if has_any(&name, DECAL_WORDS) || is_gate_number_label(&name) {
        return GroundClass::Decal;
    }
    // Dirt/grime overlays are decals unless the name clearly identifies a
    // worn hard-surface material such as AsphaltFloor_Dirt01.
    let explicit_overlay = name.starts_with("ini_dirt_")
        || has_any(&name, &["dirt_turn", "runway_dirt", "grime", "tirebend"]);
    if explicit_overlay && !hard_surface_name {
        return GroundClass::Decal;
    }
    if hard_surface_name {
        return GroundClass::Pavement(if has_any(&name, &["concrete", "cement", "beton"]) {
            Surface::Concrete
        } else {
            Surface::Asphalt
        });
    }
    let by_name = if has_any(&name, &["dirt", "sand", "soil", "clay", "mud"]) {
        Some(Surface::Dirt)
    } else if has_any(&name, &["grass", "turf"]) {
        Some(Surface::Grass)
    } else if name.contains("gravel") {
        Some(Surface::Gravel)
    } else {
        None
    };
    if let Some(surface) = by_name {
        return GroundClass::Pavement(surface);
    }
    match info.surface_type.to_ascii_uppercase().as_str() {
        "CONCRETE" | "CEMENT" => GroundClass::Pavement(Surface::Concrete),
        "ASPHALT" | "BITUMINUS" | "BITUMINOUS" | "TARMAC" | "MACADAM" => GroundClass::Pavement(Surface::Asphalt),
        "GRASS" | "SHORT_GRASS" | "LONG_GRASS" | "GRASS_BUMPY" | "HARD_TURF" => GroundClass::Pavement(Surface::Grass),
        "DIRT" | "SAND" | "CLAY" => GroundClass::Pavement(Surface::Dirt),
        "GRAVEL" => GroundClass::Pavement(Surface::Gravel),
        // PAINT is a physics/material category, not proof that the apron is
        // merely an overlay. Explicit decal names were handled above; without
        // that evidence, keep the material unclassified rather than dropping it.
        "PAINT" => GroundClass::Unknown,
        _ => GroundClass::Unknown,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GroundClass {
    Pavement(Surface),
    Decal,
    Unknown,
}

/// A conservative asphalt/concrete guess from a material tint, used only
/// when the referenced MaterialLib GUID cannot be resolved.
///
/// Earlier versions treated almost any non-transparent tint as a pavement
/// hint. That turned coloured, black, white/default and partially transparent
/// materials into generic stock asphalt/concrete stand-ins. Only a near-neutral
/// mid-grey, substantially opaque tint now qualifies: saturated colours and
/// extreme values do not contain enough information to choose a pavement
/// texture safely. This remains a fallback, not a substitute for MaterialLib.
pub fn surface_from_tint(rgba: [u8; 4]) -> Option<Surface> {
    if rgba[3] < 240 {
        return None;
    }
    let min = *rgba[..3].iter().min()? as i16;
    let max = *rgba[..3].iter().max()? as i16;
    if max - min > 24 {
        return None;
    }
    let lum = 0.299 * rgba[0] as f32 + 0.587 * rgba[1] as f32 + 0.114 * rgba[2] as f32;
    // Exclude near-black and near-white values, which are commonly defaults,
    // masks or uninformative tints rather than reliable surface identifiers.
    if !(35.0..=205.0).contains(&lum) {
        return None;
    }
    Some(if lum >= 90.0 { Surface::Concrete } else { Surface::Asphalt })
}


/// The broad visual family suggested by an image's own filename or folder.
/// These are deliberately only fallback hints: without the MaterialLib GUID
/// definition the converter cannot prove which apron uses a particular image.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
enum LocalGroundFamily {
    Asphalt,
    Concrete,
    Pavers,
    Generic,
}

#[derive(Debug, Clone)]
struct LocalGroundTexture {
    name: String,
    path: PathBuf,
    family: LocalGroundFamily,
    brightness: u8,
}

/// Package-local ground images discovered independently of MaterialLib XML.
/// Build this index once per scenery package and reuse it for every airport in
/// that package, rather than rescanning and decoding the same assets each time.
#[derive(Debug, Default, Clone)]
pub struct PackageGroundTextureCatalog {
    candidates: Vec<LocalGroundTexture>,
}

/// Results from looking for ground artwork directly in the airport package,
/// independently of MaterialLib XML files.
#[derive(Debug, Default, Clone)]
pub struct PackageGroundTextureStats {
    /// Decodable source images with ground-related names.
    pub candidates: usize,
    /// Drawn apron polygons given a package-local image.
    pub aprons_assigned: usize,
    pub asphalt: usize,
    pub concrete: usize,
    pub pavers: usize,
    pub generic: usize,
    /// A few names from the full set of decodable package-local candidates.
    pub candidate_examples: Vec<String>,
    /// A few auditable `material GUID -> chosen file` examples.
    pub examples: Vec<String>,
}

fn local_ground_family_from_text(text: &str) -> Option<LocalGroundFamily> {
    let flat = text.to_ascii_lowercase().replace('\\', "_").replace('/', "_");
    let tokens: Vec<&str> = flat.split(|c: char| !c.is_ascii_alphanumeric()).filter(|t| !t.is_empty()).collect();
    let has = |words: &[&str]| words.iter().any(|word| tokens.iter().any(|token| token == word || token.starts_with(word)));
    let asphalt = has(&["asphalt", "asph", "tarmac", "bitum", "macadam"]);
    let concrete = has(&["concrete", "conc", "cement", "beton"]);
    let pavers = has(&["brick", "paver", "paving", "herringbone", "cobble", "granite", "interlock", "tile"])
        || (tokens.contains(&"stone") && tokens.contains(&"slab"));
    let generic = has(&["ground", "apron", "pavement", "taxiway", "runway", "airfield", "ramp", "road"]);

    if asphalt {
        Some(LocalGroundFamily::Asphalt)
    } else if concrete {
        Some(LocalGroundFamily::Concrete)
    } else if pavers {
        Some(LocalGroundFamily::Pavers)
    } else if generic {
        Some(LocalGroundFamily::Generic)
    } else {
        None
    }
}

fn local_ground_texture_family(path: &Path, root: &Path) -> Option<LocalGroundFamily> {
    let relative = path.strip_prefix(root).unwrap_or(path).to_string_lossy();
    let flat = relative.to_ascii_lowercase().replace('\\', "_").replace('/', "_");

    // Do not mistake normal/roughness/ambient-occlusion and other data maps for
    // albedo artwork. The filename may have a compound suffix such as .TIF.KTX2.
    let data_map_tokens = [
        "_nrm", "_normal", "_norm", "_comp", "_rough", "_metal", "_orm",
        "_ao", "_occlusion", "_bump", "_height", "_disp", "_mask",
        "_opacity", "_spec", "_emis",
    ];
    // These are not base apron materials even when their names contain words
    // such as asphalt, concrete or ground. In particular, decal-asphalt sheets
    // and ground templates should not be tiled over thousands of apron pieces.
    let non_pavement_tokens = [
        "decal", "template", "soil", "lights", "lightmap", "sidewalk",
        "roof", "trim", "substation", "gateway", "terminal", "bridge",
    ];
    if data_map_tokens.iter().any(|token| flat.contains(token))
        || non_pavement_tokens.iter().any(|token| flat.contains(token))
    {
        return None;
    }
    local_ground_family_from_text(&relative)
}

fn local_ground_texture_candidates(root: &Path) -> Vec<LocalGroundTexture> {
    if !root.is_dir() {
        return Vec::new();
    }
    let mut candidates = Vec::new();
    for entry in WalkDir::new(root)
        .follow_links(false)
        .into_iter()
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_file())
    {
        let path = entry.path();
        crate::watchdog::activity(format!("ground texture catalogue: examining {}", path.display()));
        let filename = path.file_name().unwrap_or_default().to_string_lossy().to_ascii_lowercase();
        // The converter's texture reader supports these three containers. A
        // source such as `ASPHALT_ALB.TIF.KTX2` is included by its final suffix.
        if !(filename.ends_with(".ktx2") || filename.ends_with(".dds") || filename.ends_with(".png")) {
            continue;
        }
        let Some(family) = local_ground_texture_family(path, root) else { continue };
        let Ok((_, _, _, rgba)) = crate::texture::read_and_decode_image_file_with_timeout(path, 32) else { continue };
        let (mut sum, mut count) = (0.0f64, 0usize);
        for pixel in rgba.chunks_exact(4).filter(|pixel| pixel[3] >= 8) {
            sum += 0.299 * pixel[0] as f64 + 0.587 * pixel[1] as f64 + 0.114 * pixel[2] as f64;
            count += 1;
        }
        if count == 0 {
            continue;
        }
        let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        candidates.push(LocalGroundTexture {
            name,
            path: path.to_path_buf(),
            family,
            brightness: (sum / count as f64).round().clamp(0.0, 255.0) as u8,
        });
    }
    candidates.sort_by(|a, b| {
        a.family.cmp(&b.family)
            .then_with(|| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()))
            .then_with(|| a.path.cmp(&b.path))
    });
    candidates.dedup_by(|a, b| a.path == b.path);
    candidates
}

fn local_ground_family_for_surface(surface: Surface) -> LocalGroundFamily {
    match surface {
        Surface::Asphalt | Surface::Bituminous | Surface::Tarmac | Surface::Macadam | Surface::OilTreated => LocalGroundFamily::Asphalt,
        Surface::Concrete | Surface::Cement => LocalGroundFamily::Concrete,
        Surface::Brick | Surface::Planks => LocalGroundFamily::Pavers,
        _ => LocalGroundFamily::Generic,
    }
}

fn expected_ground_brightness(surface: Surface, tint: [u8; 4]) -> u8 {
    // A real neutral-grey tint carries more useful brightness information than
    // the broad family name. Otherwise use ordinary apron shade targets.
    if surface_from_tint(tint).is_some() {
        let lum = 0.299 * tint[0] as f32 + 0.587 * tint[1] as f32 + 0.114 * tint[2] as f32;
        return lum.round().clamp(0.0, 255.0) as u8;
    }
    match surface {
        Surface::Asphalt | Surface::Bituminous | Surface::Tarmac | Surface::Macadam | Surface::OilTreated => 85,
        Surface::Brick | Surface::Planks => 135,
        Surface::Unknown => 110,
        _ => 125,
    }
}

fn choose_local_ground_texture_for_family<'a>(
    candidates: &'a [LocalGroundTexture],
    wanted: LocalGroundFamily,
    target_brightness: u8,
) -> Option<&'a LocalGroundTexture> {
    candidates.iter().filter(|candidate| candidate.family == wanted).min_by_key(|candidate| {
        // A colour/tint vote can identify the broad surface family, but it
        // cannot identify a different material family. Never use an asphalt
        // image for concrete (or a generic ground image for either): that was
        // the source of large, pale, visibly incorrect apron areas at VHHH.
        (candidate.brightness.abs_diff(target_brightness), candidate.name.to_ascii_lowercase())
    })
}

impl PackageGroundTextureCatalog {
    /// Scan all supported source images once, retaining only decodable images
    /// whose names or paths identify them as ground albedo artwork.
    pub fn scan(root: &Path) -> Self {
        Self { candidates: local_ground_texture_candidates(root) }
    }

    /// Fill missing apron image references from the indexed ground images. A
    /// real MaterialLib texture always wins. Missing GUIDs are handled as groups,
    /// so every apron piece sharing one GUID receives the same selected image.
    /// This remains approximate because filenames cannot recover the missing
    /// material-GUID-to-image mapping.
    pub fn apply(&self, ap: &mut Airport) -> PackageGroundTextureStats {
        let candidates = self.candidates.as_slice();
        let mut stats = PackageGroundTextureStats {
            candidates: candidates.len(),
            candidate_examples: candidates.iter().take(12).map(|candidate| candidate.name.clone()).collect(),
            ..Default::default()
        };
        if candidates.is_empty() {
            return stats;
        }

        // Keep insertion order deterministic while grouping unresolved apron pieces
        // by material GUID. Airports generally have few unique ground material GUIDs
        // relative to their thousands of polygon pieces.
        let mut groups: Vec<(Guid, Vec<usize>)> = Vec::new();
        let mut group_by_guid: HashMap<Guid, usize> = HashMap::new();
        for (index, apron) in ap.aprons.iter().enumerate() {
            // Preserve any real MaterialLib/source image path. If the definition
            // names a file but that file is absent, the local package scan may
            // still give this apron a usable ground image.
            if !apron.is_drawn() || apron.decal_texture_path.as_ref().is_some_and(|path| path.is_file()) {
                continue;
            }
            let Some(guid) = apron.material_guid else { continue };
            let group = *group_by_guid.entry(guid).or_insert_with(|| {
                groups.push((guid, Vec::new()));
                groups.len() - 1
            });
            groups[group].1.push(index);
        }

        for (guid, indices) in groups {
            let mut named_family_votes: HashMap<LocalGroundFamily, usize> = HashMap::new();
            let mut tint_family_votes: HashMap<LocalGroundFamily, usize> = HashMap::new();
            let mut brightness_votes = Vec::new();
            for &index in &indices {
                let apron = &ap.aprons[index];
                // A material name is direct evidence of the source family's
                // identity. A neutral-grey vertex tint is only a weak proxy:
                // it often describes physics/colour, not whether the artwork
                // is asphalt, concrete slabs, or another paving material.
                if let Some(family) = apron.material_name.as_deref().and_then(local_ground_family_from_text) {
                    *named_family_votes.entry(family).or_default() += 1;
                } else if let Some(tinted_surface) = surface_from_tint(apron.tint) {
                    *tint_family_votes.entry(local_ground_family_for_surface(tinted_surface)).or_default() += 1;
                    brightness_votes.push(expected_ground_brightness(apron.surface, apron.tint));
                }
            }
            // Prefer a real material-name classification. If only tint evidence
            // exists, require at least 75% of all apron placements with this GUID
            // to agree on a family. A handful of tinted placements must not
            // assign one approximate image to thousands of otherwise unknown
            // polygons sharing the same GUID.
            let (family_votes, tint_only) = if named_family_votes.is_empty() {
                (&tint_family_votes, true)
            } else {
                (&named_family_votes, false)
            };
            let best_votes = family_votes.values().copied().max().unwrap_or(0);
            if best_votes == 0 || (tint_only && best_votes * 4 < indices.len() * 3) {
                continue;
            }
            // On a tie prefer asphalt, then concrete, pavers, and generic.
            // Deterministic tie-breaking keeps reports/rebuilds reproducible.
            let wanted = [
                LocalGroundFamily::Generic,
                LocalGroundFamily::Pavers,
                LocalGroundFamily::Concrete,
                LocalGroundFamily::Asphalt,
            ].into_iter().max_by_key(|family| family_votes.get(family).copied().unwrap_or(0))
                .unwrap_or(LocalGroundFamily::Generic);
            brightness_votes.sort_unstable();
            let target_brightness = brightness_votes.get(brightness_votes.len() / 2).copied().unwrap_or_else(|| {
                match wanted {
                    LocalGroundFamily::Asphalt => 85,
                    LocalGroundFamily::Concrete => 125,
                    LocalGroundFamily::Pavers => 135,
                    LocalGroundFamily::Generic => 110,
                }
            });
            let Some(texture) = choose_local_ground_texture_for_family(candidates, wanted, target_brightness) else { continue };
            for index in indices {
                let apron = &mut ap.aprons[index];
                apron.decal_texture = Some(texture.name.clone());
                apron.decal_texture_path = Some(texture.path.clone());
                apron.brightness = Some(texture.brightness);
                stats.aprons_assigned += 1;
                match texture.family {
                    LocalGroundFamily::Asphalt => stats.asphalt += 1,
                    LocalGroundFamily::Concrete => stats.concrete += 1,
                    LocalGroundFamily::Pavers => stats.pavers += 1,
                    LocalGroundFamily::Generic => stats.generic += 1,
                }
            }
            if stats.examples.len() < 12 {
                stats.examples.push(format!("{guid} -> {}", texture.name));
            }
        }
        stats
    }
}

/// Convenience wrapper for callers converting a single airport. Package
/// converters should scan once and reuse `PackageGroundTextureCatalog`.
pub fn apply_package_ground_textures(ap: &mut Airport, root: &Path) -> PackageGroundTextureStats {
    PackageGroundTextureCatalog::scan(root).apply(ap)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineColour {
    Yellow,
    White,
    Red,
    Unknown,
}

/// What a painted line's material name says about its appearance.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LineLook {
    pub colour: LineColour,
    pub dashed: bool,
    pub hold_short: bool,
    /// Painted with a black border (iniBuilds' taxiway lines).
    pub bordered: bool,
    /// A taxiway edge line rather than a centreline.
    pub edge: bool,
    /// The name says "centerline" or "centreline" (not a black-bordered one): the
    /// material draws a taxiway centre line whatever style the record carries.
    pub centre: bool,
    /// Outlines, seams and faded lines: texture detail X-Plane draws itself.
    pub skip: bool,
}

pub fn classify_line(info: &MaterialInfo) -> LineLook {
    classify_line_name(&info.name)
}

/// [`classify_line`] for a bare material name.
pub fn classify_line_name(name: &str) -> LineLook {
    let name = name.to_ascii_lowercase();
    // iniBuilds' taxiway lines "INI_CenterLine_Black" and "INI_Edge_Line_Black"
    // are yellow lines with a black border (their textures show it), not
    // black outlines; they carry every centreline and edge line at Dubai.
    let bordered = name.contains("black") && has_any(&name, &["centerline", "centreline", "edge_line", "edgeline"]);
    let white = name.contains("white");
    let yellow = bordered || name.contains("yellow") || name.contains("_wy") || name.contains("wy_");
    let red = name.contains("red");
    let centre = !bordered && has_any(&name, &["centerline", "centreline"]);
    let colour = if yellow {
        LineColour::Yellow
    } else if white {
        LineColour::White
    } else if red {
        LineColour::Red
    } else if centre {
        // A centre line is yellow unless the name says otherwise.
        LineColour::Yellow
    } else {
        LineColour::Unknown
    };
    LineLook {
        colour,
        // "Dasjed" is a real typo in a shipping iniBuilds material name.
        dashed: has_any(&name, &["dash", "dasjed", "broken"]),
        hold_short: name.contains("hold"),
        bordered,
        edge: name.contains("edge"),
        centre,
        skip: !bordered && has_any(&name, &["black", "seam", "faded", "shadow", "grunge", "crack"]),
    }
}

/// How an airport's materials were resolved.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ResolveStats {
    pub aprons_named: usize,
    pub aprons_from_tint: usize,
    pub aprons_defaulted: usize,
    pub lines_named: usize,
    pub runways_named: usize,
    /// Aprons whose material is not on this PC, textured with a stock
    /// stand-in of the same class.
    pub aprons_stand_in_texture: usize,
    /// Taxi paths whose material the catalog lacks and the built-in table of
    /// stock materials names: they take its class and shade.
    pub paths_from_stock_table: usize,
}

/// A stock material to texture pavement whose own material is not on this PC
/// (MSFS 2024 streams its stock ground materials). Among the simulator's plain
/// asphalts and concretes, the one whose texture is nearest a typical airport
/// shade: dark grey taxiway asphalt, mid-grey concrete. Stock names repeat
/// across libraries with textures from near black to near white, so the
/// choice is by measured brightness, not by name alone.
fn stand_in_material(catalog: &MaterialCatalog, surface: Surface) -> Option<(&MaterialInfo, u8)> {
    let (names, target): (&[&str], i32) = match surface {
        Surface::Asphalt => (&["Asphalt_Generic05", "Asphalt_Generic06", "Asphalt_Generic03", "Asphalt_Generic02", "Taxi_Asphalt"], 85),
        Surface::Concrete => (&["ConcreteDirt01", "Aso_Concrete", "Concrete11", "CEMENTDIRT01", "Tile_Concrete01"], 125),
        _ => return None,
    };
    names
        .iter()
        .flat_map(|n| catalog.find_by_name(n))
        .filter_map(|m| brightness(m).map(|b| (m, b)))
        .min_by_key(|(_, b)| (*b as i32 - target).abs())
}

/// Give every apron a surface and every painted line a material name.
pub fn resolve_airport(ap: &mut Airport, catalog: &MaterialCatalog) -> ResolveStats {
    let mut stats = ResolveStats::default();
    // Texture brightness is read once per material.
    let mut bright: HashMap<Guid, Option<u8>> = HashMap::new();
    let mut brightness_of = |guid: Guid, info: &MaterialInfo| *bright.entry(guid).or_insert_with(|| brightness(info));
    let stand_ins: HashMap<Surface, (&MaterialInfo, u8)> = [Surface::Asphalt, Surface::Concrete]
        .into_iter()
        .filter_map(|s| stand_in_material(catalog, s).map(|m| (s, m)))
        .collect();
    for a in &mut ap.aprons {
        let Some(guid) = a.material_guid else { continue };
        match catalog.get(&guid) {
            Some(info) => {
                a.material_name = Some(info.name.clone());
                a.decal_texture = info.decal_texture.clone();
                a.decal_texture_path = info.texture_path.clone();
                match classify_ground(info) {
                    GroundClass::Pavement(s) => {
                        a.surface = s;
                        a.brightness = brightness_of(guid, info);
                    }
                    GroundClass::Decal => a.draw = false,
                    GroundClass::Unknown => {
                        // Unknown means "no reliable physics class", not "not
                        // ground". Keep the MaterialLib image already assigned
                        // above and choose only the underlying apt.dat surface
                        // from the apron tint. This is intentionally family-agnostic.
                        a.surface = surface_from_tint(a.tint).unwrap_or(Surface::Asphalt);
                    },
                }
                stats.aprons_named += 1;
            }
            None => match surface_from_tint(a.tint) {
                Some(s) => {
                    a.surface = s;
                    stats.aprons_from_tint += 1;
                    if let Some((m, b)) = stand_ins.get(&s) {
                        a.decal_texture = m.decal_texture.clone();
                        a.decal_texture_path = m.texture_path.clone();
                        a.brightness = Some(*b);
                        stats.aprons_stand_in_texture += 1;
                    }
                }
                None => {
                    a.surface = Surface::Asphalt;
                    stats.aprons_defaulted += 1;
                }
            },
        }
    }
    // What a line texture draws across the line is read once per material, from
    // its colours (never its name).
    let mut strips: HashMap<Guid, Option<crate::texture::linestrip::LineStrip>> = HashMap::new();
    for l in &mut ap.painted_lines {
        if let Some((guid, info)) = l.material_guid.and_then(|g| catalog.get(&g).map(|i| (g, i))) {
            l.material_name = Some(info.name.clone());
            l.texture_path = info.texture_path.clone();
            l.strip = *strips
                .entry(guid)
                .or_insert_with(|| info.texture_path.as_deref().and_then(crate::texture::linestrip::classify_file));
            stats.lines_named += 1;
        }
    }
    for p in &mut ap.taxi_paths {
        let Some(guid) = p.material_guid else { continue };
        if let Some(info) = catalog.get(&guid) {
            p.material_name = Some(info.name.clone());
            if let GroundClass::Pavement(s) = classify_ground(info) {
                p.surface = s;
                p.brightness = brightness_of(guid, info);
            }
        } else if let Some((s, b)) = crate::stock_materials::lookup(&guid) {
            // A stock material this PC's catalog lacks (MSFS 2024 streams them): the path's
            // surface byte is 0 (concrete) whatever the material, so its class and its shade
            // come from the table of stock materials.
            p.surface = s;
            p.brightness = Some(b);
            stats.paths_from_stock_table += 1;
        }
    }
    for r in &mut ap.runways {
        let Some(guid) = r.material_guid else { continue };
        if let Some(info) = catalog.get(&guid) {
            r.material_name = Some(info.name.clone());
            stats.runways_named += 1;
            if let GroundClass::Pavement(s) = classify_ground(info) {
                r.surface = s;
                r.brightness = brightness_of(guid, info);
            }
        }
    }
    stats
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::convert::tables::shaded_surface_code;
    use crate::model::TaxiPath;

    fn info(name: &str, surface: &str) -> MaterialInfo {
        MaterialInfo {
            name: name.into(),
            surface_type: surface.into(),
            decal_texture: None,
            texture_path: None,
        }
    }

    fn textured_info(name: &str, surface: &str) -> MaterialInfo {
        MaterialInfo {
            name: name.into(),
            surface_type: surface.into(),
            decal_texture: Some(format!("{name}_ALBEDO.DDS")),
            texture_path: Some(std::path::PathBuf::from(format!("/textures/{name}_ALBEDO.DDS"))),
        }
    }

    #[test]
    fn brightness_comes_from_the_texture_next_to_the_library() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("Textures")).unwrap();
        image::RgbaImage::from_pixel(8, 8, image::Rgba([100, 100, 100, 255]))
            .save(dir.path().join("Textures").join("DARK.PNG"))
            .unwrap();
        std::fs::write(
            dir.path().join("Library.xml"),
            r#"<Library><Material Name="INI_Asphalt_9" Guid="{BA5CE1B0-FEE5-42C1-8AF1-75FC656D3226}" SurfaceType="CEMENT">
                <TextureList><Texture FileName="TEXTURES\dark.png" Binding="MTL_BITMAP_DECAL0"/></TextureList></Material></Library>"#,
        )
        .unwrap();
        let mut cat = MaterialCatalog::default();
        assert_eq!(cat.load_library_file(&dir.path().join("Library.xml")), 1);
        let g: Guid = "{BA5CE1B0-FEE5-42C1-8AF1-75FC656D3226}".parse().unwrap();
        let m = cat.get(&g).unwrap();
        assert!(m.texture_path.is_some(), "found despite the case difference");
        assert_eq!(brightness(m), Some(100));
        assert_eq!(brightness(&info("x", "y")), None);
    }

    #[test]
    fn an_apron_keeps_where_its_material_s_texture_is() {
        // A package can hold another image of the same name elsewhere; the
        // decal draws the one beside its material library.
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("Textures")).unwrap();
        image::RgbaImage::from_pixel(8, 8, image::Rgba([100, 100, 100, 255]))
            .save(dir.path().join("Textures").join("TILES.PNG"))
            .unwrap();
        std::fs::write(
            dir.path().join("Library.xml"),
            r#"<Library><Material Name="INI_Tiles" Guid="{BA5CE1B0-FEE5-42C1-8AF1-75FC656D3226}" SurfaceType="CONCRETE">
                <TextureList><Texture FileName="TEXTURES\TILES.PNG" Binding="MTL_BITMAP_DECAL0"/></TextureList></Material></Library>"#,
        )
        .unwrap();
        let mut cat = MaterialCatalog::default();
        cat.load_library_file(&dir.path().join("Library.xml"));
        let guid: Guid = "{BA5CE1B0-FEE5-42C1-8AF1-75FC656D3226}".parse().unwrap();
        let mut ap = Airport {
            aprons: vec![Apron { draw: true, material_guid: Some(guid), ..Default::default() }],
            ..Default::default()
        };
        resolve_airport(&mut ap, &cat);
        assert_eq!(ap.aprons[0].decal_texture_path, Some(dir.path().join("Textures").join("TILES.PNG")));
    }

    #[test]
    fn source_package_material_overrides_stock_guid_and_texture() {
        let dir = tempfile::tempdir().unwrap();
        let lib = dir.path().join("MaterialLibs").join("airport");
        let tex = lib.join("Textures");
        std::fs::create_dir_all(&tex).unwrap();
        image::RgbaImage::from_pixel(8, 8, image::Rgba([35, 35, 35, 255]))
            .save(tex.join("CUSTOM_ASPHALT.png")).unwrap();
        let guid = "{BA5CE1B0-FEE5-42C1-8AF1-75FC656D3226}";
        let xml = format!(r#"<Library><Material Name="Airport_Asphalt_Generic_01" Guid="{guid}" SurfaceType="ASPHALT"><TextureList><Texture FileName="CUSTOM_ASPHALT.png" Binding="MTL_BITMAP_DECAL0"/></TextureList></Material></Library>"#);
        std::fs::write(lib.join("Library.xml"), xml).unwrap();
        let mut cat = MaterialCatalog::default();
        cat.insert(guid.parse().unwrap(), info("Stock_Asphalt", "ASPHALT"));
        cat.load_package(dir.path());
        let material = cat.get(&guid.parse().unwrap()).unwrap();
        assert_eq!(material.name, "Airport_Asphalt_Generic_01");
        assert!(material.texture_path.as_ref().is_some_and(|p| p.ends_with("CUSTOM_ASPHALT.png")));
    }

    #[test]
    fn material_library_finds_extensionless_asobo_texture_names() {
        let dir = tempfile::tempdir().unwrap();
        let textures = dir.path().join("textures");
        std::fs::create_dir_all(&textures).unwrap();
        let image_path = textures.join("INI_ASPH02_ALB_c5d5e5e.PNG.DDS");
        let ktx2_path = textures.join("INI_ASPH02_ALB_c5d5e5e.PNG.KTX2");
        // A PNG payload with the MSFS compound suffix exercises real decode
        // validation; the sibling KTX2 is deliberately invalid and must lose.
        image::RgbaImage::from_pixel(8, 8, image::Rgba([70, 70, 70, 255]))
            .save_with_format(&image_path, image::ImageFormat::Png)
            .unwrap();
        std::fs::write(&ktx2_path, b"invalid KTX2 payload").unwrap();
        let guid = "{BA5CE1B0-FEE5-42C1-8AF1-75FC656D3226}";
        std::fs::write(
            dir.path().join("Library.xml"),
            format!(r#"<Library><Material Name="INI_ASPH02" Guid="{guid}" SurfaceType="ASPHALT"><TextureList><Texture FileName="INI_ASPH02_ALB_c5d5e5e" Binding="MTL_BITMAP_DECAL0"/></TextureList></Material></Library>"#),
        ).unwrap();
        let mut cat = MaterialCatalog::default();
        assert_eq!(cat.load_library_file(&dir.path().join("Library.xml")), 1);
        let info = cat.get(&guid.parse().unwrap()).unwrap();
        assert_eq!(info.decal_texture.as_deref(), Some("INI_ASPH02_ALB_c5d5e5e.PNG.DDS"));
        assert_eq!(info.texture_path.as_deref(), Some(image_path.as_path()), "a decodable image sibling should be selected instead of the KTX2 copy");
    }

    #[test]
    fn material_library_finds_texture_folder_at_package_root() {
        let dir = tempfile::tempdir().unwrap();
        let lib_dir = dir.path().join("MaterialLibs").join("INI");
        let textures = dir.path().join("Textures");
        std::fs::create_dir_all(&lib_dir).unwrap();
        std::fs::create_dir_all(&textures).unwrap();
        let image_path = textures.join("INI_ASPH02_ALB_c5d5e5e.PNG.DDS");
        std::fs::write(&image_path, b"placeholder").unwrap();
        let files = library_texture_files(&lib_dir);
        assert_eq!(find_library_texture(&files, "INI_ASPH02_ALB_c5d5e5e"), Some(image_path));
    }

    #[test]
    fn material_library_prefers_exact_name_before_extensionless_match() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("Textures")).unwrap();
        let dds = dir.path().join("Textures").join("asphalt.PNG.DDS");
        let ktx2 = dir.path().join("Textures").join("asphalt.PNG.KTX2");
        std::fs::write(&dds, b"dds").unwrap();
        std::fs::write(&ktx2, b"ktx2").unwrap();
        assert_eq!(find_library_texture(&[ktx2.clone(), dds.clone()], "ASPHALT.PNG.DDS"), Some(dds.clone()), "an exact filename match wins");
        assert_eq!(
            find_library_texture(&[ktx2, dds.clone()], "ASPHALT"),
            Some(dds),
            "when the library omits the extension, prefer a supported legacy DDS sibling over KTX2"
        );
    }

    #[test]
    fn nested_material_libs_are_found_under_msfs_2024_packages() {
        let dir = tempfile::tempdir().unwrap();
        let nested = dir.path().join("Official/OneStore/fs-base-materials/scenery/world/MaterialLibs");
        std::fs::create_dir_all(nested.join("shared")).unwrap();
        std::fs::write(nested.join("shared/Library.xml"), LIB).unwrap();
        let packages = material_packages_under(dir.path());
        assert!(packages.iter().any(|p| p.ends_with("fs-base-materials/scenery/world")));
        let mut catalog = MaterialCatalog::default();
        assert_eq!(catalog.load_package(&dir.path().join("Official/OneStore/fs-base-materials")), 2);
    }

    #[test]
    fn material_library_tags_and_attributes_are_case_insensitive() {
        let xml = r#"<library><material name="Brick" guid="{BA5CE1B0-FEE5-42C1-8AF1-75FC656D3226}" surfaceType="PAINT"><textureList><texture filename="BRICK.DDS" binding="mtl_bitmap_decal0"/></textureList></material></library>"#;
        let parsed = parse_library(xml);
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].1.name, "Brick");
        assert_eq!(parsed[0].1.decal_texture.as_deref(), Some("BRICK.DDS"));
    }

    #[test]
    fn utf16le_material_library_xml_is_read() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("Library.xml");
        let mut bytes = vec![0xFF, 0xFE];
        let xml = format!("<?xml version=\"1.0\" encoding=\"UTF-16\"?>{LIB}");
        for unit in xml.encode_utf16() { bytes.extend_from_slice(&unit.to_le_bytes()); }
        std::fs::write(&path, bytes).unwrap();
        let mut catalog = MaterialCatalog::default();
        assert_eq!(catalog.load_library_file(&path), 2);
        assert!(catalog.find_by_name("INI_Asphalt_1").next().is_some());
    }

    #[test]
    fn material_package_scan_includes_community_and_official_packages() {
        let dir = tempfile::tempdir().unwrap();
        for package in [
            dir.path().join("Official/OneStore/fs-base-materials"),
            dir.path().join("Community/ini-builds-vhhh"),
        ] {
            std::fs::create_dir_all(package.join("MaterialLibs")).unwrap();
        }
        let found = material_packages_under(dir.path());
        assert_eq!(found.len(), 2);
        assert!(found.iter().any(|p| p.ends_with("ini-builds-vhhh")));
        assert!(found.iter().any(|p| p.ends_with("fs-base-materials")));
    }

    #[test]
    fn gate_and_stand_numbers_are_ground_decals() {
        for name in ["INI_Gate_12", "INI_Stand_B7", "INI_GateNo_15", "INI_ParkingNum_04", "VHHH_GE_num"] {
            assert_eq!(classify_ground(&info(name, "PAINT")), GroundClass::Decal, "{name}");
        }
        assert_eq!(classify_ground(&info("INI_Gate_Light", "PAINT")), GroundClass::Unknown);
    }

    const LIB: &str = r#"<Library Version="1.1.0">
        <Material Version="1.5.0" Name="INI_Letter_B_Thin" Guid="{EE189856-C5C9-4136-9679-376F12F4BFD7}" SurfaceType="PAINT"/>
        <Material Name="INI_Asphalt_1" Guid="{BA5CE1B0-FEE5-42C1-8AF1-75FC656D3225}" SurfaceType="CONCRETE"><TagList/></Material>
        <Material Name="no guid"/>
    </Library>"#;

    #[test]
    fn loads_a_library_by_guid() {
        let mut cat = MaterialCatalog::default();
        assert_eq!(cat.load_library_text(LIB), 2);
        let g: Guid = "{BA5CE1B0-FEE5-42C1-8AF1-75FC656D3225}".parse().unwrap();
        assert_eq!(cat.get(&g).unwrap().name, "INI_Asphalt_1");
        assert_eq!(cat.load_library_text("not xml"), 0);
    }

    #[test]
    fn a_library_with_a_second_top_level_element_still_reads() {
        // Read leniently, as the model XMLs are (none of the 14 installed on
        // 2026-10-12 needs it).
        let mut cat = MaterialCatalog::default();
        assert_eq!(cat.load_library_text(&format!("{LIB}\n<Other/>\n")), 2);
    }

    #[test]
    fn unknown_ground_materials_get_a_stock_stand_in_texture_only_from_confident_tints() {
        // Two neutral grey source tints with enough information to choose a
        // surface class receive stock stand-ins; the transparent/default one does not.
        let dir = tempfile::tempdir().unwrap();
        let tex = dir.path().join("Textures");
        std::fs::create_dir_all(&tex).unwrap();
        let mut xml = String::from("<Library>");
        for (i, (name, level)) in [("Asphalt_Generic03", 40u8), ("Asphalt_Generic05", 90), ("ConcreteDirt01", 200), ("Aso_Concrete", 120)]
            .iter()
            .enumerate()
        {
            image::RgbaImage::from_pixel(4, 4, image::Rgba([*level, *level, *level, 255]))
                .save(tex.join(format!("{name}.png")))
                .unwrap();
            xml.push_str(&format!(
                r#"<Material Name="{name}" Guid="{{{i}{i}{i}{i}{i}{i}{i}{i}-1111-1111-1111-111111111111}}" SurfaceType="CEMENT">
                   <TextureList><Texture FileName="TEXTURES\{name}.png" Binding="MTL_BITMAP_DECAL0"/></TextureList></Material>"#
            ));
        }
        xml.push_str("</Library>");
        std::fs::write(dir.path().join("Library.xml"), xml).unwrap();
        let mut cat = MaterialCatalog::default();
        assert_eq!(cat.load_library_file(&dir.path().join("Library.xml")), 4);
        let streamed: Guid = "{8E26DDCB-02D6-4436-972E-3D8921C4EFB4}".parse().unwrap();
        let apron = |tint| Apron {
            draw: true,
            material_guid: Some(streamed),
            tint,
            ..Default::default()
        };
        let mut ap = Airport {
            aprons: vec![apron([68, 70, 72, 255]), apron([114, 121, 123, 255]), apron([0, 0, 0, 0])],
            ..Default::default()
        };
        let st = resolve_airport(&mut ap, &cat);
        assert_eq!((st.aprons_from_tint, st.aprons_stand_in_texture, st.aprons_defaulted), (2, 2, 1));
        assert_eq!(ap.aprons[0].surface, Surface::Asphalt);
        assert_eq!(ap.aprons[0].decal_texture.as_deref(), Some("Asphalt_Generic05.png"), "90 is nearer 85 than 40");
        assert_eq!(ap.aprons[0].brightness, Some(90));
        assert_eq!(ap.aprons[1].surface, Surface::Concrete);
        assert_eq!(ap.aprons[1].decal_texture.as_deref(), Some("Aso_Concrete.png"), "120 is nearer 125 than 200");
        assert!(ap.aprons[2].decal_texture.is_none(), "no tint, nothing to go on");
    }

    #[test]
    fn package_local_ground_images_are_used_when_material_library_guids_are_missing() {
        let dir = tempfile::tempdir().unwrap();
        let textures = dir.path().join("Textures");
        std::fs::create_dir_all(&textures).unwrap();
        let asphalt = textures.join("VHHH_Ground_Asphalt_ALB.png");
        let concrete = textures.join("VHHH_Ground_Concrete_ALB.png");
        let terminal = textures.join("VHHH_TERMINAL_ALBD.png");
        let normal = textures.join("VHHH_Ground_Asphalt_NRM.png");
        let decal = textures.join("MAT_DECAL_ASPHALT15_ALBD.png");
        let soil = textures.join("VHHH_GROUND_SOIL4_ALBD.png");
        image::RgbaImage::from_pixel(8, 8, image::Rgba([72, 72, 72, 255])).save(&asphalt).unwrap();
        image::RgbaImage::from_pixel(8, 8, image::Rgba([130, 130, 130, 255])).save(&concrete).unwrap();
        image::RgbaImage::from_pixel(8, 8, image::Rgba([200, 190, 180, 255])).save(&terminal).unwrap();
        image::RgbaImage::from_pixel(8, 8, image::Rgba([128, 128, 255, 255])).save(&normal).unwrap();
        image::RgbaImage::from_pixel(8, 8, image::Rgba([70, 70, 70, 255])).save(&decal).unwrap();
        image::RgbaImage::from_pixel(8, 8, image::Rgba([90, 90, 90, 255])).save(&soil).unwrap();

        let guid: Guid = "{8E26DDCB-02D6-4436-972E-3D8921C4EFB4}".parse().unwrap();
        let concrete_guid: Guid = "{1F319291-3698-4202-8D63-18C44EC27BDE}".parse().unwrap();
        let unknown_guid: Guid = "{A1B2C3D4-1234-4ABC-8DEF-0123456789AB}".parse().unwrap();
        let apron = |material_guid, tint| Apron {
            draw: true,
            material_guid: Some(material_guid),
            tint,
            vertices: vec![
                crate::geo::LatLon::new(0.0, 0.0),
                crate::geo::LatLon::new(0.0, 0.001),
                crate::geo::LatLon::new(0.001, 0.001),
                crate::geo::LatLon::new(0.001, 0.0),
            ],
            ..Default::default()
        };
        let mut airport = Airport {
            aprons: vec![
                apron(guid, [68, 70, 72, 255]),
                apron(concrete_guid, [125, 128, 130, 255]),
                apron(unknown_guid, [0, 0, 0, 0]),
            ],
            ..Default::default()
        };

        // The missing library leaves GUIDs unresolved, but the airport's own
        // named ground images can still supply usable draped artwork.
        resolve_airport(&mut airport, &MaterialCatalog::default());
        let stats = apply_package_ground_textures(&mut airport, dir.path());
        assert_eq!(stats.candidates, 2, "terminal, normal, decal and soil images are not base apron candidates");
        assert!(stats.candidate_examples.iter().any(|name| name.contains("Asphalt")));
        assert!(stats.candidate_examples.iter().any(|name| name.contains("Concrete")));
        assert_eq!(stats.aprons_assigned, 2, "the apron with no informative tint must not receive an arbitrary asphalt image");
        assert_eq!(stats.asphalt, 1);
        assert_eq!(stats.concrete, 1);
        assert_eq!(airport.aprons[0].decal_texture_path.as_deref(), Some(asphalt.as_path()));
        assert_eq!(airport.aprons[1].decal_texture_path.as_deref(), Some(concrete.as_path()));
        assert!(airport.aprons[2].decal_texture_path.is_none(), "unknown tint does not identify a surface family");
        assert_eq!(crate::decals::airport_ground(&airport.aprons).len(), 2);
    }

    #[test]
    fn a_minority_tint_vote_does_not_spread_a_fallback_across_a_guid_group() {
        let dir = tempfile::tempdir().unwrap();
        let textures = dir.path().join("Textures");
        std::fs::create_dir_all(&textures).unwrap();
        let concrete = textures.join("VHHH_Ground_Concrete_ALB.png");
        image::RgbaImage::from_pixel(8, 8, image::Rgba([130, 130, 130, 255])).save(&concrete).unwrap();
        let guid: Guid = "{1F319291-3698-4202-8D63-18C44EC27BDE}".parse().unwrap();
        let apron = |tint| Apron {
            draw: true,
            material_guid: Some(guid),
            tint,
            vertices: vec![
                crate::geo::LatLon::new(0.0, 0.0),
                crate::geo::LatLon::new(0.0, 0.001),
                crate::geo::LatLon::new(0.001, 0.001),
                crate::geo::LatLon::new(0.001, 0.0),
            ],
            ..Default::default()
        };
        let mut airport = Airport {
            aprons: vec![
                apron([125, 128, 130, 255]),
                apron([0, 0, 0, 0]),
                apron([0, 0, 0, 0]),
                apron([0, 0, 0, 0]),
            ],
            ..Default::default()
        };
        resolve_airport(&mut airport, &MaterialCatalog::default());
        let stats = apply_package_ground_textures(&mut airport, dir.path());
        assert_eq!(stats.aprons_assigned, 0, "one tint vote must not texture all four placements sharing an unresolved GUID");
        assert!(airport.aprons.iter().all(|apron| apron.decal_texture_path.is_none()));
    }

    #[test]
    fn unfamiliar_texture_bearing_materials_are_preserved_without_a_family_whitelist() {
        // These are intentionally not a complete list. The point is that a
        // resolved albedo is retained irrespective of the material's name;
        // the name is not required to contain asphalt/concrete/brick/plaster.
        for name in ["Plaster_Facade", "Brick_Pavers", "Ceramic_Tile", "Granite_Slab", "Composite_Surface"] {
            let material = textured_info(name, "PAINT");
            assert_eq!(classify_ground(&material), GroundClass::Unknown, "{name}");

            let guid: Guid = "{BA5CE1B0-FEE5-42C1-8AF1-75FC656D3226}".parse().unwrap();
            let mut catalog = MaterialCatalog::default();
            catalog.insert(guid, material.clone());
            let mut airport = Airport {
                aprons: vec![Apron {
                    draw: true,
                    material_guid: Some(guid),
                    tint: [160, 160, 160, 255],
                    vertices: vec![
                        crate::geo::LatLon::new(0.0, 0.0),
                        crate::geo::LatLon::new(0.0, 0.001),
                        crate::geo::LatLon::new(0.001, 0.001),
                        crate::geo::LatLon::new(0.001, 0.0),
                    ],
                    ..Default::default()
                }],
                ..Default::default()
            };
            resolve_airport(&mut airport, &catalog);
            let apron = &airport.aprons[0];
            assert!(apron.draw, "{name} must not be discarded as a decal");
            assert_eq!(apron.decal_texture, material.decal_texture, "{name}");
            assert_eq!(apron.decal_texture_path, material.texture_path, "{name}");

            let ground = crate::decals::airport_ground(&airport.aprons);
            assert_eq!(ground.len(), 1, "{name} must become a ground polygon");
            assert_eq!(ground[0].texture_path, material.texture_path, "{name}");
        }
    }

    #[test]
    fn explicitly_named_decals_remain_decals_even_with_a_texture() {
        let material = textured_info("INI_Number_3", "PAINT");
        assert_eq!(classify_ground(&material), GroundClass::Decal);
    }

    #[test]
    fn names_beat_the_physics_surface_type() {
        assert_eq!(
            classify_ground(&info("INI_Asphalt_1", "CONCRETE")),
            GroundClass::Pavement(Surface::Asphalt)
        );
        assert_eq!(
            classify_ground(&info("INI_ASPH02", "CONCRETE")),
            GroundClass::Pavement(Surface::Asphalt),
            "iniBuilds abbreviates asphalt in its material names"
        );
        // Worn pavement, not dirt ground: Asobo tags these concrete and asphalt.
        assert_eq!(
            classify_ground(&info("CEMENTDIRT01", "CEMENT")),
            GroundClass::Pavement(Surface::Concrete)
        );
        assert_eq!(
            classify_ground(&info("ConcreteDirt01", "CEMENT")),
            GroundClass::Pavement(Surface::Concrete)
        );
        assert_eq!(
            classify_ground(&info("AsphaltFloor_Dirt01", "CEMENT")),
            GroundClass::Pavement(Surface::Asphalt)
        );
        assert_eq!(classify_ground(&info("MudSand", "UNDEFINED")), GroundClass::Pavement(Surface::Dirt));
        assert_eq!(classify_ground(&info("Groud_sand", "DIRT")), GroundClass::Pavement(Surface::Dirt));
        assert_eq!(
            classify_ground(&info("PaintRough01", "CEMENT")),
            GroundClass::Pavement(Surface::Concrete)
        );
        assert_eq!(classify_ground(&info("INI_Number_3", "PAINT")), GroundClass::Decal);
        assert_eq!(classify_ground(&info("INI_Dirt_TireBend", "PAINT")), GroundClass::Decal);
        assert_eq!(classify_ground(&info("INI_Dirt_Turn90", "ASPHALT")), GroundClass::Decal);
        assert_eq!(classify_ground(&info("INI_Runway_Dirt", "ASPHALT")), GroundClass::Decal);
        assert_eq!(classify_ground(&info("INI_Asphalt_1_gp_frame", "ASPHALT")), GroundClass::Decal);
        assert_eq!(classify_ground(&info("INI_Zebra", "CONCRETE")), GroundClass::Decal);
        assert_eq!(classify_ground(&info("Mystery", "UNDEFINED")), GroundClass::Unknown);
    }

    const TAXI_ASPHALT: &str = "{b008c78f-e00d-4776-9afb-3842e7c0d02f}";
    const TAXI_CONCRETE: &str = "{85d02b2b-08a1-452e-ab07-6d5ae7f52884}";

    /// A drawn taxi path as the BGL reader leaves it: its surface byte is 0,
    /// which reads as concrete, and its material is a GUID.
    fn path_of(material: Option<&str>) -> TaxiPath {
        TaxiPath {
            draw_surface: true,
            material_guid: material.map(|g| g.parse().unwrap()),
            ..Default::default()
        }
    }

    #[test]
    fn a_taxi_path_takes_its_class_and_shade_from_the_stock_material_table() {
        let mut ap = Airport {
            taxi_paths: vec![path_of(Some(TAXI_ASPHALT)), path_of(Some(TAXI_CONCRETE))],
            ..Default::default()
        };
        // This PC's catalog lacks both materials (MSFS 2024 streams its stock ones).
        let st = resolve_airport(&mut ap, &MaterialCatalog::default());
        let (asphalt, concrete) = (&ap.taxi_paths[0], &ap.taxi_paths[1]);
        assert_eq!((asphalt.surface, asphalt.brightness), (Surface::Asphalt, Some(109)));
        assert_eq!(shaded_surface_code(&asphalt.surface, asphalt.brightness), 24, "dark asphalt, not plain concrete");
        assert_eq!((concrete.surface, concrete.brightness), (Surface::Concrete, Some(144)));
        assert_eq!(shaded_surface_code(&concrete.surface, concrete.brightness), 53);
        assert_eq!(st.paths_from_stock_table, 2);
    }

    #[test]
    fn a_taxi_path_of_an_unknown_material_stays_the_plain_concrete_of_its_surface_byte() {
        let mut ap = Airport {
            taxi_paths: vec![path_of(Some("{12345678-1234-1234-1234-123456789abc}")), path_of(None)],
            ..Default::default()
        };
        let st = resolve_airport(&mut ap, &MaterialCatalog::default());
        for p in &ap.taxi_paths {
            assert_eq!((p.surface, p.brightness), (Surface::Concrete, None));
            assert_eq!(shaded_surface_code(&p.surface, p.brightness), 2);
        }
        assert_eq!(st.paths_from_stock_table, 0);
    }

    #[test]
    fn a_taxi_path_the_catalog_knows_takes_the_catalog_s_class_not_the_table_s() {
        // The same GUID as the stock Taxi_Asphalt, named by a library as concrete: the
        // catalog is the package's own word and wins.
        let mut cat = MaterialCatalog::default();
        cat.load_library_text(&format!(r#"<Library><Material Name="Pack_Concrete" Guid="{TAXI_ASPHALT}" SurfaceType="CONCRETE"/></Library>"#));
        let mut ap = Airport {
            taxi_paths: vec![path_of(Some(TAXI_ASPHALT))],
            ..Default::default()
        };
        let st = resolve_airport(&mut ap, &cat);
        assert_eq!(ap.taxi_paths[0].material_name.as_deref(), Some("Pack_Concrete"));
        assert_eq!(ap.taxi_paths[0].surface, Surface::Concrete);
        assert_eq!(ap.taxi_paths[0].brightness, None, "the catalog's material has no texture on disk");
        assert_eq!(st.paths_from_stock_table, 0);
    }

    #[test]
    fn tint_decides_between_asphalt_and_concrete_only_for_neutral_mid_grey_values() {
        assert_eq!(surface_from_tint([0x69, 0x6E, 0x72, 0xFF]), Some(Surface::Concrete));
        assert_eq!(surface_from_tint([0x42, 0x45, 0x47, 0xFF]), Some(Surface::Asphalt));
        assert_eq!(surface_from_tint([97, 16, 16, 255]), None, "saturated red is not evidence of asphalt");
        assert_eq!(surface_from_tint([255, 255, 255, 255]), None, "white/default tint is uninformative");
        assert_eq!(surface_from_tint([0, 0, 0, 255]), None, "black/default tint is uninformative");
        assert_eq!(surface_from_tint([100, 103, 105, 180]), None, "partly transparent tint is too uncertain");
        assert_eq!(surface_from_tint([0, 0, 0, 0]), None);
    }

    #[test]
    fn line_names_give_colour_and_dash() {
        let l = classify_line(&info("INI_Lines_Yellow_Dashed", "PAINT"));
        assert_eq!((l.colour, l.dashed, l.skip), (LineColour::Yellow, true, false));
        let l = classify_line(&info("INI_Lines_Dashed_White", "UNDEFINED"));
        assert_eq!((l.colour, l.dashed), (LineColour::White, true));
        let l = classify_line(&info("INI_CenterLine_Black_Dasjed", "CONCRETE"));
        assert_eq!((l.colour, l.dashed, l.bordered, l.skip), (LineColour::Yellow, true, true, false));
        let l = classify_line(&info("INI_CenterLine_Black", "CEMENT"));
        assert_eq!((l.colour, l.dashed, l.bordered, l.edge, l.skip), (LineColour::Yellow, false, true, false, false));
        let l = classify_line(&info("INI_Edge_Line_Black", "CEMENT"));
        assert_eq!((l.colour, l.bordered, l.edge, l.skip), (LineColour::Yellow, true, true, false));
        assert!(classify_line(&info("Asphalt05_BLack", "ASPHALT")).skip, "other black lines stay out");
        let red = classify_line(&info("INI_Red_Lines", "PAINT"));
        assert_eq!((red.colour, red.skip), (LineColour::Red, false), "X-Plane has red lines");
        assert!(!classify_line(&info("INI_Red_White", "PAINT")).skip);
        assert!(classify_line(&info("INI_Seam", "CONCRETE")).skip);
        assert_eq!(classify_line(&info("INI_Lines_WY", "PAINT")).colour, LineColour::Yellow);
        let c = classify_line(&info("INI_LINES_CENTERLINEC", "PAINT"));
        assert_eq!((c.colour, c.centre, c.skip), (LineColour::Yellow, true, false), "a centreline name is a centre role");
        assert!(classify_line(&info("INI_LINES_WHITE_CENTERLINE", "PAINT")).centre);
        assert!(!classify_line(&info("INI_CenterLine_Black", "CEMENT")).centre, "the bordered ones keep their kind");
        assert!(!classify_line(&info("INI_Edge_Line_White", "PAINT")).centre);
    }
}
