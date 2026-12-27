//! Model libraries: where the 3D buildings live.
//!
//! An MSFS scenery package ships its models compiled into a "modellib" BGL,
//! often close to a gigabyte. The file holds a MODEL_DATA section (0x2B) whose
//! subsection begins with an index of `GUID, u32 offset, u32 size` entries; the
//! offsets are relative to the start of that subsection's data. Each entry
//! points at a RIFF container of form `GLTF` holding:
//!
//! - `GXML`: the ModelInfo XML, giving the model's name and its LOD list,
//!   most detailed first;
//! - `GLBD`: one `GLBZ` chunk per LOD, each a `u32` inflated length followed by a
//!   Zstandard frame that inflates to a standard binary glTF (GLB v2) file.
//!
//! Placed scenery objects name their model by GUID, so this module is the bridge
//! between "put object X here" and the geometry of X. Libraries are read with
//! seeks rather than loaded whole, because several of them would not fit in
//! memory at once.

use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use super::file::{HEADER_SIZE, MAGIC1, MAGIC2};
use super::guid::Guid;

pub const SECTION_MODEL_DATA: u32 = 0x2B;
const INDEX_ENTRY_SIZE: usize = 24;
/// A real LOD inflates to a few megabytes. This only stops a corrupt length
/// field from exhausting memory.
const MAX_GLB_SIZE: usize = 512 * 1024 * 1024;

#[derive(thiserror::Error, Debug)]
pub enum ModelLibError {
    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),
    #[error("not a BGL file")]
    NotBgl,
    #[error("the file has no model data section")]
    NoModelData,
    #[error("model {0} is not in this library")]
    UnknownModel(Guid),
    #[error("malformed model container: {0}")]
    Malformed(String),
    #[error("could not decompress LOD: {0}")]
    Decompress(String),
}

/// Where one model's container sits in the library file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IndexEntry {
    pub guid: Guid,
    pub offset: u64,
    pub size: u32,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Lod {
    /// The source glTF file name the LOD was built from.
    pub file: String,
    /// Screen-size threshold below which MSFS switches to the next LOD;
    /// `None` when the ModelInfo gives none.
    pub min_size: Option<f32>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct ModelInfo {
    pub guid: Option<Guid>,
    pub name: String,
    pub lods: Vec<Lod>,
    /// The names of the animations MSFS plays by itself (see
    /// [`autoplay_names`]), in the order the XML gives them.
    pub autoplay: Vec<String>,
    /// The drives of the behaviour code that reads the simulation time (see
    /// [`crate::bgl::behavior::clock_drives`]); `None` for a model without.
    /// [`parse_model_info`] leaves it `None`: it reads no files.
    pub clock: Option<crate::bgl::behavior::ClockDrives>,
    /// Why behaviour code that reads the clock was left alone, when it was.
    pub clock_note: Option<String>,
}

/// One model's container, borrowed from its bytes.
#[derive(Debug, Clone)]
pub struct ModelBlob<'a> {
    pub xml: Option<&'a str>,
    /// Each LOD chunk as `(chunk id, body)`, in file order (most detailed first).
    pub lods: Vec<([u8; 4], &'a [u8])>,
}

fn le32(b: &[u8], at: usize) -> Option<u32> {
    b.get(at..at.checked_add(4)?)
        .map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

/// Walk RIFF-style chunks (`4cc`, `u32 size`, body padded to an even length),
/// stopping cleanly at the first chunk that would run past the buffer.
fn chunks(buf: &[u8]) -> Vec<([u8; 4], &[u8])> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    while pos + 8 <= buf.len() {
        let id = [buf[pos], buf[pos + 1], buf[pos + 2], buf[pos + 3]];
        let Some(size) = le32(buf, pos + 4).map(|s| s as usize) else {
            break;
        };
        let start = pos + 8;
        let end = match start.checked_add(size) {
            Some(e) if e <= buf.len() => e,
            _ => break,
        };
        out.push((id, &buf[start..end]));
        pos = end + (size & 1);
    }
    out
}

fn trim_nul(b: &[u8]) -> &[u8] {
    let end = b.iter().rposition(|&c| c != 0).map_or(0, |p| p + 1);
    &b[..end]
}

/// Split a model container into its XML and LOD chunks.
pub fn parse_model_blob(blob: &[u8]) -> Result<ModelBlob<'_>, ModelLibError> {
    if blob.len() < 12 || &blob[0..4] != b"RIFF" {
        return Err(ModelLibError::Malformed("missing RIFF header".into()));
    }
    if &blob[8..12] != b"GLTF" {
        return Err(ModelLibError::Malformed(format!(
            "unexpected RIFF form {:?}",
            String::from_utf8_lossy(&blob[8..12])
        )));
    }
    let declared = le32(blob, 4).unwrap_or(0) as usize;
    let body_end = 8usize.saturating_add(declared).min(blob.len());
    let mut xml = None;
    let mut lods = Vec::new();
    for (id, body) in chunks(&blob[12..body_end]) {
        match &id {
            b"GXML" => xml = std::str::from_utf8(trim_nul(body)).ok(),
            b"GLBD" => lods.extend(chunks(body)),
            _ => {}
        }
    }
    Ok(ModelBlob { xml, lods })
}

/// Turn one LOD chunk into the bytes of a GLB file.
pub fn decode_lod(id: &[u8; 4], body: &[u8]) -> Result<Vec<u8>, ModelLibError> {
    if id == b"GLBZ" {
        let declared = le32(body, 0).ok_or_else(|| ModelLibError::Decompress("GLBZ chunk too short".into()))? as usize;
        if declared > MAX_GLB_SIZE {
            return Err(ModelLibError::Decompress(format!(
                "declared size {declared} is implausibly large"
            )));
        }
        let mut decoder = ruzstd::decoding::StreamingDecoder::new(&body[4..])
            .map_err(|e| ModelLibError::Decompress(e.to_string()))?;
        let mut out = Vec::with_capacity(declared);
        // Read one byte beyond the declared size so an over-long stream is caught.
        (&mut decoder)
            .take(declared as u64 + 1)
            .read_to_end(&mut out)
            .map_err(|e| ModelLibError::Decompress(e.to_string()))?;
        if out.len() != declared {
            return Err(ModelLibError::Decompress(format!(
                "inflated to {} bytes but the header said {declared}",
                out.len()
            )));
        }
        return Ok(out);
    }
    // An uncompressed GLB under any chunk id is usable as it stands.
    if body.starts_with(b"glTF") {
        return Ok(body.to_vec());
    }
    Err(ModelLibError::Malformed(format!(
        "unknown LOD chunk {:?}",
        String::from_utf8_lossy(id)
    )))
}

/// The names of the animations a ModelInfo XML has MSFS play by itself: an
/// `<Animation>` whose `typeParam` holds `autoplay` and whose `type` is
/// `Standard` or not given, in any letter case; each name once.
///
/// The tags are read as plain text, not by an XML parser: the XML of many
/// models is not well-formed (two root elements, a doubled attribute), and
/// MSFS reads them all the same.
pub fn autoplay_names(xml: &str) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    let mut rest = xml;
    while let Some(at) = rest.find("<Animation") {
        let after = &rest[at + "<Animation".len()..];
        rest = after;
        // `<Animations>` and other longer tag names are not animations.
        if !after.starts_with(|c: char| c.is_whitespace() || c == '/' || c == '>') {
            continue;
        }
        let tag = &after[..after.find('>').unwrap_or(after.len())];
        let attrs = tag_attributes(tag);
        let get = |name: &str| attrs.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| *v);
        let playing = get("typeParam").is_some_and(|p| p.to_ascii_lowercase().contains("autoplay"))
            && get("type").is_none_or(|t| t.trim().eq_ignore_ascii_case("standard"));
        if let Some(name) = get("name").filter(|_| playing) {
            if !names.iter().any(|n| n == name) {
                names.push(name.to_string());
            }
        }
    }
    names
}

/// The `name="value"` (or `'value'`) pairs of a tag's text, in order.
fn tag_attributes(tag: &str) -> Vec<(&str, &str)> {
    let mut out = Vec::new();
    let mut rest = tag;
    while let Some(eq) = rest.find('=') {
        let name = rest[..eq].trim().rsplit(|c: char| c.is_whitespace()).next().unwrap_or("");
        let value = rest[eq + 1..].trim_start();
        let Some(quote) = value.chars().next().filter(|&q| q == '"' || q == '\'') else {
            rest = &rest[eq + 1..];
            continue;
        };
        let inner = &value[1..];
        let end = inner.find(quote).unwrap_or(inner.len());
        out.push((name, &inner[..end]));
        rest = inner.get(end + 1..).unwrap_or("");
    }
    out
}

/// Read the name and LOD list out of the ModelInfo XML, and the animations
/// MSFS plays by itself (those also when the XML is not well-formed).
pub fn parse_model_info(xml: &str) -> ModelInfo {
    let mut info = ModelInfo {
        autoplay: autoplay_names(xml),
        ..Default::default()
    };
    let Ok(doc) = roxmltree::Document::parse(xml) else {
        return info;
    };
    for node in doc.descendants() {
        match node.tag_name().name() {
            "ModelInfo" => {
                info.name = node.attribute("name").unwrap_or_default().to_string();
                info.guid = node.attribute("guid").and_then(|g| g.parse().ok());
            }
            "LOD" => info.lods.push(Lod {
                file: node.attribute("ModelFile").unwrap_or_default().to_string(),
                // Both spellings occur: Tuwaiq Designs' OBBI writes minSize.
                min_size: node
                    .attribute("minSize")
                    .or_else(|| node.attribute("MinSize"))
                    .and_then(|v| v.trim().parse().ok()),
            }),
            _ => {}
        }
    }
    info
}

/// The ModelInfo XML of the container `entry` in the open library `f`,
/// walking the container's chunk heads (see [`parse_model_blob`]) and
/// reading the `GXML` body alone.
fn read_xml_chunk(f: &mut File, entry: &IndexEntry) -> Result<Option<String>, ModelLibError> {
    let mut head = [0u8; 12];
    f.seek(SeekFrom::Start(entry.offset))?;
    f.read_exact(&mut head)?;
    if &head[0..4] != b"RIFF" || &head[8..12] != b"GLTF" {
        return Err(ModelLibError::Malformed("missing RIFF GLTF header".into()));
    }
    let declared = le32(&head, 4).unwrap_or(0) as u64;
    let end = 8u64.saturating_add(declared).min(entry.size as u64);
    let mut pos = 12u64;
    while pos + 8 <= end {
        let mut chunk = [0u8; 8];
        f.seek(SeekFrom::Start(entry.offset + pos))?;
        f.read_exact(&mut chunk)?;
        let size = le32(&chunk, 4).unwrap_or(0) as u64;
        if pos + 8 + size > end {
            break;
        }
        if &chunk[0..4] == b"GXML" {
            let mut body = vec![0u8; size as usize];
            f.read_exact(&mut body)?;
            return Ok(std::str::from_utf8(trim_nul(&body)).ok().map(str::to_string));
        }
        pos += 8 + size + (size & 1);
    }
    Ok(None)
}

/// An open model library file, or a SimObject's model folder read as a
/// library of one model (see [`ModelLibrary::folder`]).
#[derive(Debug)]
pub struct ModelLibrary {
    /// The library file, or the model folder.
    path: PathBuf,
    entries: HashMap<Guid, IndexEntry>,
    order: Vec<Guid>,
    folder: Option<FolderModel>,
}

/// The one model of a SimObject model folder (see [`ModelLibrary::folder`]).
#[derive(Debug)]
struct FolderModel {
    guid: Guid,
    /// Its ModelInfo XML.
    xml: String,
    name: String,
    /// The folders its textures are looked up in, the first that holds a
    /// texture first.
    texture_dirs: Vec<PathBuf>,
    /// Its behaviour clock, read once in [`ModelLibrary::folder`].
    clock: Option<crate::bgl::behavior::ClockDrives>,
    clock_note: Option<String>,
}

/// The behaviour clock of a model XML as `(drives, note)`; `home` is the
/// folder its includes are read from.
fn read_clock(xml: &str, home: Option<&Path>) -> (Option<crate::bgl::behavior::ClockDrives>, Option<String>) {
    match crate::bgl::behavior::clock_drives(xml.trim_start_matches('\u{feff}'), home) {
        Ok(drives) => (drives, None),
        Err(why) if why.starts_with("behaviour clock not written") => (None, Some(why)),
        Err(why) => (None, Some(format!("behaviour clock not written: {why}"))),
    }
}

impl ModelLibrary {
    /// Read the model index. Only the headers and the index are read here.
    pub fn open(path: &Path) -> Result<Self, ModelLibError> {
        let mut f = File::open(path)?;
        let file_len = f.metadata()?.len();
        let mut head = [0u8; HEADER_SIZE];
        f.read_exact(&mut head).map_err(|_| ModelLibError::NotBgl)?;
        if le32(&head, 0) != Some(MAGIC1) || le32(&head, 16) != Some(MAGIC2) {
            return Err(ModelLibError::NotBgl);
        }
        let count = le32(&head, 0x14).unwrap_or(0) as usize;
        if count > 4096 {
            return Err(ModelLibError::Malformed(format!("{count} sections")));
        }
        let mut table = vec![0u8; count * 20];
        f.read_exact(&mut table)?;

        let mut entries = HashMap::new();
        let mut order = Vec::new();
        for t in table.chunks_exact(20) {
            if le32(t, 0) != Some(SECTION_MODEL_DATA) {
                continue;
            }
            let flag = le32(t, 4).unwrap_or(0);
            let sub_count = le32(t, 8).unwrap_or(0) as usize;
            let sub_offset = le32(t, 12).unwrap_or(0) as u64;
            let sub_size = if flag & 0x10000 != 0 { 20 } else { 16 };
            if sub_count > 65_536 || sub_offset + (sub_count * sub_size) as u64 > file_len {
                return Err(ModelLibError::Malformed("model section table out of range".into()));
            }
            let mut subs = vec![0u8; sub_count * sub_size];
            f.seek(SeekFrom::Start(sub_offset))?;
            f.read_exact(&mut subs)?;
            for s in subs.chunks_exact(sub_size) {
                let records = le32(s, 4).unwrap_or(0) as u64;
                let data_offset = le32(s, 8).unwrap_or(0) as u64;
                if data_offset + records * INDEX_ENTRY_SIZE as u64 > file_len {
                    return Err(ModelLibError::Malformed("model index out of range".into()));
                }
                let mut index = vec![0u8; records as usize * INDEX_ENTRY_SIZE];
                f.seek(SeekFrom::Start(data_offset))?;
                f.read_exact(&mut index)?;
                for e in index.chunks_exact(INDEX_ENTRY_SIZE) {
                    let Some(guid) = Guid::from_slice(e) else { continue };
                    let offset = data_offset + le32(e, 16).unwrap_or(0) as u64;
                    let size = le32(e, 20).unwrap_or(0);
                    // Skip entries that point outside the file rather than failing
                    // the whole library over one bad record.
                    if size == 0 || offset + size as u64 > file_len {
                        continue;
                    }
                    if entries.insert(guid, IndexEntry { guid, offset, size }).is_none() {
                        order.push(guid);
                    }
                }
            }
        }
        if entries.is_empty() {
            return Err(ModelLibError::NoModelData);
        }
        Ok(ModelLibrary {
            path: path.to_path_buf(),
            entries,
            order,
            folder: None,
        })
    }

    /// The model of a SimObject model folder as a library holding it alone,
    /// under `guid`: `xml` is the ModelInfo XML its model.cfg names, `dir`
    /// the folder that XML lies in, `name` the name it is converted under,
    /// and `texture_dirs` the folders its textures are found in, searched
    /// in order. Its levels are the XML's whose files are in `dir`, each a
    /// `.gltf` with its `.bin` (or a `.glb`), given as GLB bytes.
    pub fn folder(guid: Guid, dir: &Path, xml: String, name: String, texture_dirs: Vec<PathBuf>) -> ModelLibrary {
        let (clock, clock_note) = read_clock(&xml, Some(dir));
        ModelLibrary {
            path: dir.to_path_buf(),
            entries: HashMap::new(),
            order: vec![guid],
            folder: Some(FolderModel { guid, xml, name, texture_dirs, clock, clock_note }),
        }
    }

    /// The library file, or the model folder of a folder library.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The folders the textures of the library's models are found in, in
    /// the order they are searched: the `texture` folder beside a library
    /// file; a folder library's own list.
    pub fn texture_dirs(&self) -> Vec<PathBuf> {
        match &self.folder {
            Some(f) => f.texture_dirs.clone(),
            None => self.path.parent().map(|home| home.join("texture")).into_iter().collect(),
        }
    }

    pub fn len(&self) -> usize {
        self.order.len()
    }

    pub fn is_empty(&self) -> bool {
        self.order.is_empty()
    }

    pub fn contains(&self, guid: &Guid) -> bool {
        self.entries.contains_key(guid) || self.folder.as_ref().is_some_and(|f| f.guid == *guid)
    }

    /// The folder model `guid`, when this is its folder library.
    fn folder_model(&self, guid: &Guid) -> Option<Result<&FolderModel, ModelLibError>> {
        let f = self.folder.as_ref()?;
        Some(if f.guid == *guid { Ok(f) } else { Err(ModelLibError::UnknownModel(*guid)) })
    }

    /// A folder model's info: its XML's LOD list, those levels whose files
    /// are in the folder, under its own GUID and name.
    fn folder_info(&self, f: &FolderModel) -> ModelInfo {
        let mut info = parse_model_info(f.xml.trim_start_matches('\u{feff}'));
        info.guid = Some(f.guid);
        info.name = f.name.clone();
        info.clock = f.clock.clone();
        info.clock_note = f.clock_note.clone();
        info.lods.retain(|l| !l.file.is_empty() && self.path.join(&l.file).is_file());
        info
    }

    /// Model GUIDs in the order the library lists them.
    pub fn guids(&self) -> &[Guid] {
        &self.order
    }

    fn entry(&self, guid: &Guid) -> Result<&IndexEntry, ModelLibError> {
        self.entries.get(guid).ok_or(ModelLibError::UnknownModel(*guid))
    }

    fn read_blob(&self, entry: &IndexEntry) -> Result<Vec<u8>, ModelLibError> {
        let mut f = File::open(&self.path)?;
        f.seek(SeekFrom::Start(entry.offset))?;
        let mut blob = vec![0u8; entry.size as usize];
        f.read_exact(&mut blob)?;
        Ok(blob)
    }

    /// The model's name and LOD list.
    pub fn info(&self, guid: &Guid) -> Result<ModelInfo, ModelLibError> {
        if let Some(f) = self.folder_model(guid) {
            return Ok(self.folder_info(f?));
        }
        let blob = self.read_blob(self.entry(guid)?)?;
        let parsed = parse_model_blob(&blob)?;
        let mut info = parsed.xml.map(parse_model_info).unwrap_or_default();
        if let Some(xml) = parsed.xml {
            (info.clock, info.clock_note) = read_clock(xml, None);
        }
        if info.guid.is_none() {
            info.guid = Some(*guid);
        }
        // Keep the LOD list the same length as the geometry actually present.
        info.lods.resize(parsed.lods.len(), Lod::default());
        Ok(info)
    }

    /// Every model's name, in the library's order; empty for a model whose
    /// XML gives none or cannot be read. Only each container's chunk heads
    /// and its XML are read, not its levels of detail: a package's libraries
    /// run to gigabytes.
    pub fn names(&self) -> Vec<(Guid, String)> {
        if let Some(f) = &self.folder {
            return vec![(f.guid, f.name.clone())];
        }
        let Ok(mut f) = File::open(&self.path) else {
            return self.order.iter().map(|g| (*g, String::new())).collect();
        };
        self.order
            .iter()
            .map(|g| {
                let xml = self.entries.get(g).and_then(|e| read_xml_chunk(&mut f, e).ok().flatten());
                (*g, xml.map(|x| parse_model_info(&x).name).unwrap_or_default())
            })
            .collect()
    }

    /// The model's ModelInfo XML, when it has one.
    pub fn xml(&self, guid: &Guid) -> Result<Option<String>, ModelLibError> {
        if let Some(f) = self.folder_model(guid) {
            return Ok(Some(f?.xml.clone()));
        }
        let blob = self.read_blob(self.entry(guid)?)?;
        Ok(parse_model_blob(&blob)?.xml.map(str::to_string))
    }

    /// The GLB bytes of one LOD, 0 being the most detailed.
    pub fn load_lod(&self, guid: &Guid, lod: usize) -> Result<Vec<u8>, ModelLibError> {
        if let Some(f) = self.folder_model(guid) {
            let info = self.folder_info(f?);
            let file = &info
                .lods
                .get(lod)
                .ok_or_else(|| ModelLibError::Malformed(format!("model {guid} has no LOD {lod}")))?
                .file;
            let bytes = std::fs::read(self.path.join(file))?;
            if bytes.starts_with(b"glTF") {
                return Ok(bytes);
            }
            return crate::jetways::gltf_to_glb(&bytes, &self.path).map_err(|e| ModelLibError::Malformed(format!("{file}: {e}")));
        }
        let blob = self.read_blob(self.entry(guid)?)?;
        let parsed = parse_model_blob(&blob)?;
        let (id, body) = parsed
            .lods
            .get(lod)
            .ok_or_else(|| ModelLibError::Malformed(format!("model {guid} has no LOD {lod}")))?;
        decode_lod(id, body)
    }
}

/// Every model library in a package, searched together.
#[derive(Debug, Default)]
pub struct ModelCatalog {
    libraries: Vec<ModelLibrary>,
    by_guid: HashMap<Guid, usize>,
}

impl ModelCatalog {
    /// Add a library. A model defined in more than one keeps its first definition.
    pub fn add(&mut self, lib: ModelLibrary) {
        let idx = self.libraries.len();
        for g in lib.guids() {
            self.by_guid.entry(*g).or_insert(idx);
        }
        self.libraries.push(lib);
    }

    pub fn find(&self, guid: &Guid) -> Option<&ModelLibrary> {
        self.by_guid.get(guid).map(|&i| &self.libraries[i])
    }

    pub fn len(&self) -> usize {
        self.by_guid.len()
    }

    pub fn is_empty(&self) -> bool {
        self.by_guid.is_empty()
    }

    pub fn libraries(&self) -> &[ModelLibrary] {
        &self.libraries
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A Zstandard frame holding `payload` as one raw (stored) block. Built by
    /// hand so the tests need no encoder.
    fn raw_zstd_frame(payload: &[u8]) -> Vec<u8> {
        assert!(payload.len() <= 255, "test helper uses a one-byte content size");
        let mut out = vec![0x28, 0xB5, 0x2F, 0xFD];
        out.push(0x20); // single segment, one-byte frame content size, no checksum
        out.push(payload.len() as u8);
        let header = 1u32 | ((payload.len() as u32) << 3); // last block, raw type
        out.extend_from_slice(&header.to_le_bytes()[..3]);
        out.extend_from_slice(payload);
        out
    }

    fn chunk(id: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut out = id.to_vec();
        out.extend_from_slice(&(body.len() as u32).to_le_bytes());
        out.extend_from_slice(body);
        if body.len() % 2 == 1 {
            out.push(0);
        }
        out
    }

    fn fake_glb(tag: u8) -> Vec<u8> {
        let mut g = b"glTF".to_vec();
        g.extend_from_slice(&2u32.to_le_bytes());
        g.extend_from_slice(&16u32.to_le_bytes());
        g.extend_from_slice(&[tag; 4]);
        g
    }

    fn glbz(glb: &[u8]) -> Vec<u8> {
        let mut body = (glb.len() as u32).to_le_bytes().to_vec();
        body.extend_from_slice(&raw_zstd_frame(glb));
        chunk(b"GLBZ", &body)
    }

    fn model_blob(name: &str, guid: &str, lods: &[Vec<u8>]) -> Vec<u8> {
        let xml = format!(
            "<ModelInfo guid=\"{guid}\" version=\"1.1\" name=\"{name}\"><LODS>{}</LODS></ModelInfo>\0\0",
            (0..lods.len())
                .map(|i| format!("<LOD ModelFile=\"{name}_LOD{i}.gltf\" MinSize=\"{}\"/>", 3 - i))
                .collect::<String>()
        );
        let mut glbd = Vec::new();
        for l in lods {
            glbd.extend_from_slice(&glbz(l));
        }
        let mut form = b"GLTF".to_vec();
        form.extend_from_slice(&chunk(b"GXML", xml.as_bytes()));
        form.extend_from_slice(&chunk(b"GLBD", &glbd));
        chunk(b"RIFF", &form)
    }

    const GUID_TEXT: &str = "{f9ce0800-4f38-4d70-a87a-38bc99899e0b}";

    #[test]
    fn parses_a_container_and_inflates_each_lod() {
        let blob = model_blob("OMDB_GATE_B12", GUID_TEXT, &[fake_glb(1), fake_glb(2)]);
        let parsed = parse_model_blob(&blob).unwrap();
        assert_eq!(parsed.lods.len(), 2);
        let info = parse_model_info(parsed.xml.unwrap());
        assert_eq!(info.name, "OMDB_GATE_B12");
        assert_eq!(info.guid, Some(GUID_TEXT.parse().unwrap()));
        assert_eq!(info.lods.len(), 2);
        assert_eq!(info.lods[1].file, "OMDB_GATE_B12_LOD1.gltf");
        let (id, body) = &parsed.lods[1];
        assert_eq!(decode_lod(id, body).unwrap(), fake_glb(2));
    }

    #[test]
    fn min_size_is_read_in_either_spelling() {
        // Tuwaiq Designs' OBBI writes minSize, other packages MinSize; a LOD
        // with neither has none.
        let info = parse_model_info(
            r#"<ModelInfo name="X"><LODS><LOD minSize="240" ModelFile="a.gltf"/><LOD MinSize="120" ModelFile="b.gltf"/><LOD ModelFile="c.gltf"/></LODS></ModelInfo>"#,
        );
        let sizes: Vec<Option<f32>> = info.lods.iter().map(|l| l.min_size).collect();
        assert_eq!(sizes, [Some(240.0), Some(120.0), None]);
        assert_eq!(Lod::default().min_size, None, "a LOD the XML does not list");
    }

    const SPIN: &str = r#"<ModelInfo guid="{f9ce0800-4f38-4d70-a87a-38bc99899e0b}" name="R"><LODS><LOD ModelFile="r.gltf"/></LODS><Animation name="Spin" guid="a" type="Standard" typeParam="Autoplay"/></ModelInfo>"#;

    #[test]
    fn a_standard_autoplay_animation_is_self_playing() {
        assert_eq!(parse_model_info(SPIN).autoplay, ["Spin"]);
    }

    #[test]
    fn letter_case_and_extra_words_do_not_matter() {
        let xml = r#"<ModelInfo name="R"><Animation name="A" guid="a" type="Standard" typeParam="AutoPlay,Random"/><Animation name="B" guid="b" typeparam="AUTOPLAY"/></ModelInfo>"#;
        assert_eq!(parse_model_info(xml).autoplay, ["A", "B"]);
    }

    #[test]
    fn a_sim_animation_is_not_self_playing() {
        let xml = r#"<ModelInfo name="R"><Animation name="Spin" guid="a" type="Sim" typeParam="AutoPlay"/></ModelInfo>"#;
        assert!(parse_model_info(xml).autoplay.is_empty());
    }

    #[test]
    fn an_animation_without_autoplay_is_not_self_playing() {
        let xml = r#"<ModelInfo name="R"><Animation name="Spin" guid="a" type="Standard" typeParam="Random"/></ModelInfo>"#;
        assert!(parse_model_info(xml).autoplay.is_empty());
    }

    #[test]
    fn names_are_found_in_xml_with_two_roots() {
        let xml = format!("{SPIN}<ModelBehaviors></ModelBehaviors>");
        assert!(roxmltree::Document::parse(&xml).is_err(), "not well-formed");
        assert_eq!(parse_model_info(&xml).autoplay, ["Spin"]);
    }

    #[test]
    fn a_name_is_listed_once() {
        let xml = r#"<ModelInfo name="R"><Animations><Animation name="Spin" typeParam="AutoPlay"/><Animation name="Spin" typeParam="AutoPlay"></Animation></Animations></ModelInfo>"#;
        assert_eq!(parse_model_info(xml).autoplay, ["Spin"]);
    }

    #[test]
    fn nul_padded_xml_is_trimmed() {
        let blob = model_blob("X", GUID_TEXT, &[fake_glb(0)]);
        let parsed = parse_model_blob(&blob).unwrap();
        assert!(!parsed.xml.unwrap().ends_with('\0'));
    }

    #[test]
    fn a_length_mismatch_is_an_error() {
        let glb = fake_glb(7);
        let mut body = ((glb.len() + 3) as u32).to_le_bytes().to_vec();
        body.extend_from_slice(&raw_zstd_frame(&glb));
        assert!(matches!(decode_lod(b"GLBZ", &body), Err(ModelLibError::Decompress(_))));
    }

    #[test]
    fn garbage_is_rejected_not_panicked_on() {
        assert!(parse_model_blob(b"not a riff").is_err());
        assert!(parse_model_blob(b"RIFF\x04\x00\x00\x00WAVE").is_err());
        assert!(decode_lod(b"GLBZ", &[1, 2]).is_err());
        assert!(decode_lod(b"GLBZ", &[4, 0, 0, 0, 0xFF, 0xFF, 0xFF, 0xFF]).is_err());
        assert!(decode_lod(b"ABCD", b"nonsense").is_err());
        // A container whose chunk sizes overrun the buffer yields no LODs.
        let mut blob = model_blob("X", GUID_TEXT, &[fake_glb(0)]);
        blob.truncate(blob.len() - 5);
        assert!(parse_model_blob(&blob).unwrap().lods.is_empty());
    }

    #[test]
    fn uncompressed_glb_passes_through() {
        let glb = fake_glb(9);
        assert_eq!(decode_lod(b"GLB\0", &glb).unwrap(), glb);
    }

    /// Write a minimal library file: header, one MODEL_DATA section, one
    /// subsection whose data is the index followed by the model containers.
    fn write_library(models: &[(Guid, Vec<u8>)]) -> tempfile::NamedTempFile {
        let section_table = HEADER_SIZE;
        let sub_table = section_table + 20;
        let data = sub_table + 16;
        let index_len = models.len() * INDEX_ENTRY_SIZE;
        let mut index = Vec::new();
        let mut blobs = Vec::new();
        for (g, blob) in models {
            index.extend_from_slice(&g.0);
            index.extend_from_slice(&((index_len + blobs.len()) as u32).to_le_bytes());
            index.extend_from_slice(&(blob.len() as u32).to_le_bytes());
            blobs.extend_from_slice(blob);
        }
        let mut out = Vec::new();
        out.extend_from_slice(&MAGIC1.to_le_bytes());
        out.extend_from_slice(&(HEADER_SIZE as u32).to_le_bytes());
        out.extend_from_slice(&[0u8; 8]);
        out.extend_from_slice(&MAGIC2.to_le_bytes());
        out.extend_from_slice(&1u32.to_le_bytes());
        out.extend_from_slice(&[0u8; 32]);
        for v in [SECTION_MODEL_DATA, 0, 1, sub_table as u32, 16] {
            out.extend_from_slice(&v.to_le_bytes());
        }
        for v in [0u32, models.len() as u32, data as u32, (index_len + blobs.len()) as u32] {
            out.extend_from_slice(&v.to_le_bytes());
        }
        out.extend_from_slice(&index);
        out.extend_from_slice(&blobs);
        let mut file = tempfile::NamedTempFile::new().unwrap();
        std::io::Write::write_all(&mut file, &out).unwrap();
        file
    }

    #[test]
    fn opens_a_library_file_and_loads_by_guid() {
        let a: Guid = GUID_TEXT.parse().unwrap();
        let b: Guid = "{380f3e00-532b-4533-b6de-513aa4606794}".parse().unwrap();
        let file = write_library(&[
            (a, model_blob("GATE_B12", GUID_TEXT, &[fake_glb(1), fake_glb(2)])),
            (
                b,
                model_blob("GATE_G11", "{380f3e00-532b-4533-b6de-513aa4606794}", &[fake_glb(3)]),
            ),
        ]);
        let lib = ModelLibrary::open(file.path()).unwrap();
        assert_eq!(lib.len(), 2);
        assert_eq!(lib.guids(), &[a, b]);
        assert_eq!(lib.info(&b).unwrap().name, "GATE_G11");
        assert_eq!(lib.load_lod(&a, 1).unwrap(), fake_glb(2));
        assert_eq!(lib.load_lod(&b, 0).unwrap(), fake_glb(3));
        assert!(matches!(lib.load_lod(&b, 5), Err(ModelLibError::Malformed(_))));
        assert!(matches!(lib.info(&Guid::NIL), Err(ModelLibError::UnknownModel(_))));

        let mut catalog = ModelCatalog::default();
        catalog.add(lib);
        assert!(catalog.find(&a).is_some());
        assert!(catalog.find(&Guid::NIL).is_none());
        assert_eq!(catalog.len(), 2);
    }

    #[test]
    fn names_are_read_from_each_models_xml_alone() {
        // A model with an odd-length XML (padded chunk) and one without XML.
        let a: Guid = GUID_TEXT.parse().unwrap();
        let b: Guid = "{380f3e00-532b-4533-b6de-513aa4606794}".parse().unwrap();
        let c: Guid = "{12e032be-489a-462a-8762-0bec7be40236}".parse().unwrap();
        let mut bare = b"GLTF".to_vec();
        bare.extend_from_slice(&chunk(b"GLBD", &glbz(&fake_glb(4))));
        let file = write_library(&[
            (a, model_blob("GATE_B12x", GUID_TEXT, &[fake_glb(1), fake_glb(2)])),
            (b, model_blob("egll-ident-double-vdgs-base", "{380f3e00-532b-4533-b6de-513aa4606794}", &[fake_glb(3)])),
            (c, chunk(b"RIFF", &bare)),
        ]);
        let lib = ModelLibrary::open(file.path()).unwrap();
        let names = lib.names();
        assert_eq!(
            names,
            vec![(a, "GATE_B12x".to_string()), (b, "egll-ident-double-vdgs-base".to_string()), (c, String::new())]
        );
        for (g, n) in &names {
            assert_eq!(&lib.info(g).unwrap().name, n, "the same name as the whole container gives");
        }
    }

    #[test]
    fn a_file_without_models_is_reported() {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        std::io::Write::write_all(&mut file, b"definitely not a bgl file at all, just text").unwrap();
        assert!(matches!(ModelLibrary::open(file.path()), Err(ModelLibError::NotBgl)));
    }

    fn folder_lib(xml: &str, dir: &Path) -> ModelLibrary {
        ModelLibrary::folder(GUID_TEXT.parse().unwrap(), dir, xml.to_string(), "M".into(), Vec::new())
    }

    const INLINE_CLOCK: &str = r#"<ModelInfo><Behaviors><Template Name="T"><Component ID="c" Node="lens"><UseTemplate Name="ASOBO_GT_Update"><UPDATE_CODE>(E:SIMULATION TIME, seconds) 2 % 1 &lt; (&gt;I:a)</UPDATE_CODE></UseTemplate><UseTemplate Name="ASOBO_GT_Material_Emissive_Code"><EMISSIVE_CODE>(I:a)</EMISSIVE_CODE></UseTemplate></Component></Template><UseTemplate Name="T"/></Behaviors></ModelInfo>"#;

    #[test]
    fn folder_model_carries_the_clock_from_its_include() {
        let (_tmp, home) = crate::bgl::behavior::tests::pair();
        let lib = folder_lib(crate::bgl::behavior::tests::MODEL, &home);
        let info = lib.info(&GUID_TEXT.parse().unwrap()).unwrap();
        let clock = info.clock.expect("drives");
        assert!((clock.period_s - 1.3).abs() < 1e-4, "{}", clock.period_s);
        assert!(info.clock_note.is_none());
    }

    #[test]
    fn folder_model_with_an_inline_template_has_drives() {
        let dir = tempfile::tempdir().unwrap();
        let lib = folder_lib(INLINE_CLOCK, dir.path());
        let info = lib.info(&GUID_TEXT.parse().unwrap()).unwrap();
        let clock = info.clock.expect("drives");
        assert!((clock.period_s - 2.0).abs() < 1e-4);
        assert_eq!(clock.hides.len(), 1);
    }

    #[test]
    fn folder_model_with_a_missing_include_has_no_clock() {
        // The include is skipped, and without it the XML has no clock code.
        let dir = tempfile::tempdir().unwrap();
        let lib = folder_lib(crate::bgl::behavior::tests::MODEL, dir.path());
        let info = lib.info(&GUID_TEXT.parse().unwrap()).unwrap();
        assert!(info.clock.is_none());
    }

    #[test]
    fn folder_model_with_an_unfit_clock_gets_a_note() {
        let dir = tempfile::tempdir().unwrap();
        let xml = INLINE_CLOCK.replace("(E:SIMULATION TIME, seconds)", "(A:TITLE, string)");
        let lib = folder_lib(&xml, dir.path());
        let info = lib.info(&GUID_TEXT.parse().unwrap()).unwrap();
        assert!(info.clock.is_none());
        let note = info.clock_note.expect("note");
        assert!(note.starts_with("behaviour clock not written: "), "{note}");
        assert!(note.contains("A:TITLE"), "{note}");
    }

    #[test]
    fn parse_model_info_reads_no_clock() {
        let info = parse_model_info(INLINE_CLOCK);
        assert!(info.clock.is_none() && info.clock_note.is_none());
    }

    /// Run against a real library: `MSFS2XP_MODELLIB=<path to a modellib .BGL>`.
    #[test]
    #[ignore]
    fn real_library_inflates_every_lod0() {
        let Ok(path) = std::env::var("MSFS2XP_MODELLIB") else {
            return;
        };
        let lib = ModelLibrary::open(Path::new(&path)).unwrap();
        let mut ok = 0;
        for g in lib.guids() {
            let glb = lib.load_lod(g, 0).unwrap_or_else(|e| panic!("{g}: {e}"));
            assert!(glb.starts_with(b"glTF"), "{g} did not inflate to a GLB");
            ok += 1;
        }
        eprintln!("inflated LOD0 of {ok} models from {path}");
    }
}
