//! Everything the window does that is not drawing it: remembered settings,
//! the command lines it runs, and texture
//! thumbnails. Kept free of UI code so it can be tested anywhere.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use msfs2xp::fixes::TextureFix;
use msfs2xp::texture;

/// Bumped when defaults change in a way that should also update saved GUI preferences.
const SETTINGS_VERSION: u32 = 2;

/// The window title, with the version from Cargo.toml.
pub fn title() -> String {
    format!("MSFS2XP v{} by X-Plane Bros", env!("CARGO_PKG_VERSION"))
}

/// What the Convert tab remembers between runs. Newer quality and airport
/// options use serde defaults when an older settings file does not contain
/// their keys, preserving compatibility with existing user preferences.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Every package folder in the list, ticked or not.
    pub packages: Vec<String>,
    /// Settings schema version, used for one-time preference migrations.
    pub settings_version: u32,
    /// The folders in `packages` whose tick is off. Stored this way round so
    /// a file saved before the ticks existed loads with every folder ticked.
    pub unticked: Vec<String>,
    pub output: String,
    /// Optional MSFS Packages root (contains Official/OneStore) used to resolve
    /// stock MaterialLibs and their decal textures on macOS.
    pub msfs_packages_path: String,
    /// Light building glass at night with a generated lit-room texture. Only
    /// passed on at full glass opacity (see [`glow_allowed`]).
    pub glass_glow: bool,
    /// How see-through building glass is, in percent: one of [`GLASS_OPACITIES`].
    pub glass_opacity: u8,
    /// Object texture cap; ground artwork has a separate cap below.
    pub max_texture: u32,
    pub max_ground_texture: u32,
    /// Per-model triangle budget used to step down to coarser LODs.
    pub max_triangles: usize,
    /// Keep full-detail LODs close to large buildings; costs more frame rate.
    pub keep_finest_near: bool,
    pub normal_maps: bool,
    pub normal_max: u32,
    pub network: bool,
    pub union: bool,
    pub sim: String,
    /// Dark window colours. A preference of the window, not a converter option.
    pub dark_mode: bool,
    /// Night textures made from the day textures of buildings without one:
    /// "auto" (packs without an airport), "on" or "off", as --night-lights
    /// takes it. The key replaces `night_windows`, which is ignored.
    pub night_lights: String,
    /// Whether converted custom jetways use native XP12 animation datarefs or SAM3.
    pub jetway_mode: String,
}

impl Default for Settings {
    fn default() -> Self {
        #[cfg(windows)]
        let downloads = std::env::var("USERPROFILE")
            .map(|home| Path::new(&home).join("Downloads").join("msfs2xp"))
            .unwrap_or_else(|_| PathBuf::from("msfs2xp-output"));
        #[cfg(not(windows))]
        let downloads = std::env::var("HOME")
            .map(|home| Path::new(&home).join("Downloads").join("msfs2xp"))
            .unwrap_or_else(|_| PathBuf::from("msfs2xp-output"));
        Settings {
            settings_version: SETTINGS_VERSION,
            packages: Vec::new(),
            unticked: Vec::new(),
            output: downloads.display().to_string(),
            msfs_packages_path: std::env::var("MSFS_PACKAGES_PATH").unwrap_or_default(),
            glass_glow: false,
            glass_opacity: 50,
            max_texture: 4096,
            max_ground_texture: 4096,
            max_triangles: 250_000,
            keep_finest_near: true,
            normal_maps: true,
            normal_max: 512,
            network: true,
            union: true,
            sim: "auto".into(),
            dark_mode: false,
            night_lights: "auto".into(),
            jetway_mode: "native".into(),
        }
    }
}

/// Where the settings live. Windows uses `%APPDATA%`; macOS uses the usual
/// per-user Application Support directory.
#[cfg(windows)]
pub fn settings_path() -> Option<PathBuf> {
    std::env::var("APPDATA").ok().map(|d| Path::new(&d).join("msfs2xp").join("gui.json"))
}

#[cfg(target_os = "macos")]
pub fn settings_path() -> Option<PathBuf> {
    std::env::var("HOME")
        .ok()
        .map(|d| Path::new(&d).join("Library").join("Application Support").join("msfs2xp").join("gui.json"))
}

#[cfg(not(any(windows, target_os = "macos")))]
pub fn settings_path() -> Option<PathBuf> {
    None
}

pub fn load_settings() -> Settings {
    settings_path().and_then(|p| std::fs::read(p).ok()).map(|b| parse_settings(&b)).unwrap_or_default()
}

/// Settings from the text of a settings file, with the glass opacity on an
/// item of its list. Unreadable text gives the defaults.
pub fn parse_settings(bytes: &[u8]) -> Settings {
    // Read the stored version separately: #[serde(default)] otherwise fills
    // a missing version from Settings::default(), making a legacy file look
    // current even when it contains the old performance-profile booleans.
    let value: serde_json::Value = serde_json::from_slice(bytes).unwrap_or_default();
    let stored_version = value.get("settings_version").and_then(serde_json::Value::as_u64).unwrap_or(0) as u32;
    let mut s: Settings = serde_json::from_value(value).unwrap_or_default();
    if stored_version < SETTINGS_VERSION {
        // 0.7.1 shipped these two switches off by default. Make this user's
        // first 0.7.2 launch match the requested detail-first profile; after
        // saving, later manual choices are preserved.
        s.keep_finest_near = true;
        s.normal_maps = true;
    }
    s.settings_version = SETTINGS_VERSION;
    s.packages = clean_packages(std::mem::take(&mut s.packages));
    s.unticked = clean_packages(std::mem::take(&mut s.unticked));
    s.glass_opacity = snap_opacity(s.glass_opacity);
    s.sim = sim_value(Some(sim_index(&s.sim))).to_string();
    s.night_lights = night_value(Some(night_index(&s.night_lights))).to_string();
    s.jetway_mode = jetway_mode_value(Some(jetway_mode_index(&s.jetway_mode))).to_string();
    s
}

/// The record layouts offered: the value saved and passed to `--sim`, and
/// the name shown in the list.
pub const SIM_LAYOUTS: [(&str, &str); 5] =
    [("auto", "Auto"), ("2020", "MSFS 2020"), ("2024", "MSFS 2024"), ("fsx", "FSX"), ("p3d", "P3D")];

/// Place in [`SIM_LAYOUTS`] of the layout saved as `value`; an unknown one
/// gives Auto.
pub fn sim_index(value: &str) -> usize {
    SIM_LAYOUTS.iter().position(|(v, _)| *v == value).unwrap_or(0)
}

/// The name shown for the layout saved as `value`.
pub fn sim_label(value: &str) -> &'static str {
    SIM_LAYOUTS[sim_index(value)].1
}

/// The value saved for the layout at `index` in the list; none gives auto.
pub fn sim_value(index: Option<usize>) -> &'static str {
    index.and_then(|i| SIM_LAYOUTS.get(i)).map_or(SIM_LAYOUTS[0].0, |(v, _)| v)
}

/// The choices for dark buildings at night: the value saved and passed to
/// `--night-lights`, and the name shown in the list.
pub const NIGHT_LIGHTS: [(&str, &str); 3] =
    [("auto", "Night light on landmark packs"), ("on", "Night light on every pack"), ("off", "Off")];

/// Place in [`NIGHT_LIGHTS`] of the choice saved as `value`; an unknown one
/// gives auto.
pub fn night_index(value: &str) -> usize {
    NIGHT_LIGHTS.iter().position(|(v, _)| *v == value).unwrap_or(0)
}

/// The value saved for the choice at `index` in the list; none gives auto.
pub fn night_value(index: Option<usize>) -> &'static str {
    index.and_then(|i| NIGHT_LIGHTS.get(i)).map_or(NIGHT_LIGHTS[0].0, |(v, _)| v)
}

/// Jetway animation targets: native X-Plane 12 or Stairport SAM3.
pub const JETWAY_MODES: [(&str, &str); 2] = [("native", "X-Plane 12 native"), ("sam3", "Stairport SAM3")];

pub fn jetway_mode_index(value: &str) -> usize {
    JETWAY_MODES.iter().position(|(v, _)| *v == value).unwrap_or(0)
}

pub fn jetway_mode_value(index: Option<usize>) -> &'static str {
    index.and_then(|i| JETWAY_MODES.get(i)).map_or(JETWAY_MODES[0].0, |(v, _)| v)
}

/// Model triangle budgets exposed in the Mac GUI. Smaller limits ask the
/// converter to step down to coarser source LODs when available.
pub const MAX_TRIANGLE_OPTIONS: [(usize, &str); 4] = [
    (250_000, "250,000 (performance)"),
    (500_000, "500,000 (balanced)"),
    (1_000_000, "1,000,000 (detail)"),
    (usize::MAX, "Unlimited"),
];

pub fn triangle_label(value: usize) -> &'static str {
    MAX_TRIANGLE_OPTIONS.iter().find(|(v, _)| *v == value).map_or("Custom", |(_, label)| *label)
}

/// The entries of a saved package list that are folders. An earlier window
/// could also save "auto:2020" / "auto:2024" for a whole MSFS install; the
/// buttons that added them are gone, so a package must be a folder path and
/// those entries are dropped on load.
pub fn clean_packages(list: Vec<String>) -> Vec<String> {
    list.into_iter().filter(|p| !p.starts_with("auto:")).collect()
}

/// The packages to convert: the list without the unticked folders.
pub fn ticked_packages(s: &Settings) -> Vec<String> {
    s.packages.iter().filter(|p| !s.unticked.contains(p)).cloned().collect()
}

/// The glass opacities offered, in percent.
pub const GLASS_OPACITIES: [u8; 10] = [10, 20, 30, 40, 50, 60, 70, 80, 90, 100];

/// The offered glass opacity nearest `pct` (halves round up).
pub fn snap_opacity(pct: u8) -> u8 {
    ((u16::from(pct) + 5) / 10 * 10).clamp(10, 100) as u8
}

/// Glowing windows need fully opaque glass.
pub fn glow_allowed(opacity: u8) -> bool {
    opacity >= 100
}

pub fn save_settings(s: &Settings) {
    if let Some(p) = settings_path() {
        if let Some(dir) = p.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(text) = serde_json::to_string_pretty(s) {
            let _ = std::fs::write(p, text);
        }
    }
}

/// The program the jobs run: this one, started again with the job's
/// arguments (the window and the command line are one exe).
pub fn cli_path() -> PathBuf {
    std::env::current_exe().unwrap_or_else(|_| PathBuf::from("msfs2xp.exe"))
}

/// Whether this start opens the window: no arguments at all (only the
/// program name). Any argument, even `--help`, is the command line.
pub fn wants_window(args: &[String]) -> bool {
    args.len() <= 1
}

/// Arguments for `msfs2xp convert` from the Convert tab: the ticked packages,
/// every airport in them. Network generation and pavement unions are enabled
/// by default. The Mac GUI's detail-first profile enables normal maps and
/// keeps the finest large-building LOD close; both can be disabled in its UI.
pub fn convert_args(s: &Settings) -> Vec<String> {
    let mut a = vec!["convert".to_string()];
    a.extend(ticked_packages(s));
    a.extend(["-o".to_string(), s.output.clone()]);
    if s.normal_maps {
        a.push("--normal-maps".into());
    }
    a.extend(["--normal-max".to_string(), s.normal_max.to_string()]);
    let tris = if s.max_triangles == usize::MAX { "unlimited".to_string() } else { s.max_triangles.to_string() };
    a.extend(["--max-tris".to_string(), tris]);
    if !s.keep_finest_near {
        a.push("--no-finest-near".into());
    }
    if s.glass_glow && glow_allowed(s.glass_opacity) {
        a.push("--glass-glow".into());
    }
    if !s.network {
        a.push("--no-network".into());
    }
    if !s.union {
        a.push("--no-union".into());
    }
    a.extend(["--max-texture".to_string(), s.max_texture.to_string()]);
    a.extend(["--ground-texture-max".to_string(), s.max_ground_texture.to_string()]);
    a.extend(["--glass-opacity".to_string(), s.glass_opacity.to_string()]);
    if s.sim != "auto" {
        a.extend(["--sim".to_string(), s.sim.clone()]);
    }
    if s.night_lights != "auto" {
        a.extend(["--night-lights".to_string(), s.night_lights.clone()]);
    }
    if s.jetway_mode != "native" {
        a.extend(["--jetways".to_string(), s.jetway_mode.clone()]);
    }
    a
}

/// The converted textures of a pack, sorted by name (backups left out).
pub fn list_textures(pack: &Path) -> std::io::Result<Vec<String>> {
    let mut out: Vec<String> = std::fs::read_dir(pack.join("objects").join("textures"))?
        .filter_map(Result::ok)
        .filter(|e| e.path().is_file())
        .map(|e| e.file_name().to_string_lossy().to_string())
        .filter(|n| {
            let n = n.to_ascii_lowercase();
            n.ends_with(".dds") || n.ends_with(".png")
        })
        .collect();
    out.sort_by_key(|n| n.to_ascii_lowercase());
    Ok(out)
}

/// A square PNG thumbnail of a converted texture, shown as stored (the
/// converter writes DDS and PNG alike top row first, the way X-Plane 12 draws
/// them) over a dark background so transparent parts stay visible.
pub fn thumbnail_png(path: &Path, side: u32) -> anyhow::Result<Vec<u8>> {
    let data = std::fs::read(path)?;
    let (w, h, rgba) = texture::decode_within(&data, side.max(4))?;
    let img = image::RgbaImage::from_raw(w, h, rgba).ok_or_else(|| anyhow::anyhow!("bad texture size"))?;
    let k = side as f64 / w.max(h) as f64;
    let (tw, th) = (((w as f64 * k).round() as u32).max(1), ((h as f64 * k).round() as u32).max(1));
    let img = image::imageops::resize(&img, tw, th, image::imageops::FilterType::Triangle);
    let mut canvas = image::RgbaImage::from_pixel(side, side, image::Rgba([38, 38, 42, 255]));
    let (ox, oy) = ((side - tw) / 2, (side - th) / 2);
    for (x, y, p) in img.enumerate_pixels() {
        let a = p[3] as u32;
        let bg = canvas.get_pixel(ox + x, oy + y).0;
        let mix = |c: usize| ((p[c] as u32 * a + bg[c] as u32 * (255 - a)) / 255) as u8;
        canvas.put_pixel(ox + x, oy + y, image::Rgba([mix(0), mix(1), mix(2), 255]));
    }
    let mut out = Vec::new();
    canvas.write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)?;
    Ok(out)
}

/// One line about a converted texture: format, size, levels, file size.
pub fn texture_info(path: &Path) -> String {
    let Ok(data) = std::fs::read(path) else {
        return "Could not read this file.".into();
    };
    let mb = data.len() as f64 / 1e6;
    let u32_at = |o: usize| data.get(o..o + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]])).unwrap_or(0);
    match texture::detect(&data) {
        texture::SourceFormat::Dds => {
            let fourcc = data.get(84..88).map(|b| String::from_utf8_lossy(b).to_string()).unwrap_or_default();
            format!("DDS {} \u{b7} {}\u{d7}{} \u{b7} {} mip levels \u{b7} {:.1} MB", fourcc.trim_matches('\0'), u32_at(16), u32_at(12), u32_at(28).max(1), mb)
        }
        texture::SourceFormat::Png => {
            let be = |o: usize| data.get(o..o + 4).map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]])).unwrap_or(0);
            format!("PNG \u{b7} {}\u{d7}{} \u{b7} {:.1} MB", be(16), be(20), mb)
        }
        _ => format!("{:.1} MB", mb),
    }
}

/// The fix on a texture, in words.
pub fn describe(fix: &TextureFix) -> String {
    let mut parts = Vec::new();
    match (fix.flip_v, fix.flip_h) {
        (true, true) => parts.push("turned 180\u{b0}"),
        (true, false) => parts.push("flipped top to bottom"),
        (false, true) => parts.push("flipped left to right"),
        _ => {}
    }
    if fix.hide {
        parts.push("hidden");
    }
    if parts.is_empty() {
        "No fix".into()
    } else {
        format!("Fix: {}", parts.join(", "))
    }
}

/// A colour as red, green, blue.
pub type Rgb = [u8; 3];

/// The colours the window is drawn in.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Palette {
    /// Around the tabs and behind their names.
    pub window: Rgb,
    /// The tab pages, and labels and check boxes on them.
    pub page: Rgb,
    /// Inside text boxes and lists.
    pub field: Rgb,
    /// Behind the names of the tabs not shown.
    pub tab: Rgb,
    /// Text on the page: labels, check boxes, the name of the tab shown.
    pub text: Rgb,
    /// Text inside text boxes and lists.
    pub field_text: Rgb,
    /// Names of the tabs not shown.
    pub dim_text: Rgb,
    /// Text of a control that cannot be used right now.
    pub disabled: Rgb,
    /// The line round text boxes and lists.
    pub border: Rgb,
    /// The line round the tab pages and tab names.
    pub frame: Rgb,
    /// The filled part of the progress bar.
    pub accent: Rgb,
}

/// The standard Windows 10 colours the window has always had.
pub const LIGHT: Palette = Palette {
    window: [240, 240, 240],
    page: [255, 255, 255],
    field: [255, 255, 255],
    tab: [240, 240, 240],
    text: [0, 0, 0],
    field_text: [0, 0, 0],
    dim_text: [0, 0, 0],
    disabled: [109, 109, 109],
    border: [122, 122, 122],
    frame: [217, 217, 217],
    accent: [6, 176, 37],
};

/// Dark colours in the style of Windows 10 and 11 dark mode.
pub const DARK: Palette = Palette {
    window: [25, 25, 25],
    page: [32, 32, 32],
    field: [43, 43, 43],
    tab: [43, 43, 43],
    text: [240, 240, 240],
    field_text: [240, 240, 240],
    dim_text: [200, 200, 200],
    disabled: [128, 128, 128],
    border: [80, 80, 80],
    frame: [60, 60, 60],
    accent: [6, 176, 37],
};

/// The colour `t` (0 to 1) of the way from `a` to `b`.
pub fn mix(a: Rgb, b: Rgb, t: f64) -> Rgb {
    let t = t.clamp(0.0, 1.0);
    let one = |x: u8, y: u8| (f64::from(x) + (f64::from(y) - f64::from(x)) * t).round() as u8;
    [one(a[0], b[0]), one(a[1], b[1]), one(a[2], b[2])]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(args: &[&str]) -> Vec<String> {
        args.iter().map(|a| a.to_string()).collect()
    }

    #[test]
    fn no_arguments_opens_the_window_and_any_argument_is_the_command_line() {
        assert!(wants_window(&strings(&["msfs2xp.exe"])));
        assert!(wants_window(&strings(&[])));
        assert!(!wants_window(&strings(&["msfs2xp.exe", "--help"])));
        assert!(!wants_window(&strings(&["msfs2xp.exe", "convert", "pack", "-o", "out"])));
        assert!(!wants_window(&strings(&["msfs2xp.exe", ""])));
    }

    #[test]
    fn jobs_run_this_program_again() {
        assert_eq!(cli_path(), std::env::current_exe().unwrap());
    }

    /// WCAG contrast ratio of two colours: 1 (none) to 21 (black on white).
    fn contrast(a: Rgb, b: Rgb) -> f64 {
        let luminance = |c: Rgb| {
            let lin = |v: u8| {
                let v = f64::from(v) / 255.0;
                if v <= 0.03928 {
                    v / 12.92
                } else {
                    ((v + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * lin(c[0]) + 0.7152 * lin(c[1]) + 0.0722 * lin(c[2])
        };
        let (x, y) = (luminance(a), luminance(b));
        (x.max(y) + 0.05) / (x.min(y) + 0.05)
    }

    #[test]
    fn title_carries_the_version() {
        assert_eq!(title(), format!("MSFS2XP v{} by X-Plane Bros", env!("CARGO_PKG_VERSION")));
    }

    #[test]
    fn convert_arguments_use_detail_first_defaults_and_enable_airport_features() {
        let s = Settings {
            packages: vec!["D:\\pkg".into(), "auto:2024".into()],
            output: "C:\\out".into(),
            ..Settings::default()
        };
        let args = convert_args(&s);
        assert_eq!(args, [
            "convert", "D:\\pkg", "auto:2024", "-o", "C:\\out",
            "--normal-maps", "--normal-max", "512", "--max-tris", "250000",
            "--max-texture", "4096", "--ground-texture-max", "4096", "--glass-opacity", "50",
        ]);
        for absent in ["--no-network", "--no-union", "--no-finest-near"] {
            assert!(!args.iter().any(|arg| arg == absent), "{absent} unexpectedly present: {args:?}");
        }
        for never in ["--no-objects", "--no-lines", "--merge"] {
            assert!(!args.iter().any(|x| x == never), "{never} in {args:?}");
        }
    }

    #[test]
    fn conversion_arguments_follow_quality_and_airport_toggles() {
        let mut s = Settings {
            packages: vec!["D:\\pkg".into()],
            output: "C:\\out".into(),
            ..Settings::default()
        };
        s.max_texture = 2048;
        s.max_ground_texture = 8192;
        s.max_triangles = 250_000;
        s.keep_finest_near = true;
        s.normal_maps = true;
        s.normal_max = 256;
        s.network = false;
        s.union = false;
        s.sim = "2020".into();
        let a = convert_args(&s);
        for want in [
            ["--normal-max", "256"], ["--max-tris", "250000"],
            ["--max-texture", "2048"], ["--ground-texture-max", "8192"], ["--sim", "2020"],
        ] {
            assert!(a.windows(2).any(|w| w == want), "{want:?} missing from {a:?}");
        }
        assert!(!a.iter().any(|arg| arg == "--no-finest-near"));
        for want in ["--normal-maps", "--no-network", "--no-union"] {
            assert!(a.iter().any(|arg| arg == want), "{want} missing from {a:?}");
        }
    }

    #[test]
    fn saved_network_union_and_normal_map_choices_are_respected() {
        let old = parse_settings(
            br#"{"packages":["D:\\pkg"],"output":"C:\\out","normal_maps":true,
                "network":false,"union":false,"max_texture":2048,"max_ground_texture":8192,
                "max_triangles":250000,"normal_max":256}"#,
        );
        assert!(old.normal_maps);
        assert!(!old.network && !old.union);
        assert_eq!((old.max_texture, old.max_ground_texture, old.max_triangles), (2048, 8192, 250_000));
        let args = convert_args(&old);
        assert!(args.iter().any(|arg| arg == "--normal-maps"));
        assert!(args.iter().any(|arg| arg == "--no-network"));
        assert!(args.iter().any(|arg| arg == "--no-union"));
    }

    #[test]
    fn legacy_gui_preferences_are_migrated_to_detail_first_defaults_once() {
        let legacy = parse_settings(
            br#"{"packages":["/Scenery/VHHH"],"keep_finest_near":false,"normal_maps":false}"#,
        );
        assert!(legacy.keep_finest_near);
        assert!(legacy.normal_maps);
        assert_eq!(legacy.settings_version, SETTINGS_VERSION);

        let current = parse_settings(
            br#"{"settings_version":2,"keep_finest_near":false,"normal_maps":false}"#,
        );
        assert!(!current.keep_finest_near);
        assert!(!current.normal_maps, "manual choices are retained after migration");
    }

    #[test]
    fn triangle_budget_labels_and_default_are_stable() {
        assert_eq!(Settings::default().max_triangles, 250_000);
        assert_eq!(Settings::default().keep_finest_near, true);
        assert_eq!(Settings::default().normal_maps, true);
        assert_eq!(triangle_label(250_000), "250,000 (performance)");
        assert_eq!(triangle_label(500_000), "500,000 (balanced)");
        assert_eq!(triangle_label(usize::MAX), "Unlimited");
    }

    #[test]
    fn glowing_windows_are_off_unless_ticked() {
        let mut s = Settings {
            packages: vec!["D:\\pkg".into()],
            output: "C:\\out".into(),
            glass_opacity: 100,
            ..Settings::default()
        };
        assert!(!s.glass_glow, "unticked by default");
        assert!(!convert_args(&s).iter().any(|x| x == "--glass-glow"));
        s.glass_glow = true;
        assert_eq!(convert_args(&s).iter().filter(|x| *x == "--glass-glow").count(), 1);
        // Settings saved before the option existed load with it off.
        let old: Settings = serde_json::from_str(r#"{"objects":true,"normal_max":256}"#).unwrap();
        assert!(!old.glass_glow && old.normal_max == 256);
    }

    #[test]
    fn max_texture_is_4096_by_default() {
        assert_eq!(Settings::default().max_texture, 4096);
    }

    #[test]
    fn glass_opacity_is_half_by_default_and_for_old_settings() {
        assert_eq!(Settings::default().glass_opacity, 50);
        let old: Settings = serde_json::from_str(r#"{"objects":true,"sim":"2020"}"#).unwrap();
        assert_eq!(old.glass_opacity, 50);
        let s = Settings { glass_opacity: 80, ..Settings::default() };
        let back: Settings = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
        assert_eq!(back.glass_opacity, 80);
    }

    #[test]
    fn glass_opacity_snaps_to_the_nearest_item() {
        assert_eq!(GLASS_OPACITIES, [10, 20, 30, 40, 50, 60, 70, 80, 90, 100]);
        assert_eq!(snap_opacity(95), 100);
        assert_eq!(snap_opacity(44), 40);
        assert_eq!(snap_opacity(0), 10);
        assert_eq!(snap_opacity(255), 100);
        for pct in GLASS_OPACITIES {
            assert_eq!(snap_opacity(pct), pct);
        }
        // A hand edited settings file loads on an item of the list.
        assert_eq!(parse_settings(br#"{"glass_opacity":73}"#).glass_opacity, 70);
        assert_eq!(parse_settings(b"not json"), Settings::default());
    }

    #[test]
    fn convert_arguments_carry_the_glass_opacity() {
        let s = Settings { packages: vec!["D:\\pkg".into()], output: "C:\\out".into(), ..Settings::default() };
        let a = convert_args(&s);
        let at = a.iter().position(|x| x == "--glass-opacity").expect("--glass-opacity missing");
        assert_eq!(a[at + 1], "50");
        let a = convert_args(&Settings { glass_opacity: 90, ..s });
        assert!(a.windows(2).any(|w| w == ["--glass-opacity", "90"]), "{a:?}");
    }

    #[test]
    fn glowing_windows_are_passed_only_at_full_opacity() {
        assert!(glow_allowed(100));
        assert!(!glow_allowed(90) && !glow_allowed(60) && !glow_allowed(10));
        let s = Settings { packages: vec!["D:\\pkg".into()], output: "C:\\out".into(), glass_glow: true, ..Settings::default() };
        let glow = |pct| convert_args(&Settings { glass_opacity: pct, ..s.clone() }).iter().any(|x| x == "--glass-glow");
        assert!(!glow(60), "ticked below 100% is not passed");
        assert!(glow(100));
    }

    #[test]
    fn dark_mode_is_remembered_and_off_for_old_settings() {
        assert!(!Settings::default().dark_mode, "light by default");
        let old: Settings = serde_json::from_str(r#"{"objects":true,"sim":"2020"}"#).unwrap();
        assert!(!old.dark_mode && old.sim == "2020");
        let s = Settings { dark_mode: true, ..Settings::default() };
        let back: Settings = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
        assert!(back.dark_mode);
        assert_eq!(back, s);
    }

    #[test]
    fn dark_mode_does_not_change_the_command_line() {
        let s = Settings { packages: vec!["D:\\pkg".into()], output: "C:\\out".into(), ..Settings::default() };
        let dark = Settings { dark_mode: true, ..s.clone() };
        assert_eq!(convert_args(&s), convert_args(&dark));
    }

    #[test]
    fn colours_mix_from_one_end_to_the_other() {
        assert_eq!(mix([0, 0, 0], [255, 255, 255], 0.0), [0, 0, 0]);
        assert_eq!(mix([0, 0, 0], [255, 255, 255], 1.0), [255, 255, 255]);
        assert_eq!(mix([0, 0, 0], [255, 255, 255], 0.5), [128, 128, 128]);
        assert_eq!(mix([255, 32, 10], [0, 32, 20], 0.25), [191, 32, 13]);
        // Out of range amounts stay at the ends.
        assert_eq!(mix([10, 20, 30], [40, 50, 60], -1.0), [10, 20, 30]);
        assert_eq!(mix([10, 20, 30], [40, 50, 60], 2.0), [40, 50, 60]);
    }

    #[test]
    fn the_light_palette_is_the_one_the_window_already_has() {
        assert_eq!(LIGHT.page, [255, 255, 255], "white pages");
        assert_eq!(LIGHT.text, [0, 0, 0]);
        assert_eq!(LIGHT.window, [240, 240, 240]);
    }

    #[test]
    fn both_palettes_are_readable() {
        for p in [LIGHT, DARK] {
            assert!(contrast(p.text, p.page) >= 7.0, "text on the page in {p:?}");
            assert!(contrast(p.field_text, p.field) >= 7.0, "text in a box in {p:?}");
            assert!(contrast(p.text, p.tab) >= 7.0, "tab names in {p:?}");
            assert!(contrast(p.dim_text, p.tab) >= 4.5, "other tabs' names in {p:?}");
            assert!(contrast(p.disabled, p.page) >= 3.0, "greyed out text in {p:?}");
            assert!(contrast(p.disabled, p.text) >= 3.0, "greyed out differs from normal in {p:?}");
        }
        assert!(contrast([0, 0, 0], [255, 255, 255]) > 20.9);
        assert_eq!(contrast([9, 9, 9], [9, 9, 9]), 1.0);
    }

    #[test]
    fn record_layouts_show_as_names_and_save_as_values() {
        let pairs = [("auto", "Auto"), ("2020", "MSFS 2020"), ("2024", "MSFS 2024"), ("fsx", "FSX"), ("p3d", "P3D")];
        assert_eq!(SIM_LAYOUTS, pairs);
        for (i, (value, label)) in pairs.into_iter().enumerate() {
            assert_eq!(sim_index(value), i, "{value}");
            assert_eq!(sim_label(value), label);
            assert_eq!(sim_value(Some(i)), value, "{label} back to {value}");
        }
    }

    #[test]
    fn an_unknown_record_layout_falls_back_to_auto() {
        assert_eq!(sim_index("msfs2020"), 0);
        assert_eq!(sim_index(""), 0);
        assert_eq!(sim_label("x-plane"), "Auto");
        assert_eq!(sim_value(None), "auto");
        assert_eq!(sim_value(Some(99)), "auto");
        // An old settings file keeps its layout, and bad ones load as auto.
        assert_eq!(parse_settings(br#"{"sim":"fsx"}"#).sim, "fsx");
        assert_eq!(parse_settings(br#"{"sim":"FSX"}"#).sim, "auto");
    }

    #[test]
    fn night_lights_default_to_landmark_packs_and_round_trip() {
        assert_eq!(Settings::default().night_lights, "auto");
        let old = parse_settings(br#"{"glass_opacity":50}"#);
        assert_eq!(old.night_lights, "auto", "settings saved before the option");
        assert_eq!(parse_settings(br#"{"night_lights":"maybe"}"#).night_lights, "auto");
        assert_eq!(parse_settings(br#"{"night_windows":"off"}"#).night_lights, "auto", "the old key is ignored");
        let s = Settings { night_lights: "off".into(), ..Settings::default() };
        let back: Settings = serde_json::from_slice(&serde_json::to_vec(&s).unwrap()).unwrap();
        assert_eq!(back.night_lights, "off");
        assert_eq!(NIGHT_LIGHTS.map(|(v, _)| v), ["auto", "on", "off"]);
        assert_eq!(NIGHT_LIGHTS[0].1, "Night light on landmark packs");
        assert_eq!((night_index("on"), night_index("nope")), (1, 0));
        assert_eq!((night_value(Some(2)), night_value(None), night_value(Some(9))), ("off", "auto", "auto"));
    }

    #[test]
    fn convert_arguments_carry_night_lights_unless_auto() {
        let s = Settings::default();
        assert!(!convert_args(&s).iter().any(|a| a == "--night-lights"));
        let a = convert_args(&Settings { night_lights: "on".into(), ..s.clone() });
        let at = a.iter().position(|x| x == "--night-lights").expect("passed on");
        assert_eq!(a[at + 1], "on");
        let a = convert_args(&Settings { night_lights: "off".into(), ..s });
        assert_eq!(a[a.iter().position(|x| x == "--night-lights").unwrap() + 1], "off");
    }

    #[test]
    fn jetway_target_is_remembered_and_passed_to_cli() {
        assert_eq!(Settings::default().jetway_mode, "native");
        let old = parse_settings(br#"{"packages":["D:\\pkg"],"output":"D:\\out"}"#);
        assert_eq!(old.jetway_mode, "native", "older settings default to native XP12 jetways");
        assert_eq!(parse_settings(br#"{"jetway_mode":"invalid"}"#).jetway_mode, "native");
        let settings = Settings { jetway_mode: "sam3".into(), ..Settings::default() };
        let args = convert_args(&settings);
        assert!(args.windows(2).any(|pair| pair[0] == "--jetways" && pair[1] == "sam3"));
        let round_trip = parse_settings(&serde_json::to_vec(&settings).unwrap());
        assert_eq!(round_trip.jetway_mode, "sam3");
        assert_eq!(JETWAY_MODES.map(|(value, _)| value), ["native", "sam3"]);
    }

    #[test]
    fn ticks_round_trip_and_old_files_load_all_ticked() {
        let s = Settings {
            packages: vec!["D:\\a".into(), "D:\\b".into(), "D:\\c".into()],
            unticked: vec!["D:\\b".into()],
            ..Settings::default()
        };
        let back = parse_settings(&serde_json::to_vec(&s).unwrap());
        assert_eq!(back, s);
        assert_eq!(ticked_packages(&back), ["D:\\a", "D:\\c"]);
        // A file saved before the ticks existed has every package ticked.
        let old = parse_settings(br#"{"packages":["D:\\a","D:\\b"]}"#);
        assert!(old.unticked.is_empty());
        assert_eq!(ticked_packages(&old), ["D:\\a", "D:\\b"]);
    }

    #[test]
    fn convert_takes_only_the_ticked_packages() {
        let s = Settings {
            packages: vec!["D:\\a".into(), "D:\\b".into()],
            unticked: vec!["D:\\a".into()],
            output: "C:\\out".into(),
            ..Settings::default()
        };
        let a = convert_args(&s);
        assert_eq!(a[..4], ["convert", "D:\\b", "-o", "C:\\out"]);
        assert!(!a.iter().any(|x| x == "--icao" || x == "D:\\a"), "{a:?}");
    }

    #[test]
    fn saved_install_entries_are_dropped_on_load() {
        let s = parse_settings(br#"{"packages":["auto:2020","D:\\a","auto:2024"],"unticked":["auto:2020","D:\\a"]}"#);
        assert_eq!(s.packages, ["D:\\a"]);
        assert_eq!(s.unticked, ["D:\\a"]);
        assert_eq!(clean_packages(vec!["auto:2024".into(), "E:\\x".into()]), ["E:\\x"]);
    }

    #[test]
    fn fixes_are_described_in_words() {
        assert_eq!(describe(&TextureFix::default()), "No fix");
        let both = TextureFix { flip_v: true, flip_h: true, hide: true };
        assert_eq!(describe(&both), "Fix: turned 180\u{b0}, hidden");
    }

    #[test]
    fn thumbnails_are_square_pngs_and_listing_skips_backups() {
        let dir = tempfile::tempdir().unwrap();
        let tex = dir.path().join("objects").join("textures");
        std::fs::create_dir_all(tex.join("_originals")).unwrap();
        let img = image::RgbaImage::from_pixel(8, 4, image::Rgba([200, 10, 10, 255]));
        img.save(tex.join("B.png")).unwrap();
        img.save(tex.join("_originals").join("B.png")).unwrap();
        std::fs::write(tex.join("notes.txt"), "x").unwrap();
        assert_eq!(list_textures(dir.path()).unwrap(), vec!["B.png".to_string()]);
        let png = thumbnail_png(&tex.join("B.png"), 64).unwrap();
        let thumb = image::load_from_memory(&png).unwrap().to_rgba8();
        assert_eq!(thumb.dimensions(), (64, 64));
        assert_eq!(thumb.get_pixel(32, 32).0, [200, 10, 10, 255], "the texture fills the middle");
        assert!(texture_info(&tex.join("B.png")).starts_with("PNG \u{b7} 8\u{d7}4"));
    }

    #[test]
    fn dds_thumbnails_show_the_first_row_at_the_top() {
        // The converter writes DDS top row first, as MSFS and X-Plane 12 draw
        // them. 4x8 DXT1: a red block over a blue one.
        let mut dds = b"DDS ".to_vec();
        for v in [124u32, 0x1007, 8, 4, 8, 0, 1] {
            dds.extend_from_slice(&v.to_le_bytes());
        }
        dds.resize(76, 0);
        for v in [32u32, 0x4] {
            dds.extend_from_slice(&v.to_le_bytes());
        }
        dds.extend_from_slice(b"DXT1");
        dds.resize(128, 0);
        dds.extend_from_slice(&[0x00, 0xF8, 0, 0, 0, 0, 0, 0, 0x1F, 0x00, 0, 0, 0, 0, 0, 0]);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("A.dds");
        std::fs::write(&path, dds).unwrap();
        let thumb = image::load_from_memory(&thumbnail_png(&path, 64).unwrap()).unwrap().to_rgba8();
        assert_eq!(thumb.get_pixel(32, 4).0, [255, 0, 0, 255], "top");
        assert_eq!(thumb.get_pixel(32, 60).0, [0, 0, 255, 255], "bottom");
    }
}
