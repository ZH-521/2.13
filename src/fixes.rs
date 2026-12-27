//! Texture fixes chosen by hand: flips and hidden textures, remembered per
//! pack in `msfs2xp-fixes.json`.
//!
//! A fix is keyed by the texture's name up to its first dot, lower-cased, so
//! the same entry matches the MSFS source (`ROOF_ALBD.PNG.KTX2`) and the
//! converted file (`ROOF_ALBD.dds`), and the converter's opaque, faded and
//! glass copies of it (`ROOF_ALBD_opaque.dds`, `ROOF_ALBD_op3.png`,
//! `ROOF_ALBD_glass50.png`) too. The converter applies the file while it
//! writes a pack, and [`apply_to_pack`] applies one fix to a pack already on
//! disk. The file sits at the pack root, which a re-conversion leaves alone.

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::texture;

/// Name of the fixes file at the root of a pack.
pub const FILE_NAME: &str = "msfs2xp-fixes.json";

/// What the converter adds to a texture's name for the copy it makes opaque
/// when the texture is also used with its alpha (`ROOF.dds`, `ROOF_opaque.dds`).
pub const OPAQUE_COPY_SUFFIX: &str = "_opaque";

/// What the converter adds to a texture's name, followed by the glass
/// opacity in percent, for its alpha-only blended-glass copy
/// (`GLASS.dds`, `GLASS_glass50.png`; see [`glass_copy_suffix`]).
pub const GLASS_COPY_SUFFIX: &str = "_glass";

/// The suffix of the glass copy at a glass opacity in percent (`_glass50`).
pub fn glass_copy_suffix(opacity: u8) -> String {
    format!("{GLASS_COPY_SUFFIX}{opacity}")
}

/// What the converter adds to the name of a scenery night texture, followed
/// by the material's emissive factor as 8-bit hex (`RRGGBB`, `ffffff` for
/// none), for the copy it draws with that factor and dimmed to X-Plane's
/// level (`EMIS.dds`, `EMIS_litffffff.png`; see `texture::night_lit_png`).
pub const LIT_FACTOR_SUFFIX: &str = "_lit";

/// What follows the factor's hex in the name of a night texture that the
/// whole-image dim rule would dim but the texels its meshes use do not
/// (`EMIS_litffffffh.png`; see `objects::Planner::night_verdict`).
pub const LIT_UNDIMMED_MARK: &str = "h";

/// What the converter adds to a texture's name for the night texture it
/// makes from it for glowing glass (`GLASS.dds`, `GLASS_glasslit.png`).
pub const GLASS_LIT_SUFFIX: &str = "_glasslit";

/// What the converter adds to a window texture's name, followed by the
/// rooms' layout, `_` and the room texture's stem, for the copy it draws an
/// MSFS parallax window with, the rooms composited behind the panes
/// (`WINDOW.dds` over `ROOMS.dds`: `WINDOW_rooms4x4n4_ROOMS.png`; see
/// `texture::rooms`).
pub const ROOMS_SUFFIX: &str = "_rooms";

/// The same for the night copy, from the room texture's night twin
/// (`WINDOW_roomslit4x4n4_ROOMS_EMIS.png`).
pub const ROOMS_LIT_SUFFIX: &str = "_roomslit";

/// What to do to one texture. Flipping both ways is a 180 degree turn.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextureFix {
    #[serde(default)]
    pub flip_v: bool,
    #[serde(default)]
    pub flip_h: bool,
    /// Draw nothing that uses this texture.
    #[serde(default)]
    pub hide: bool,
}

impl TextureFix {
    pub fn is_none(&self) -> bool {
        !(self.flip_v || self.flip_h || self.hide)
    }

    pub fn flips(&self) -> bool {
        self.flip_v || self.flip_h
    }
}

/// Every fix for one pack.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Fixes {
    #[serde(default)]
    pub textures: BTreeMap<String, TextureFix>,
}

/// The length of `stem` without `suffix` followed by hex of one of the
/// `digits` lengths.
fn without_hex_suffix(stem: &str, suffix: &str, digits: &[usize]) -> Option<usize> {
    let (head, hex) = stem.rsplit_once(suffix)?;
    (digits.contains(&hex.len()) && hex.bytes().all(|b| b.is_ascii_hexdigit())).then_some(head.len())
}

/// Whether `label` is a rooms layout as the converter writes it
/// (`texture::rooms::RoomLayout::label`): rooms across `x` rooms down, `n`
/// and the room texture's rooms a side, once or across `x` down (`4x4n4`,
/// `1x1n2x1`).
fn is_rooms_layout(label: &str) -> bool {
    let number = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let pair = |s: &str| s.split_once('x').is_some_and(|(a, b)| number(a) && number(b));
    label.split_once('n').is_some_and(|(per_uv, atlas)| pair(per_uv) && (number(atlas) || pair(atlas)))
}

/// The length of `stem` without a rooms copy's suffix: [`ROOMS_SUFFIX`] or
/// [`ROOMS_LIT_SUFFIX`], a layout (see [`is_rooms_layout`]), `_` and the
/// room texture's stem. The first such suffix counts, so a room texture
/// named like one stays part of it.
fn without_rooms_suffix(stem: &str) -> Option<usize> {
    stem.match_indices(ROOMS_SUFFIX).map(|(i, _)| i).find(|&i| {
        let rest = &stem[i + ROOMS_SUFFIX.len()..];
        let rest = rest.strip_prefix(&ROOMS_LIT_SUFFIX[ROOMS_SUFFIX.len()..]).unwrap_or(rest);
        rest.split_once('_').is_some_and(|(label, room)| is_rooms_layout(label) && !room.is_empty())
    })
}

/// The length of `stem` without a glass copy's suffix: [`GLASS_COPY_SUFFIX`]
/// and an opacity as the converter writes it, one to three digits from 1
/// to 100 with no leading zero (`_glass50`, `_glass100`, not `_glass01`,
/// which MSFS texture names use).
fn without_glass_suffix(stem: &str) -> Option<usize> {
    let (head, digits) = stem.rsplit_once(GLASS_COPY_SUFFIX)?;
    let written = digits.bytes().all(|b| b.is_ascii_digit()) && !digits.starts_with('0');
    let opacity: u8 = digits.parse().ok().filter(|_| written)?;
    (1..=100).contains(&opacity).then_some(head.len())
}

/// What the converter adds to a texture's name, followed by the level 1 to 7,
/// for the copy it fades to
/// a piece's record opacity (`PAINT.dds`, `PAINT_op3.png`; level 8 is the
/// plain copy). `_a<q>` was not used: it is a plausible MSFS name ending.
pub const FADE_SUFFIX: &str = "_op";

/// What the converter adds before [`FADE_SUFFIX`] to the faded copy of a marking's
/// texture (bled, at the source size: `PAINT_mk_op3.png`), so it is a file of its
/// own beside the faded copy of the same texture a ground piece draws.
pub const MARKING_MARK: &str = "_mk";

/// The suffix for the brightness-compensated copy used only by draped ground
/// and grime polygons. It shares texture-fix identity with the original file.
pub const GROUND_COPY_SUFFIX: &str = "_ground";

/// The length of `stem` without a faded copy's suffix: [`FADE_SUFFIX`] and one
/// digit from 1 to 7, and the [`MARKING_MARK`] before it when there is one.
fn without_fade_suffix(stem: &str) -> Option<usize> {
    let (head, digit) = stem.rsplit_once(FADE_SUFFIX)?;
    if !matches!(digit.as_bytes(), [b'1'..=b'7']) || head.is_empty() {
        return None;
    }
    Some(head.strip_suffix(MARKING_MARK).filter(|h| !h.is_empty()).unwrap_or(head).len())
}

/// The key a texture's fix is stored under. Opaque, ground-brightness-corrected,
/// faded and glass copies, glass night textures and the rooms
/// copies of a parallax window's texture, day and night, share their texture's
/// key, so they are fixed together with it: they lie on its UVs.
pub fn key(texture_file: &str) -> String {
    let name = texture_file.rsplit(['/', '\\']).next().unwrap_or(texture_file);
    let mut stem = name.split('.').next().unwrap_or(name).to_ascii_lowercase();
    while let Some(len) = stem
        .strip_suffix(OPAQUE_COPY_SUFFIX)
        .or_else(|| stem.strip_suffix(GLASS_LIT_SUFFIX))
        .map(str::len)
        .or_else(|| without_glass_suffix(&stem))
        .or_else(|| without_fade_suffix(&stem))
        .or_else(|| without_hex_suffix(&stem, "_t", &[8]).filter(|&len| len > 0))
        .or_else(|| stem.strip_suffix(GROUND_COPY_SUFFIX).map(str::len))
        .or_else(|| without_hex_suffix(&stem, LIT_FACTOR_SUFFIX, &[6]).filter(|&len| len > 0))
        .or_else(|| {
            // The copy written undimmed: an `h` after the factor.
            let undimmed = stem.strip_suffix(LIT_UNDIMMED_MARK)?;
            without_hex_suffix(undimmed, LIT_FACTOR_SUFFIX, &[6]).filter(|&len| len > 0)
        })
        .or_else(|| without_rooms_suffix(&stem))
    {
        stem.truncate(len);
    }
    stem
}

impl Fixes {
    /// Read a fixes file; a missing file means no fixes.
    pub fn load(path: &Path) -> anyhow::Result<Fixes> {
        match std::fs::read(path) {
            Ok(bytes) => {
                let mut fixes: Fixes = serde_json::from_slice(&bytes)?;
                // A fix saved under an opaque copy's own name is its texture's.
                fixes.textures = fixes.textures.into_iter().map(|(k, fix)| (key(&k), fix)).collect();
                Ok(fixes)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Fixes::default()),
            Err(e) => Err(e.into()),
        }
    }

    pub fn save(&self, path: &Path) -> anyhow::Result<()> {
        std::fs::write(path, serde_json::to_string_pretty(self)?)?;
        Ok(())
    }

    pub fn get(&self, texture_file: &str) -> TextureFix {
        self.textures.get(&key(texture_file)).copied().unwrap_or_default()
    }

    pub fn set(&mut self, texture_file: &str, fix: TextureFix) {
        if fix.is_none() {
            self.textures.remove(&key(texture_file));
        } else {
            self.textures.insert(key(texture_file), fix);
        }
    }

    pub fn is_empty(&self) -> bool {
        self.textures.is_empty()
    }
}

/// An object that draws nothing, standing in for a hidden one. It keeps its
/// TEXTURE line so the texture it belonged to can still be found.
fn blank_object(texture_line: &str) -> String {
    format!("I\n800\nOBJ\n\n{texture_line}\nPOINT_COUNTS 0 0 0 0\n")
}

/// The TEXTURE line of an object file, read from its header.
fn texture_line(obj: &str) -> Option<&str> {
    obj.lines()
        .take_while(|l| !l.starts_with("POINT_COUNTS"))
        .find(|l| l.starts_with("TEXTURE ") || l.starts_with("TEXTURE\t"))
}

/// Apply one texture's fix to a converted pack in place and remember it in
/// the pack's fixes file. The fix goes to every texture file with its key
/// (the texture and its opaque copy), as converting again would apply it.
/// Each is rebuilt from a backup of the converted original (kept in
/// `objects/textures/_originals`), so fixes can be changed or undone any
/// number of times. Hiding blanks every object whose base texture it is
/// (backed up in `objects/_originals`); unhiding restores them. Returns how
/// many objects were hidden or restored.
pub fn apply_to_pack(pack: &Path, texture_file: &str, fix: TextureFix) -> anyhow::Result<usize> {
    let objects = pack.join("objects");
    let textures = objects.join("textures");
    let mut files = vec![texture_file.to_string()];
    for e in std::fs::read_dir(&textures)? {
        let e = e?;
        let name = e.file_name().to_string_lossy().into_owned();
        if name != texture_file && key(&name) == key(texture_file) && e.path().is_file() {
            files.push(name);
        }
    }
    let backup_dir = textures.join("_originals");
    for file in &files {
        let path = textures.join(file);
        let backup = backup_dir.join(file);
        if !backup.exists() {
            std::fs::create_dir_all(&backup_dir)?;
            std::fs::copy(&path, &backup)?;
        }
        let original = std::fs::read(&backup)?;
        let bytes = if fix.flips() {
            texture::transform_texture_file(&original, fix.flip_v, fix.flip_h)?
        } else {
            original
        };
        std::fs::write(&path, bytes)?;
    }

    let wanted: Vec<String> = files.iter().map(|f| format!("TEXTURE textures/{f}")).collect();
    let obj_backups = objects.join("_originals");
    let mut changed = 0;
    for e in std::fs::read_dir(&objects)? {
        let e = e?;
        let p = e.path();
        if !p.extension().is_some_and(|x| x.eq_ignore_ascii_case("obj")) {
            continue;
        }
        let text = std::fs::read_to_string(&p)?;
        let Some(line) = texture_line(&text).map(str::trim_end).filter(|l| wanted.iter().any(|w| w == l)) else {
            continue;
        };
        let saved = obj_backups.join(e.file_name());
        if fix.hide {
            if !saved.exists() {
                std::fs::create_dir_all(&obj_backups)?;
                std::fs::write(&saved, &text)?;
            }
            std::fs::write(&p, blank_object(line))?;
            changed += 1;
        } else if saved.exists() {
            std::fs::copy(&saved, &p)?;
            std::fs::remove_file(&saved)?;
            changed += 1;
        }
    }

    let fixes_path = pack.join(FILE_NAME);
    let mut fixes = Fixes::load(&fixes_path)?;
    fixes.set(texture_file, fix);
    fixes.save(&fixes_path)?;
    Ok(changed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_ignore_extension_and_case() {
        assert_eq!(key("ROOF_ALBD.PNG.KTX2"), "roof_albd");
        assert_eq!(key("textures/Roof_Albd.dds"), "roof_albd");
        let mut f = Fixes::default();
        f.set("ROOF_ALBD.PNG.KTX2", TextureFix { flip_v: true, ..Default::default() });
        assert!(f.get("roof_albd.dds").flip_v, "the source name's fix matches the converted file");
        f.set("roof_albd.dds", TextureFix::default());
        assert!(f.is_empty(), "clearing a fix removes it");
    }

    #[test]
    fn faded_copies_share_their_texture_fix() {
        // A copy faded to the record's opacity (rule A2) is `X_op<q>`, q 1 to 7,
        // fixed with X. A real name ending in a longer number is left alone.
        assert_eq!(key("PAINT_op3.png"), "paint");
        assert_eq!(key("textures/UTS_op7.png"), key("UTS.PNG.KTX2"));
        assert_eq!(key("PAINT_OP1.png"), "paint");
        for kept in ["PAINT_op8.png", "PAINT_op0.png", "PAINT_op12.png", "PAINT_op.png"] {
            assert_eq!(key(kept), kept.split('.').next().unwrap().to_ascii_lowercase(), "{kept}");
        }
        let mut f = Fixes::default();
        f.set("PAINT_op5.png", TextureFix { hide: true, ..Default::default() });
        assert!(f.get("PAINT.PNG.KTX2").hide && f.get("PAINT_op2.png").hide);
    }

    #[test]
    fn alpha_only_material_copies_share_their_texture_fix() {
        // A base-colour alpha factor gets an alpha-only copy named with a
        // white RGB marker; it is still the same source texture for fixes.
        assert_eq!(key("PANE_tffffff80.png"), "pane");
        assert_eq!(key("textures/PANE_tffffff00.png"), "pane");
        let mut f = Fixes::default();
        f.set("PANE_tffffff80.png", TextureFix { flip_v: true, ..Default::default() });
        assert!(f.get("PANE.PNG.DDS").flip_v);
    }

    #[test]
    fn opaque_copies_share_their_texture_fix() {
        // The converter writes `X_opaque.dds`, a copy of X made opaque, next
        // to `X.dds` when both are used; the GUI lists both files. A fix set
        // on either is the one fix of the source texture, which the converter
        // applies to both.
        assert_eq!(key("CALAF_VIDRIOLARGO2_opaque.dds"), "calaf_vidriolargo2");
        assert_eq!(key("textures/X_OPAQUE_opaque.dds"), key("X_OPAQUE.PNG.KTX2"));
        let mut f = Fixes::default();
        f.set("CALAF_VIDRIOLARGO2_opaque.dds", TextureFix { hide: true, ..Default::default() });
        assert!(f.get("CALAF_VIDRIOLARGO2.PNG.DDS").hide, "the source's fix");
        assert!(f.get("CALAF_VIDRIOLARGO2.dds").hide);
        assert_eq!(f.textures.len(), 1);
    }

    #[test]
    fn rooms_copies_share_their_window_textures_fix() {
        // A parallax window on `X` draws `X_rooms<layout>_<rooms>.png`
        // by day and `X_roomslit<layout>_<night>.png`
        // by night, both on X's UVs, so they are fixed with X.
        let window = key("OFFICEBUILDINGS_TILE_WINDOWS_001_ALBD.PNG.DDS");
        for copy in [
            "OFFICEBUILDINGS_TILE_WINDOWS_001_ALBD_rooms4x4n4_OFFICE_PARALLAX_001_ALBD.png",
            "OFFICEBUILDINGS_TILE_WINDOWS_001_ALBD_roomslit1x3n4_OFFICE_PARALLAX_001_EMIS.png",
            "OFFICEBUILDINGS_TILE_WINDOWS_001_ALBD_rooms1x1n2x1_X_rooms4x4n4_Y.png",
        ] {
            assert_eq!(key(copy), window, "{copy}");
        }
        // Names that merely look alike are left alone.
        assert_eq!(key("HOTEL_ROOMS_ALBD.PNG.DDS"), "hotel_rooms_albd");
        assert_eq!(key("HOTEL_ROOMS4x4_ALBD.dds"), "hotel_rooms4x4_albd", "no atlas");
        assert_eq!(key("HOTEL_rooms4x4n4.dds"), "hotel_rooms4x4n4", "no room texture");
    }

    #[test]
    fn scenery_night_copies_share_their_texture_fix() {
        // A scenery night texture `X` drawn with its factor is
        // `X_lit<hex>.png` on X's UVs (and a rooms night copy ends in it
        // too), so a flip of X reaches it.
        assert_eq!(key("textures/EMIS_litffffff.png"), key("EMIS.PNG.DDS"));
        assert_eq!(key("EMIS_lit595959.png"), "emis");
        assert_eq!(key("WIN_roomslit4x4n4_ROOMS_EMIS_lit808080.png"), "win");
        assert_eq!(key("EMIS_litffffffh.png"), "emis", "an undimmed copy ends in h");
        assert_eq!(key("EMIS_lit.png"), "emis_lit", "no factor");
        assert_eq!(key("EMIS_lit12345.png"), "emis_lit12345", "six digits");
        assert_eq!(key("EMIS_litxyzxyz.png"), "emis_litxyzxyz", "hex only");
        assert_eq!(key("lit_ffffff.png"), "lit_ffffff", "a solid colour texture is its own");
    }

    #[test]
    fn glass_night_textures_share_their_texture_fix() {
        // Glowing glass on `X` glows through `X_glasslit.png`, on X's UVs, so
        // it is flipped with X.
        assert_eq!(key("textures/OUTER_GLASS_glasslit.png"), key("OUTER_GLASS.PNG.DDS"));
    }

    #[test]
    fn glass_copies_share_their_texture_fix() {
        // Blended glass on `X` draws `X_glass50.png` at 50%, an alpha-only
        // copy on X's UVs, so
        // it is fixed with X at any opacity.
        assert_eq!(glass_copy_suffix(50), "_glass50");
        assert_eq!(glass_copy_suffix(100), "_glass100");
        assert_eq!(key("textures/PANE_glass50.png"), key("PANE.PNG.DDS"));
        assert_eq!(key("PANE_glass100.png"), key("PANE.PNG.DDS"));
        assert_eq!(key("PANE_glass5.png"), "pane");
        assert_eq!(key("textures/PANE_glass95.png"), "pane", "packs converted at the old 95%");
        assert_eq!(key("GLASS95.dds"), "glass95", "only the suffix");
        assert_eq!(key("PANE_glass1000.png"), "pane_glass1000", "at most three digits");
        assert_eq!(key("PANE_glass.png"), "pane_glass", "a digit at least");
        assert_eq!(key("PANE_glass5a.png"), "pane_glass5a");
        assert_eq!(key("WALL_GLASS01.PNG.DDS"), "wall_glass01", "never written with a leading zero");
        assert_eq!(key("PANE_glass101.png"), "pane_glass101", "above 100%");
        assert_eq!(key("PANE_glass+5.png"), "pane_glass+5");
    }

    #[test]
    fn fixes_saved_under_an_opaque_copy_s_own_name_still_load() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE_NAME);
        std::fs::write(&path, r#"{"textures":{"calaf_vidriolargo2_opaque":{"flip_v":true}}}"#).unwrap();
        let f = Fixes::load(&path).unwrap();
        assert!(f.get("CALAF_VIDRIOLARGO2.PNG.DDS").flip_v);
        assert!(f.get("CALAF_VIDRIOLARGO2_opaque.dds").flip_v);
    }

    #[test]
    fn fixes_round_trip_through_their_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE_NAME);
        assert!(Fixes::load(&path).unwrap().is_empty(), "no file, no fixes");
        let mut f = Fixes::default();
        f.set("A.dds", TextureFix { flip_h: true, hide: true, ..Default::default() });
        f.save(&path).unwrap();
        assert_eq!(Fixes::load(&path).unwrap(), f);
    }

    /// A 2x1 RGBA PNG: red on the left, blue on the right.
    fn two_pixels() -> Vec<u8> {
        let img = image::RgbaImage::from_raw(2, 1, vec![255, 0, 0, 255, 0, 0, 255, 255]).unwrap();
        let mut out = Vec::new();
        img.write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png).unwrap();
        out
    }

    #[test]
    fn fixes_apply_to_a_pack_and_undo() {
        let dir = tempfile::tempdir().unwrap();
        let pack = dir.path();
        std::fs::create_dir_all(pack.join("objects/textures")).unwrap();
        std::fs::write(pack.join("objects/textures/A.png"), two_pixels()).unwrap();
        let obj = "I\n800\nOBJ\n\nTEXTURE textures/A.png\nPOINT_COUNTS 3 0 0 3\n\nVT 0 0 0 0 1 0 0 0\n";
        std::fs::write(pack.join("objects/x_0.obj"), obj).unwrap();
        std::fs::write(pack.join("objects/y_0.obj"), obj.replace("A.png", "B.png")).unwrap();

        apply_to_pack(pack, "A.png", TextureFix { flip_h: true, ..Default::default() }).unwrap();
        let img = image::load_from_memory(&std::fs::read(pack.join("objects/textures/A.png")).unwrap()).unwrap().to_rgba8();
        assert_eq!(img.get_pixel(0, 0).0, [0, 0, 255, 255], "blue now on the left");
        assert!(pack.join("objects/textures/_originals/A.png").exists());

        let hidden = apply_to_pack(pack, "A.png", TextureFix { hide: true, ..Default::default() }).unwrap();
        assert_eq!(hidden, 1, "only the object using A.png");
        let blank = std::fs::read_to_string(pack.join("objects/x_0.obj")).unwrap();
        assert!(blank.contains("POINT_COUNTS 0 0 0 0") && blank.contains("TEXTURE textures/A.png"));
        assert_eq!(std::fs::read_to_string(pack.join("objects/y_0.obj")).unwrap(), obj.replace("A.png", "B.png"));
        let img = image::load_from_memory(&std::fs::read(pack.join("objects/textures/A.png")).unwrap()).unwrap().to_rgba8();
        assert_eq!(img.get_pixel(0, 0).0, [255, 0, 0, 255], "no flips: the original again");

        apply_to_pack(pack, "A.png", TextureFix::default()).unwrap();
        assert_eq!(std::fs::read_to_string(pack.join("objects/x_0.obj")).unwrap(), obj, "unhide restores the object");
        assert!(Fixes::load(&pack.join(FILE_NAME)).unwrap().is_empty());
    }

    #[test]
    fn a_fix_applies_to_a_texture_and_its_opaque_copy() {
        // Either file's fix is both files' (see `key`), so the pack changes
        // the way converting it again would change it.
        let dir = tempfile::tempdir().unwrap();
        let pack = dir.path();
        std::fs::create_dir_all(pack.join("objects/textures")).unwrap();
        for t in ["A.png", "A_opaque.png", "B.png"] {
            std::fs::write(pack.join("objects/textures").join(t), two_pixels()).unwrap();
        }
        let obj = |t: &str| {
            format!("I\n800\nOBJ\n\nTEXTURE textures/{t}\nPOINT_COUNTS 3 0 0 3\n\nVT 0 0 0 0 1 0 0 0\n")
        };
        for (o, t) in [("glass_0", "A.png"), ("frame_1", "A_opaque.png"), ("roof_0", "B.png")] {
            std::fs::write(pack.join("objects").join(format!("{o}.obj")), obj(t)).unwrap();
        }
        let left = |t: &str| {
            let bytes = std::fs::read(pack.join("objects/textures").join(t)).unwrap();
            image::load_from_memory(&bytes).unwrap().to_rgba8().get_pixel(0, 0).0
        };
        let text = |o: &str| std::fs::read_to_string(pack.join("objects").join(format!("{o}.obj"))).unwrap();

        let fix = TextureFix { flip_h: true, hide: true, ..Default::default() };
        assert_eq!(apply_to_pack(pack, "A_opaque.png", fix).unwrap(), 2, "both objects of A");
        let (flipped, as_it_was) = ([0, 0, 255, 255], [255, 0, 0, 255]);
        assert_eq!((left("A.png"), left("A_opaque.png"), left("B.png")), (flipped, flipped, as_it_was));
        assert!(text("glass_0").contains("POINT_COUNTS 0 0 0 0") && text("frame_1").contains("POINT_COUNTS 0 0 0 0"));
        assert_eq!(text("roof_0"), obj("B.png"));
        assert_eq!(Fixes::load(&pack.join(FILE_NAME)).unwrap().textures, BTreeMap::from([("a".to_string(), fix)]));

        assert_eq!(apply_to_pack(pack, "A.png", TextureFix::default()).unwrap(), 2, "both restored");
        assert_eq!((left("A.png"), left("A_opaque.png")), (as_it_was, as_it_was));
        assert_eq!((text("glass_0"), text("frame_1")), (obj("A.png"), obj("A_opaque.png")));
        assert!(Fixes::load(&pack.join(FILE_NAME)).unwrap().is_empty());
    }
}
