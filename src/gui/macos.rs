//! Native macOS graphical interface for MSFS2XP.
//!
//! This front end intentionally uses the converter's existing CLI, texture
//! repair API and validation code. A conversion is run as a child process so
//! its progress and diagnostics can be streamed into the window and cancelled.

use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use eframe::egui;
use egui::{ColorImage, TextureHandle, TextureOptions};

use msfs2xp::fixes::{self, Fixes, TextureFix};

use super::logic::{self, Settings};

const APP_TITLE: &str = "MSFS2XP";
const TEXTURE_PREVIEW_SIDE: u32 = 420;
const MAX_LOG_CHARS: usize = 160_000;
/// Stop a CLI job that has stopped producing output (for example, on a
/// damaged/unreadable texture) instead of leaving the GUI busy forever.
const JOB_IDLE_TIMEOUT: Duration = Duration::from_secs(10 * 60);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tab {
    Convert,
    Textures,
    Ktx2Converter,
    Validate,
    Preview,
    Inspect,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Job {
    Convert,
    Validate,
    Inspect,
    Ktx2ToPng,
    Ktx2BatchToPng,
}

#[derive(Debug)]
enum Message {
    Line(Job, String),
    Done(Job, Option<i32>),
}

pub fn run() -> eframe::Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(format!("{APP_TITLE} v{}", env!("CARGO_PKG_VERSION")))
            .with_inner_size([1120.0, 900.0])
            .with_min_inner_size([900.0, 720.0]),
        ..Default::default()
    };
    eframe::run_native(
        &format!("{APP_TITLE} v{}", env!("CARGO_PKG_VERSION")),
        options,
        Box::new(|cc| Ok(Box::new(MacApp::new(cc)))),
    )
}

struct MacApp {
    settings: Settings,
    tab: Tab,
    selected_package: Option<usize>,

    tx: Sender<Message>,
    rx: Receiver<Message>,
    running: Option<Job>,
    cancel_requested: bool,
    child: Option<Arc<Mutex<Option<Child>>>>,

    convert_log: String,
    validate_path: String,
    validate_log: String,
    inspect_path: String,
    inspect_icao: String,
    inspect_hex: bool,
    inspect_log: String,

    texture_pack: Option<PathBuf>,
    texture_names: Vec<String>,
    texture_filter: String,
    selected_texture: Option<String>,
    fixes: Fixes,
    preview: Option<TextureHandle>,
    preview_for: Option<String>,
    texture_status: String,
    ktx2_input_path: String,
    ktx2_output_path: String,
    ktx2_status: String,
    ktx2_log: String,
    ktx2_batch_inputs: Vec<String>,
    ktx2_batch_output: String,

    notice: String,
    notice_is_error: bool,
}

fn selectable_log_view(ui: &mut egui::Ui, id: &'static str, text: &str, max_height: f32) {
    ui.horizontal(|ui| {
        if ui.add_enabled(!text.is_empty(), egui::Button::new("Copy all log")).clicked() {
            ui.ctx().copy_text(text.to_owned());
        }
        ui.small("Select text; drag beyond the top or bottom edge to keep scrolling; press ⌘C to copy.");
    });
    // Keep the log in an outer ScrollArea and give TextEdit its full document
    // height. This is intentional: a height-limited TextEdit keeps its own
    // internal viewport and selection stops advancing when the pointer leaves
    // that viewport on some macOS input backends.
    let available_height = ui.available_height();
    let log_height = if available_height.is_finite() {
        max_height.min(available_height.max(220.0))
    } else {
        max_height
    };
    let line_count = text.lines().count().max(8);
    let document_height = (line_count as f32 * 17.0 + 14.0).max(log_height);
    egui::ScrollArea::vertical()
        .id_salt((id, "selection-scroll"))
        .max_height(log_height)
        .auto_shrink([false, false])
        .show(ui, |log_ui| {
            let mut display_text = text.to_owned();
            let response = log_ui.add_sized(
                [log_ui.available_width(), document_height],
                egui::TextEdit::multiline(&mut display_text)
                    .id(egui::Id::new(id))
                    .font(egui::TextStyle::Monospace)
                    .desired_width(f32::INFINITY)
                    .desired_rows(line_count),
            );

            // Explicitly move the parent viewport while a text selection is
            // being dragged near/beyond an edge. Positive Y moves the content
            // down (towards earlier text); negative Y moves it up.
            let pointer = log_ui.ctx().input(|input| {
                (input.pointer.button_down(egui::PointerButton::Primary), input.pointer.interact_pos())
            });
            if response.has_focus() && pointer.0 {
                if let Some(position) = pointer.1 {
                    let viewport = log_ui.clip_rect();
                    let edge = 28.0f32;
                    let delta_y = if position.y < viewport.top() + edge {
                        (viewport.top() + edge - position.y).clamp(8.0, 36.0)
                    } else if position.y > viewport.bottom() - edge {
                        -(position.y - (viewport.bottom() - edge)).clamp(8.0, 36.0)
                    } else {
                        0.0
                    };
                    if delta_y != 0.0 {
                        log_ui.scroll_with_delta(egui::vec2(0.0, delta_y));
                        log_ui.ctx().request_repaint();
                    }
                }
            }
        });
}

impl MacApp {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let settings = logic::load_settings();
        cc.egui_ctx.set_visuals(if settings.dark_mode {
            egui::Visuals::dark()
        } else {
            egui::Visuals::light()
        });
        let (tx, rx) = channel();
        Self {
            settings,
            tab: Tab::Convert,
            selected_package: None,
            tx,
            rx,
            running: None,
            cancel_requested: false,
            child: None,
            convert_log: String::new(),
            validate_path: String::new(),
            validate_log: String::new(),
            inspect_path: String::new(),
            inspect_icao: String::new(),
            inspect_hex: false,
            inspect_log: String::new(),
            texture_pack: None,
            texture_names: Vec::new(),
            texture_filter: String::new(),
            selected_texture: None,
            fixes: Fixes::default(),
            preview: None,
            preview_for: None,
            texture_status: "Open a converted scenery pack to browse its textures.".into(),
            ktx2_input_path: String::new(),
            ktx2_output_path: String::new(),
            ktx2_status: "Choose a KTX2 file in Finder to begin.".into(),
            ktx2_log: String::new(),
            ktx2_batch_inputs: Vec::new(),
            ktx2_batch_output: String::new(),
            notice: String::new(),
            notice_is_error: false,
        }
    }

    fn save_settings(&self) {
        logic::save_settings(&self.settings);
    }

    fn set_notice(&mut self, message: impl Into<String>, is_error: bool) {
        self.notice = message.into();
        self.notice_is_error = is_error;
    }

    fn add_log(target: &mut String, line: &str) {
        target.push_str(line);
        target.push('\n');
        if target.len() > MAX_LOG_CHARS {
            let mut keep_from = target.len().saturating_sub(MAX_LOG_CHARS);
            while !target.is_char_boundary(keep_from) {
                keep_from += 1;
            }
            let boundary = target[keep_from..].find('\n').map(|n| keep_from + n + 1).unwrap_or(keep_from);
            target.drain(..boundary);
        }
    }

    fn receive_messages(&mut self) {
        while let Ok(message) = self.rx.try_recv() {
            match message {
                Message::Line(job, line) => match job {
                    Job::Convert => Self::add_log(&mut self.convert_log, &line),
                    Job::Validate => Self::add_log(&mut self.validate_log, &line),
                    Job::Inspect => Self::add_log(&mut self.inspect_log, &line),
                    Job::Ktx2ToPng | Job::Ktx2BatchToPng => {
                        Self::add_log(&mut self.ktx2_log, &line);
                        self.ktx2_status = line;
                    }
                },
                Message::Done(job, code) => {
                    self.running = None;
                    self.child = None;
                    let was_cancelled = std::mem::take(&mut self.cancel_requested);
                    let result = if was_cancelled {
                        "stopped".to_string()
                    } else {
                        match code {
                            Some(0) => "finished successfully".to_string(),
                            Some(n) => format!("finished with exit code {n}"),
                            None => "stopped".to_string(),
                        }
                    };
                    let line = match job {
                        Job::Convert => format!("Conversion {result}."),
                        Job::Validate => format!("Validation {result}."),
                        Job::Inspect => format!("Inspection {result}."),
                        Job::Ktx2ToPng => format!("KTX2-to-PNG conversion {result}."),
                        Job::Ktx2BatchToPng => format!("Bulk KTX2 conversion {result}."),
                    };
                    match job {
                        Job::Convert => Self::add_log(&mut self.convert_log, &line),
                        Job::Validate => Self::add_log(&mut self.validate_log, &line),
                        Job::Inspect => Self::add_log(&mut self.inspect_log, &line),
                        Job::Ktx2ToPng | Job::Ktx2BatchToPng => Self::add_log(&mut self.ktx2_log, &line),
                    }
                    if matches!(job, Job::Ktx2ToPng | Job::Ktx2BatchToPng) { self.ktx2_status = line.clone(); }
                    self.set_notice(line, code != Some(0) && !was_cancelled);
                }
            }
        }
    }

    fn start_job(&mut self, job: Job, args: Vec<String>) {
        if self.running.is_some() {
            self.set_notice("Another task is already running. Cancel it or wait for it to finish.", true);
            return;
        }
        let executable = logic::cli_path();
        let mut command = Command::new(&executable);
        command.args(&args);
        if job == Job::Convert && !self.settings.msfs_packages_path.trim().is_empty() {
            command.env("MSFS_PACKAGES_PATH", self.settings.msfs_packages_path.trim());
        }
        let mut child = match command
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .stdin(Stdio::null())
            .spawn()
        {
            Ok(child) => child,
            Err(err) => {
                self.set_notice(format!("Could not start {}: {err}", executable.display()), true);
                return;
            }
        };

        let mut readers: Vec<Box<dyn Read + Send>> = Vec::new();
        if let Some(stdout) = child.stdout.take() {
            readers.push(Box::new(stdout));
        }
        if let Some(stderr) = child.stderr.take() {
            readers.push(Box::new(stderr));
        }
        let last_activity = Arc::new(Mutex::new(Instant::now()));
        for pipe in readers {
            let sender = self.tx.clone();
            let activity = Arc::clone(&last_activity);
            thread::spawn(move || {
                for line in BufReader::new(pipe).lines() {
                    match line {
                        Ok(line) => {
                            if let Ok(mut last) = activity.lock() { *last = Instant::now(); }
                            if sender.send(Message::Line(job, line)).is_err() {
                                break;
                            }
                        }
                        Err(_) => break,
                    }
                }
            });
        }

        let shared_child = Arc::new(Mutex::new(Some(child)));
        let waiter_child = Arc::clone(&shared_child);
        let sender = self.tx.clone();
        let activity = Arc::clone(&last_activity);
        thread::spawn(move || {
            let mut timeout_reported = false;
            loop {
                let idle = activity.lock().map(|last| last.elapsed()).unwrap_or_default();
                if idle >= JOB_IDLE_TIMEOUT && !timeout_reported {
                    if let Ok(mut guard) = waiter_child.lock() {
                        if let Some(process) = guard.as_mut() { let _ = process.kill(); }
                    }
                    timeout_reported = true;
                    let _ = sender.send(Message::Line(job, format!("ERROR: no conversion output for {} minutes; stopped the stalled task. Check the last texture/model in the log and retry after repairing or excluding it.", JOB_IDLE_TIMEOUT.as_secs() / 60)));
                }
                let result = {
                let mut guard = match waiter_child.lock() {
                    Ok(guard) => guard,
                    Err(_) => break,
                };
                let polled = if let Some(process) = guard.as_mut() {
                    process.try_wait()
                } else {
                    return;
                };
                match polled {
                    Ok(Some(status)) => {
                        *guard = None;
                        Some(status.code())
                    }
                    Ok(None) => None,
                    Err(_) => {
                        *guard = None;
                        Some(None)
                    }
                }
            };
            if let Some(code) = result {
                thread::sleep(Duration::from_millis(120));
                let _ = sender.send(Message::Done(job, code));
                break;
            }
            thread::sleep(Duration::from_millis(120));
            }
        });

        self.child = Some(shared_child);
        self.running = Some(job);
        self.cancel_requested = false;
        self.set_notice("Task started…", false);
    }

    fn cancel_job(&mut self) {
        let Some(child) = self.child.as_ref().cloned() else { return };
        let result = if let Ok(mut guard) = child.lock() {
            if let Some(process) = guard.as_mut() {
                process.kill().map_err(|err| err.to_string())
            } else {
                Ok(())
            }
        } else {
            Err("the process lock is unavailable".to_string())
        };
        match result {
            Ok(()) => {
                self.cancel_requested = true;
                self.set_notice("Cancellation requested…", false);
            }
            Err(err) => self.set_notice(format!("Could not stop the task: {err}"), true),
        }
    }

    fn add_package_folder(&mut self) {
        if let Some(path) = rfd::FileDialog::new().set_title("Choose an MSFS package folder").pick_folder() {
            let value = path.to_string_lossy().into_owned();
            if !self.settings.packages.contains(&value) {
                self.settings.packages.push(value);
                self.selected_package = Some(self.settings.packages.len() - 1);
                self.save_settings();
            }
        }
    }

    fn choose_msfs_packages_folder(&mut self) {
        let dialog = rfd::FileDialog::new().set_title("Choose MSFS Packages (Official and Community)");
        let dialog = if !self.settings.msfs_packages_path.trim().is_empty() {
            dialog.set_directory(&self.settings.msfs_packages_path)
        } else {
            dialog
        };
        if let Some(path) = dialog.pick_folder() {
            self.settings.msfs_packages_path = path.to_string_lossy().into_owned();
            self.save_settings();
        }
    }

    fn choose_output_folder(&mut self) {
        let dialog = rfd::FileDialog::new().set_title("Choose the X-Plane scenery output folder");
        let dialog = if !self.settings.output.trim().is_empty() {
            dialog.set_directory(&self.settings.output)
        } else {
            dialog
        };
        if let Some(path) = dialog.pick_folder() {
            self.settings.output = path.to_string_lossy().into_owned();
            self.save_settings();
        }
    }

    fn open_path(path: &Path) {
        if !path.exists() {
            return;
        }
        let _ = Command::new("open").arg(path).spawn();
    }

    fn start_conversion(&mut self) {
        let mut args = logic::convert_args(&self.settings);
        // Keep one level of detail in the GUI log so material base-colour
        // factors and texture-decoder diagnostics are visible without asking
        // Mac users to rerun the same package from Terminal.
        args.insert(0, "-v".into());
        if args.len() <= 2 || logic::ticked_packages(&self.settings).is_empty() {
            self.set_notice("Add at least one package folder and leave it ticked.", true);
            return;
        }
        if self.settings.output.trim().is_empty() {
            self.set_notice("Choose an output folder first.", true);
            return;
        }
        if self.settings.glass_glow && self.settings.glass_opacity < 100 {
            self.set_notice("Glowing windows require Glass opacity to be 100%.", true);
            return;
        }
        self.save_settings();
        self.convert_log.clear();
        Self::add_log(&mut self.convert_log, &format!("msfs2xp {}", args.join(" ")));
        self.start_job(Job::Convert, args);
    }

    fn choose_texture_pack(&mut self, ctx: &egui::Context) {
        let Some(pack) = rfd::FileDialog::new().set_title("Choose a converted MSFS2XP scenery pack").pick_folder() else {
            return;
        };
        match logic::list_textures(&pack) {
            Ok(names) => {
                self.texture_pack = Some(pack.clone());
                self.texture_names = names;
                self.texture_filter.clear();
                self.selected_texture = self.texture_names.first().cloned();
                self.fixes = Fixes::load(&pack.join(fixes::FILE_NAME)).unwrap_or_default();
                self.texture_status = format!("{} texture(s) loaded from {}", self.texture_names.len(), pack.display());
                self.preview = None;
                self.preview_for = None;
                self.load_texture_preview(ctx);
                self.set_notice("Texture pack loaded.", false);
            }
            Err(err) => {
                self.set_notice(
                    format!("That folder does not look like a converted pack ({}): {err}", pack.display()),
                    true,
                );
            }
        }
    }

    fn visible_texture_names(&self) -> Vec<String> {
        let filter = self.texture_filter.to_ascii_lowercase();
        self.texture_names
            .iter()
            .filter(|name| filter.is_empty() || name.to_ascii_lowercase().contains(&filter))
            .cloned()
            .collect()
    }

    fn load_texture_preview(&mut self, ctx: &egui::Context) {
        let (Some(pack), Some(name)) = (&self.texture_pack, &self.selected_texture) else {
            self.preview = None;
            self.preview_for = None;
            return;
        };
        if self.preview_for.as_deref() == Some(name.as_str()) && self.preview.is_some() {
            return;
        }
        let path = pack.join("objects").join("textures").join(name);
        let Ok(png) = logic::thumbnail_png(&path, TEXTURE_PREVIEW_SIDE) else {
            self.preview = None;
            self.preview_for = Some(name.clone());
            return;
        };
        let Ok(image) = image::load_from_memory(&png) else {
            self.preview = None;
            self.preview_for = Some(name.clone());
            return;
        };
        let rgba = image.to_rgba8();
        let size = [rgba.width() as usize, rgba.height() as usize];
        let color = ColorImage::from_rgba_unmultiplied(size, rgba.as_raw());
        self.preview = Some(ctx.load_texture(name.clone(), color, TextureOptions::LINEAR));
        self.preview_for = Some(name.clone());
    }

    fn change_texture_fix(&mut self, ctx: &egui::Context, edit: impl FnOnce(&mut TextureFix)) {
        let (Some(pack), Some(name)) = (&self.texture_pack, &self.selected_texture) else {
            self.set_notice("Choose a texture first.", true);
            return;
        };
        let pack = pack.clone();
        let name = name.clone();
        let mut fix = self.fixes.get(&name);
        edit(&mut fix);
        match fixes::apply_to_pack(&pack, &name, fix) {
            Ok(objects) => {
                self.fixes.set(&name, fix);
                self.texture_status = if objects > 0 {
                    let state = if fix.hide { "hidden" } else { "restored" };
                    format!("{}; {objects} object(s) {state}.", logic::describe(&fix))
                } else {
                    logic::describe(&fix)
                };
                self.preview = None;
                self.preview_for = None;
                self.load_texture_preview(ctx);
                self.set_notice(format!("Updated {name} and saved the fix in the scenery pack."), false);
            }
            Err(err) => self.set_notice(format!("Could not change {name}: {err}"), true),
        }
    }

    fn validate_tab(&mut self, ui: &mut egui::Ui) {
        ui.heading("Validate an X-Plane apt.dat");
        ui.label("Check an airport data file for structural problems before loading it in X-Plane.");
        ui.add_space(12.0);
        ui.horizontal(|ui| {
            ui.label("apt.dat file");
            ui.text_edit_singleline(&mut self.validate_path);
            if ui.button("Browse…").clicked() {
                if let Some(path) = rfd::FileDialog::new()
                    .set_title("Choose an apt.dat file")
                    .add_filter("apt.dat", &["dat"])
                    .pick_file()
                {
                    self.validate_path = path.to_string_lossy().into_owned();
                }
            }
            if ui.add_enabled(self.running.is_none() && !self.validate_path.trim().is_empty(), egui::Button::new("Validate")).clicked() {
                self.validate_log.clear();
                self.start_job(Job::Validate, vec!["validate".into(), self.validate_path.trim().into()]);
            }
        });
        ui.add_space(12.0);
        if self.running == Some(Job::Validate) {
            ui.horizontal(|ui| { ui.spinner(); ui.label("Checking file…"); });
        }
        selectable_log_view(ui, "validate-log", &self.validate_log, 600.0);
    }

    fn inspect_tab(&mut self, ui: &mut egui::Ui) {
        ui.heading("Inspect an MSFS BGL file");
        ui.label("Show the record structure of a BGL file. This is intended for advanced users.");
        ui.add_space(12.0);
        ui.horizontal(|ui| {
            ui.label("BGL file");
            ui.text_edit_singleline(&mut self.inspect_path);
            if ui.button("Browse…").clicked() {
                if let Some(path) = rfd::FileDialog::new().set_title("Choose a BGL file").add_filter("BGL files", &["bgl"]).pick_file() {
                    self.inspect_path = path.to_string_lossy().into_owned();
                }
            }
        });
        ui.horizontal(|ui| {
            ui.label("ICAO filter");
            ui.add(egui::TextEdit::singleline(&mut self.inspect_icao).desired_width(100.0).hint_text("Optional"));
            ui.checkbox(&mut self.inspect_hex, "Hex dump unknown records");
            let enabled = self.running.is_none() && !self.inspect_path.trim().is_empty();
            if ui.add_enabled(enabled, egui::Button::new("Inspect")).clicked() {
                self.inspect_log.clear();
                let mut args = vec!["inspect".into(), self.inspect_path.trim().into()];
                if !self.inspect_icao.trim().is_empty() {
                    args.extend(["--icao".into(), self.inspect_icao.trim().to_ascii_uppercase()]);
                }
                if self.inspect_hex { args.push("--hex".into()); }
                self.start_job(Job::Inspect, args);
            }
            if ui.button("Save output…").clicked() {
                if self.inspect_log.is_empty() {
                    self.set_notice("There is no inspection output to save yet.", true);
                } else if let Some(path) = rfd::FileDialog::new().set_title("Save inspection output").set_file_name("bgl-inspection.txt").save_file() {
                    match std::fs::write(&path, &self.inspect_log) {
                        Ok(()) => self.set_notice(format!("Saved {}", path.display()), false),
                        Err(err) => self.set_notice(format!("Could not save output: {err}"), true),
                    }
                }
            }
        });
        ui.add_space(12.0);
        if self.running == Some(Job::Inspect) {
            ui.horizontal(|ui| { ui.spinner(); ui.label("Inspecting BGL…"); });
        }
        selectable_log_view(ui, "inspect-log", &self.inspect_log, 600.0);
    }

    fn choose_ktx2_input(&mut self) {
        // Do not filter by a lowercase extension here: Finder may otherwise
        // hide source files whose final suffix is uppercase `.KTX2` or whose
        // compound name ends in `.PNG.KTX2`. The decoder validates the actual
        // KTX2 signature after selection.
        let Some(input) = rfd::FileDialog::new()
            .set_title("Choose a KTX2 texture in Finder")
            .pick_file() else { return };
        let stem = input.file_stem().and_then(|name| name.to_str()).unwrap_or("texture");
        let output = input.with_file_name(format!("{stem}.png"));
        self.ktx2_input_path = input.to_string_lossy().into_owned();
        self.ktx2_output_path = output.to_string_lossy().into_owned();
        self.ktx2_status = format!("Ready to convert {}", input.display());
        self.ktx2_log.clear();
    }

    fn choose_ktx2_output(&mut self) {
        let input = PathBuf::from(self.ktx2_input_path.trim());
        let current_output = PathBuf::from(self.ktx2_output_path.trim());
        let default_name = current_output.file_name()
            .and_then(|name| name.to_str())
            .map(str::to_owned)
            .unwrap_or_else(|| "texture.png".to_string());
        let mut dialog = rfd::FileDialog::new()
            .set_title("Choose where to save the PNG")
            .add_filter("PNG image", &["png"])
            .set_file_name(&default_name);
        if let Some(parent) = current_output.parent().filter(|path| !path.as_os_str().is_empty()) {
            dialog = dialog.set_directory(parent);
        } else if let Some(parent) = input.parent() {
            dialog = dialog.set_directory(parent);
        }
        if let Some(output) = dialog.save_file() {
            self.ktx2_output_path = output.to_string_lossy().into_owned();
            self.ktx2_status = format!("Output set to {}", output.display());
        }
    }

    fn convert_ktx2_to_png(&mut self) {
        if self.running.is_some() {
            self.set_notice("Another task is already running. Cancel it or wait for it to finish.", true);
            return;
        }
        let input = PathBuf::from(self.ktx2_input_path.trim());
        if self.ktx2_input_path.trim().is_empty() || !input.is_file() {
            self.set_notice("Choose an existing KTX2 file from Finder first.", true);
            return;
        }
        let output = PathBuf::from(self.ktx2_output_path.trim());
        if self.ktx2_output_path.trim().is_empty()
            || !output.extension().is_some_and(|extension| extension.to_string_lossy().eq_ignore_ascii_case("png"))
        {
            self.set_notice("Choose a PNG output file first.", true);
            return;
        }
        self.ktx2_log.clear();
        self.ktx2_status = format!("Starting conversion: {}", input.display());
        self.start_job(Job::Ktx2ToPng, vec![
            "ktx2-to-png".into(), input.display().to_string(),
            "--out".into(), output.display().to_string(),
        ]);
    }

    fn choose_ktx2_batch_inputs(&mut self) {
        if let Some(paths) = rfd::FileDialog::new()
            .set_title("Choose multiple KTX2 textures")
            .pick_files()
        {
            self.ktx2_batch_inputs = paths.into_iter().map(|path| path.to_string_lossy().into_owned()).collect();
            self.ktx2_status = format!("{} KTX2 file(s) selected for bulk conversion.", self.ktx2_batch_inputs.len());
            self.ktx2_log.clear();
        }
    }

    fn choose_ktx2_batch_output(&mut self) {
        if let Some(path) = rfd::FileDialog::new()
            .set_title("Choose the bulk PNG output folder")
            .pick_folder()
        {
            self.ktx2_batch_output = path.to_string_lossy().into_owned();
        }
    }

    fn convert_ktx2_batch(&mut self) {
        if self.running.is_some() { return; }
        if self.ktx2_batch_inputs.is_empty() {
            self.set_notice("Select one or more KTX2 files from Finder first.", true);
            return;
        }
        if self.ktx2_batch_output.trim().is_empty() {
            self.set_notice("Choose an output folder for the PNG files.", true);
            return;
        }
        self.ktx2_log.clear();
        self.ktx2_status = format!("Starting bulk conversion of {} KTX2 file(s)…", self.ktx2_batch_inputs.len());
        let mut args = vec!["ktx2-batch-to-png".into()];
        args.extend(self.ktx2_batch_inputs.iter().cloned());
        args.extend(["--out".into(), self.ktx2_batch_output.clone()]);
        self.start_job(Job::Ktx2BatchToPng, args);
    }

    fn ktx2_converter_tab(&mut self, ui: &mut egui::Ui) {
        ui.heading("KTX2 to PNG converter");
        ui.label("Convert an individual MSFS KTX2 texture to a full-resolution PNG. Choose the source in Finder and select where the PNG should be saved.");
        ui.add_space(14.0);

        ui.group(|ui| {
            ui.label("Source KTX2 file");
            ui.horizontal(|ui| {
                let field_width = (ui.available_width() - 172.0).max(120.0);
                ui.add(egui::TextEdit::singleline(&mut self.ktx2_input_path)
                    .desired_width(field_width)
                    .hint_text("No KTX2 file selected"));
                if ui.button("Choose from Finder…").clicked() {
                    self.choose_ktx2_input();
                }
            });
            ui.add_space(10.0);
            ui.label("Destination PNG file");
            ui.horizontal(|ui| {
                let field_width = (ui.available_width() - 132.0).max(120.0);
                ui.add(egui::TextEdit::singleline(&mut self.ktx2_output_path)
                    .desired_width(field_width)
                    .hint_text("Select a PNG destination"));
                if ui.button("Save PNG as…").clicked() {
                    self.choose_ktx2_output();
                }
            });
        });

        ui.add_space(18.0);
        ui.separator();
        ui.heading("Bulk conversion");
        ui.label("Select multiple KTX2 files in Finder and convert them into PNGs in one batch. A failed file is reported without stopping the remaining files.");
        ui.horizontal(|ui| {
            if ui.button("Choose multiple KTX2 files…").clicked() { self.choose_ktx2_batch_inputs(); }
            ui.label(format!("{} file(s) selected", self.ktx2_batch_inputs.len()));
            if ui.button("Choose output folder…").clicked() { self.choose_ktx2_batch_output(); }
        });
        ui.add(egui::TextEdit::singleline(&mut self.ktx2_batch_output)
            .desired_width(ui.available_width()).hint_text("PNG output folder"));
        ui.horizontal(|ui| {
            if ui.add_enabled(self.running.is_none() && !self.ktx2_batch_inputs.is_empty() && !self.ktx2_batch_output.trim().is_empty(),
                egui::Button::new("Convert selected files").min_size([190.0, 34.0].into())).clicked() {
                self.convert_ktx2_batch();
            }
            if ui.add_enabled(self.running == Some(Job::Ktx2BatchToPng), egui::Button::new("Cancel bulk conversion")).clicked() {
                self.cancel_job();
            }
        });

        ui.add_space(12.0);
        ui.horizontal(|ui| {
            let can_convert = self.running.is_none()
                && !self.ktx2_input_path.trim().is_empty()
                && !self.ktx2_output_path.trim().is_empty();
            if ui.add_enabled(can_convert, egui::Button::new("Convert KTX2 to PNG").min_size([190.0, 36.0].into())).clicked() {
                self.convert_ktx2_to_png();
            }
            if ui.add_enabled(self.running == Some(Job::Ktx2ToPng), egui::Button::new("Cancel")).clicked() {
                self.cancel_job();
            }
            if matches!(self.running, Some(Job::Ktx2ToPng | Job::Ktx2BatchToPng)) {
                ui.spinner();
                ui.label("Decoding in an isolated worker…");
            }
        });
        ui.add_space(6.0);
        ui.label(&self.ktx2_status);
        if !self.ktx2_log.is_empty() {
            ui.separator();
            ui.heading("Conversion log");
            selectable_log_view(ui, "ktx2-conversion-log", &self.ktx2_log, 520.0);
        }
    }

    fn textures_tab(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.heading("Texture repair");
            if ui.button("Open converted pack…").clicked() { self.choose_texture_pack(ctx); }
            if let Some(pack) = &self.texture_pack {
                if ui.button("Open texture folder").clicked() {
                    Self::open_path(&pack.join("objects").join("textures"));
                }
            }
        });
        if let Some(pack) = &self.texture_pack {
            ui.label(format!("{}  ·  {} textures", pack.display(), self.texture_names.len()));
        } else {
            ui.label("Open a scenery pack created by MSFS2XP to inspect and repair its textures.");
        }
        ui.separator();
        ui.horizontal(|ui| {
            ui.label("Filter");
            ui.add(egui::TextEdit::singleline(&mut self.texture_filter).desired_width(280.0).hint_text("Find a texture by name"));
        });
        ui.add_space(6.0);
        ui.columns(2, |columns| {
            columns[0].heading("Textures");
            egui::ScrollArea::vertical().id_salt("texture-list").show(&mut columns[0], |ui| {
                for name in self.visible_texture_names() {
                    let fix = self.fixes.get(&name);
                    let label = if fix.is_none() { name.clone() } else { format!("{name}  *") };
                    if ui.selectable_label(self.selected_texture.as_deref() == Some(name.as_str()), label).clicked() {
                        self.selected_texture = Some(name.clone());
                        self.preview = None;
                        self.preview_for = None;
                        self.load_texture_preview(ctx);
                    }
                }
            });
            columns[1].heading("Selected texture");
            if let Some(name) = self.selected_texture.clone() {
                let path = self.texture_pack.as_ref().map(|pack| pack.join("objects").join("textures").join(&name));
                columns[1].strong(&name);
                if let Some(path) = path {
                    columns[1].label(logic::texture_info(&path));
                }
                self.load_texture_preview(ctx);
                if let Some(preview) = &self.preview {
                    columns[1].add(egui::Image::new(preview).fit_to_exact_size(egui::vec2(300.0, 300.0)));
                } else {
                    columns[1].label("No preview available for this texture.");
                }
                let fix = self.fixes.get(&name);
                columns[1].label(format!("Current fix: {}", logic::describe(&fix)));
                columns[1].horizontal_wrapped(|ui| {
                    if ui.button("Flip vertical").clicked() { self.change_texture_fix(ctx, |f| f.flip_v = !f.flip_v); }
                    if ui.button("Flip horizontal").clicked() { self.change_texture_fix(ctx, |f| f.flip_h = !f.flip_h); }
                    if ui.button("Turn 180°").clicked() {
                        self.change_texture_fix(ctx, |f| { f.flip_v = !f.flip_v; f.flip_h = !f.flip_h; });
                    }
                    let hide_label = if fix.hide { "Restore objects" } else { "Hide objects" };
                    if ui.button(hide_label).clicked() { self.change_texture_fix(ctx, |f| f.hide = !f.hide); }
                    if ui.button("Revert all fixes").clicked() { self.change_texture_fix(ctx, |f| *f = TextureFix::default()); }
                });
                columns[1].label(&self.texture_status);
            } else {
                columns[1].label("Choose a texture from the list to preview and edit it.");
            }
        });
    }

    fn convert_tab(&mut self, ui: &mut egui::Ui) {
        ui.heading("Convert Microsoft Flight Simulator scenery");
        ui.label("Create X-Plane 12 scenery packs from MSFS 2020/2024 package folders.");
        ui.add_space(8.0);

        ui.horizontal(|ui| {
            ui.heading("Package folders");
            if ui.button("Add package folder…").clicked() { self.add_package_folder(); }
            if ui.add_enabled(self.selected_package.is_some(), egui::Button::new("Remove selected")).clicked() {
                if let Some(index) = self.selected_package.take() {
                    if index < self.settings.packages.len() {
                        let removed = self.settings.packages.remove(index);
                        self.settings.unticked.retain(|p| p != &removed);
                        self.save_settings();
                    }
                }
            }
        });
        egui::Frame::group(ui.style()).show(ui, |ui| {
            egui::ScrollArea::vertical().max_height(142.0).show(ui, |ui| {
                if self.settings.packages.is_empty() {
                    ui.weak("No packages added yet. Add a package folder or a folder containing packages.");
                }
                for (index, package) in self.settings.packages.clone().iter().enumerate() {
                    ui.horizontal(|ui| {
                        let mut included = !self.settings.unticked.contains(package);
                        if ui.checkbox(&mut included, "").changed() {
                            if included {
                                self.settings.unticked.retain(|p| p != package);
                            } else if !self.settings.unticked.contains(package) {
                                self.settings.unticked.push(package.clone());
                            }
                            self.save_settings();
                        }
                        if ui.selectable_label(self.selected_package == Some(index), package).clicked() {
                            self.selected_package = Some(index);
                        }
                    });
                }
            });
        });

        ui.add_space(8.0);
        ui.horizontal(|ui| {
            ui.label("Output folder");
            let changed = ui.text_edit_singleline(&mut self.settings.output).changed();
            if changed { self.save_settings(); }
            if ui.button("Browse…").clicked() { self.choose_output_folder(); }
            if ui.button("Open").clicked() {
                if self.settings.output.trim().is_empty() {
                    self.set_notice("Choose an output folder first.", true);
                } else {
                    Self::open_path(Path::new(self.settings.output.trim()));
                }
            }
        });

        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.label("MSFS Packages (for accurate materials)");
            let changed = ui.text_edit_singleline(&mut self.settings.msfs_packages_path).changed();
            if changed { self.save_settings(); }
            if ui.button("Browse…").clicked() { self.choose_msfs_packages_folder(); }
            if ui.button("Clear").clicked() {
                self.settings.msfs_packages_path.clear();
                self.save_settings();
            }
        });
        ui.small("For accurate MSFS 2024 ground materials, set this to the top-level MSFS Packages folder containing Official/OneStore and Community. Without it, the converter cannot load stock/add-on MaterialLib GUID mappings. Local image fallbacks are approximate and, when based only on neutral-grey tints, now require at least 75% agreement across all apron placements sharing the GUID. For custom add-on mappings, preserve the relevant MaterialLibs, Library.xml and Textures folders.");

        ui.add_space(6.0);
        ui.collapsing("Conversion options", |ui| {
            egui::Grid::new("conversion-options")
                .num_columns(2)
                .spacing([28.0, 8.0])
                .show(ui, |ui| {
                    egui::ComboBox::from_label("Record layout")
                        .selected_text(logic::sim_label(&self.settings.sim))
                        .show_ui(ui, |ui| {
                            for (value, label) in logic::SIM_LAYOUTS {
                                if ui.selectable_value(&mut self.settings.sim, value.to_string(), label).changed() {
                                    self.save_settings();
                                }
                            }
                        });
                    egui::ComboBox::from_label("Model triangle budget")
                        .selected_text(logic::triangle_label(self.settings.max_triangles))
                        .show_ui(ui, |ui| {
                            for (value, label) in logic::MAX_TRIANGLE_OPTIONS {
                                if ui.selectable_value(&mut self.settings.max_triangles, value, label).changed() {
                                    self.save_settings();
                                }
                            }
                        });
                    ui.end_row();

                    if ui.checkbox(&mut self.settings.keep_finest_near, "Keep finest large-building LOD up close").changed() {
                        self.save_settings();
                    }
                    ui.label("More close-up detail; can reduce frame rate");
                    ui.end_row();

                    egui::ComboBox::from_label("Object texture max")
                        .selected_text(format!("{} px", self.settings.max_texture))
                        .show_ui(ui, |ui| {
                            for size in [2048, 4096, 8192] {
                                if ui.selectable_value(&mut self.settings.max_texture, size, format!("{size} px")).changed() {
                                    self.save_settings();
                                }
                            }
                        });
                    egui::ComboBox::from_label("Ground texture max")
                        .selected_text(format!("{} px", self.settings.max_ground_texture))
                        .show_ui(ui, |ui| {
                            for size in [2048, 4096, 8192] {
                                if ui.selectable_value(&mut self.settings.max_ground_texture, size, format!("{size} px")).changed() {
                                    self.save_settings();
                                }
                            }
                        });
                    ui.end_row();

                    if ui.checkbox(&mut self.settings.normal_maps, "Convert normal maps (uses extra VRAM)").changed() {
                        self.save_settings();
                    }
                    egui::ComboBox::from_label("Normal map size")
                        .selected_text(format!("{} px", self.settings.normal_max))
                        .show_ui(ui, |ui| {
                            for size in [256, 512, 1024] {
                                if ui.selectable_value(&mut self.settings.normal_max, size, format!("{size} px")).changed() {
                                    self.save_settings();
                                }
                            }
                        });
                    ui.end_row();

                    egui::ComboBox::from_label("Glass opacity")
                        .selected_text(format!("{}%", self.settings.glass_opacity))
                        .show_ui(ui, |ui| {
                            for opacity in logic::GLASS_OPACITIES {
                                if ui.selectable_value(&mut self.settings.glass_opacity, opacity, format!("{opacity}%")).changed() {
                                    self.save_settings();
                                }
                            }
                        });
                    egui::ComboBox::from_label("Dark buildings at night")
                        .selected_text(match self.settings.night_lights.as_str() {
                            "on" => "Every pack",
                            "off" => "Off",
                            _ => "Landmark packs only",
                        })
                        .show_ui(ui, |ui| {
                            for (value, label) in logic::NIGHT_LIGHTS {
                                if ui.selectable_value(&mut self.settings.night_lights, value.to_string(), label).changed() {
                                    self.save_settings();
                                }
                            }
                        });
                    ui.end_row();

                    egui::ComboBox::from_label("Jetway type")
                        .selected_text(if self.settings.jetway_mode == "sam3" { "Stairport SAM3" } else { "X-Plane 12 native" })
                        .show_ui(ui, |ui| {
                            for (value, label) in logic::JETWAY_MODES {
                                if ui.selectable_value(&mut self.settings.jetway_mode, value.to_string(), label).changed() {
                                    self.save_settings();
                                }
                            }
                        });
                    ui.label("Choose the animation system for converted jetways");
                    ui.end_row();

                    let enabled = logic::glow_allowed(self.settings.glass_opacity);
                    let mut glow = self.settings.glass_glow;
                    if ui.add_enabled(enabled, egui::Checkbox::new(&mut glow, "Glowing windows")).changed() {
                        self.settings.glass_glow = glow;
                        self.save_settings();
                    }
                    if ui.checkbox(&mut self.settings.network, "Build ATC taxi routes").changed() {
                        self.save_settings();
                    }
                    ui.end_row();

                    if ui.checkbox(&mut self.settings.union, "Merge pavement polygons").changed() {
                        self.save_settings();
                    }
                    ui.label("Each airport is written to its own scenery pack.");
                    ui.end_row();
                });
            ui.small("Detail-first defaults: the finest large-building LOD is restored close to the aircraft and normal maps are enabled. These improve façade detail and surface relief, but use more triangles and video memory. Turn either option off for better performance. The 250,000-triangle budget still selects lighter LODs farther away when the source package provides them.");
            ui.small("Ground texture resolution is independent of object textures. Choose 8192 px to retain more source pavement detail when the original textures support it; this can increase video-memory use.");
            ui.small("MSFS airport terrain blends and terrain-level textures are not reproduced pixel-for-pixel; the converter carries package ground materials, decals, tint and UV mapping into X-Plane.");
            ui.small("Eligible MSFS multi-point painted-line curves are reconstructed as X-Plane Bezier paths. Hold-short bars and true-angle corners remain straight; the original MSFS spline tangents are not stored in the BGL.");
            if self.settings.glass_opacity < 100 {
                ui.small("Glowing windows are available only when Glass opacity is set to 100%.");
            }
        });

        ui.add_space(8.0);
        ui.horizontal(|ui| {
            let can_convert = self.running.is_none()
                && !logic::ticked_packages(&self.settings).is_empty()
                && !self.settings.output.trim().is_empty();
            if ui.add_enabled(can_convert, egui::Button::new("Convert").min_size([120.0, 34.0].into())).clicked() {
                self.start_conversion();
            }
            if ui.add_enabled(self.running.is_some(), egui::Button::new("Cancel")).clicked() { self.cancel_job(); }
            if let Some(job) = self.running {
                ui.spinner();
                ui.label(match job {
                    Job::Convert => "Converting packages…",
                    Job::Validate => "Validating…",
                    Job::Inspect => "Inspecting…",
                    Job::Ktx2ToPng => "Converting KTX2 to PNG…",
                    Job::Ktx2BatchToPng => "Bulk converting KTX2 files…",
                });
            }
        });
        selectable_log_view(ui, "convert-log", &self.convert_log, 560.0);
    }
}

impl eframe::App for MacApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.receive_messages();
        if self.running.is_some() {
            ctx.request_repaint_after(Duration::from_millis(120));
        }

        egui::TopBottomPanel::top("top-bar").show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.heading(format!("{APP_TITLE}  v{}", env!("CARGO_PKG_VERSION")));
                ui.separator();
                for (tab, label) in [
                    (Tab::Convert, "Convert"),
                    (Tab::Textures, "Textures"),
                    (Tab::Ktx2Converter, "KTX2 Converter"),
                    (Tab::Validate, "Validate"),
                    (Tab::Preview, "Preview"),
                    (Tab::Inspect, "Inspect"),
                ] {
                    if ui.selectable_label(self.tab == tab, label).clicked() { self.tab = tab; }
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let mut dark = self.settings.dark_mode;
                    if ui.checkbox(&mut dark, "Dark mode").changed() {
                        self.settings.dark_mode = dark;
                        ctx.set_visuals(if dark { egui::Visuals::dark() } else { egui::Visuals::light() });
                        self.save_settings();
                    }
                });
            });
        });

        egui::TopBottomPanel::bottom("status-bar").show(ctx, |ui| {
            ui.horizontal(|ui| {
                if !self.notice.is_empty() {
                    if self.notice_is_error { ui.colored_label(egui::Color32::from_rgb(190, 55, 55), &self.notice); }
                    else { ui.weak(&self.notice); }
                } else {
                    ui.weak("MSFS scenery → X-Plane 12 scenery");
                }
            });
        });

        egui::CentralPanel::default().show(ctx, |ui| {
            ui.add_space(4.0);
            match self.tab {
                Tab::Convert => self.convert_tab(ui),
                Tab::Textures => self.textures_tab(ctx, ui),
                Tab::Ktx2Converter => self.ktx2_converter_tab(ui),
                Tab::Validate => self.validate_tab(ui),
                Tab::Preview => {
                    ui.heading("Airport preview");
                    ui.label("The Preview command and Preview tab are not implemented in the source project yet.");
                }
                Tab::Inspect => self.inspect_tab(ui),
            }
        });
    }
}

impl Drop for MacApp {
    fn drop(&mut self) {
        self.save_settings();
        if let Some(child) = self.child.as_ref() {
            if let Ok(mut guard) = child.lock() {
                if let Some(process) = guard.as_mut() { let _ = process.kill(); }
            }
        }
    }
}
