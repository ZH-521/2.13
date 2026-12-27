//! The `convert`, `list` and `validate` commands.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use anyhow::Context;
use rayon::prelude::*;
use walkdir::WalkDir;

use crate::bgl::records::Variant;
use crate::cli::{ConvertArgs, ListArgs, ValidateArgs};
use crate::convert::{self, Options, Report};
use crate::model::Airport;
use crate::package::{self, Loaded, Source};
use crate::xplane::{self, apt::AptAirport, Apt};

static OBJECT_STAGE_NONCE: AtomicU64 = AtomicU64::new(1);

fn variant_hint(sim: &str) -> Option<Variant> {
    match sim {
        "fsx" => Some(Variant::Fsx),
        "p3d" => Some(Variant::P3dV5),
        _ => None,
    }
}

/// Folder names X-Plane and Windows both accept.
pub fn pack_folder_name(title: &str) -> String {
    let cleaned: String = title
        .chars()
        .map(|c| {
            if matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') {
                '-'
            } else {
                c
            }
        })
        .collect();
    let cleaned = cleaned.trim().trim_end_matches('.').to_string();
    format!(
        "{} (msfs2xp)",
        if cleaned.is_empty() {
            "Converted airport"
        } else {
            &cleaned
        }
    )
}

fn wanted(icao: &str, filter: &[String]) -> bool {
    filter.is_empty() || filter.iter().any(|f| f.eq_ignore_ascii_case(icao))
}

/// Whether X-Plane can take an airport: it rejects one with no runway,
/// water runway or helipad.
fn usable(a: &Airport) -> bool {
    !a.runways.is_empty() || !a.helipads.is_empty()
}

/// Whether a package needs a scenery-object-only pack: it has no airport
/// layout X-Plane can take, but does contain placed models, jetway records/art,
/// or airport ground geometry which can still be drawn as DSF overlays. This
/// is important for MSFS2024 add-on BGLs which describe aprons/markings and
/// stands as an overlay without duplicating the stock runway record.
fn objects_only(loaded: &Loaded, args: &ConvertArgs) -> bool {
    let has_ground_overlay = args.ground.is_none() && loaded.airports.iter().any(|airport| {
        !airport.aprons.is_empty()
            || !airport.apron_edge_lights.is_empty()
            || !airport.painted_lines.is_empty()
            || !airport.painted_polygons.is_empty()
            || !airport.projected_meshes.is_empty()
    });
    let has_jetway_records = args.ground.is_none() && loaded.airports.iter().any(|airport| {
        airport.parkings.iter().any(|parking| !parking.jetways.is_empty())
    });
    let has_jetway_art = args.ground.is_none() && crate::jetways::has_art(&loaded.airports);
    !args.no_objects
        && args.icao.is_empty()
        && !loaded.airports.iter().any(usable)
        && (!loaded.placements.is_empty() || has_ground_overlay || has_jetway_records || has_jetway_art)
}

/// Whether a package's buildings get night textures made from their day
/// textures (see `objects::ObjectOptions::night_lights`): as
/// `--night-lights` says, or with `auto`, when the package has no airport.
pub fn night_lights_on(args: &ConvertArgs, loaded: &Loaded) -> bool {
    match args.night_lights.as_str() {
        "on" => true,
        "off" => false,
        _ => objects_only(loaded, args),
    }
}

/// Convert every airport of a loaded source, isolating panics per airport.
fn convert_loaded(loaded: &Loaded, filter: &[String], opts: &Options) -> Vec<(AptAirport, Report)> {
    loaded
        .airports
        .iter()
        .filter(|a| wanted(&a.icao, filter))
        .filter(|a| {
            if !usable(a) {
                eprintln!("note: {} ({}) has no runway or helipad; skipped", a.icao, a.name);
            }
            usable(a)
        })
        .filter_map(|ap| {
            let airport = ap.clone();
            let options = *opts;
            let icao = ap.icao.clone();
            match crate::watchdog::run(format!("airport {icao} layout conversion"), move || {
                crate::watchdog::activity(format!("airport {icao}: starting layout conversion"));
                convert::convert(&airport, &options)
            }) {
                Ok(pair) => Some(pair),
                Err(reason) => {
                    eprintln!("warning: airport {} skipped: {reason}", ap.icao);
                    None
                }
            }
        })
        .collect()
}

/// The file whose presence in a scenery pack tells the openSAM plugin to
/// leave the pack's airports alone: no docking display, marshaller or
/// automatic docking of its own there (openSAM 5.4.0, `scenery.cpp`).
const NO_AUTODGS: &str = "no_autodgs.txt";

/// Write a pack's README.txt and, for a pack with airports, an empty
/// [`NO_AUTODGS`] beside it.
fn write_readme(dir: &Path, source_titles: &[String], reports: &[Report], problems: &[String]) -> anyhow::Result<()> {
    std::fs::write(dir.join("README.txt"), readme(source_titles, reports, problems)).context("writing README")?;
    if !reports.is_empty() {
        std::fs::write(dir.join(NO_AUTODGS), "").with_context(|| format!("writing {NO_AUTODGS}"))?;
    }
    Ok(())
}

fn readme(source_titles: &[String], reports: &[Report], problems: &[String]) -> String {
    let mut s = String::new();
    s.push_str("Converted by msfs2xp from Microsoft Flight Simulator scenery.\r\n\r\n");
    s.push_str("Install: copy this whole folder into \"X-Plane 12/Custom Scenery\".\r\n");
    s.push_str("X-Plane adds it to scenery_packs.ini on the next start.\r\n\r\n");
    s.push_str("Source packages:\r\n");
    for t in source_titles {
        s.push_str(&format!("  - {t}\r\n"));
    }
    s.push_str("\r\nAirports:\r\n");
    if reports.is_empty() {
        s.push_str("  none: this pack holds the package's buildings and other objects only\r\n");
    }
    for r in reports {
        s.push_str(&format!("\r\n{} {} ({})\r\n", r.icao, r.name, r.sim));
        for (k, v) in &r.converted {
            s.push_str(&format!("  converted {v:>6}  {k}\r\n"));
        }
        for (k, v) in &r.dropped {
            s.push_str(&format!("  skipped   {v:>6}  {k}\r\n"));
        }
    }
    if !reports.is_empty() {
        s.push_str(&format!(
            "\r\n{NO_AUTODGS}: with the openSAM plugin installed, this empty file stops openSAM\r\n\
             from adding its own docking display and marshaller at this pack's airports,\r\n\
             and from docking the jetways itself (its dock command, or when the beacon\r\n\
             goes off): only X-Plane's own jetway command (sim/ground_ops/jetway) docks\r\n\
             them there. Without openSAM it does nothing.\r\n"
        ));
        s.push_str(
            "\r\nIf you edit this pack in WorldEditor, keep the airport's \"Always flatten\" ticked\r\n\
             (it writes \"1302 flatten 1\" into apt.dat, as the converter does). X-Plane then\r\n\
             levels its terrain under the airport the way MSFS does. Without it every object\r\n\
             stands on X-Plane's own terrain at its origin, and furniture inside buildings\r\n\
             floats or sinks by the terrain's height.\r\n",
        );
    }
    if !problems.is_empty() {
        s.push_str("\r\nFiles that could not be read:\r\n");
        for p in problems {
            s.push_str(&format!("  - {p}\r\n"));
        }
    }
    s.push_str("\r\nThis pack is for personal use with scenery you own. Do not redistribute it.\r\n");
    s
}

/// Write the material-resolution diagnostics beside the other pack reports.
/// `Loaded::notes` are also shown in the GUI/Terminal log, but that log is easy
/// to lose after a conversion; keep the material decisions with the pack.
fn write_material_report(dir: &Path, notes: &[String]) -> anyhow::Result<()> {
    let mut text = String::from(
        "MSFS2XP material-resolution report\n\
         ================================\n\n\
         Original MSFS material images take priority. X-Plane stock images are\n\
         not substituted for an attached source texture. An unresolved material\n\
         may still receive an apt.dat surface class from a conservative tint guess;\n\
         that is a physics/surface classification, not proof that its MSFS image\n\
         was found or converted. Read the scan summary and unresolved GUID samples\n\
         below to diagnose missing MaterialLib definitions.\n\n",
    );
    if notes.is_empty() {
        text.push_str("No material-resolution notes were recorded.\n");
    } else {
        for note in notes {
            text.push_str("- ");
            text.push_str(note);
            text.push('\n');
        }
    }
    std::fs::write(dir.join("msfs2xp-materials.txt"), text)
        .with_context(|| format!("writing material report in {}", dir.display()))
}

/// Write one scenery pack and return its folder and validation problems.
fn write_pack(
    out_root: &Path,
    folder: &str,
    airports: Vec<AptAirport>,
    reports: &[Report],
    titles: &[String],
    problems: &[String],
    ground: Option<&Path>,
) -> anyhow::Result<(PathBuf, Vec<String>)> {
    let dir = out_root.join(folder);
    let nav = dir.join("Earth nav data");
    std::fs::create_dir_all(&nav).with_context(|| format!("creating {}", nav.display()))?;
    let apt = Apt { airports };
    let mut text = xplane::write(&apt);
    let mut taken = Vec::new();
    if let Some(g) = ground {
        let file = std::fs::File::open(g).with_context(|| format!("opening {}", g.display()))?;
        let merged;
        (merged, taken) = with_ground(&text, std::io::BufReader::new(file))?;
        for icao in &taken {
            println!("  ground: {icao} taken from {}", g.display());
        }
        text = merged;
    }
    // A WorldEditor facade beside each custom jetway object whose `1501`
    // rows are written (an airport taken from --ground has X-Plane's rows).
    // X-Plane draws nothing from it; it lets WorldEditor import the jetway.
    let (facades, notes) =
        xplane::jetway_facade::jetway_facades(apt.airports.iter().filter(|a| !taken.contains(&a.icao)));
    for n in notes {
        eprintln!("note: {n}");
    }
    xplane::jetway_facade::write_facades(&dir, &facades).context("writing jetway facades")?;
    let issues = match xplane::validate(&text) {
        Ok(_) => Vec::new(),
        Err(e) => e,
    };
    std::fs::write(nav.join("apt.dat"), &text).context("writing apt.dat")?;
    write_readme(&dir, titles, reports, problems)?;
    std::fs::write(dir.join("msfs2xp-report.json"), serde_json::to_string_pretty(reports)?)
        .context("writing report")?;
    Ok((dir, issues))
}

/// The ICAO of an apt.dat airport header row (land airport, seaplane base or
/// heliport).
fn airport_header(line: &str) -> Option<&str> {
    let mut f = line.split_whitespace();
    if !matches!(f.next(), Some("1" | "16" | "17")) {
        return None;
    }
    f.nth(3)
}

/// Replace each airport in `ours` with the same airport from an X-Plane
/// apt.dat (`ground`), header to the next airport, keeping ours where the
/// ground file lacks it. Returns the new text and the airports replaced.
fn with_ground(ours: &str, ground: impl std::io::BufRead) -> anyhow::Result<(String, Vec<String>)> {
    use std::collections::HashMap;
    let wanted: Vec<&str> = ours.lines().filter_map(airport_header).collect();
    let mut blocks: HashMap<String, Vec<String>> = HashMap::new();
    let mut current: Option<String> = None;
    for line in ground.lines() {
        let line = line?;
        let line = line.trim_end_matches('\r');
        if let Some(icao) = airport_header(line) {
            if current.is_some() && blocks.len() == wanted.len() {
                break;
            }
            current = wanted.contains(&icao).then(|| icao.to_string());
        } else if line.trim() == "99" {
            current = None;
        }
        if let Some(icao) = &current {
            blocks.entry(icao.clone()).or_default().push(line.to_string());
        }
    }
    let nl = if ours.contains("\r\n") { "\r\n" } else { "\n" };
    let mut out = String::with_capacity(ours.len());
    let mut skipping = false;
    let mut taken = Vec::new();
    for line in ours.lines() {
        if let Some(icao) = airport_header(line) {
            skipping = false;
            if let Some(rows) = blocks.get(icao) {
                for r in rows {
                    out.push_str(r);
                    out.push_str(nl);
                }
                taken.push(icao.to_string());
                skipping = true;
                continue;
            }
        } else if line.trim() == "99" {
            skipping = false;
        }
        if !skipping {
            out.push_str(line);
            out.push_str(nl);
        }
    }
    Ok((out, taken))
}

fn summary_row(r: &Report) -> String {
    let c = |k: &str| r.converted.get(k).copied().unwrap_or(0);
    format!(
        "{:<8} {:<34} {:>4} {:>6} {:>6} {:>6} {:>5} {:>6} {:>5}",
        r.icao,
        r.name.chars().take(34).collect::<String>(),
        c("runways") + c("water runways") + c("helipads"),
        c("apron polygons") + c("taxiway surface polygons"),
        c("painted lines") + c("taxiway centrelines") + c("taxiway edge lines") + c("hold-short bars"),
        c("taxi network edges"),
        c("ramp starts"),
        c("jetways"),
        r.warnings.len()
    )
}

/// What the objects summary line says of night textures: how many were made
/// from day textures and how many of the scenery's own were dimmed to
/// X-Plane's level and how many drawn with their emissive factor, each only
/// when there are some.
fn night_summary(r: &crate::objects::ObjectsReport) -> String {
    let mut s = String::new();
    if r.night_made > 0 {
        s.push_str(&format!(", {} night textures made", r.night_made));
    }
    if r.night_dimmed > 0 {
        s.push_str(&format!(", {} dimmed to X-Plane's level", r.night_dimmed));
    }
    if r.night_factored > 0 {
        s.push_str(&format!(", {} with their factor", r.night_factored));
    }
    s
}

/// The summary line of the projected meshes (see `crate::objects`), when the
/// package has any record, drawn or skipped; the tiles are counted when some
/// record was large enough to be cut into them (see `crate::meshtiles`).
fn projected_meshes_line(r: &crate::objects::ObjectsReport) -> Option<String> {
    if r.projected_meshes == 0 && r.projected_meshes_skipped.is_empty() {
        return None;
    }
    let skipped: usize = r.projected_meshes_skipped.iter().map(|(_, n)| n).sum();
    let tiled = if r.projected_meshes_tiled > 0 {
        format!("{} of them as {} tiles; ", r.projected_meshes_tiled, r.projected_mesh_tiles)
    } else {
        String::new()
    };
    Some(format!(
        "  projected meshes: {} drawn as draped objects ({tiled}{skipped} skipped: models in no library on this PC)",
        r.projected_meshes
    ))
}

/// The summary line of the pole lights (see `crate::poles`), for a package
/// with helper lights.
fn pole_lights_summary(r: &crate::objects::ObjectsReport) -> Option<String> {
    (r.pole_lights_moved + r.pole_lights_left > 0).then(|| {
        format!(
            "  pole lights: {} helper lights now shine from {} pole lamps; {} left where the package puts them",
            r.pole_lights_moved, r.pole_lamps_lit, r.pole_lights_left
        )
    })
}

/// One line per missing model (see `crate::standins`), most placed first, at
/// most `MISSING_SHOWN` of them and then a count of the rest, saying how many
/// placements it has at how many spots, how high, and whether it was drawn as
/// a library stand-in or left out and why.
fn missing_model_lines(verdicts: &[crate::standins::Verdict]) -> Vec<String> {
    const MISSING_SHOWN: usize = 10;
    let mut lines: Vec<String> = verdicts
        .iter()
        .take(MISSING_SHOWN)
        .map(|v| {
            let height = if v.height_m.abs() <= 1.0 {
                "on the ground".to_string()
            } else if v.height_m > 0.0 {
                format!("{:.1} m above ground", v.height_m)
            } else {
                format!("{:.1} m below ground", -v.height_m)
            };
            let fate = match v.kind {
                Some(kind) => format!("drawn as {kind}"),
                None => format!("left out ({})", v.why),
            };
            format!(
                "  missing model {}: {} placements at {} spots, {height}, {fate}",
                v.guid, v.placements, v.spots
            )
        })
        .collect();
    if verdicts.len() > MISSING_SHOWN {
        lines.push(format!("  ... {} more in msfs2xp-objects.json", verdicts.len() - MISSING_SHOWN));
    }
    lines
}

/// One line per model that failed (see `ObjectsReport::failed_models`), each
/// with its own message, at most `FAILED_SHOWN` of them and then a count of
/// the rest: a failed model is named, never only counted.
fn failed_model_lines(failed: &[String]) -> Vec<String> {
    const FAILED_SHOWN: usize = 10;
    let mut lines: Vec<String> = failed.iter().take(FAILED_SHOWN).map(|f| format!("  failed: {f}")).collect();
    if failed.len() > FAILED_SHOWN {
        lines.push(format!("  ... {} more in msfs2xp-objects.json", failed.len() - FAILED_SHOWN));
    }
    lines
}

/// What the objects summary line says of the stock lights written from the
/// converter's own table (see `crate::stock_lights`), of those among them
/// measured to a roof or other surface below them (when there are some, see
/// `ObjectsReport::stock_lights_over_surface`), and of those left out (at or
/// under the ground, or given from sea level with no airport near enough to
/// know their height above it), only for a package with some.
fn stock_lights_summary(r: &crate::objects::ObjectsReport) -> String {
    let written: usize = r.stock_lights.values().sum();
    let mut s = String::new();
    if written > 0 || r.stock_lights_skipped > 0 {
        s.push_str(&format!("; {written} stock lights written from the converter's own table"));
    }
    if r.stock_lights_over_surface > 0 {
        s.push_str(&format!(", {} measured to a roof below rather than the ground", r.stock_lights_over_surface));
    }
    if r.stock_lights_skipped > 0 {
        s.push_str(&format!(
            ", {} at or under the ground, or with no known height above it, left out",
            r.stock_lights_skipped
        ));
    }
    s
}

/// The summary line for the buildings whose first level is drawn up close
/// beside a coarser kept one (see `ObjectsReport::finest_near`), and the
/// triangles that adds; none for a package with none.
fn finest_summary(r: &crate::objects::ObjectsReport) -> Option<String> {
    let n = r.finest_near.len();
    (n > 0).then(|| {
        format!(
            "  objects: {n} building{} drawn in full up close ({:.1}M more triangles)",
            if n == 1 { "" } else { "s" },
            r.finest_triangles as f64 / 1e6
        )
    })
}

/// Convert the buildings and other placed objects of a package into the pack
/// folder `folder`, printing what was made. Returns whether anything was
/// placed in the scenery. It also returns the custom jetway models written
/// (see crate::jetways).
/// Replace only the generated object directory and DSF tiles with a completed
/// staging build. Existing scenery remains untouched until the build succeeds.
fn commit_object_stage(stage: &Path, pack_dir: &Path) -> anyhow::Result<()> {
    std::fs::create_dir_all(pack_dir)?;
    let staged_objects = stage.join("objects");
    anyhow::ensure!(staged_objects.is_dir(), "object stage did not produce an objects directory");
    let final_objects = pack_dir.join("objects");
    let previous_objects = stage.join(".previous-objects");
    if final_objects.exists() {
        std::fs::rename(&final_objects, &previous_objects)
            .with_context(|| format!("staging previous {}", final_objects.display()))?;
    }
    if let Err(error) = std::fs::rename(&staged_objects, &final_objects) {
        if previous_objects.exists() {
            let _ = std::fs::rename(&previous_objects, &final_objects);
        }
        return Err(error).with_context(|| format!("installing {}", final_objects.display()));
    }

    let final_nav = pack_dir.join("Earth nav data");
    let staged_nav = stage.join("Earth nav data");
    let previous_nav = stage.join(".previous-nav");
    let mut previous_files = Vec::<(PathBuf, PathBuf)>::new();
    let mut installed_files = Vec::<PathBuf>::new();
    let nav_result = (|| -> anyhow::Result<()> {
        if final_nav.is_dir() {
            for entry in WalkDir::new(&final_nav).min_depth(2).max_depth(2).into_iter().filter_map(Result::ok) {
                if entry.file_type().is_file() && entry.path().extension().is_some_and(|ext| ext.eq_ignore_ascii_case("dsf")) {
                    let relative = entry.path().strip_prefix(&final_nav)?;
                    let backup = previous_nav.join(relative);
                    if let Some(parent) = backup.parent() { std::fs::create_dir_all(parent)?; }
                    std::fs::rename(entry.path(), &backup)
                        .with_context(|| format!("staging previous DSF {}", entry.path().display()))?;
                    previous_files.push((backup, entry.path().to_path_buf()));
                }
            }
        }
        if staged_nav.is_dir() {
            std::fs::create_dir_all(&final_nav)?;
            for entry in WalkDir::new(&staged_nav).min_depth(2).max_depth(2).into_iter().filter_map(Result::ok) {
                if entry.file_type().is_file() && entry.path().extension().is_some_and(|ext| ext.eq_ignore_ascii_case("dsf")) {
                    let relative = entry.path().strip_prefix(&staged_nav)?;
                    let destination = final_nav.join(relative);
                    if let Some(parent) = destination.parent() { std::fs::create_dir_all(parent)?; }
                    std::fs::rename(entry.path(), &destination)
                        .with_context(|| format!("installing DSF {}", destination.display()))?;
                    installed_files.push(destination);
                }
            }
        }
        Ok(())
    })();
    if let Err(error) = nav_result {
        for path in installed_files { let _ = std::fs::remove_file(path); }
        for (backup, original) in previous_files.into_iter().rev() {
            if let Some(parent) = original.parent() { let _ = std::fs::create_dir_all(parent); }
            let _ = std::fs::rename(backup, original);
        }
        let _ = std::fs::remove_dir_all(&final_objects);
        if previous_objects.exists() { let _ = std::fs::rename(&previous_objects, &final_objects); }
        return Err(error).context("committing staged DSF tiles");
    }

    std::fs::remove_dir_all(stage).with_context(|| format!("removing completed staging folder {}", stage.display()))?;
    Ok(())
}

fn convert_objects(
    args: &ConvertArgs,
    loaded: &Loaded,
    folder: &str,
) -> anyhow::Result<(bool, bool, Vec<crate::jetways::JetwayObjects>)> {
    let dir = args.out.join(folder);
    let began = Instant::now();
    let mut opts = crate::objects::ObjectOptions {
        lod: args.lod,
        max_triangles: args.max_tris,
        keep_finest_near: !args.no_finest_near,
        max_texture: args.max_texture,
        max_ground_texture: args.ground_texture_max,
        normal_maps: args.normal_maps,
        normal_max: args.normal_max,
        fixes: args.fixes.clone(),
        decals: args.ground.is_none(),
        glass_glow: args.glass_glow,
        glass_opacity: args.glass_opacity,
        night_lights: night_lights_on(args, loaded),
        pole_lights: !args.no_pole_lights,
        stock_lights: !args.no_stock_lights,
        head_glow: !args.no_head_glow,
        stop_bars: !args.no_lines,
        painted_lines: painted_lines_wanted(args),
        source_sim: loaded.source.sim,
        sam_jetways: args.jetways == "sam3",
    };
    // The staging build must read the same pack-local manual texture fixes as
    // a direct build did before output staging was introduced.
    if opts.fixes.is_none() {
        opts.fixes = Some(dir.join(crate::fixes::FILE_NAME));
    }
    std::fs::create_dir_all(&args.out)?;
    let stage_id = OBJECT_STAGE_NONCE.fetch_add(1, Ordering::Relaxed);
    let stage_dir = args.out.join(format!(".msfs2xp-object-stage-{}-{stage_id}", std::process::id()));
    if stage_dir.exists() { std::fs::remove_dir_all(&stage_dir)?; }
    let loaded_for_worker = loaded.clone();
    let stage_for_worker = stage_dir.clone();
    let opts_for_worker = opts.clone();
    // Give each package an isolated Rayon pool. A timed-out model conversion
    // may leave a worker blocked; it must not occupy the global pool needed by
    // the next scenery package. The staging directory also prevents a detached
    // object build from overwriting the last completed output.
    let default_object_threads = std::thread::available_parallelism()
        .map_or(1, |count| count.get().min(16));
    let object_threads = args.jobs.unwrap_or(default_object_threads).max(1);
    let build_result = crate::watchdog::run(
        format!("object build for {folder}"),
        move || {
            crate::watchdog::activity("object build: creating isolated model-conversion worker pool");
            let object_progress = crate::watchdog::current();
            let pool = rayon::ThreadPoolBuilder::new()
                .num_threads(object_threads)
                .thread_name(|index| format!("msfs2xp-object-{index}"))
                .build()
                .map_err(|error| anyhow::anyhow!("could not create isolated object worker pool: {error}"))?;
            let result = pool.install(|| {
                let build = || {
                    crate::watchdog::activity("object build: preparing package and model catalog");
                    crate::objects::build(&loaded_for_worker, &stage_for_worker, &opts_for_worker)
                };
                match object_progress {
                    Some(progress) => crate::watchdog::with_progress(progress, build),
                    None => build(),
                }
            });
            if crate::watchdog::cancelled() {
                let _ = std::fs::remove_dir_all(&stage_for_worker);
            }
            result
        },
    );
    let r = match build_result {
        Ok(Ok(report)) => {
            if let Err(error) = commit_object_stage(&stage_dir, &dir) {
                eprintln!("warning: objects for {folder} were built but could not be committed: {error:#}");
                let _ = std::fs::remove_dir_all(&stage_dir);
                return Ok((false, false, Vec::new()));
            }
            report
        }
        Ok(Err(error)) => {
            let _ = std::fs::remove_dir_all(&stage_dir);
            eprintln!("warning: objects for {folder} failed: {error:#}");
            return Ok((false, false, Vec::new()));
        }
        Err(reason) => {
            if !reason.contains("no progress for") {
                // Capacity errors and panics have no live worker left behind;
                // only a true inactivity timeout may still be writing here.
                let _ = std::fs::remove_dir_all(&stage_dir);
            }
            eprintln!("warning: objects for {folder} skipped: {reason}");
            return Ok((false, false, Vec::new()));
        }
    };
    println!(
        "  objects: {} of {} placements from {} models: {} object files, {} textures ({:.0} MB), {:.1}M triangles, {} DSF tile(s), {:.0}s{}",
        r.placed,
        r.placements,
        r.models_converted,
        r.object_files,
        r.textures_written,
        r.texture_vram_mb,
        r.triangles as f64 / 1e6,
        r.dsf_tiles.len(),
        began.elapsed().as_secs_f64(),
        night_summary(&r)
    );
    if r.painted_lines > 0 {
        println!(
            "  painted lines: {} custom MSFS-to-X-Plane .lin DSF lines ({} m; {} source textures, {} generated fallbacks)",
            r.painted_lines, r.painted_line_metres, r.painted_line_source_textures, r.painted_line_generated_textures
        );
    }
    if r.projected_meshes_grouped_objects > 0 {
        println!(
            "  gate markings: {} projected-mesh model(s) split into {} grouped draped objects above their source overlay",
            r.projected_meshes_grouped_objects, r.projected_mesh_group_objects
        );
    }
    if r.projected_meshes_as_polygons > 0 {
        println!(
            "  projected meshes: {} record(s) still use {} draped .pol feature(s); see msfs2xp-objects.json to distinguish pavement and mesh-based markings",
            r.projected_meshes_as_polygons, r.projected_mesh_polygons
        );
    }
    if r.static_aircraft > 0 {
        println!("  objects: left out {} static aircraft placements", r.static_aircraft);
    }
    let stock_lights = stock_lights_summary(&r);
    if r.stock_placements > 0 || r.not_in_package > 0 || !stock_lights.is_empty() || !r.failed_models.is_empty() {
        println!(
            "  objects: {} placements use MSFS 2020 stock models; {} use stock models not on this PC (MSFS 2024 streams them){stock_lights}; {} models failed",
            r.stock_placements,
            r.not_in_package,
            r.failed_models.len()
        );
        for line in failed_model_lines(&r.failed_models) {
            println!("{line}");
        }
    }
    if r.kept_textured_lods > 0 {
        println!(
            "  objects: {} models kept over their triangle budget: their coarser levels lose their textures",
            r.kept_textured_lods
        );
    }
    const KEPT_SHOWN: usize = 10;
    for line in r.kept_over_budget.iter().take(KEPT_SHOWN) {
        println!("  objects: {line}");
    }
    if r.kept_over_budget.len() > KEPT_SHOWN {
        println!(
            "  objects: {} more models kept over their triangle budget (see msfs2xp-objects.json)",
            r.kept_over_budget.len() - KEPT_SHOWN
        );
    }
    if let Some(line) = finest_summary(&r) {
        println!("{line}");
    }
    if r.texture_fixes > 0 {
        println!("  texture fixes: {} applied", r.texture_fixes);
    }
    if r.normal_maps > 0 {
        println!("  normal maps: {} for buildings 15 m and larger", r.normal_maps);
    } else if args.normal_maps {
        println!("  normal maps: enabled, but no usable normal/COMP maps were converted; surface relief will remain flat");
    }
    if r.missing_textures.is_empty() {
        println!("  model textures: no missing or unreadable texture files reported");
    } else {
        println!(
            "  model textures: {} texture file(s) were missing or could not be decoded; inspect msfs2xp-objects.json",
            r.missing_textures.len()
        );
        for missing in r.missing_textures.iter().take(12) {
            println!("  model textures: {missing}");
        }
        if r.missing_textures.len() > 12 {
            println!("  model textures: {} additional item(s) in msfs2xp-objects.json", r.missing_textures.len() - 12);
        }
    }
    if r.solid_textures > 0 {
        println!("  material colours: {} one-colour textures for untextured materials", r.solid_textures);
    }
    if r.ground_brightness_corrected > 0 {
        println!(
            "  ground albedo: {} untinted ground/grime texture copies corrected for X-Plane's brighter draped-texture response",
            r.ground_brightness_corrected
        );
    }
    if !r.stand_ins.is_empty() {
        let total: usize = r.stand_ins.values().sum();
        let kinds: Vec<String> = r.stand_ins.iter().map(|(k, n)| format!("{n} {k}")).collect();
        println!(
            "  stand-ins: {total} X-Plane library objects for models not on this PC ({})",
            kinds.join(", ")
        );
    }
    for line in missing_model_lines(&r.stand_in_models) {
        println!("{line}");
    }
    if let Some(line) = pole_lights_summary(&r) {
        println!("{line}");
    }
    if r.ground_polygons > 0 {
        if r.ground_fallback_polygons > 0 {
            println!(
                "  ground: {} pavement polygons draped ({} use a legacy fallback texture; see msfs2xp-materials.txt for MaterialLib stand-in decisions)",
                r.ground_polygons, r.ground_fallback_polygons
            );
        } else {
            println!("  ground: {} pavement polygons draped with the package's own textures", r.ground_polygons);
        }
    }
    if r.runway_ground_lifted > 0 || r.runway_paint > 0 {
        println!(
            "  runways: {} pavement polygons and {} flat-colour paint polygons draped over X-Plane's runway pavement",
            r.runway_ground_lifted, r.runway_paint
        );
        if r.runway_paint_no_colour > 0 {
            println!("  runways: {} drawn pieces on a runway have no colour and are left out", r.runway_paint_no_colour);
        }
    }
    if let Some(line) = projected_meshes_line(&r) {
        println!("{line}");
    }
    if r.decals > 0 || !r.missing_decal_textures.is_empty() {
        println!(
            "  decals: {} textured markings draped over the pavement ({} decal textures missing)",
            r.decals,
            r.missing_decal_textures.len()
        );
    }
    if !r.jetway_models.is_empty() {
        println!("  jetways: {} models written as their own docking objects", r.jetway_models.len());
    }
    std::fs::write(dir.join("msfs2xp-objects.json"), serde_json::to_string_pretty(&r)?)?;
    Ok((true, !r.dsf_tiles.is_empty(), r.jetway_models))
}

/// Write a package with no X-Plane-usable airport as a scenery-only pack.
/// Ground overlays and package objects are still valid DSF content even when
/// the source BGL relies on a stock runway and therefore cannot contribute an
/// independent apt.dat airport. SAM3 placements are also written here when
/// selected; native apt.dat jetway rows still require a usable airport layout.
fn write_objects_pack(args: &ConvertArgs, loaded: &mut Loaded) -> anyhow::Result<(Option<PathBuf>, bool)> {
    let title = loaded.source.display_name();
    let folder = pack_folder_name(&title);
    let (build_ok, has_output) = if args.jetways == "sam3" || crate::jetways::has_art(&loaded.airports) {
        let opts = convert_options(args);
        let (_pairs, build_ok) = convert_with_jetways(args, loaded, &folder, &opts)?;
        let has_output = build_ok && args.out.join(&folder).join("objects").exists();
        (build_ok, has_output)
    } else {
        let (build_ok, has_output, _) = convert_objects(args, loaded, &folder)?;
        (build_ok, has_output)
    };
    if !build_ok || !has_output {
        return Ok((None, !build_ok));
    }
    let dir = args.out.join(&folder);
    write_readme(&dir, &[title], &[], &loaded.problems)?;
    Ok((Some(dir), false))
}

/// Convert a package's objects and then its airports when a jetway backend
/// needs custom model output. Native XP12 mode preserves the pre-SAM 1500/1501
/// apt.dat plus WED facade path. SAM3 mode instead writes local animated OBJ
/// placements and SAM.xml, then suppresses all native jetway rows before the
/// airport layout is converted.
fn convert_with_jetways(
    args: &ConvertArgs,
    loaded: &mut Loaded,
    folder: &str,
    opts: &Options,
) -> anyhow::Result<(Vec<(AptAirport, Report)>, bool)> {
    let (build_ok, _has_output, jetways) = convert_objects(args, loaded, folder)?;
    for n in crate::jetways::name_objects(&mut loaded.airports, &jetways) {
        eprintln!("note: {n}");
    }
    let scenery_dir = args.out.join(folder);
    if args.jetways == "sam3" {
        // Never reuse a previous run's SAM.xml after an object-build failure:
        // its matching OBJ files may be stale even if they still exist.
        let sam_instances = if build_ok {
            crate::jetways::write_sam_xml(
                &loaded.airports,
                &scenery_dir,
                &loaded.source.display_name(),
            )?
        } else {
            let stale = scenery_dir.join("SAM.xml");
            if stale.exists() { std::fs::remove_file(stale)?; }
            0
        };
        let sam_xml_ready = build_ok && sam_instances > 0 && scenery_dir.join("SAM.xml").is_file();
        // SAM3 instances are local OBJ placements in the DSF, not native
        // apt.dat 1500/1501 rows. Suppress every native row even when a SAM
        // model could not be exported, so X-Plane cannot silently add its
        // default jetway facade next to (or instead of) the selected backend.
        let suppressed = crate::jetways::suppress_all_jetways(&mut loaded.airports);
        if sam_xml_ready {
            eprintln!("note: generated SAM.xml with {sam_instances} custom jetway instance(s); native apt.dat jetway rows suppressed");
        } else {
            eprintln!("warning: SAM3 was selected but no valid SAM.xml could be generated; all native/default jetway rows were disabled");
        }
        if suppressed > sam_instances {
            eprintln!("warning: SAM3 mode omitted {} jetway placement(s) without a complete measured rig and exported local OBJ", suppressed - sam_instances);
        }
    } else {
        // Do not leave a stale SAM configuration when the same output pack is
        // regenerated with native XP12 jetways selected.
        let stale = scenery_dir.join("SAM.xml");
        if stale.exists() { std::fs::remove_file(stale)?; }
    }
    Ok((convert_loaded(loaded, &args.icao, opts), build_ok))
}

/// Whether a stop bar that MSFS draws flush is left out of apt.dat for the
/// object writer to place inset lights along. They are objects: with none
/// written (--no-objects, or --merge, which writes layouts only) the bar keeps
/// its code 106 row.
fn inset_stop_bars(args: &ConvertArgs) -> bool {
    !args.no_objects && !args.merge
}

/// Whether the object writer converts MSFS painted lines into package-local
/// X-Plane `.lin` DSF resources (not under --ground, nor with --no-lines).
fn painted_lines_wanted(args: &ConvertArgs) -> bool {
    !args.no_lines && args.ground.is_none()
}

/// What the converter generates for these arguments.
fn convert_options(args: &ConvertArgs) -> Options {
    Options {
        union: !args.no_union,
        network: !args.no_network,
        lines: !args.no_lines,
        inset_stop_bars: inset_stop_bars(args),
        // Custom MSFS painted lines are DSF `.lin` resources, so they need objects written too.
        dsf_lines: inset_stop_bars(args) && painted_lines_wanted(args),
    }
}

pub fn run_convert(args: &ConvertArgs) -> anyhow::Result<i32> {
    args.check()?;
    crate::texture::reset_image_conversion_state();
    let started = Instant::now();
    if let Some(jobs) = args.jobs {
        let _ = rayon::ThreadPoolBuilder::new().num_threads(jobs.max(1)).build_global();
    }
    let mut sources: Vec<Source> = Vec::new();
    for input in &args.inputs {
        let input_path = input.clone();
        let label = input.clone();
        match crate::watchdog::run(format!("input discovery {label}"), move || {
            crate::watchdog::activity(format!("discovering packages under {input_path}"));
            package::discover(&input_path)
        }) {
            Ok(Ok(found)) => sources.extend(found),
            Ok(Err(error)) => return Err(error),
            Err(reason) => eprintln!("warning: input {label} skipped: {reason}"),
        }
    }
    if sources.is_empty() {
        anyhow::bail!("no scenery packages were discovered from the supplied inputs");
    }
    let opts = convert_options(args);
    if args.preview {
        eprintln!("note: --preview is not implemented yet; open the pack in WorldEditor to inspect it");
    }
    let hint = variant_hint(&args.sim);

    let results: Vec<(Loaded, Vec<(AptAirport, Report)>)> = sources
        .par_iter()
        .filter_map(|src| {
            let source = src.clone();
            let source_name = source.name.clone();
            let loaded = match crate::watchdog::run(
                format!("package load {source_name}"),
                move || {
                    crate::watchdog::activity(format!("loading package {}: reading BGL and material data", source.name));
                    package::load(&source, hint)
                },
            ) {
                Ok(loaded) => loaded,
                Err(reason) => {
                    eprintln!("warning: package {source_name} skipped: {reason}");
                    return None;
                }
            };
            crate::watchdog::activity(format!("package {}: converting airport layouts", loaded.source.name));
            let converted = convert_loaded(&loaded, &args.icao, &opts);
            Some((loaded, converted))
        })
        .collect();

    std::fs::create_dir_all(&args.out).with_context(|| format!("creating {}", args.out.display()))?;
    println!(
        "{:<8} {:<34} {:>4} {:>6} {:>6} {:>6} {:>5} {:>6} {:>5}",
        "ICAO", "Name", "Rwy", "Pave", "Lines", "Edges", "Ramps", "Jetwy", "Warn"
    );
    let mut written = 0usize;
    let mut invalid = 0usize;
    let mut object_build_skips = 0usize;
    let mut packs = Vec::new();

    let mut emit = |folder: String,
                    pairs: Vec<(AptAirport, Report)>,
                    titles: Vec<String>,
                    problems: Vec<String>|
     -> anyhow::Result<()> {
        if pairs.is_empty() {
            return Ok(());
        }
        let (apts, reports): (Vec<_>, Vec<_>) = pairs.into_iter().unzip();
        for r in &reports {
            println!("{}", summary_row(r));
        }
        let (dir, issues) = write_pack(&args.out, &folder, apts, &reports, &titles, &problems, args.ground.as_deref())?;
        if !issues.is_empty() {
            invalid += 1;
            eprintln!(
                "warning: {} failed validation ({} issues):",
                dir.display(),
                issues.len()
            );
            for i in issues.iter().take(15) {
                eprintln!("  {i}");
            }
        }
        written += reports.len();
        packs.push(dir);
        Ok(())
    };

    // Packs of objects alone, for packages without an airport.
    let mut object_packs: Vec<PathBuf> = Vec::new();
    if args.merge {
        let mut all = Vec::new();
        let mut titles = Vec::new();
        let mut problems = Vec::new();
        let mut material_notes = Vec::new();
        for (mut loaded, mut pairs) in results {
            if objects_only(&loaded, args) {
                eprintln!(
                    "note: {} has no airport to merge; converting its objects into a pack of its own",
                    loaded.source.name
                );
                let (pack, skipped) = write_objects_pack(args, &mut loaded)?;
                if skipped { object_build_skips += 1; }
                object_packs.extend(pack);
                continue;
            }
            if args.jetways == "sam3" {
                let suppressed = crate::jetways::suppress_all_jetways(&mut loaded.airports);
                if suppressed > 0 {
                    eprintln!("warning: SAM3 mode with --merge omitted {suppressed} jetway placement(s); merged layout output does not build custom jetway objects or SAM.xml");
                }
                pairs = convert_loaded(&loaded, &args.icao, &opts);
            }
            titles.push(loaded.source.display_name());
            problems.extend(loaded.problems);
            material_notes.extend(loaded.notes);
            all.extend(pairs);
        }
        let merged_airports = !all.is_empty();
        let merged_folder = pack_folder_name("msfs2xp merged airports");
        emit(merged_folder.clone(), all, titles, problems)?;
        if args.jetways == "sam3" {
            let stale = args.out.join(&merged_folder).join("SAM.xml");
            if stale.exists() { std::fs::remove_file(stale)?; }
        }
        if merged_airports {
            write_material_report(&args.out.join(&merged_folder), &material_notes)?;
        }
        if merged_airports && !args.no_objects {
            eprintln!("note: --merge writes airport layouts only; run without --merge to convert buildings");
        }
    } else {
        for (mut loaded, pairs) in results {
            for p in &loaded.problems {
                eprintln!("note: {}: {p}", loaded.source.name);
            }
            for n in &loaded.notes {
                eprintln!("note: {n}");
            }
            let alone = objects_only(&loaded, args);
            if alone {
                eprintln!("note: {} has no airport to convert; converting its objects only", loaded.source.name);
            } else if pairs.is_empty() {
                eprintln!("note: {} contains no convertible airport", loaded.source.name);
            }
            let title = loaded.source.display_name();
            let has_airports = !pairs.is_empty();
            let folder = pack_folder_name(&title);
            if has_airports && args.jetways == "sam3" && args.no_objects {
                // SAM3 instances are backed by custom objects and SAM.xml.
                // In layout-only mode neither can be produced, so never leave
                // apt.dat's generic native jetway fallback in place.
                let suppressed = crate::jetways::suppress_all_jetways(&mut loaded.airports);
                if suppressed > 0 {
                    eprintln!("warning: SAM3 mode with --no-objects omitted {suppressed} jetway placement(s); no native fallback rows were written");
                }
                let stale = args.out.join(&folder).join("SAM.xml");
                if stale.exists() { std::fs::remove_file(stale)?; }
                let pairs = convert_loaded(&loaded, &args.icao, &opts);
                emit(folder.clone(), pairs, vec![title], loaded.problems.clone())?;
                write_material_report(&args.out.join(&folder), &loaded.notes)?;
            } else if has_airports && !args.no_objects && (args.jetways == "sam3" || crate::jetways::has_art(&loaded.airports)) {
                // SAM3 selection is authoritative even when the scenery has
                // no art folder or the rig cannot be exported: the guarded
                // object-first pass removes every native fallback row.
                let (pairs, object_build_ok) = convert_with_jetways(args, &mut loaded, &folder, &opts)?;
                if !object_build_ok { object_build_skips += 1; }
                emit(folder.clone(), pairs, vec![title], loaded.problems.clone())?;
                write_material_report(&args.out.join(&folder), &loaded.notes)?;
            } else {
                emit(folder.clone(), pairs, vec![title], loaded.problems.clone())?;
                if has_airports && !args.no_objects {
                    let (object_build_ok, _has_output, _) = convert_objects(args, &loaded, &folder)?;
                    if !object_build_ok { object_build_skips += 1; }
                } else if alone {
                    let (pack, skipped) = write_objects_pack(args, &mut loaded)?;
                    if skipped { object_build_skips += 1; }
                    object_packs.extend(pack);
                }
                if has_airports {
                    write_material_report(&args.out.join(&folder), &loaded.notes)?;
                }
            }
        }
    }

    for p in packs.iter().chain(&object_packs) {
        println!("wrote {}", p.display());
    }
    let seconds = started.elapsed().as_secs_f64();
    if object_packs.is_empty() {
        println!("{written} airport(s) in {seconds:.1}s");
    } else {
        println!("{written} airport(s) and {} pack(s) of objects only in {seconds:.1}s", object_packs.len());
    }
    if object_build_skips > 0 {
        eprintln!(
            "warning: conversion completed with {} skipped object build(s); airport layout files may exist, but those packages are incomplete. See the preceding object-build/watchdog diagnostics.",
            object_build_skips,
        );
    }
    Ok(if written == 0 && object_packs.is_empty() {
        2
    } else if invalid > 0 || object_build_skips > 0 {
        3
    } else {
        0
    })
}

pub fn run_list(args: &ListArgs) -> anyhow::Result<i32> {
    let mut total = 0;
    let mut objects_alone = 0;
    for input in &args.inputs {
        for src in package::discover(input)? {
            let loaded = package::load(&src, None);
            println!(
                "{}  [{}]  {} BGL files, {} model libraries, {} placed objects",
                src.display_name(),
                src.sim.label(),
                src.files.len(),
                loaded.model_libraries.len(),
                loaded.placements.len()
            );
            for a in loaded.airports.iter().filter(|a| wanted(&a.icao, &args.icao)) {
                total += 1;
                println!(
                    "  {:<8} {:<34} runways {:>2}  stands {:>4}  taxi paths {:>5}  aprons {:>6}  lines {:>5}",
                    a.icao,
                    a.name.chars().take(34).collect::<String>(),
                    a.runways.len(),
                    a.parkings.len(),
                    a.taxi_paths.len(),
                    a.aprons.len(),
                    a.painted_lines.len()
                );
            }
            for p in &loaded.problems {
                println!("  note: {p}");
            }
            let has_ground_overlay = loaded.airports.iter().any(|airport| {
                !airport.aprons.is_empty()
                    || !airport.apron_edge_lights.is_empty()
                    || !airport.painted_lines.is_empty()
                    || !airport.painted_polygons.is_empty()
                    || !airport.projected_meshes.is_empty()
            });
            let has_jetway_records = loaded.airports.iter().any(|airport| {
                airport.parkings.iter().any(|parking| !parking.jetways.is_empty())
            });
            let has_jetway_art = crate::jetways::has_art(&loaded.airports);
            if (!loaded.placements.is_empty() || has_ground_overlay || has_jetway_records || has_jetway_art)
                && !loaded.airports.iter().any(usable)
            {
                objects_alone += 1;
                println!("  note: no X-Plane-usable airport; {} placed objects, airport ground overlays and/or jetways convert as a scenery-only pack", loaded.placements.len());
            }
        }
    }
    // A package without an airport is still worth converting for its
    // objects, unless particular airports were asked for.
    Ok(if total == 0 && (objects_alone == 0 || !args.icao.is_empty()) { 2 } else { 0 })
}

pub fn run_validate(args: &ValidateArgs) -> anyhow::Result<i32> {
    let text = std::fs::read_to_string(&args.apt).with_context(|| format!("reading {}", args.apt.display()))?;
    match xplane::validate(&text) {
        Ok(r) => {
            println!(
                "valid: {} airport(s), {} rows, {} runways, {} pavements, {} lines, {} network nodes, {} edges, {} ramps, {} jetways",
                r.airports, r.rows, r.runways, r.pavements, r.lines, r.network_nodes, r.network_edges, r.ramp_starts, r.jetways
            );
            Ok(0)
        }
        Err(errors) => {
            for e in &errors {
                println!("{e}");
            }
            println!("{} problem(s)", errors.len());
            Ok(1)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn material_resolution_report_is_written_at_pack_root() {
        let dir = tempfile::tempdir().unwrap();
        let notes = vec!["VHHH: 3 unknown materials, 1 stock stand-in texture".to_string()];
        write_material_report(dir.path(), &notes).unwrap();
        let path = dir.path().join("msfs2xp-materials.txt");
        let contents = std::fs::read_to_string(path).unwrap();
        assert!(contents.contains("Original MSFS material images take priority"));
        assert!(contents.contains(&notes[0]));
    }


    #[test]
    fn the_projected_meshes_line_counts_tiles_only_when_there_are_some() {
        let mut r = crate::objects::ObjectsReport::default();
        assert_eq!(projected_meshes_line(&r), None);
        r.projected_meshes = 462;
        r.projected_meshes_skipped = vec![("g".into(), 3)];
        assert_eq!(
            projected_meshes_line(&r).unwrap(),
            "  projected meshes: 462 drawn as draped objects (3 skipped: models in no library on this PC)"
        );
        r.projected_meshes_tiled = 13;
        r.projected_mesh_tiles = 611;
        assert_eq!(
            projected_meshes_line(&r).unwrap(),
            "  projected meshes: 462 drawn as draped objects (13 of them as 611 tiles; 3 skipped: models in no library on this PC)"
        );
    }
    #[test]
    fn pack_names_are_filesystem_safe() {
        assert_eq!(
            pack_folder_name("KORD Chicago O'Hare International"),
            "KORD Chicago O'Hare International (msfs2xp)"
        );
        assert_eq!(pack_folder_name("A/B: C?"), "A-B- C- (msfs2xp)");
        assert_eq!(pack_folder_name("  "), "Converted airport (msfs2xp)");
    }

    #[test]
    fn ground_layout_replaces_our_airport_only() {
        let ours = "I\n1200 msfs2xp\n\n1 28 0 0 OMDB Ours\n100 ours\n1500 jetway\n\n1 600 0 0 KORD Ours\n100 kord\n\n99\n";
        let ground = "I\r\n1200 gateway\r\n\r\n1 10 0 0 EGLL Heathrow\r\n100 egll\r\n\r\n1     62 0 0 OMDB Dubai Intl\r\n110 2 0.25 0 apron\r\n1500 gate\r\n\r\n1 5 0 0 OMDM Minhad\r\n100 omdm\r\n99\r\n";
        let (text, taken) = with_ground(ours, ground.as_bytes()).unwrap();
        assert_eq!(taken, vec!["OMDB".to_string()]);
        assert!(text.contains("1     62 0 0 OMDB Dubai Intl\n110 2 0.25 0 apron\n1500 gate\n"));
        assert!(!text.contains("100 ours") && !text.contains("1500 jetway"), "our OMDB rows are gone");
        assert!(text.contains("1 600 0 0 KORD Ours\n100 kord\n"), "an airport the ground file lacks stays");
        assert!(!text.contains("EGLL") && !text.contains("OMDM"), "other ground airports are not copied");
        assert!(text.trim_end().ends_with("99"));
    }

    #[test]
    fn glowing_glass_below_full_opacity_stops_before_converting() {
        use clap::Parser;
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("out");
        let argv = ["msfs2xp", "convert", "pkg", "-o", out.to_str().unwrap(), "--glass-glow", "--glass-opacity", "60"];
        let crate::cli::Cmd::Convert(args) = crate::cli::Cli::try_parse_from(argv).unwrap().cmd else { unreachable!() };
        let err = run_convert(&args).unwrap_err().to_string();
        assert!(err.contains("--glass-glow") && err.contains("--glass-opacity 100"), "{err}");
        assert!(!out.exists(), "nothing written");
    }

    /// `msfs2xp convert` with these arguments.
    fn convert_args(argv: &[&str]) -> ConvertArgs {
        use clap::Parser;
        let argv = ["msfs2xp", "convert"].iter().chain(argv);
        match crate::cli::Cli::try_parse_from(argv).unwrap().cmd {
            crate::cli::Cmd::Convert(a) => a,
            other => panic!("{other:?}"),
        }
    }

    /// A binary glTF of one flat triangle, 10 m on a side.
    fn triangle_glb() -> Vec<u8> {
        let mut bin = Vec::new();
        for p in [[0f32, 0.0, 0.0], [10.0, 0.0, 0.0], [0.0, 0.0, 10.0]] {
            for c in p.iter().chain(&[0.0, 1.0, 0.0]) {
                bin.extend_from_slice(&c.to_le_bytes());
            }
        }
        for i in [0u16, 1, 2] {
            bin.extend_from_slice(&i.to_le_bytes());
        }
        bin.resize(bin.len().next_multiple_of(4), 0);
        let mut json = format!(
            r#"{{"asset":{{"version":"2.0"}},"scene":0,"scenes":[{{"nodes":[0]}}],"nodes":[{{"mesh":0}}],
            "meshes":[{{"primitives":[{{"attributes":{{"POSITION":0,"NORMAL":1}},"indices":2}}]}}],
            "buffers":[{{"byteLength":{}}}],
            "bufferViews":[{{"buffer":0,"byteOffset":0,"byteLength":72,"byteStride":24}},{{"buffer":0,"byteOffset":72,"byteLength":6}}],
            "accessors":[
              {{"bufferView":0,"componentType":5126,"count":3,"type":"VEC3"}},
              {{"bufferView":0,"byteOffset":12,"componentType":5126,"count":3,"type":"VEC3"}},
              {{"bufferView":1,"componentType":5123,"count":3,"type":"SCALAR"}}]}}"#,
            bin.len()
        )
        .into_bytes();
        json.resize(json.len().next_multiple_of(4), b' ');
        let mut glb = b"glTF".to_vec();
        for v in [2, 12 + 8 + json.len() + 8 + bin.len(), json.len()] {
            glb.extend_from_slice(&(v as u32).to_le_bytes());
        }
        glb.extend_from_slice(b"JSON");
        glb.extend_from_slice(&json);
        glb.extend_from_slice(&(bin.len() as u32).to_le_bytes());
        glb.extend_from_slice(b"BIN\0");
        glb.extend_from_slice(&bin);
        glb
    }

    /// [`triangle_glb`] on a node 5 m east that turns once round +Y in 4 s,
    /// in an animation named "Spin".
    fn spinning_triangle_glb() -> Vec<u8> {
        let mut bin = Vec::new();
        for p in [[0f32, 0.0, 0.0], [10.0, 0.0, 0.0], [0.0, 0.0, 10.0]] {
            for c in p.iter().chain(&[0.0, 1.0, 0.0]) {
                bin.extend_from_slice(&c.to_le_bytes());
            }
        }
        for i in [0u16, 1, 2] {
            bin.extend_from_slice(&i.to_le_bytes());
        }
        bin.resize(80, 0);
        for t in 0..5 {
            bin.extend_from_slice(&(t as f32).to_le_bytes());
        }
        for k in 0..5 {
            let h = (45.0 * k as f32).to_radians();
            for c in [0.0, h.sin(), 0.0, h.cos()] {
                bin.extend_from_slice(&c.to_le_bytes());
            }
        }
        let mut json = format!(
            r#"{{"asset":{{"version":"2.0"}},"scene":0,"scenes":[{{"nodes":[0]}}],"nodes":[{{"mesh":0,"translation":[5,0,0]}}],
            "meshes":[{{"primitives":[{{"attributes":{{"POSITION":0,"NORMAL":1}},"indices":2}}]}}],
            "animations":[{{"name":"Spin","channels":[{{"sampler":0,"target":{{"node":0,"path":"rotation"}}}}],"samplers":[{{"input":3,"output":4}}]}}],
            "buffers":[{{"byteLength":{}}}],
            "bufferViews":[{{"buffer":0,"byteOffset":0,"byteLength":72,"byteStride":24}},{{"buffer":0,"byteOffset":72,"byteLength":6}},
              {{"buffer":0,"byteOffset":80,"byteLength":20}},{{"buffer":0,"byteOffset":100,"byteLength":80}}],
            "accessors":[
              {{"bufferView":0,"componentType":5126,"count":3,"type":"VEC3"}},
              {{"bufferView":0,"byteOffset":12,"componentType":5126,"count":3,"type":"VEC3"}},
              {{"bufferView":1,"componentType":5123,"count":3,"type":"SCALAR"}},
              {{"bufferView":2,"componentType":5126,"count":5,"type":"SCALAR"}},
              {{"bufferView":3,"componentType":5126,"count":5,"type":"VEC4"}}]}}"#,
            bin.len()
        )
        .into_bytes();
        json.resize(json.len().next_multiple_of(4), b' ');
        let mut glb = b"glTF".to_vec();
        for v in [2, 12 + 8 + json.len() + 8 + bin.len(), json.len()] {
            glb.extend_from_slice(&(v as u32).to_le_bytes());
        }
        glb.extend_from_slice(b"JSON");
        glb.extend_from_slice(&json);
        glb.extend_from_slice(&(bin.len() as u32).to_le_bytes());
        glb.extend_from_slice(b"BIN\0");
        glb.extend_from_slice(&bin);
        glb
    }

    /// A package like Tuwaiq Designs' Riyadh landmarks: a model library with
    /// one building, one placement of it in Riyadh, and no airport.
    fn landmark_package(root: &Path) -> String {
        let xml = r#"<ModelInfo name="LANDMARK"><LODS><LOD ModelFile="LANDMARK_LOD0.gltf"/></LODS></ModelInfo>"#;
        landmark_package_with(root, xml, &triangle_glb())
    }

    /// [`landmark_package`] with its model's ModelInfo XML and level 0 given.
    fn landmark_package_with(root: &Path, xml: &str, glb: &[u8]) -> String {
        use crate::bgl::file::SECTION_SCENERY_OBJECT;
        use crate::bgl::modellib::SECTION_MODEL_DATA;
        use crate::bgl::records::scenery::SO_LIBRARY_OBJECT;
        use crate::bgl::testutil::{BglBuilder, Bytes};
        let guid = [0x5A; 16];
        let chunk = |id: &[u8; 4], body: &[u8]| {
            let mut c = id.to_vec();
            c.extend_from_slice(&(body.len() as u32).to_le_bytes());
            c.extend_from_slice(body);
            if body.len() % 2 == 1 {
                c.push(0);
            }
            c
        };
        let mut form = b"GLTF".to_vec();
        form.extend(chunk(b"GXML", xml.as_bytes()));
        form.extend(chunk(b"GLBD", &chunk(b"GLB\0", glb)));
        let model = chunk(b"RIFF", &form);
        // The library's index: GUID, offset from the index, size.
        let index = Bytes::new().raw(&guid).u32(24).u32(model.len() as u32).raw(&model).done();
        let placement = Bytes::new()
            .u16(SO_LIBRARY_OBJECT)
            .u16(64)
            .pos2(24.7136, 46.6753)
            .i32(0)
            .u16(0x0001) // above ground
            .zeros(10) // pitch, bank, heading and two unknowns
            .zeros(16) // instance id
            .raw(&guid)
            .f32(1.0)
            .done();
        let pkg = root.join("tuwaiqdesigns-landmarks-riyadh");
        let scenery = pkg.join("Scenery");
        std::fs::create_dir_all(&scenery).unwrap();
        std::fs::write(pkg.join("manifest.json"), r#"{"title":"riyadhcituwaiq","content_type":"SCENERY"}"#).unwrap();
        std::fs::write(scenery.join("model.BGL"), BglBuilder::new().section(SECTION_MODEL_DATA, vec![index]).build()).unwrap();
        std::fs::write(scenery.join("objects.bgl"), BglBuilder::new().section(SECTION_SCENERY_OBJECT, vec![placement]).build())
            .unwrap();
        pkg.display().to_string()
    }

    /// A binary glTF of boxes (min corner, max corner, material), one
    /// primitive each, with the given materials (a JSON array).
    fn boxes_glb(parts: &[([f32; 3], [f32; 3], usize)], materials: &str) -> Vec<u8> {
        boxes_glb_with(parts, materials, "")
    }

    /// [`boxes_glb`] with `node` (a JSON object, such as a light) as a
    /// second root node when not empty.
    fn boxes_glb_with(parts: &[([f32; 3], [f32; 3], usize)], materials: &str, node: &str) -> Vec<u8> {
        let (mut bin, mut views, mut accessors, mut prims) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        for (n, &(lo, hi, material)) in parts.iter().enumerate() {
            let start = bin.len();
            for i in 0..8 {
                let p = [0, 1, 2].map(|k| if i >> k & 1 == 0 { lo[k] } else { hi[k] });
                for c in p.iter().chain(&[0.0, 1.0, 0.0]) {
                    bin.extend_from_slice(&c.to_le_bytes());
                }
            }
            let idx = bin.len();
            let sides: [u16; 36] = [
                0, 1, 3, 0, 3, 2, 4, 6, 7, 4, 7, 5, 0, 4, 5, 0, 5, 1, 2, 3, 7, 2, 7, 6, 0, 2, 6, 0, 6, 4, 1, 5, 7, 1, 7, 3,
            ];
            for i in sides {
                bin.extend_from_slice(&i.to_le_bytes());
            }
            views.push(format!(r#"{{"buffer":0,"byteOffset":{start},"byteLength":192,"byteStride":24}}"#));
            views.push(format!(r#"{{"buffer":0,"byteOffset":{idx},"byteLength":72}}"#));
            let (v, a) = (2 * n, 3 * n);
            accessors.push(format!(r#"{{"bufferView":{v},"componentType":5126,"count":8,"type":"VEC3"}}"#));
            accessors.push(format!(r#"{{"bufferView":{v},"byteOffset":12,"componentType":5126,"count":8,"type":"VEC3"}}"#));
            accessors.push(format!(r#"{{"bufferView":{},"componentType":5123,"count":36,"type":"SCALAR"}}"#, v + 1));
            prims.push(format!(
                r#"{{"attributes":{{"POSITION":{a},"NORMAL":{}}},"indices":{},"material":{material}}}"#,
                a + 1,
                a + 2
            ));
        }
        let (roots, nodes) = if node.is_empty() {
            ("0".to_string(), r#"{"mesh":0}"#.to_string())
        } else {
            ("0,1".to_string(), format!(r#"{{"mesh":0}},{node}"#))
        };
        let mut json = format!(
            r#"{{"asset":{{"version":"2.0"}},"scene":0,"scenes":[{{"nodes":[{roots}]}}],"nodes":[{nodes}],
            "meshes":[{{"primitives":[{}]}}],"materials":{materials},"buffers":[{{"byteLength":{}}}],
            "bufferViews":[{}],"accessors":[{}]}}"#,
            prims.join(","),
            bin.len(),
            views.join(","),
            accessors.join(",")
        )
        .into_bytes();
        json.resize(json.len().next_multiple_of(4), b' ');
        let mut glb = b"glTF".to_vec();
        for v in [2, 12 + 8 + json.len() + 8 + bin.len(), json.len()] {
            glb.extend_from_slice(&(v as u32).to_le_bytes());
        }
        glb.extend_from_slice(b"JSON");
        glb.extend_from_slice(&json);
        glb.extend_from_slice(&(bin.len() as u32).to_le_bytes());
        glb.extend_from_slice(b"BIN\0");
        glb.extend_from_slice(&bin);
        glb
    }

    /// Where the test pole stands, and its heading.
    const POLE_AT: (f64, f64) = (24.7136, 46.6753);
    const POLE_HEADING: f64 = 299.0;

    /// A package of an apron mast and a helper light, as Mombasa's: the mast
    /// (`POLE`) is a 20 m shaft carrying a 4 m frame with a glowing housing
    /// face at 20.5 m on its +Z side (emissive factor, no emissive texture),
    /// placed at heading 299; the helper (`HELPER`) is one macro light 21 m
    /// up pointing down (180 degrees, 120 cd, orange), no mesh, placed 30 m
    /// east of the mast. No airport. `site` gives the mast's scale and the
    /// heights above the ground the two are placed at. `more` are other
    /// placements, each (metres east of the mast, metres above the ground,
    /// the model's GUID as text), upright, facing north, at scale 1.
    fn pole_package(root: &Path, site: Site, more: &[(f64, f64, &str)]) -> String {
        use crate::bgl::file::SECTION_SCENERY_OBJECT;
        use crate::bgl::modellib::SECTION_MODEL_DATA;
        use crate::bgl::records::scenery::SO_LIBRARY_OBJECT;
        use crate::bgl::testutil::{BglBuilder, Bytes};
        let chunk = |id: &[u8; 4], body: &[u8]| {
            let mut c = id.to_vec();
            c.extend_from_slice(&(body.len() as u32).to_le_bytes());
            c.extend_from_slice(body);
            if body.len() % 2 == 1 {
                c.push(0);
            }
            c
        };
        let model = |name: &str, glb: Vec<u8>| {
            let xml = format!(r#"<ModelInfo name="{name}"><LODS><LOD ModelFile="{name}_LOD0.gltf"/></LODS></ModelInfo>"#);
            let mut form = b"GLTF".to_vec();
            form.extend(chunk(b"GXML", xml.as_bytes()));
            form.extend(chunk(b"GLBD", &chunk(b"GLB\0", &glb)));
            chunk(b"RIFF", &form)
        };
        let pole = model(
            "POLE",
            boxes_glb(
                &[
                    ([-0.15, 0.0, -0.15], [0.15, 20.0, 0.15], 0),
                    ([-2.0, 20.0, -0.15], [2.0, 21.0, 0.15], 0),
                    ([-0.45, 20.3, 0.2], [0.45, 20.7, 0.2], 1),
                ],
                r#"[{"name":"steel"},{"name":"lamp","emissiveFactor":[1,1,1]}]"#,
            ),
        );
        let helper = model(
            "HELPER",
            crate::model3d::glb::tests::nodes_glb(
                r#"[{"name":"Light","translation":[0,21,0],"rotation":[0.70710678,0,0,0.70710678],
                "extensions":{"ASOBO_macro_light":{"color":[1.0,0.445,0.0],"cone_angle":180.0,"flash_frequency":0,"intensity":120.0}}}]"#,
            ),
        );
        let (pole_guid, helper_guid) = ([0x5A; 16], [0x6B; 16]);
        // The library's index (GUID, offset from the index, size), then the models.
        let first = Bytes::new().raw(&pole_guid).u32(48).u32(pole.len() as u32).done();
        let rest = Bytes::new()
            .raw(&helper_guid)
            .u32(48 + pole.len() as u32)
            .u32(helper.len() as u32)
            .raw(&pole)
            .raw(&helper)
            .done();
        let placed = |lat: f64, lon: f64, up: f64, pitch: f64, heading: f64, guid: &[u8; 16], scale: f32| {
            Bytes::new()
                .u16(SO_LIBRARY_OBJECT)
                .u16(64)
                .pos2(lat, lon)
                .i32((up * 1000.0).round() as i32)
                .u16(0x0001) // above ground
                .u16(angle_u16(pitch))
                .zeros(2) // bank
                .u16(angle_u16(heading))
                .zeros(4) // two unknowns
                .zeros(16) // instance id
                .raw(guid)
                .f32(scale)
                .done()
        };
        let east_30m = 30.0 / (111_320.0 * POLE_AT.0.to_radians().cos());
        let pkg = root.join("test-airport-pole-lights");
        let scenery = pkg.join("Scenery");
        std::fs::create_dir_all(&scenery).unwrap();
        std::fs::write(pkg.join("manifest.json"), r#"{"title":"poletest","content_type":"SCENERY"}"#).unwrap();
        std::fs::write(scenery.join("model.BGL"), BglBuilder::new().section(SECTION_MODEL_DATA, vec![first, rest]).build()).unwrap();
        let mut placements = vec![
            placed(POLE_AT.0, POLE_AT.1, site.pole_up, site.pole_pitch, POLE_HEADING, &pole_guid, site.scale),
            placed(POLE_AT.0, POLE_AT.1 + east_30m, site.helper_up, 0.0, 0.0, &helper_guid, 1.0),
        ];
        for &(east, up, guid) in more {
            let guid = guid.parse::<crate::bgl::guid::Guid>().unwrap().0;
            placements.push(placed(POLE_AT.0, POLE_AT.1 + east_30m * east / 30.0, up, 0.0, 0.0, &guid, 1.0));
        }
        std::fs::write(scenery.join("objects.bgl"), BglBuilder::new().section(SECTION_SCENERY_OBJECT, placements).build()).unwrap();
        pkg.display().to_string()
    }

    /// The mast's scale, the heights above the ground the mast and the
    /// helper light are placed at, in metres, and the mast's pitch in degrees.
    #[derive(Clone, Copy)]
    struct Site {
        scale: f32,
        pole_up: f64,
        helper_up: f64,
        pole_pitch: f64,
    }

    /// Both on the ground, the mast upright at its own size.
    const ON_THE_GROUND: Site = Site {
        scale: 1.0,
        pole_up: 0.0,
        helper_up: 0.0,
        pole_pitch: 0.0,
    };

    /// An angle in degrees as a placement record's 16-bit fraction of a turn.
    fn angle_u16(deg: f64) -> u16 {
        (deg.rem_euclid(360.0) / 360.0 * 65_536.0).round() as u32 as u16
    }

    /// Convert the pole package with `extra` arguments: the pack folder, the
    /// object files on disk, and its one DSF tile, parsed.
    fn convert_pole_package(
        extra: &[&str],
        site: Site,
    ) -> (tempfile::TempDir, PathBuf, Vec<String>, crate::xplane::dsf::tests::Parsed) {
        convert_pole_package_with(extra, site, &[])
    }

    /// [`convert_pole_package`] with `more` placements (see [`pole_package`]).
    fn convert_pole_package_with(
        extra: &[&str],
        site: Site,
        more: &[(f64, f64, &str)],
    ) -> (tempfile::TempDir, PathBuf, Vec<String>, crate::xplane::dsf::tests::Parsed) {
        let dir = tempfile::tempdir().unwrap();
        let pkg = pole_package(dir.path(), site, more);
        let out = dir.path().join("out");
        let mut argv = vec![pkg.as_str(), "-o", out.to_str().unwrap()];
        argv.extend(extra);
        assert_eq!(run_convert(&convert_args(&argv)).unwrap(), 0);
        let pack = out.join("poletest (msfs2xp)");
        let mut files: Vec<String> = std::fs::read_dir(pack.join("objects"))
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.path().is_file())
            .map(|e| e.file_name().to_string_lossy().to_string())
            .collect();
        files.sort();
        let dsf = std::fs::read(pack.join("Earth nav data").join("+20+040").join("+24+046.dsf")).unwrap();
        let parsed = crate::xplane::dsf::tests::parse(&dsf);
        (dir, pack, files, parsed)
    }

    #[test]
    fn a_helper_light_shines_from_the_lamp_of_its_pole() {
        let (_dir, pack, files, dsf) = convert_pole_package(&[], ON_THE_GROUND);
        assert!(!files.iter().any(|f| f.starts_with("HELPER")), "the helper's object is gone: {files:?}");
        assert!(!dsf.objects.iter().any(|o| o.contains("HELPER")), "{:?}", dsf.objects);
        let lamps: Vec<&String> = files.iter().filter(|f| f.contains("_lamps")).collect();
        assert_eq!(lamps.len(), 1, "{files:?}");
        let lamps_at = dsf.objects.iter().position(|o| o.ends_with(lamps[0].as_str())).expect("listed");
        // Every object stands at the pole's point and heading, the lamps too.
        assert!(dsf.placements.iter().any(|p| p.3 == lamps_at), "{:?}", dsf.placements);
        for &(lat, lon, heading, _) in &dsf.placements {
            assert!((lat - POLE_AT.0).abs() < 1e-6 && (lon - POLE_AT.1).abs() < 1e-6, "{lat} {lon}");
            assert!((heading - POLE_HEADING).abs() < 0.01, "{heading}");
        }
        // The light at the housing, in the pole's object frame (x and z turned
        // round): (0, 20.5, -0.2); 100 x 20.5^2 cd, a sixth of it as glare.
        let text = std::fs::read_to_string(pack.join("objects").join(lamps[0])).unwrap();
        let line = |kind: &str| -> Vec<String> {
            let l = text.lines().find(|l| l.starts_with(&format!("LIGHT_PARAM {kind}"))).unwrap_or_else(|| panic!("{text}"));
            l.split_whitespace().map(str::to_string).collect()
        };
        let (spill, glare) = (line("spot_params_sp_pm"), line("spot_params_bb_pm"));
        let at = |t: &[String]| [2, 3, 4].map(|i| t[i].parse::<f64>().unwrap());
        let d = at(&spill).iter().zip([0.0, 20.5, -0.2]).map(|(a, b)| (a - b).powi(2)).sum::<f64>().sqrt();
        assert!(d < 0.3, "{spill:?}");
        assert_eq!(at(&glare), at(&spill));
        let cd = |s: &str| s.trim_end_matches("cd").parse::<f64>().unwrap();
        let (spill_cd, glare_cd) = (cd(&spill[9]), cd(&glare[8]));
        assert!((spill_cd / 42_025.0 - 1.0).abs() < 0.05, "{spill_cd}");
        assert!((glare_cd - spill_cd / 6.0).abs() <= 1.0, "{glare_cd}");
        let report: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(pack.join("msfs2xp-objects.json")).unwrap()).unwrap();
        // A count of 0 is left out.
        let n = |k: &str| report.get(k).map_or(Some(0), serde_json::Value::as_u64);
        assert_eq!((n("pole_lights_moved"), n("pole_lamps_lit"), n("pole_lights_left")), (Some(1), Some(1), Some(0)));
        assert!(report.get("pole_lights_left").is_none());
    }

    #[test]
    fn a_stock_light_hung_by_a_pole_lamp_takes_no_part_in_the_pole_lights() {
        // A stock Light_Warm hung where the helper light hangs, 30 m east of
        // the mast and 21 m up. Taken for a helper light, it would light the
        // lamp in its place, being the brighter.
        let light_warm = "{db0162e7-91a2-46e9-81b7-55a66cec8839}";
        let (_dir, pack, files, _) = convert_pole_package(&[], ON_THE_GROUND);
        let (_with_dir, with_pack, with_files, with_dsf) =
            convert_pole_package_with(&[], ON_THE_GROUND, &[(30.0, 21.0, light_warm)]);
        let lamps: Vec<&String> = files.iter().filter(|f| f.contains("_lamps")).collect();
        assert_eq!(lamps.len(), 1, "{files:?}");
        let mut expected = files.clone();
        expected.push("Light_Warm_h84_0.obj".to_string());
        expected.sort();
        assert_eq!(with_files, expected);
        let read = |pack: &Path, f: &str| std::fs::read_to_string(pack.join("objects").join(f)).unwrap();
        assert_eq!(read(&with_pack, lamps[0]), read(&pack, lamps[0]), "the lamp keeps the helper's own light");
        // The stock light stays where the author hung it.
        let at = with_dsf.objects.iter().position(|o| o.ends_with("Light_Warm_h84_0.obj")).expect("listed");
        let rows: Vec<_> = with_dsf.placements.iter().filter(|p| p.3 == at).collect();
        assert_eq!(rows.len(), 1);
        let east = (rows[0].1 - POLE_AT.1) * 111_320.0 * POLE_AT.0.to_radians().cos();
        assert!((east - 30.0).abs() < 0.1, "{east}");
        let report: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(with_pack.join("msfs2xp-objects.json")).unwrap()).unwrap();
        assert_eq!((report["pole_lights_moved"].as_u64(), report.get("pole_lights_left")), (Some(1), None));
        assert_eq!(report["stock_lights"]["Light_Warm"], 1);
    }

    #[test]
    fn without_stock_lights_a_stock_light_is_missing_as_before() {
        let light_warm = "{db0162e7-91a2-46e9-81b7-55a66cec8839}";
        let (_dir, pack, files, _) = convert_pole_package(&[], ON_THE_GROUND);
        let (_off_dir, off_pack, off_files, _) =
            convert_pole_package_with(&["--no-stock-lights"], ON_THE_GROUND, &[(30.0, 21.0, light_warm)]);
        assert_eq!(off_files, files);
        let read = |pack: &Path, f: &str| std::fs::read_to_string(pack.join(f)).unwrap();
        for f in &files {
            assert_eq!(read(&off_pack.join("objects"), f), read(&pack.join("objects"), f), "{f}");
        }
        let report: serde_json::Value = serde_json::from_str(&read(&off_pack, "msfs2xp-objects.json")).unwrap();
        assert_eq!(report["not_in_package"], 1);
        assert_eq!(report["missing_models"], serde_json::json!([[light_warm, 1]]));
        assert!(report.get("stock_lights").is_none() && report.get("stock_lights_skipped").is_none(), "{report}");
    }

    #[test]
    fn a_scaled_lifted_pole_takes_the_light_in_its_own_frame() {
        // The mast drawn at scale 1.5, placed 4 m up; the helper light 13.75 m
        // up, so at 34.75 m, the lamp's height. The housing (0, 20.5, 0.2) is
        // drawn at (0, 20.5 x 1.5 + 4, -0.2 x 1.5) in the mast's object.
        let site = Site {
            scale: 1.5,
            pole_up: 4.0,
            helper_up: 13.75,
            pole_pitch: 0.0,
        };
        let (_dir, pack, files, _) = convert_pole_package(&[], site);
        let lamps: Vec<&String> = files.iter().filter(|f| f.contains("_lamps")).collect();
        assert_eq!(lamps.len(), 1, "{files:?}");
        assert!(lamps[0].starts_with("POLE_s1500_h16_lamps"), "{}", lamps[0]);
        let text = std::fs::read_to_string(pack.join("objects").join(lamps[0])).unwrap();
        let spill: Vec<f64> = text
            .lines()
            .find(|l| l.starts_with("LIGHT_PARAM spot_params_sp_pm"))
            .unwrap_or_else(|| panic!("{text}"))
            .split_whitespace()
            .skip(2)
            .take(8)
            .map(|t| t.trim_end_matches("cd").parse().unwrap())
            .collect();
        let d = spill[..3].iter().zip([0.0, 34.75, -0.3]).map(|(a, b)| (a - b).powi(2)).sum::<f64>().sqrt();
        assert!(d < 0.3, "{spill:?}");
        // A lifted mast's lamp is measured from the plane the mast stands
        // on: 100 x 30.75^2.
        assert!((spill[7] / 94_556.0 - 1.0).abs() < 0.05, "{spill:?}");
    }

    #[test]
    fn a_pole_between_quarter_metres_and_its_lamps_stand_at_its_exact_height() {
        // The mast 4.1 m up: its objects are lifted 4 m, as at 4 m, and its
        // rows carry the other 0.1 m, the lamps' row with them. The helper
        // light, 13.75 m up, is on a quarter metre and stays on the ground.
        let site = Site {
            scale: 1.5,
            pole_up: 4.1,
            helper_up: 13.75,
            pole_pitch: 0.0,
        };
        let (_dir, _pack, files, dsf) = convert_pole_package(&["--no-pole-lights"], site);
        assert!(files.iter().any(|f| f == "POLE_s1500_h16_0.obj"), "{files:?}");
        let pole_at = dsf.objects.iter().position(|o| o.contains("POLE_s1500_h16_")).expect("listed");
        let helper_at = dsf.objects.iter().position(|o| o.contains("HELPER")).expect("listed");
        let height_of = |object: usize| {
            let i = dsf.placements.iter().position(|p| p.3 == object).expect("placed");
            dsf.heights[i]
        };
        let pole = height_of(pole_at).expect("a height row");
        assert!((pole - 0.1).abs() < 0.001, "{pole}");
        assert_eq!(height_of(helper_at), None);
        // With the pole lights pass, the lamps go with their pole.
        let (_dir, _pack, files, dsf) = convert_pole_package(&[], site);
        let lamps = files.iter().find(|f| f.contains("_lamps")).expect("a lamps object");
        let lamps_at = dsf.objects.iter().position(|o| o.ends_with(lamps.as_str())).expect("listed");
        assert_eq!(dsf.placements.len(), dsf.heights.len());
        for (p, h) in dsf.placements.iter().zip(&dsf.heights) {
            let h = h.unwrap_or_else(|| panic!("{} on the ground", dsf.objects[p.3]));
            assert!((h - 0.1).abs() < 0.001, "{}: {h}", dsf.objects[p.3]);
        }
        assert!(dsf.placements.iter().any(|p| p.3 == lamps_at));
    }

    #[test]
    fn a_mast_laid_flat_takes_no_helper_light() {
        // Pitched a quarter turn the mast lies on the ground, as it is drawn,
        // so it has no lamp head for the helper light to move to.
        let (_dir, _pack, files, _) = convert_pole_package(&[], Site { pole_pitch: 90.0, ..ON_THE_GROUND });
        assert!(files.iter().any(|f| f == "POLE_p900_0.obj"), "{files:?}");
        assert!(files.iter().any(|f| f.starts_with("HELPER")), "the helper stays: {files:?}");
        assert!(!files.iter().any(|f| f.contains("_lamps")), "{files:?}");
    }

    #[test]
    fn a_leaning_mast_takes_the_light_at_its_lamp_as_drawn() {
        // Pitched 2 degrees, the housing (0, 20.5, 0.2) leans 20.5 x sin 2 =
        // 0.72 m along the mast's Z, either way: 0.5 or 0.9 m off the
        // mast's foot in plan, where upright it is 0.2 m.
        let (_dir, pack, files, _) = convert_pole_package(&[], Site { pole_pitch: 2.0, ..ON_THE_GROUND });
        let lamps: Vec<&String> = files.iter().filter(|f| f.contains("_lamps")).collect();
        assert_eq!(lamps.len(), 1, "{files:?}");
        assert!(lamps[0].starts_with("POLE_p20_lamps"), "{}", lamps[0]);
        let text = std::fs::read_to_string(pack.join("objects").join(lamps[0])).unwrap();
        let at: Vec<f64> = text
            .lines()
            .find(|l| l.starts_with("LIGHT_PARAM spot_params_sp_pm"))
            .unwrap_or_else(|| panic!("{text}"))
            .split_whitespace()
            .skip(2)
            .take(3)
            .map(|t| t.parse().unwrap())
            .collect();
        let plan = at[0].hypot(at[2]);
        assert!(at[0].abs() < 0.1 && (0.4..1.1).contains(&plan), "{at:?}");
    }

    /// A package of one slab, 2 m wide and 20 m high and deep (half its
    /// diagonal 14.2 m, under the 15 m of a building), drawn with a 512x512
    /// texture, placed at `placements` (longitude, pitch, heading). No
    /// airport.
    fn slab_package(root: &Path, placements: &[(f64, f64, f64)]) -> String {
        use crate::bgl::file::SECTION_SCENERY_OBJECT;
        use crate::bgl::modellib::SECTION_MODEL_DATA;
        use crate::bgl::records::scenery::SO_LIBRARY_OBJECT;
        use crate::bgl::testutil::{BglBuilder, Bytes};
        let chunk = |id: &[u8; 4], body: &[u8]| {
            let mut c = id.to_vec();
            c.extend_from_slice(&(body.len() as u32).to_le_bytes());
            c.extend_from_slice(body);
            if body.len() % 2 == 1 {
                c.push(0);
            }
            c
        };
        let materials = r#"[{"name":"wall","pbrMetallicRoughness":{"baseColorTexture":{"index":0}}}],
            "textures":[{"source":0}],"images":[{"uri":"..\\TEXTURE\\SLAB.PNG.DDS"}]"#;
        let glb = boxes_glb(&[([-1.0, 0.0, -10.0], [1.0, 20.0, 10.0], 0)], materials);
        let xml = r#"<ModelInfo name="SLAB"><LODS><LOD ModelFile="SLAB_LOD0.gltf"/></LODS></ModelInfo>"#;
        let mut form = b"GLTF".to_vec();
        form.extend(chunk(b"GXML", xml.as_bytes()));
        form.extend(chunk(b"GLBD", &chunk(b"GLB\0", &glb)));
        let model = chunk(b"RIFF", &form);
        let guid = [0x5A; 16];
        let index = Bytes::new().raw(&guid).u32(24).u32(model.len() as u32).raw(&model).done();
        let records = placements
            .iter()
            .map(|&(lon, pitch, heading)| {
                Bytes::new()
                    .u16(SO_LIBRARY_OBJECT)
                    .u16(64)
                    .pos2(24.7136, lon)
                    .i32(0)
                    .u16(0x0001) // above ground
                    .u16(angle_u16(pitch))
                    .zeros(2) // bank
                    .u16(angle_u16(heading))
                    .zeros(4) // two unknowns
                    .zeros(16) // instance id
                    .raw(&guid)
                    .f32(1.0)
                    .done()
            })
            .collect();
        let pkg = root.join("test-landmarks-slab");
        let scenery = pkg.join("Scenery");
        one_colour_dds_sized(&scenery.join("TEXTURE").join("SLAB.PNG.DDS"), 0xF800, 512);
        std::fs::write(pkg.join("manifest.json"), r#"{"title":"slab","content_type":"SCENERY"}"#).unwrap();
        std::fs::write(scenery.join("model.BGL"), BglBuilder::new().section(SECTION_MODEL_DATA, vec![index]).build()).unwrap();
        std::fs::write(scenery.join("objects.bgl"), BglBuilder::new().section(SECTION_SCENERY_OBJECT, records).build()).unwrap();
        pkg.display().to_string()
    }

    /// Files of a folder by name.
    type Files<T> = std::collections::BTreeMap<String, T>;

    /// Convert the slab package placed at `placements` (see
    /// [`slab_package`]) with textures at most 1024 a side: its object files
    /// by name, its texture files by name, and its one DSF tile, parsed.
    fn convert_slab_package(placements: &[(f64, f64, f64)]) -> (Files<String>, Files<Vec<u8>>, crate::xplane::dsf::tests::Parsed) {
        let dir = tempfile::tempdir().unwrap();
        let pkg = slab_package(dir.path(), placements);
        let out = dir.path().join("out");
        assert_eq!(run_convert(&convert_args(&[&pkg, "-o", out.to_str().unwrap(), "--max-texture", "1024"])).unwrap(), 0);
        let pack = out.join("slab (msfs2xp)");
        let files = |d: &Path| -> Files<Vec<u8>> {
            std::fs::read_dir(d)
                .unwrap()
                .filter_map(Result::ok)
                .filter(|e| e.path().is_file())
                .map(|e| (e.file_name().to_string_lossy().to_string(), std::fs::read(e.path()).unwrap()))
                .collect()
        };
        let objects = files(&pack.join("objects")).into_iter().map(|(f, b)| (f, String::from_utf8(b).unwrap())).collect();
        let textures = files(&pack.join("objects").join("textures"));
        let dsf = std::fs::read(pack.join("Earth nav data").join("+20+040").join("+24+046.dsf")).unwrap();
        (objects, textures, crate::xplane::dsf::tests::parse(&dsf))
    }

    #[test]
    fn a_tilted_placement_is_a_variant_of_its_own_drawn_as_far_and_textured_as_the_upright_one() {
        // Pitched 45 degrees, the slab's box grows to half a diagonal of 20 m:
        // measured on the tilted model it would be a building (a night
        // texture made from its day texture), drawn farther, with a texture
        // twice the size. Size goes by the model as MSFS stores it.
        let (objects, textures, dsf) = convert_slab_package(&[(46.6753, 0.0, 0.0), (46.6763, 45.0, 30.0)]);
        let names: Vec<&str> = objects.keys().map(String::as_str).collect();
        assert_eq!(names, ["SLAB_0.obj", "SLAB_p450_0.obj"]);
        let (upright, tilted) = (&objects["SLAB_0.obj"], &objects["SLAB_p450_0.obj"]);
        let lines = |text: &str, head: &str| -> Vec<String> {
            text.lines().filter(|l| l.starts_with(head)).map(str::to_string).collect()
        };
        for head in ["TEXTURE", "ATTR_LOD", "GLOBAL_"] {
            assert_eq!(lines(tilted, head), lines(upright, head), "{head}");
        }
        assert_eq!(textures.keys().collect::<Vec<_>>(), ["SLAB.dds"]);
        assert_eq!(crate::texture::load(&textures["SLAB.dds"]).unwrap().width, 512, "a 14.2 m model's");
        // The tilted copy is the upright one turned: every vertex as far from
        // the origin, not every one where it was.
        let points = |text: &str| -> Vec<[f64; 3]> {
            lines(text, "VT ")
                .iter()
                .map(|l| {
                    let v: Vec<f64> = l.split_whitespace().skip(1).take(3).map(|t| t.parse().unwrap()).collect();
                    [v[0], v[1], v[2]]
                })
                .collect()
        };
        let (a, b) = (points(upright), points(tilted));
        assert_eq!(a.len(), b.len());
        for (p, q) in a.iter().zip(&b) {
            let len = |v: &[f64; 3]| (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
            assert!((len(p) - len(q)).abs() < 1e-3, "{p:?} {q:?}");
        }
        assert_ne!(a, b);
        // Both placed at their own heading.
        let mut placed: Vec<(&str, f64)> = dsf
            .placements
            .iter()
            .map(|p| (dsf.objects[p.3].rsplit('/').next().unwrap(), (p.2 * 100.0).round() / 100.0))
            .collect();
        placed.sort_by(|x, y| x.0.cmp(y.0));
        assert_eq!(placed, [("SLAB_0.obj", 0.0), ("SLAB_p450_0.obj", 30.0)]);
        // The upright copy is written as it is without the tilted one.
        let (alone, ..) = convert_slab_package(&[(46.6753, 0.0, 0.0)]);
        assert_eq!(alone.keys().collect::<Vec<_>>(), ["SLAB_0.obj"]);
        assert_eq!(&alone["SLAB_0.obj"], upright);
    }

    /// Convert a package of one helper light placed at `pitch` and `bank`:
    /// an omni light 21 m up and a 50 m sheet 50 m under its ground, as
    /// Orbx Dubai's city lights carry. Its object's text and the report.
    fn convert_sheet_light(pitch: f64, bank: f64) -> (String, serde_json::Value) {
        use crate::bgl::file::SECTION_SCENERY_OBJECT;
        use crate::bgl::modellib::SECTION_MODEL_DATA;
        use crate::bgl::records::scenery::SO_LIBRARY_OBJECT;
        use crate::bgl::testutil::{BglBuilder, Bytes};
        let chunk = |id: &[u8; 4], body: &[u8]| {
            let mut c = id.to_vec();
            c.extend_from_slice(&(body.len() as u32).to_le_bytes());
            c.extend_from_slice(body);
            if body.len() % 2 == 1 {
                c.push(0);
            }
            c
        };
        let glb = boxes_glb_with(
            &[([-25.0, -50.1, -25.0], [25.0, -50.0, 25.0], 0)],
            r#"[{"name":"sheet"}]"#,
            r#"{"name":"Light","translation":[0,21,0],
            "extensions":{"ASOBO_macro_light":{"color":[1.0,0.9,0.7],"cone_angle":360.0,"flash_frequency":0,"intensity":120.0}}}"#,
        );
        let xml = r#"<ModelInfo name="SHEETLIGHT"><LODS><LOD ModelFile="SHEETLIGHT_LOD0.gltf"/></LODS></ModelInfo>"#;
        let mut form = b"GLTF".to_vec();
        form.extend(chunk(b"GXML", xml.as_bytes()));
        form.extend(chunk(b"GLBD", &chunk(b"GLB\0", &glb)));
        let model = chunk(b"RIFF", &form);
        let guid = [0x5A; 16];
        let index = Bytes::new().raw(&guid).u32(24).u32(model.len() as u32).raw(&model).done();
        let placement = Bytes::new()
            .u16(SO_LIBRARY_OBJECT)
            .u16(64)
            .pos2(24.7136, 46.6753)
            .i32(0)
            .u16(0x0001) // above ground
            .u16(angle_u16(pitch))
            .u16(angle_u16(bank))
            .zeros(6) // heading and two unknowns
            .zeros(16) // instance id
            .raw(&guid)
            .f32(1.0)
            .done();
        let dir = tempfile::tempdir().unwrap();
        let pkg = dir.path().join("test-landmarks-sheet");
        let scenery = pkg.join("Scenery");
        std::fs::create_dir_all(&scenery).unwrap();
        std::fs::write(pkg.join("manifest.json"), r#"{"title":"sheet","content_type":"SCENERY"}"#).unwrap();
        std::fs::write(scenery.join("model.BGL"), BglBuilder::new().section(SECTION_MODEL_DATA, vec![index]).build()).unwrap();
        std::fs::write(scenery.join("objects.bgl"), BglBuilder::new().section(SECTION_SCENERY_OBJECT, vec![placement]).build())
            .unwrap();
        let out = dir.path().join("out");
        assert_eq!(run_convert(&convert_args(&[pkg.to_str().unwrap(), "-o", out.to_str().unwrap()])).unwrap(), 0);
        let pack = out.join("sheet (msfs2xp)");
        let objects: Vec<PathBuf> = std::fs::read_dir(pack.join("objects"))
            .unwrap()
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x == "obj"))
            .collect();
        assert_eq!(objects.len(), 1, "{objects:?}");
        let report = serde_json::from_str(&std::fs::read_to_string(pack.join("msfs2xp-objects.json")).unwrap()).unwrap();
        (std::fs::read_to_string(&objects[0]).unwrap(), report)
    }

    #[test]
    fn a_tilted_light_with_nothing_above_its_ground_turns_its_light_and_not_its_sheet() {
        // Turned whole, a bank of 180 lifts the sheet 50 m into the sky and
        // a pitch of 75 half of it; nobody is meant to see it, so it stays
        // where it is. The light turns: 21 m up becomes 21 cos(angle).
        for (pitch, bank, cos) in [(0.0, 180.0, -1.0), (75.0, 0.0, 75f64.to_radians().cos())] {
            let (text, report) = convert_sheet_light(pitch, bank);
            let heights: Vec<f64> = text
                .lines()
                .filter_map(|l| l.strip_prefix("VT "))
                .map(|l| l.split_whitespace().nth(1).unwrap().parse().unwrap())
                .collect();
            assert!(!heights.is_empty() && heights.iter().all(|&y| y < -49.0), "{pitch} {bank}: {heights:?}");
            let light: Vec<f64> = text
                .lines()
                .find(|l| l.starts_with("LIGHT_PARAM "))
                .unwrap_or_else(|| panic!("{pitch} {bank}: {text}"))
                .split_whitespace()
                .skip(2)
                .take(3)
                .map(|t| t.parse().unwrap())
                .collect();
            assert!((light[1] - 21.0 * cos).abs() < 0.01, "{pitch} {bank}: {light:?}");
            // No flare field: no glare; no lamp body: still a helper light.
            assert!(!text.contains("spot_params_bb"), "{pitch} {bank}: {text}");
            assert_eq!(report.get("pole_lights_left").and_then(serde_json::Value::as_u64), Some(1), "{pitch} {bank}: {report}");
        }
    }

    #[test]
    fn a_tilted_model_s_far_level_is_tilted_too() {
        // A 30 m tower (see `building_model`) with a far level, pitched 45
        // degrees: no corner of either level stays 30 m up.
        use crate::bgl::file::SECTION_SCENERY_OBJECT;
        use crate::bgl::modellib::SECTION_MODEL_DATA;
        use crate::bgl::records::scenery::SO_LIBRARY_OBJECT;
        use crate::bgl::testutil::{BglBuilder, Bytes};
        let dir = tempfile::tempdir().unwrap();
        let model = building_model("TOWER", "WALL.PNG.DDS", true);
        let guid = [0x5A; 16];
        let index = Bytes::new().raw(&guid).u32(24).u32(model.len() as u32).raw(&model).done();
        let placement = Bytes::new()
            .u16(SO_LIBRARY_OBJECT)
            .u16(64)
            .pos2(24.7136, 46.6753)
            .i32(0)
            .u16(0x0001) // above ground
            .u16(angle_u16(45.0))
            .zeros(8) // bank, heading and two unknowns
            .zeros(16) // instance id
            .raw(&guid)
            .f32(1.0)
            .done();
        let pkg = dir.path().join("test-landmarks-tower");
        let scenery = pkg.join("Scenery");
        one_colour_dds(&scenery.join("TEXTURE").join("WALL.PNG.DDS"), 0xF800);
        std::fs::write(pkg.join("manifest.json"), r#"{"title":"tower","content_type":"SCENERY"}"#).unwrap();
        std::fs::write(scenery.join("model.BGL"), BglBuilder::new().section(SECTION_MODEL_DATA, vec![index]).build()).unwrap();
        std::fs::write(scenery.join("objects.bgl"), BglBuilder::new().section(SECTION_SCENERY_OBJECT, vec![placement]).build())
            .unwrap();
        let out = dir.path().join("out");
        assert_eq!(run_convert(&convert_args(&[pkg.to_str().unwrap(), "-o", out.to_str().unwrap()])).unwrap(), 0);
        let text = std::fs::read_to_string(out.join("tower (msfs2xp)").join("objects").join("TOWER_p450_0.obj")).unwrap();
        assert_eq!(text.matches("ATTR_LOD ").count(), 2, "a near and a far level: {text}");
        let top = text
            .lines()
            .filter_map(|l| l.strip_prefix("VT "))
            .map(|l| l.split_whitespace().nth(1).unwrap().parse::<f64>().unwrap())
            .fold(f64::MIN, f64::max);
        // 30 cos 45 + 10 sin 45 = 28.3 m at most.
        assert!(top < 28.5, "{top}");
    }

    #[test]
    fn without_pole_lights_the_helper_stays_where_the_package_puts_it() {
        let (_dir, pack, files, dsf) = convert_pole_package(&["--no-pole-lights"], ON_THE_GROUND);
        assert!(files.iter().any(|f| f.starts_with("HELPER")), "{files:?}");
        assert!(!files.iter().any(|f| f.contains("_lamps")), "{files:?}");
        let helper_at = dsf.objects.iter().position(|o| o.contains("HELPER")).expect("listed");
        let helper = dsf.placements.iter().find(|p| p.3 == helper_at).expect("placed");
        assert!(helper.1 > POLE_AT.1 + 1e-4, "east of the pole: {helper:?}");
        let report = std::fs::read_to_string(pack.join("msfs2xp-objects.json")).unwrap();
        assert!(!report.contains("pole_lights"), "{report}");
    }

    #[test]
    fn a_package_without_airports_converts_its_objects() {
        // Landmark and city packs place buildings but have no airport. They
        // used to come out as nothing, with exit code 2. These are the
        // window's arguments for Riyadh's landmarks.
        let dir = tempfile::tempdir().unwrap();
        let pkg = landmark_package(dir.path());
        let out = dir.path().join("out");
        let args = convert_args(&[
            &pkg, "-o", out.to_str().unwrap(), "--normal-maps", "--normal-max", "512", "--no-network", "--no-union",
            "--max-texture", "2048", "--glass-opacity", "20",
        ]);
        assert_eq!(run_convert(&args).unwrap(), 0);
        let pack = out.join("riyadhcituwaiq (msfs2xp)");
        let nav = pack.join("Earth nav data");
        assert!(nav.join("+20+040").join("+24+046.dsf").is_file(), "the building is placed");
        let objects: Vec<_> = std::fs::read_dir(pack.join("objects")).unwrap().filter_map(Result::ok).filter(|e| e.path().is_file()).collect();
        assert_eq!(objects.len(), 1, "{objects:?}");
        assert!(!nav.join("apt.dat").exists(), "no airport, so no apt.dat");
        assert!(pack.join("README.txt").is_file());
        // No airport for openSAM to leave alone.
        assert!(!pack.join("no_autodgs.txt").exists());
        assert!(!std::fs::read_to_string(pack.join("README.txt")).unwrap().contains("no_autodgs"));
    }

    #[test]
    fn a_pack_with_an_airport_keeps_opensams_own_docking_display_away() {
        let out = tempfile::tempdir().unwrap();
        let loaded = loaded_with(vec![], vec![usable_airport()]);
        let (apts, reports): (Vec<_>, Vec<_>) = convert_loaded(&loaded, &[], &Options::default()).into_iter().unzip();
        assert_eq!(apts.len(), 1);
        let (dir, _) = write_pack(out.path(), "pack", apts, &reports, &["test".into()], &[], None).unwrap();
        // An empty file in the pack's root, which the openSAM plugin looks
        // for, and a sentence on it in the pack's README.
        assert_eq!(std::fs::read(dir.join("no_autodgs.txt")).unwrap(), b"");
        let readme = std::fs::read_to_string(dir.join("README.txt")).unwrap();
        assert!(readme.contains("no_autodgs.txt") && readme.contains("openSAM"), "{readme}");
        // openSAM no longer docks there itself either; X-Plane's command does.
        assert!(readme.contains("beacon") && readme.contains("sim/ground_ops/jetway"), "{readme}");
    }

    #[test]
    fn the_readme_tells_worldeditor_users_to_keep_always_flatten() {
        let out = tempfile::tempdir().unwrap();
        let loaded = loaded_with(vec![], vec![usable_airport()]);
        let (apts, reports): (Vec<_>, Vec<_>) = convert_loaded(&loaded, &[], &Options::default()).into_iter().unzip();
        assert_eq!(apts.len(), 1);
        let (dir, _) = write_pack(out.path(), "pack", apts, &reports, &["test".into()], &[], None).unwrap();
        // A WorldEditor export without "Always flatten" drops the converter's
        // flatten line, and objects then stand on X-Plane's uneven terrain.
        let text = std::fs::read_to_string(dir.join("README.txt")).unwrap();
        assert!(text.contains("Always flatten") && text.contains("1302 flatten 1"), "{text}");
        // A pack with no airport has no apt.dat to flatten.
        let no_airport = readme(&["test".into()], &[], &[]);
        assert!(!no_airport.contains("Always flatten"), "{no_airport}");
    }

    #[test]
    fn a_part_the_model_plays_by_itself_turns_in_x_plane() {
        // The same model, once with its XML naming the animation AutoPlay and
        // once without: only the first turns.
        for (type_param, moves) in [(r#" typeParam="AutoPlay""#, true), ("", false)] {
            let dir = tempfile::tempdir().unwrap();
            let xml = format!(
                r#"<ModelInfo name="LANDMARK"><LODS><LOD ModelFile="LANDMARK_LOD0.gltf"/></LODS><Animation name="Spin" guid="{{0b1c2d3e-0000-0000-0000-000000000000}}" type="Standard"{type_param}/></ModelInfo>"#
            );
            let pkg = landmark_package_with(dir.path(), &xml, &spinning_triangle_glb());
            let out = dir.path().join("out");
            assert_eq!(run_convert(&convert_args(&[&pkg, "-o", out.to_str().unwrap()])).unwrap(), 0);
            let objects = out.join("riyadhcituwaiq (msfs2xp)").join("objects");
            let texts: Vec<String> = std::fs::read_dir(&objects)
                .unwrap()
                .filter_map(Result::ok)
                .filter(|e| e.path().extension().is_some_and(|x| x == "obj"))
                .map(|e| std::fs::read_to_string(e.path()).unwrap())
                .collect();
            assert_eq!(texts.len(), 1);
            let text = &texts[0];
            if moves {
                assert!(text.contains("\nANIM_rotate_begin ") && text.contains("\nANIM_keyframe_loop 4.0000\n"), "{text}");
                assert!(text.contains("\nANIM_trans -5.0000 0.0000 0.0000 -5.0000 0.0000 0.0000 0 0 no_ref\n"), "{text}");
            } else {
                assert!(!text.contains("ANIM_"), "{text}");
            }
        }
    }

    #[test]
    fn merging_puts_a_package_without_airports_in_a_pack_of_its_own() {
        let dir = tempfile::tempdir().unwrap();
        let pkg = landmark_package(dir.path());
        let out = dir.path().join("out");
        let args = convert_args(&[&pkg, "-o", out.to_str().unwrap(), "--merge"]);
        assert_eq!(run_convert(&args).unwrap(), 0);
        let pack = out.join("riyadhcituwaiq (msfs2xp)");
        assert!(pack.join("Earth nav data").join("+20+040").join("+24+046.dsf").is_file());
        assert!(!out.join(pack_folder_name("msfs2xp merged airports")).exists(), "no airports to merge");
    }

    #[test]
    fn a_package_without_airports_is_left_out_without_objects_or_when_airports_are_picked() {
        let dir = tempfile::tempdir().unwrap();
        let pkg = landmark_package(dir.path());
        let out = dir.path().join("out");
        for extra in ["--no-objects", "--icao=OERK"] {
            let args = convert_args(&[&pkg, "-o", out.to_str().unwrap(), extra]);
            assert_eq!(run_convert(&args).unwrap(), 2, "{extra}: nothing to convert");
            assert!(!out.join("riyadhcituwaiq (msfs2xp)").exists(), "{extra}");
        }
    }

    /// A model library entry of a building named `name` drawn with `texture`;
    /// with `far`, a second level of a third of its triangles, which the
    /// converter keeps for distant views.
    fn building_model(name: &str, texture: &str, far: bool) -> Vec<u8> {
        let chunk = |id: &[u8; 4], body: &[u8]| {
            let mut c = id.to_vec();
            c.extend_from_slice(&(body.len() as u32).to_le_bytes());
            c.extend_from_slice(body);
            if body.len() % 2 == 1 {
                c.push(0);
            }
            c
        };
        let materials = format!(
            r#"[{{"name":"wall","pbrMetallicRoughness":{{"baseColorTexture":{{"index":0}}}}}}],
                "textures":[{{"source":0}}],"images":[{{"uri":"..\\TEXTURE\\{texture}"}}]"#
        );
        let one_box = ([0.0, 0.0, 0.0], [10.0, 10.0, 10.0], 0);
        let mut levels = vec![if far {
            boxes_glb(&[one_box, ([0.0, 10.0, 0.0], [10.0, 20.0, 10.0], 0), ([0.0, 20.0, 0.0], [10.0, 30.0, 10.0], 0)], &materials)
        } else {
            boxes_glb(&[one_box], &materials)
        }];
        if far {
            levels.push(boxes_glb(&[([0.0, 0.0, 0.0], [10.0, 30.0, 10.0], 0)], &materials));
        }
        let lods: String = (0..levels.len()).map(|l| format!(r#"<LOD ModelFile="{name}_LOD{l}.gltf"/>"#)).collect();
        let xml = format!(r#"<ModelInfo name="{name}"><LODS>{lods}</LODS></ModelInfo>"#);
        let mut form = b"GLTF".to_vec();
        form.extend(chunk(b"GXML", xml.as_bytes()));
        form.extend(chunk(b"GLBD", &levels.iter().flat_map(|glb| chunk(b"GLB\0", glb)).collect::<Vec<u8>>()));
        chunk(b"RIFF", &form)
    }

    /// A library object placed in Riyadh at longitude `lon`.
    fn placed_object(lon: f64, guid: &[u8; 16]) -> Vec<u8> {
        use crate::bgl::records::scenery::SO_LIBRARY_OBJECT;
        crate::bgl::testutil::Bytes::new()
            .u16(SO_LIBRARY_OBJECT)
            .u16(64)
            .pos2(24.7136, lon)
            .i32(0)
            .u16(0x0001) // above ground
            .zeros(10) // pitch, bank, heading and two unknowns
            .zeros(16) // instance id
            .raw(guid)
            .f32(1.0)
            .done()
    }

    /// An 8x8 DXT1 texture of one RGB565 colour with its whole mip chain,
    /// saved as `path`.
    fn one_colour_dds(path: &Path, rgb565: u16) {
        one_colour_dds_sized(path, rgb565, 8);
    }

    /// [`one_colour_dds`] `side` texels a side (a power of two).
    fn one_colour_dds_sized(path: &Path, rgb565: u16, side: u32) {
        let [lo, hi] = rgb565.to_le_bytes();
        let block = [lo, hi, 0, 0, 0, 0, 0, 0];
        let sides = std::iter::successors(Some(side), |&s| (s > 1).then_some(s / 2));
        let img = crate::texture::TextureImage {
            width: side,
            height: side,
            format: crate::texture::PixelFormat::Bc1,
            mips: sides.map(|s| block.repeat(((s / 4).max(1) * (s / 4).max(1)) as usize)).collect(),
        };
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, crate::texture::to_xplane_dds(&img).unwrap()).unwrap();
    }

    /// A package of two buildings, `WEST` drawn with `VEG.DDS.DDS` (red) and
    /// `EAST` with `VEG.PNG.DDS` (blue): two images with one stem, as
    /// Wellington's NZWN_VEGGIES. No airport.
    fn same_stem_package(root: &Path) -> String {
        use crate::bgl::file::SECTION_SCENERY_OBJECT;
        use crate::bgl::modellib::SECTION_MODEL_DATA;
        use crate::bgl::testutil::{BglBuilder, Bytes};
        let (west, east) = (building_model("WEST", "VEG.DDS.DDS", false), building_model("EAST", "VEG.PNG.DDS", false));
        let (west_guid, east_guid) = ([0x5A; 16], [0x6B; 16]);
        let first = Bytes::new().raw(&west_guid).u32(48).u32(west.len() as u32).done();
        let rest = Bytes::new()
            .raw(&east_guid)
            .u32(48 + west.len() as u32)
            .u32(east.len() as u32)
            .raw(&west)
            .raw(&east)
            .done();
        let pkg = root.join("test-landmarks-same-stem");
        let scenery = pkg.join("Scenery");
        let textures = scenery.join("TEXTURE");
        // Red and blue in RGB565.
        for (name, rgb565) in [("VEG.DDS.DDS", 0xF800u16), ("VEG.PNG.DDS", 0x001F)] {
            one_colour_dds(&textures.join(name), rgb565);
        }
        std::fs::write(pkg.join("manifest.json"), r#"{"title":"samestem","content_type":"SCENERY"}"#).unwrap();
        std::fs::write(scenery.join("model.BGL"), BglBuilder::new().section(SECTION_MODEL_DATA, vec![first, rest]).build()).unwrap();
        let placements = vec![placed_object(46.6753, &west_guid), placed_object(46.6763, &east_guid)];
        std::fs::write(scenery.join("objects.bgl"), BglBuilder::new().section(SECTION_SCENERY_OBJECT, placements).build()).unwrap();
        pkg.display().to_string()
    }

    /// A package of two folders of scenery, each with a model library and
    /// its own `TEXTURE` folder holding a `VEG.PNG.DDS`: red in `A`, whose
    /// `WEST` is drawn with it, and blue in `B`, whose `EAST` is, as
    /// Warsaw's EPBC Babice and Warsaw Landmarks folders. No airport.
    fn two_folder_package(root: &Path) -> String {
        use crate::bgl::file::SECTION_SCENERY_OBJECT;
        use crate::bgl::modellib::SECTION_MODEL_DATA;
        use crate::bgl::testutil::{BglBuilder, Bytes};
        let pkg = root.join("test-landmarks-two-folders");
        let scenery = pkg.join("Scenery");
        for (folder, name, guid, rgb565) in [("A", "WEST", [0x5A; 16], 0xF800u16), ("B", "EAST", [0x6B; 16], 0x001F)] {
            // WEST also has a far level, which must draw A's image too.
            let model = building_model(name, "VEG.PNG.DDS", name == "WEST");
            let entry = Bytes::new().raw(&guid).u32(24).u32(model.len() as u32).raw(&model).done();
            let dir = scenery.join(folder);
            one_colour_dds(&dir.join("TEXTURE").join("VEG.PNG.DDS"), rgb565);
            std::fs::write(dir.join("model.BGL"), BglBuilder::new().section(SECTION_MODEL_DATA, vec![entry]).build()).unwrap();
        }
        std::fs::write(pkg.join("manifest.json"), r#"{"title":"twofolders","content_type":"SCENERY"}"#).unwrap();
        let placements = vec![placed_object(46.6753, &[0x5A; 16]), placed_object(46.6763, &[0x6B; 16])];
        std::fs::write(scenery.join("objects.bgl"), BglBuilder::new().section(SECTION_SCENERY_OBJECT, placements).build()).unwrap();
        pkg.display().to_string()
    }

    /// The objects of the two-folder package converted with this fixes file
    /// at the pack root, each with the texture it draws.
    fn two_folder_objects_with_fixes(fixes: &str) -> (tempfile::TempDir, PathBuf, std::collections::BTreeMap<String, String>) {
        let dir = tempfile::tempdir().unwrap();
        let pkg = two_folder_package(dir.path());
        let out = dir.path().join("out");
        let pack = out.join("twofolders (msfs2xp)");
        std::fs::create_dir_all(&pack).unwrap();
        std::fs::write(pack.join(crate::fixes::FILE_NAME), fixes).unwrap();
        assert_eq!(run_convert(&convert_args(&[&pkg, "-o", out.to_str().unwrap()])).unwrap(), 0);
        let objects = pack.join("objects");
        let drawn = std::fs::read_dir(&objects)
            .unwrap()
            .filter_map(Result::ok)
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|f| f.ends_with(".obj"))
            .map(|f| {
                let text = std::fs::read_to_string(objects.join(&f)).unwrap();
                let line = text.lines().find(|l| l.starts_with("TEXTURE ")).unwrap_or_else(|| panic!("{text}"));
                let texture = line["TEXTURE ".len()..].to_string();
                (f, texture)
            })
            .collect();
        (dir, objects, drawn)
    }

    #[test]
    fn two_folders_with_one_texture_name_each_draw_their_own_image() {
        // MSFS draws a model with the copy of a texture in the texture
        // folder beside its library. The converter kept one copy of each
        // file name for the whole package, so one folder's models drew the
        // other folder's image.
        let (_dir, objects, drawn) = two_folder_objects_with_fixes(r#"{"textures":{}}"#);
        let (west, east) = (&drawn["WEST_0.obj"], &drawn["EAST_0.obj"]);
        assert_ne!(west, east, "a file each");
        let rgb_of = |file: &str| -> [u8; 3] {
            let bytes = std::fs::read(objects.join(file)).unwrap();
            let rgba = crate::texture::decode_rgba8(&crate::texture::load(&bytes).unwrap(), 0).unwrap();
            [rgba[0], rgba[1], rgba[2]]
        };
        assert_eq!((rgb_of(west), rgb_of(east)), ([255, 0, 0], [0, 0, 255]), "{west} {east}");
        // The copy last in path order keeps the name, the other adds a number.
        assert_eq!((west.as_str(), east.as_str()), ("textures/VEG_2.dds", "textures/VEG.dds"));
        // WEST's far level draws A's image as well: one object, near and far.
        let west_objects: Vec<String> = drawn.keys().filter(|f| f.starts_with("WEST_")).cloned().collect();
        let texts: Vec<String> = west_objects.iter().map(|f| std::fs::read_to_string(objects.join(f)).unwrap()).collect();
        let lods = texts.iter().map(|t| t.matches("ATTR_LOD ").count()).sum::<usize>();
        assert_eq!(lods, 2, "a near and a far level: {west_objects:?}");
        let textures: Vec<&str> = texts.iter().flat_map(|t| t.lines().filter(|l| l.starts_with("TEXTURE "))).collect();
        assert_eq!((west_objects.len(), textures), (1, vec!["TEXTURE textures/VEG_2.dds"]), "{west_objects:?}");
    }

    #[test]
    fn a_hide_saved_on_a_folder_copy_hides_only_its_objects() {
        let objects = |fixes: &str| two_folder_objects_with_fixes(fixes).2.into_keys().collect::<Vec<_>>();
        assert_eq!(objects(r#"{"textures":{"VEG_2.dds":{"hide":true}}}"#), vec!["EAST_0.obj"]);
        assert_eq!(objects(r#"{"textures":{"VEG.dds":{"hide":true}}}"#), vec!["WEST_0.obj"]);
    }

    #[test]
    fn two_textures_with_one_stem_each_draw_their_own_image() {
        let dir = tempfile::tempdir().unwrap();
        let pkg = same_stem_package(dir.path());
        let out = dir.path().join("out");
        assert_eq!(run_convert(&convert_args(&[&pkg, "-o", out.to_str().unwrap()])).unwrap(), 0);
        let objects = out.join("samestem (msfs2xp)").join("objects");
        let texture_of = |obj: &str| -> String {
            let text = std::fs::read_to_string(objects.join(obj)).unwrap();
            let line = text.lines().find(|l| l.starts_with("TEXTURE ")).unwrap_or_else(|| panic!("{text}"));
            line["TEXTURE ".len()..].to_string()
        };
        let (west, east) = (texture_of("WEST_0.obj"), texture_of("EAST_0.obj"));
        assert_ne!(west, east, "a file each");
        // Each file holds its own source's image.
        let rgb_of = |file: &str| -> [u8; 3] {
            let bytes = std::fs::read(objects.join(file)).unwrap();
            let rgba = crate::texture::decode_rgba8(&crate::texture::load(&bytes).unwrap(), 0).unwrap();
            [rgba[0], rgba[1], rgba[2]]
        };
        assert_eq!((rgb_of(&west), rgb_of(&east)), ([255, 0, 0], [0, 0, 255]), "{west} {east}");
    }

    /// The objects of the same-stem package converted with this fixes file
    /// at the pack root.
    fn same_stem_objects_with_fixes(fixes: &str) -> Vec<String> {
        same_stem_conversion_with_fixes(fixes).0
    }

    /// The objects of the same-stem package converted with this fixes file
    /// at the pack root, and its objects report.
    fn same_stem_conversion_with_fixes(fixes: &str) -> (Vec<String>, serde_json::Value) {
        let dir = tempfile::tempdir().unwrap();
        let pkg = same_stem_package(dir.path());
        let out = dir.path().join("out");
        let pack = out.join("samestem (msfs2xp)");
        std::fs::create_dir_all(&pack).unwrap();
        std::fs::write(pack.join(crate::fixes::FILE_NAME), fixes).unwrap();
        assert_eq!(run_convert(&convert_args(&[&pkg, "-o", out.to_str().unwrap()])).unwrap(), 0);
        let mut objects: Vec<String> = std::fs::read_dir(pack.join("objects"))
            .unwrap()
            .filter_map(Result::ok)
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|f| f.ends_with(".obj"))
            .collect();
        objects.sort();
        let report = serde_json::from_str(&std::fs::read_to_string(pack.join("msfs2xp-objects.json")).unwrap()).unwrap();
        (objects, report)
    }

    #[test]
    fn the_report_counts_the_fixes_that_meet_a_texture() {
        // A hide found by a texture's name and a flip found by a written file.
        let fixes = r#"{"textures":{"VEG_png.dds":{"hide":true},"VEG.dds":{"flip_v":true}}}"#;
        let (objects, report) = same_stem_conversion_with_fixes(fixes);
        assert_eq!(objects, vec!["WEST_0.obj"]);
        assert_eq!(report["texture_fixes"], 2, "{report}");
        assert!(report.get("unused_texture_fixes").is_none(), "{report}");
    }

    #[test]
    fn a_fix_that_meets_no_texture_is_listed_and_not_counted() {
        // A flip saved on a file the conversion no longer writes does
        // nothing, and the report says so.
        let (objects, report) = same_stem_conversion_with_fixes(r#"{"textures":{"GONE.dds":{"flip_v":true}}}"#);
        assert_eq!(objects, vec!["EAST_0.obj", "WEST_0.obj"]);
        assert_eq!(report["texture_fixes"], 0, "{report}");
        assert_eq!(report["unused_texture_fixes"], serde_json::json!(["gone"]), "{report}");
    }

    #[test]
    fn a_hide_saved_on_a_renamed_texture_hides_only_its_image() {
        // The window saves a fix under the converted file's name: hiding
        // VEG_png.dds (EAST's VEG.PNG.DDS, renamed apart from VEG.DDS.DDS)
        // hides EAST alone.
        assert_eq!(same_stem_objects_with_fixes(r#"{"textures":{"VEG_png.dds":{"hide":true}}}"#), vec!["WEST_0.obj"]);
        assert_eq!(same_stem_objects_with_fixes(r#"{"textures":{}}"#), vec!["EAST_0.obj", "WEST_0.obj"]);
    }

    #[test]
    fn a_hide_saved_on_the_plain_name_hides_only_that_image() {
        // VEG.dds is WEST's VEG.DDS.DDS, which keeps the stem; EAST's image
        // is VEG_png.dds and stays.
        assert_eq!(same_stem_objects_with_fixes(r#"{"textures":{"VEG.dds":{"hide":true}}}"#), vec!["EAST_0.obj"]);
    }

    /// `convert` arguments with nothing but a package and an output folder.
    fn convert_args_for_tests() -> ConvertArgs {
        convert_args(&["pkg", "-o", "out"])
    }

    /// One placed library object, in Riyadh.
    fn placement() -> crate::bgl::records::scenery::RawPlacement {
        crate::bgl::records::scenery::RawPlacement {
            lat: 24.7136,
            lon: 46.6753,
            alt_m: 0.0,
            agl: true,
            pitch: 0.0,
            bank: 0.0,
            heading: 0.0,
            scale: 1.0,
            guid: crate::bgl::guid::Guid([0x5A; 16]),
        }
    }

    /// An airport X-Plane can take: it has a runway.
    fn usable_airport() -> Airport {
        Airport { icao: "OERK".into(), runways: vec![Default::default()], ..Default::default() }
    }

    /// A loaded package with these placements and airports and nothing else.
    fn loaded_with(placements: Vec<crate::bgl::records::scenery::RawPlacement>, airports: Vec<Airport>) -> Loaded {
        Loaded {
            source: Source {
                name: "pkg".into(),
                root: PathBuf::new(),
                title: None,
                files: Vec::new(),
                sim: Default::default(),
            },
            airports,
            placements,
            model_libraries: Vec::new(),
            sim_models: Vec::new(),
            problems: Vec::new(),
            notes: Vec::new(),
        }
    }

    #[test]
    fn flush_stop_bars_leave_apt_dat_only_when_objects_are_written() {
        let on = convert_args(&["x", "-o", "out"]);
        assert!(inset_stop_bars(&on));
        assert!(!inset_stop_bars(&convert_args(&["x", "-o", "out", "--no-objects"])), "no objects: the 106 row stays");
        assert!(!inset_stop_bars(&convert_args(&["x", "-o", "out", "--merge"])), "a merged pack has no objects: the row stays");
    }

    #[test]
    fn dsf_lines_leave_apt_dat_only_when_the_dsf_is_written() {
        // Custom MSFS painted-line rows leave apt.dat only when the object writer
        // draws their package-local DSF `.lin` resources.
        assert!(convert_options(&convert_args(&["x", "-o", "out"])).dsf_lines);
        assert!(painted_lines_wanted(&convert_args(&["x", "-o", "out"])));
        for flag in ["--no-objects", "--merge"] {
            let o = convert_options(&convert_args(&["x", "-o", "out", flag]));
            assert!(!o.dsf_lines, "{flag}: the apt.dat marking row stays");
        }
        // Under --ground MSFS's painted markings are not converted: no DSF lines, no row dropped.
        let g = convert_args(&["x", "-o", "out", "--ground", "apt.dat"]);
        assert!(!convert_options(&g).dsf_lines && !painted_lines_wanted(&g), "--ground");
        assert!(!painted_lines_wanted(&convert_args(&["x", "-o", "out", "--no-lines"])));
        assert!(
            !convert_options(&convert_args(&["x", "-o", "out", "--no-lines"])).dsf_lines,
            "--no-lines must not suppress apt.dat markings for DSF lines that will not be written"
        );
    }

    #[test]
    fn night_lights_follow_the_option_or_whether_the_pack_has_an_airport() {
        let args = |v: &str| ConvertArgs { night_lights: v.into(), ..convert_args_for_tests() };
        let landmark = loaded_with(vec![placement()], vec![]); // objects, no airport
        let airport = loaded_with(vec![placement()], vec![usable_airport()]);
        assert!(night_lights_on(&args("auto"), &landmark));
        assert!(!night_lights_on(&args("auto"), &airport));
        assert!(night_lights_on(&args("on"), &airport));
        assert!(!night_lights_on(&args("off"), &landmark));
    }

    #[test]
    fn airport_ground_overlays_are_not_dropped_when_the_bgl_has_no_runway_record() {
        let args = convert_args_for_tests();
        let overlay = Airport {
            icao: "KXYZ".into(),
            painted_polygons: vec![crate::model::PaintedPolygon {
                colour: [255, 220, 0, 255],
                vertices: vec![
                    crate::geo::LatLon::new(25.0, 55.0),
                    crate::geo::LatLon::new(25.0, 55.001),
                    crate::geo::LatLon::new(25.001, 55.001),
                ],
            }],
            ..Default::default()
        };
        let loaded = loaded_with(Vec::new(), vec![overlay]);
        assert!(objects_only(&loaded, &args), "ground-only BGL content must still reach the DSF object/overlay writer");

        let mut ground_replaced = convert_args_for_tests();
        ground_replaced.ground = Some(PathBuf::from("replacement.apt.dat"));
        assert!(!objects_only(&loaded, &ground_replaced), "--ground explicitly replaces the MSFS ground layout");

        let jetway_only = loaded_with(
            Vec::new(),
            vec![Airport {
                icao: "KJWX".into(),
                parkings: vec![crate::model::Parking {
                    jetways: vec![crate::model::StandJetway::default()],
                    ..Default::default()
                }],
                ..Default::default()
            }],
        );
        assert!(objects_only(&jetway_only, &args), "a jetway-only overlay must reach the selected export backend even without a runway");
    }

    #[test]
    fn the_objects_summary_counts_night_textures_only_when_there_are_some() {
        let report = |night_made, night_dimmed, night_factored| crate::objects::ObjectsReport {
            night_made,
            night_dimmed,
            night_factored,
            ..Default::default()
        };
        assert_eq!(night_summary(&report(0, 0, 0)), "");
        assert_eq!(night_summary(&report(179, 0, 0)), ", 179 night textures made");
        assert_eq!(night_summary(&report(0, 12, 0)), ", 12 dimmed to X-Plane's level");
        assert_eq!(night_summary(&report(0, 0, 3)), ", 3 with their factor");
        assert_eq!(
            night_summary(&report(179, 12, 5)),
            ", 179 night textures made, 12 dimmed to X-Plane's level, 5 with their factor"
        );
    }

    #[test]
    fn the_missing_model_lines_say_what_was_left_out_and_why() {
        let verdict = |n: usize, spots: usize, kind: Option<&'static str>, why: &'static str, height_m: f64| {
            crate::standins::Verdict {
                guid: format!("{{{n:08x}-0000-0000-0000-000000000000}}"),
                placements: n,
                spots,
                kind,
                why,
                height_m,
                spacing_m: 0.0,
                linear: 0.0,
                on_pavement: 0.0,
                aligned: 0.0,
            }
        };
        let lines = missing_model_lines(&[
            verdict(839, 141, None, "raised off the ground", 4.5),
            verdict(120, 120, Some("car-park lights"), "", 0.0),
            verdict(3, 3, None, "too few placements", -2.0),
        ]);
        assert_eq!(
            lines,
            [
                "  missing model {00000347-0000-0000-0000-000000000000}: 839 placements at 141 spots, 4.5 m above ground, left out (raised off the ground)",
                "  missing model {00000078-0000-0000-0000-000000000000}: 120 placements at 120 spots, on the ground, drawn as car-park lights",
                "  missing model {00000003-0000-0000-0000-000000000000}: 3 placements at 3 spots, 2.0 m below ground, left out (too few placements)",
            ]
        );
        assert!(missing_model_lines(&[]).is_empty());
        let many: Vec<_> = (1..=13).map(|n| verdict(n, n, None, "layout unclear", 0.0)).collect();
        let lines = missing_model_lines(&many);
        assert_eq!(lines.len(), 11);
        assert_eq!(lines[10], "  ... 3 more in msfs2xp-objects.json");
    }

    #[test]
    fn the_failed_model_lines_name_each_model_and_its_error() {
        assert!(failed_model_lines(&[]).is_empty());
        let one = ["{f64bcce6}: bahrainairportmainterm: objects/bahrainairportmainterm_105.obj: No space (os error 112)".to_string()];
        assert_eq!(
            failed_model_lines(&one),
            ["  failed: {f64bcce6}: bahrainairportmainterm: objects/bahrainairportmainterm_105.obj: No space (os error 112)"]
        );
        let many: Vec<String> = (1..=13).map(|n| format!("model {n}: broken")).collect();
        let lines = failed_model_lines(&many);
        assert_eq!(lines.len(), 11);
        assert_eq!(lines[9], "  failed: model 10: broken");
        assert_eq!(lines[10], "  ... 3 more in msfs2xp-objects.json");
    }

    #[test]
    fn the_pole_lights_line_is_printed_only_for_a_package_with_helper_lights() {
        let report = |pole_lights_moved, pole_lamps_lit, pole_lights_left| crate::objects::ObjectsReport {
            pole_lights_moved,
            pole_lamps_lit,
            pole_lights_left,
            ..Default::default()
        };
        assert_eq!(pole_lights_summary(&report(0, 0, 0)), None);
        assert_eq!(
            pole_lights_summary(&report(22, 12, 2)).as_deref(),
            Some("  pole lights: 22 helper lights now shine from 12 pole lamps; 2 left where the package puts them")
        );
        assert!(pole_lights_summary(&report(0, 0, 680)).is_some(), "helper lights that all stay");
    }

    #[test]
    fn the_objects_summary_names_the_buildings_drawn_in_full_up_close_only_when_there_are_some() {
        let report = |names: &[&str], finest_triangles| crate::objects::ObjectsReport {
            finest_near: names.iter().map(|n| format!("{n}: within 200 m")).collect(),
            finest_triangles,
            ..Default::default()
        };
        assert_eq!(finest_summary(&report(&[], 0)), None);
        assert_eq!(
            finest_summary(&report(&["a", "b", "c"], 16_393_795)).as_deref(),
            Some("  objects: 3 buildings drawn in full up close (16.4M more triangles)")
        );
        assert_eq!(
            finest_summary(&report(&["a"], 881_735)).as_deref(),
            Some("  objects: 1 building drawn in full up close (0.9M more triangles)")
        );
    }

    #[test]
    fn the_objects_summary_counts_stock_lights_only_when_there_are_some() {
        let report = |written: &[(&str, usize)], stock_lights_skipped| crate::objects::ObjectsReport {
            stock_lights: written.iter().map(|&(n, c)| (n.to_string(), c)).collect(),
            stock_lights_skipped,
            ..Default::default()
        };
        assert_eq!(stock_lights_summary(&report(&[], 0)), "");
        assert_eq!(
            stock_lights_summary(&report(&[("Light_Cold", 6), ("Light_Warm", 37), ("Light_Warm_Medium", 5)], 1)),
            "; 48 stock lights written from the converter's own table, 1 at or under the ground, or with no known height above it, left out"
        );
        assert_eq!(
            stock_lights_summary(&report(&[("Light_Warm", 36)], 0)),
            "; 36 stock lights written from the converter's own table"
        );
        assert_eq!(
            stock_lights_summary(&report(&[], 2)),
            "; 0 stock lights written from the converter's own table, 2 at or under the ground, or with no known height above it, left out"
        );
        // One of them measured to the roof it hangs over.
        let over_roof = crate::objects::ObjectsReport {
            stock_lights_over_surface: 1,
            ..report(&[("Light_Cold", 6), ("Light_Warm", 37), ("Light_Warm_Medium", 5)], 1)
        };
        assert_eq!(
            stock_lights_summary(&over_roof),
            "; 48 stock lights written from the converter's own table, 1 measured to a roof below rather than the ground, 1 at or under the ground, or with no known height above it, left out"
        );
    }

    #[test]
    fn listing_a_package_without_airports_is_not_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let pkg = landmark_package(dir.path());
        let list = |icao: &[&str]| {
            let args = ListArgs { inputs: vec![pkg.clone()], icao: icao.iter().map(|s| s.to_string()).collect() };
            run_list(&args).unwrap()
        };
        assert_eq!(list(&[]), 0, "its objects can be converted");
        assert_eq!(list(&["OERK"]), 2, "the airport asked for is not there");
    }

    #[test]
    fn a_jetway_with_its_own_model_names_the_objects_written_for_it() {
        let package = tempfile::tempdir().unwrap();
        crate::jetways::tests::write_simobject(package.path());
        let stand = crate::model::Parking {
            name: "501".into(),
            kind: crate::model::ParkingKind::GateHeavy,
            pos: crate::geo::LatLon::new(51.47, -0.45),
            jetways: vec![crate::model::StandJetway {
                base: Some((crate::geo::LatLon::new(51.4701, -0.45), 90.0)),
                model: crate::model::JetwayModel::SimObject("Test Jetway".into()),
                ..Default::default()
            }],
            ..Default::default()
        };
        let mut loaded = loaded_with(vec![], vec![Airport { parkings: vec![stand], ..usable_airport() }]);
        loaded.source.root = package.path().to_path_buf();
        crate::jetways::resolve_airports(&mut loaded.airports, package.path(), &[]);
        assert!(crate::jetways::has_art(&loaded.airports));
        let out = tempfile::tempdir().unwrap();
        let args = ConvertArgs { out: out.path().to_path_buf(), ..convert_args_for_tests() };
        let (pairs, object_build_ok) = convert_with_jetways(&args, &mut loaded, "pack", &Options::default()).unwrap();
        assert!(object_build_ok, "the isolated object build must complete before jetways are named");
        assert_eq!(pairs[0].0.jetways[0].custom, vec!["objects/jw.obj"]);
        assert!(out.path().join("pack").join("objects").join("jw.obj").is_file());
        assert!(out.path().join("pack").join("objects").join("textures").join("jw_atlas.png").is_file());
        // The pack written from them: beside the object, a WorldEditor
        // facade naming it for every tunnel size, so WED can open the jetway.
        let native_obj = std::fs::read_to_string(out.path().join("pack").join("objects").join("jw.obj")).unwrap();
        assert!(native_obj.contains("sim/graphics/animation/jetways/"), "native OBJ retains the pre-SAM X-Plane animation datarefs");
        assert!(!native_obj.contains("sam/jetway/"), "native mode must not retarget any animation to SAM");
        let (apts, reports): (Vec<_>, Vec<_>) = pairs.into_iter().unzip();
        write_pack(out.path(), "pack", apts, &reports, &[], &[], None).unwrap();
        let fac = std::fs::read_to_string(out.path().join("pack").join("objects").join("jw.fac")).unwrap();
        for size in 0..4 {
            assert!(fac.contains(&format!("\n#tunnel jw.obj {size}\n")), "{fac}");
        }
        let apt = std::fs::read_to_string(out.path().join("pack").join("Earth nav data").join("apt.dat")).unwrap();
        let style = apt.lines().find(|l| l.starts_with("1500 ")).unwrap().split_whitespace().nth(4).unwrap();
        assert!(fac.contains(&format!("\n#cabin {style}\n")), "{fac}");
        assert!(!out.path().join("pack").join("SAM.xml").exists(),
            "native XP12 mode must not emit a SAM configuration");

        let sam_out = tempfile::tempdir().unwrap();
        // Reusing an output folder from a previous native build must not
        // leave its WED facade available when the SAM backend is selected.
        let stale_facade = sam_out.path().join("pack").join("objects").join("jw.fac");
        std::fs::create_dir_all(stale_facade.parent().unwrap()).unwrap();
        std::fs::write(&stale_facade, "stale native jetway facade").unwrap();
        let mut sam_args = convert_args_for_tests();
        sam_args.out = sam_out.path().to_path_buf();
        sam_args.jetways = "sam3".into();
        let (sam_pairs, sam_build_ok) = convert_with_jetways(&sam_args, &mut loaded, "pack", &Options::default()).unwrap();
        assert!(sam_build_ok);
        assert!(!stale_facade.exists(),
            "committing the SAM object stage must remove stale native WED facade files from a previous conversion");
        assert!(sam_pairs[0].0.jetways.is_empty(),
            "SAM3 must use DSF OBJ instances and must not emit native apt.dat jetway/facade placements");
        let sam_obj = std::fs::read_to_string(sam_out.path().join("pack").join("objects").join("jw.obj")).unwrap();
        for dataref in [
            "sam/jetway/rotate1",
            "sam/jetway/rotate2",
            "sam/jetway/rotate3",
            "sam/jetway/extent",
            "sam/jetway/wheels",
            "sam/jetway/wheelrotatel",
            "sam/jetway/wheelrotatec",
        ] {
            assert!(sam_obj.contains(dataref), "SAM3 OBJ must use {dataref}, not Laminar's native animation: {sam_obj}");
        }
        assert!(!sam_obj.contains("sim/graphics/animation/jetways/"),
            "SAM3 OBJ must not retain any of the default X-Plane jetway animation drivers");
        let sam_xml_path = sam_out.path().join("pack").join("SAM.xml");
        assert!(sam_xml_path.is_file(), "SAM3 mode must create SAM.xml");
        let sam_xml = std::fs::read_to_string(sam_xml_path).unwrap();
        assert!(sam_xml.contains("<sets>") && sam_xml.contains("<jetways>"), "SAM3 legacy schema: {sam_xml}");
        assert!(sam_xml.contains("libraryInstance=\"false\""), "custom model instances must bind to scenery OBJ placements: {sam_xml}");
        let (sam_apts, sam_reports): (Vec<_>, Vec<_>) = sam_pairs.into_iter().unzip();
        write_pack(sam_out.path(), "pack", sam_apts, &sam_reports, &[], &[], None).unwrap();
        assert!(!sam_out.path().join("pack").join("objects").join("jw.fac").exists(),
            "SAM3 mode must not create the native WED facade shim");
        let sam_apt = std::fs::read_to_string(sam_out.path().join("pack").join("Earth nav data").join("apt.dat")).unwrap();
        assert!(!sam_apt.lines().any(|line| line.starts_with("1500 ") || line.starts_with("1501 ")),
            "SAM3 mode must not emit native jetway rows: {sam_apt}");
        let nav = sam_out.path().join("pack").join("Earth nav data");
        let dsf_path = walkdir::WalkDir::new(&nav).into_iter().filter_map(Result::ok)
            .find(|entry| entry.file_type().is_file() && entry.path().extension().is_some_and(|ext| ext.eq_ignore_ascii_case("dsf")))
            .expect("SAM3 custom jetway must be placed in a DSF tile").into_path();
        let parsed_dsf = crate::xplane::dsf::tests::parse(&std::fs::read(dsf_path).unwrap());
        let object_index = parsed_dsf.objects.iter().position(|path| path == "objects/jw.obj")
            .expect("SAM3 DSF object definitions must include the local custom jetway OBJ");
        assert!(parsed_dsf.placements.iter().any(|placement| placement.3 == object_index),
            "SAM3 DSF must place the local jetway OBJ so SAM can bind its datarefs");

        // A selected SAM3 backend must never leave the generic native 1500
        // fallback in apt.dat when this package has no exportable SimObject rig.
        let unsupported_out = tempfile::tempdir().unwrap();
        let unsupported_jetway = crate::model::StandJetway {
            base: Some((crate::geo::LatLon::new(51.4701, -0.45), 90.0)),
            ..Default::default()
        };
        let mut unsupported = loaded_with(vec![], vec![Airport {
            parkings: vec![crate::model::Parking {
                name: "502".into(),
                pos: crate::geo::LatLon::new(51.47, -0.45),
                jetways: vec![unsupported_jetway],
                ..Default::default()
            }],
            ..usable_airport()
        }]);
        let mut unsupported_args = convert_args_for_tests();
        unsupported_args.out = unsupported_out.path().to_path_buf();
        unsupported_args.jetways = "sam3".into();
        let (unsupported_pairs, unsupported_build_ok) = convert_with_jetways(
            &unsupported_args, &mut unsupported, "pack", &Options::default(),
        ).unwrap();
        assert!(unsupported_build_ok);
        assert!(unsupported_pairs[0].0.jetways.is_empty(),
            "SAM3 must omit unsupported placements rather than falling back to native 1500 jetways");
        assert!(unsupported_out.path().join("pack").join("objects").is_dir(),
            "an empty but successful object stage must still commit its objects directory");
        assert!(!unsupported_out.path().join("pack").join("SAM.xml").exists(),
            "a pack without an exportable rig must not contain an empty or stale SAM.xml");
    }
}
