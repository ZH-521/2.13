//! Command line interface definition.

use std::path::PathBuf;

use clap::{Parser, Subcommand};

/// Convert Microsoft Flight Simulator airports into X-Plane 12 scenery.
#[derive(Parser, Debug)]
#[command(name = "msfs2xp", version, about, long_about = None)]
pub struct Cli {
    /// Increase log verbosity (repeatable).
    #[arg(short, long, global = true, action = clap::ArgAction::Count)]
    pub verbose: u8,

    #[command(subcommand)]
    pub cmd: Cmd,
}

#[derive(Subcommand, Debug)]
pub enum Cmd {
    /// Convert one or more BGL files, XML files or packages into X-Plane scenery packs.
    Convert(ConvertArgs),
    /// List the airports found in the given inputs without writing anything.
    List(ListArgs),
    /// Dump the record structure of a BGL file (for reverse engineering).
    Inspect(InspectArgs),
    /// Render an HTML/SVG preview of an apt.dat file.
    Preview(PreviewArgs),
    /// Check that an apt.dat file is structurally valid.
    Validate(ValidateArgs),
    /// Convert a KTX2 texture to a full-resolution PNG image.
    Ktx2ToPng(Ktx2ToPngArgs),
    /// Convert multiple KTX2 textures into PNG files in one output folder.
    Ktx2BatchToPng(Ktx2BatchToPngArgs),
    /// Internal worker process; hidden from normal help output.
    #[command(name = "__decode-ktx2-png-worker", hide = true)]
    DecodeKtx2PngWorker(DecodeKtx2PngWorkerArgs),
}

#[derive(clap::Args, Debug)]
pub struct ConvertArgs {
    /// Inputs: .bgl, .xml, a package folder, a Community/OneStore folder, or auto:2020 / auto:2024.
    #[arg(required = true)]
    pub inputs: Vec<String>,

    /// Output directory that will hold the generated scenery pack(s).
    #[arg(short, long)]
    pub out: PathBuf,

    /// Only convert these ICAO identifiers (comma separated).
    #[arg(long, value_delimiter = ',')]
    pub icao: Vec<String>,

    /// Write every airport into one merged scenery pack.
    #[arg(long)]
    pub merge: bool,

    /// Force a record layout instead of detecting it.
    #[arg(long, default_value = "auto", value_parser = ["auto", "2020", "2024", "fsx", "p3d"])]
    pub sim: String,

    /// Jetway animation/export target: native X-Plane 12 jetways or Stairport SAM3.
    #[arg(long, default_value = "native", value_parser = ["native", "sam3"])]
    pub jetways: String,

    /// Do not union taxiway/apron polygons (faster, more rows).
    #[arg(long)]
    pub no_union: bool,

    /// Do not generate the ATC taxi network.
    #[arg(long)]
    pub no_network: bool,

    /// Do not generate painted lines and lights.
    #[arg(long)]
    pub no_lines: bool,

    /// Also write a preview.html next to each apt.dat.
    #[arg(long)]
    pub preview: bool,

    /// Also write airports.json with the intermediate model.
    #[arg(long)]
    pub json: bool,

    /// Number of packages to convert in parallel.
    #[arg(short, long)]
    pub jobs: Option<usize>,

    /// Skip converting the 3D buildings and other placed objects.
    #[arg(long)]
    pub no_objects: bool,

    /// Model level of detail to convert; 0 is the most detailed.
    #[arg(long, default_value_t = 0)]
    pub lod: usize,

    /// Step down to coarser model LODs until each model has at most this many
    /// triangles; unlimited by default (every triangle the MSFS model has), or a
    /// number such as 500000 to cap it.
    #[arg(long, default_value = "unlimited", value_parser = parse_max_tris)]
    pub max_tris: usize,

    /// Do not restore the highest-detail LOD up close for large buildings after stepping down to meet --max-tris.
    /// Reduces close-range geometry at the cost of near-field detail.
    #[arg(long)]
    pub no_finest_near: bool,

    /// Largest texture side for model textures; smaller objects get less by their size.
    #[arg(long, default_value_t = 4096)]
    pub max_texture: u32,

    /// Independent largest texture side for airport ground/grime artwork. Use 8192 on a system with sufficient VRAM to retain more source detail.
    #[arg(long, default_value_t = 4096)]
    pub ground_texture_max: u32,

    /// Also convert normal maps (surface detail) for buildings 15 m and larger.
    /// Costs video memory: X-Plane keeps normal maps uncompressed.
    #[arg(long)]
    pub normal_maps: bool,

    /// Largest normal map side with --normal-maps (they stay uncompressed in X-Plane).
    #[arg(long, default_value_t = 512)]
    pub normal_max: u32,

    /// Light opaque/glass windows of buildings at night with a generated lit-room texture.
    /// Needs --glass-opacity 100.
    #[arg(long)]
    pub glass_glow: bool,

    /// How opaque building glass is drawn, in percent (1 to 100). At 100 it is solid.
    #[arg(long, default_value_t = crate::model3d::obj8::DEFAULT_GLASS_OPACITY,
          value_parser = clap::value_parser!(u8).range(1..=100))]
    pub glass_opacity: u8,

    /// Give buildings without a night texture one made from their day texture,
    /// lit the way X-Plane's own buildings are: auto (packs without an airport,
    /// such as landmarks and city packs), on (every pack) or off.
    #[arg(long, default_value = "auto", value_parser = ["auto", "on", "off"])]
    pub night_lights: String,

    /// Texture fixes file (flips, hidden textures). By default each pack's own
    /// msfs2xp-fixes.json is used.
    #[arg(long)]
    pub fixes: Option<PathBuf>,

    /// Leave the helper lights pack authors hang in mid-air where the package
    /// puts them, instead of moving each to the lamp of the pole it belongs to.
    #[arg(long)]
    pub no_pole_lights: bool,

    /// Treat the stock MSFS lights packages hang in the air (Light_Warm,
    /// Light_Warm_Medium, Light_Cold) as models not on this PC, as before,
    /// instead of writing them from the converter's own table when no
    /// library on this PC holds them.
    #[arg(long)]
    pub no_stock_lights: bool,

    /// Leave out the glow the converter gives a small lamp head that glows
    /// by its own material but has no light in the model (a floodlight head
    /// on a terminal roof).
    #[arg(long)]
    pub no_head_glow: bool,

    /// Take each airport's ground layout (pavement, painted lines, signs, taxi
    /// routes, stands, jetways) from this X-Plane apt.dat instead of converting
    /// MSFS's, e.g. "X-Plane 12/Global Scenery/Global Airports/Earth nav data/apt.dat".
    /// Buildings and other objects are still converted; MSFS's painted markings are not.
    #[arg(long)]
    pub ground: Option<PathBuf>,
}

/// The value of `--max-tris`: a positive number caps the triangles of a model;
/// 0, "unlimited" or "none" (any case) mean no limit, which is `usize::MAX`.
fn parse_max_tris(s: &str) -> Result<usize, String> {
    if s.eq_ignore_ascii_case("unlimited") || s.eq_ignore_ascii_case("none") {
        return Ok(usize::MAX);
    }
    match s.parse::<usize>() {
        Ok(0) => Ok(usize::MAX),
        Ok(n) => Ok(n),
        Err(_) => Err(format!("`{s}` is not a number, \"unlimited\" or \"none\"")),
    }
}

impl ConvertArgs {
    /// Check the options that depend on each other: glowing glass shows
    /// lit rooms through solid glass only, so it needs full glass opacity.
    pub fn check(&self) -> anyhow::Result<()> {
        if self.glass_glow && self.glass_opacity < 100 {
            anyhow::bail!(
                "--glass-glow only works with --glass-opacity 100 (glass opacity is {}); raise the opacity or leave out --glass-glow",
                self.glass_opacity
            );
        }
        Ok(())
    }
}

#[derive(clap::Args, Debug)]
pub struct ListArgs {
    /// Inputs, as for `convert`.
    #[arg(required = true)]
    pub inputs: Vec<String>,

    /// Only list these ICAO identifiers (comma separated).
    #[arg(long, value_delimiter = ',')]
    pub icao: Vec<String>,
}

#[derive(clap::Args, Debug)]
pub struct InspectArgs {
    /// BGL file to inspect.
    pub file: PathBuf,

    /// Restrict output to one airport.
    #[arg(long)]
    pub icao: Option<String>,

    /// Hex dump unknown records.
    #[arg(long)]
    pub hex: bool,
}

#[derive(clap::Args, Debug)]
pub struct PreviewArgs {
    /// apt.dat file to render.
    pub apt: PathBuf,

    /// Output HTML file.
    #[arg(short, long)]
    pub out: PathBuf,
}

#[derive(clap::Args, Debug)]
pub struct ValidateArgs {
    /// apt.dat file to check.
    pub apt: PathBuf,
}

#[derive(clap::Args, Debug)]
pub struct Ktx2ToPngArgs {
    /// Source KTX2 texture.
    pub input: PathBuf,
    /// PNG output path (defaults to the same name with a .png extension).
    #[arg(short, long)]
    pub out: Option<PathBuf>,
}

#[derive(clap::Args, Debug)]
pub struct Ktx2BatchToPngArgs {
    /// One or more source KTX2 files.
    #[arg(required = true)]
    pub inputs: Vec<PathBuf>,
    /// Destination folder for the generated PNG files.
    #[arg(short, long)]
    pub out: PathBuf,
}

#[derive(clap::Args, Debug)]
pub struct DecodeKtx2PngWorkerArgs {
    /// Source KTX2 texture.
    pub input: PathBuf,
    /// Temporary PNG output path.
    pub output: PathBuf,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ktx2_to_png_cli_accepts_default_and_explicit_output() {
        let default = Cli::try_parse_from(["msfs2xp", "ktx2-to-png", "input.ktx2"]).unwrap();
        assert!(matches!(default.cmd, Cmd::Ktx2ToPng(Ktx2ToPngArgs { out: None, .. })));
        let explicit = Cli::try_parse_from(["msfs2xp", "ktx2-to-png", "input.ktx2", "--out", "output.png"]).unwrap();
        assert!(matches!(explicit.cmd, Cmd::Ktx2ToPng(Ktx2ToPngArgs { out: Some(_), .. })));
    }

    #[test]
    fn internal_ktx2_worker_cli_is_hidden_but_parseable() {
        let parsed = Cli::try_parse_from(["msfs2xp", "__decode-ktx2-png-worker", "input.ktx2", "output.png"]).unwrap();
        assert!(matches!(parsed.cmd, Cmd::DecodeKtx2PngWorker(_)));
    }

    fn convert(args: &[&str]) -> ConvertArgs {
        let argv = ["msfs2xp", "convert", "pkg", "-o", "out"].iter().chain(args);
        match Cli::try_parse_from(argv).unwrap().cmd {
            Cmd::Convert(a) => a,
            other => panic!("{other:?}"),
        }
    }

    fn parses(args: &[&str]) -> bool {
        let argv = ["msfs2xp", "convert", "pkg", "-o", "out"].iter().chain(args);
        Cli::try_parse_from(argv).is_ok()
    }

    #[test]
    fn glass_glow_is_off_unless_asked_for() {
        assert!(!convert(&[]).glass_glow);
        assert!(convert(&["--glass-glow", "--glass-opacity", "100"]).glass_glow);
    }

    #[test]
    fn jetway_target_defaults_to_native_and_can_select_sam3() {
        assert_eq!(convert(&[]).jetways, "native");
        assert_eq!(convert(&["--jetways", "sam3"]).jetways, "sam3");
        assert!(Cli::try_parse_from(["msfs2xp", "convert", "x.bgl", "-o", "out", "--jetways", "other"]).is_err());
    }

    #[test]
    fn night_lights_default_to_auto_and_take_on_or_off() {
        assert_eq!(convert(&[]).night_lights, "auto");
        assert_eq!(convert(&["--night-lights", "on"]).night_lights, "on");
        assert_eq!(convert(&["--night-lights", "off"]).night_lights, "off");
        assert!(Cli::try_parse_from(["msfs2xp", "convert", "x.bgl", "-o", "out", "--night-lights", "maybe"]).is_err());
        assert!(Cli::try_parse_from(["msfs2xp", "convert", "x.bgl", "-o", "out", "--night-windows", "on"]).is_err(), "the old name is gone");
    }

    #[test]
    fn glass_opacity_is_a_percent_and_50_by_default() {
        assert_eq!(convert(&[]).glass_opacity, 50);
        assert_eq!(convert(&["--glass-opacity", "80"]).glass_opacity, 80);
        assert_eq!(convert(&["--glass-opacity", "1"]).glass_opacity, 1);
        assert_eq!(convert(&["--glass-opacity", "100"]).glass_opacity, 100);
        for bad in ["0", "101", "255", "-5", "fifty"] {
            assert!(!parses(&["--glass-opacity", bad]), "{bad}");
        }
    }

    #[test]
    fn pole_lights_are_on_unless_turned_off() {
        assert!(!convert(&[]).no_pole_lights);
        assert!(convert(&["--no-pole-lights"]).no_pole_lights);
    }

    #[test]
    fn stock_lights_are_on_unless_turned_off() {
        assert!(!convert(&[]).no_stock_lights);
        assert!(convert(&["--no-stock-lights"]).no_stock_lights);
    }

    #[test]
    fn head_glows_are_on_unless_turned_off() {
        assert!(!convert(&[]).no_head_glow);
        assert!(convert(&["--no-head-glow"]).no_head_glow);
    }

    #[test]
    fn ground_texture_max_is_independent_of_model_texture_max() {
        assert_eq!(convert(&[]).max_texture, 4096);
        assert_eq!(convert(&[]).ground_texture_max, 4096);
        let args = convert(&["--max-texture", "2048", "--ground-texture-max", "8192"]);
        assert_eq!(args.max_texture, 2048);
        assert_eq!(args.ground_texture_max, 8192);
    }

    #[test]
    fn no_finest_near_is_opt_in() {
        assert!(!convert(&[]).no_finest_near);
        assert!(convert(&["--no-finest-near"]).no_finest_near);
    }

    #[test]
    fn max_tris_is_unlimited_by_default_and_takes_a_number_or_a_word() {
        assert_eq!(convert(&[]).max_tris, usize::MAX);
        for word in ["unlimited", "UNLIMITED", "none", "NONE", "None", "0"] {
            assert_eq!(convert(&["--max-tris", word]).max_tris, usize::MAX, "{word}");
        }
        assert_eq!(convert(&["--max-tris", "500000"]).max_tris, 500_000);
        assert_eq!(convert(&["--max-tris=1"]).max_tris, 1);
        for bad in ["abc", "-1", "1.5", "", "unlimit"] {
            assert!(!parses(&["--max-tris", bad]), "{bad:?}");
        }
        assert!(!parses(&["--max-tris=-1"]));
    }

    #[test]
    fn glass_glow_needs_full_glass_opacity() {
        assert!(convert(&[]).check().is_ok());
        assert!(convert(&["--glass-opacity", "60"]).check().is_ok());
        assert!(convert(&["--glass-glow", "--glass-opacity", "100"]).check().is_ok());
        let err = convert(&["--glass-glow", "--glass-opacity", "60"]).check().unwrap_err().to_string();
        assert!(err.contains("--glass-glow") && err.contains("--glass-opacity 100") && err.contains("60"), "{err}");
        assert!(convert(&["--glass-glow"]).check().is_err(), "not at the default 50");
    }
}
