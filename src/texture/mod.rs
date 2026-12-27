//! Texture conversion: MSFS KTX2 and DDS in, textures X-Plane 12 loads out.
//!
//! KTX2 packages may contain directly encoded mip levels, Zstandard
//! supercompression, Basis Universal payloads, and Vulkan ASTC block formats.
//! This reader supports standard Vulkan BC/ASTC block formats, 8-bit RGBA and
//! 16-bit UNORM RGBA, and applies KTX orientation/swizzle metadata before
//! conversion. Vendor-specific supercompression remains unsupported without
//! its decoder. Two output
//! paths:
//!
//! - BC1/BC2/BC3 (DXT1/3/5) with power-of-two sides are passed through as DDS,
//!   block for block, keeping GPU compression and the whole mip chain from the
//!   level chosen down to 1x1. The rows stay in the source's order, top row
//!   first: X-Plane 12 draws a DDS that way, as MSFS does.
//! - Every other format (BC4/5/6H/7, RGBA) is decoded and written as PNG, whose
//!   row order is unambiguous. X-Plane's BC7 DDS support is not confirmed, so it
//!   is not relied on. So are BC1-3 of other sizes: X-Plane 12 refuses a DDS
//!   whose sides are not powers of two ("is DDS but its size is not power of
//!   2") and draws the object untextured.
//!
//! Every texture written has power-of-two sides (see `pot_within`).
//!
//! glTF OPAQUE materials ignore alpha, but X-Plane alpha-tests every object,
//! so for them a texture with see-through texels is written with every texel
//! made opaque, its colour kept (`convert_opaque_capped`).
//!
//! Either way every file is stored top row first, the image as MSFS shows it,
//! so object UVs use one rule for every texture (T = 1 - V).

pub mod atlas;
pub mod linestrip;
pub mod rooms;
pub(crate) mod raw;

use raw::{as_usize, slice_at, u32_at, u64_at};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex, OnceLock};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[derive(thiserror::Error, Debug)]
pub enum TextureError {
    #[error("{container} is truncated: needed {need} bytes at offset {offset}, file has {len}")]
    Truncated {
        container: &'static str,
        offset: usize,
        need: usize,
        len: usize,
    },
    #[error("{container} is malformed: {detail}")]
    Malformed { container: &'static str, detail: String },
    #[error("unsupported texture: {0}")]
    Unsupported(String),
    #[error("PNG encoding failed: {0}")]
    Png(String),
    #[error("{operation} exceeded the {seconds}-second per-image limit")]
    Timeout { operation: &'static str, seconds: u64 },
    #[error("could not start {operation} worker: {detail}")]
    Worker { operation: &'static str, detail: String },
    #[error("image decoder worker limit reached; skipping this image")]
    WorkerLimit,
    #[error("image was previously timed out and is quarantined for this conversion: {0}")]
    Quarantined(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceFormat {
    Ktx2,
    Dds,
    Png,
    Unknown,
}

const KTX2_ID: [u8; 12] = [0xAB, 0x4B, 0x54, 0x58, 0x20, 0x32, 0x30, 0xBB, 0x0D, 0x0A, 0x1A, 0x0A];

/// Non-KTX2 image work is isolated on a bounded worker pool. KTX2/Basis
/// transcoding runs in a separate process that can be killed on timeout.
const IMAGE_OPERATION_TIMEOUT: Duration = Duration::from_secs(30);
/// KTX2 transcoding runs in a child process so a wedged native Basis decoder
/// can be terminated rather than leaving a detached thread alive forever.
const KTX2_PROCESS_TIMEOUT: Duration = Duration::from_secs(20);
static KTX2_WORKER_NONCE: AtomicUsize = AtomicUsize::new(1);
const MAX_DETACHED_IMAGE_WORKERS: usize = 4;
const MAX_ABANDONED_IMAGE_WORKERS: usize = 8;
const MAX_KTX2_DIMENSION: u32 = 32_768;
const MAX_KTX2_DECODE_BYTES: usize = 512 * 1024 * 1024;
// Reject pathological source containers before std::fs::read can reserve a
// huge buffer. KTX2's decoded mip budget is already capped at 512 MiB; permit
// no larger encoded KTX2 than that, and cap other source images at 1 GiB.
const MAX_KTX2_SOURCE_BYTES: u64 = 512 * 1024 * 1024;
const MAX_OTHER_SOURCE_IMAGE_BYTES: u64 = 1024 * 1024 * 1024;
static ACTIVE_IMAGE_WORKERS: AtomicUsize = AtomicUsize::new(0);
static ABANDONED_IMAGE_WORKERS: AtomicUsize = AtomicUsize::new(0);
// Image operations are requested from Rayon workers. Reaching the detached
// worker limit is normal under parallel texture conversion, so callers wait
// for a slot rather than treating contention as a failed texture. A worker
// timeout releases its slot and wakes the queue even if the native decoder
// thread is still abandoned.
static IMAGE_WORKER_SLOTS: OnceLock<(Mutex<()>, Condvar)> = OnceLock::new();
thread_local! {
    /// A conversion worker may call a decoder helper internally. Such nested
    /// calls must run inline: they are already covered by the outer image's
    /// deadline and must not consume a second worker slot or deadlock the pool.
    static IN_IMAGE_WORKER: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}
static QUARANTINED_IMAGE_PATHS: OnceLock<Mutex<std::collections::HashSet<String>>> = OnceLock::new();

fn image_path_key(path: &Path) -> String {
    let path = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    let value = path.to_string_lossy().into_owned();
    if cfg!(windows) { value.to_ascii_lowercase() } else { value }
}

pub fn is_ktx2_path(path: &Path) -> bool {
    let has_ktx2_suffix = path
        .extension()
        .is_some_and(|extension| extension.to_string_lossy().eq_ignore_ascii_case("ktx2"));
    // The container signature wins over the filename. A number of packages
    // contain identical images in multiple container formats (and filenames
    // can be misleading); treating every `.ktx2` suffix as a KTX2 payload
    // sent perfectly valid DDS files into the Basis decoder. Keep the suffix
    // as a fallback for missing/truncated/unknown files so a damaged KTX2 is
    // still quarantined instead of being retried as an ordinary image.
    let Ok(mut file) = std::fs::File::open(path) else { return has_ktx2_suffix };
    let mut header = [0u8; 12];
    match file.read_exact(&mut header) {
        Ok(()) if header == KTX2_ID => true,
        // Recognize the other formats handled by `detect` even when a file
        // happens to carry a `.ktx2` suffix.
        Ok(()) if header.starts_with(b"DDS ") || header.starts_with(&[0x89, b'P', b'N', b'G']) => false,
        Ok(()) => has_ktx2_suffix,
        Err(_) => has_ktx2_suffix,
    }
}

fn path_is_ktx2(path: &Path) -> bool {
    is_ktx2_path(path)
}

/// Refuse an image file whose encoded size is outside the converter's safety
/// budget. KTX2 is identified by extension or its 12-byte file signature.
/// This is checked before reading the whole file into memory.
pub fn validate_image_file_size(path: &Path) -> Result<(), TextureError> {
    let metadata = match std::fs::metadata(path) {
        Ok(metadata) => metadata,
        // Missing optional channels (for example a material's metal map) are
        // handled by their existing source-specific fallback logic. Do not
        // turn a preflight size check into a new hard failure for them.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(TextureError::Unsupported(format!("{}: {error}", path.display()))),
    };
    let ktx2 = path_is_ktx2(path);
    let limit = if ktx2 { MAX_KTX2_SOURCE_BYTES } else { MAX_OTHER_SOURCE_IMAGE_BYTES };
    if metadata.len() > limit {
        return Err(TextureError::Malformed {
            container: if ktx2 { "KTX2" } else { "image" },
            detail: format!("source file is {} bytes; safety limit is {} bytes", metadata.len(), limit),
        });
    }
    Ok(())
}

/// Record a source image that exceeded its hard decode/conversion deadline.
/// Every later stage skips that same file instead of reopening the same
/// blocking KTX2 payload repeatedly.
fn mark_image_path_quarantined(path: &Path) {
    let cache = QUARANTINED_IMAGE_PATHS.get_or_init(|| Mutex::new(std::collections::HashSet::new()));
    if let Ok(mut paths) = cache.lock() {
        paths.insert(image_path_key(path));
    }
}

/// Quarantine one image that is known to be malformed or unsupported. This
/// does not disable sibling KTX2 files: a parse error is specific to this file.
pub fn quarantine_image_path_only(path: &Path) {
    mark_image_path_quarantined(path);
}

/// Quarantine one source image that exceeded its hard deadline. KTX2 codecs
/// run in a killable child process, so a failed texture never disables its
/// unrelated sibling textures.
pub fn quarantine_image_path(path: &Path) {
    mark_image_path_quarantined(path);
}

pub fn image_path_is_quarantined(path: &Path) -> bool {
    let Some(cache) = QUARANTINED_IMAGE_PATHS.get() else { return false };
    cache.lock().ok().is_some_and(|paths| paths.contains(&image_path_key(path)))
}

/// Whether this exact source path must be skipped without another read or
/// decode attempt. KTX2 timeouts no longer use a global circuit breaker: the
/// decoder child is killed, so healthy sibling files remain usable.
pub fn image_path_is_disabled(path: &Path) -> bool {
    image_path_is_quarantined(path)
}

/// Start a fresh conversion's image quarantine scope. Detached non-KTX2
/// workers remain counted until they actually exit; KTX2 decoder workers are
/// child processes and are terminated on timeout.
pub fn reset_image_conversion_state() {
    if let Some(cache) = QUARANTINED_IMAGE_PATHS.get() {
        if let Ok(mut paths) = cache.lock() { paths.clear(); }
    }
}

/// Create a collision-free temporary directory for isolated image work.
fn temporary_ktx2_directory() -> Result<PathBuf, TextureError> {
    let root = std::env::temp_dir();
    for _ in 0..32 {
        let nonce = KTX2_WORKER_NONCE.fetch_add(1, Ordering::Relaxed);
        let directory = root.join(format!("msfs2xp-ktx2-{}-{nonce}", std::process::id()));
        match std::fs::create_dir(&directory) {
            Ok(()) => return Ok(directory),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(TextureError::Unsupported(format!("cannot create KTX2 temporary directory {}: {error}", directory.display()))),
        }
    }
    Err(TextureError::Worker { operation: "KTX2 temporary directory", detail: "could not allocate a unique temporary directory".into() })
}

/// The hidden CLI worker entry point. This is intentionally a direct decode:
/// the parent process owns the hard deadline and can kill this process if a
/// native Basis/KTX2 decoder gets stuck.
pub fn decode_ktx2_file_to_png_worker(input: &Path, output: &Path) -> Result<(), TextureError> {
    validate_image_file_size(input)?;
    let data = std::fs::read(input)
        .map_err(|error| TextureError::Unsupported(format!("{}: {error}", input.display())))?;
    if detect(&data) != SourceFormat::Ktx2 {
        return Err(TextureError::Unsupported(format!("{} is not a KTX2 file", input.display())));
    }
    let (width, height, rgba) = decode_within_inner(&data, u32::MAX)?;
    let mut png = Vec::new();
    let encoder = image::codecs::png::PngEncoder::new(&mut png);
    image::ImageEncoder::write_image(
        encoder,
        &rgba,
        width,
        height,
        image::ExtendedColorType::Rgba8,
    ).map_err(|error| TextureError::Png(error.to_string()))?;
    std::fs::write(output, png)
        .map_err(|error| TextureError::Unsupported(format!("{}: {error}", output.display())))?;
    Ok(())
}

/// Return the executable that understands the hidden worker command.
/// `current_exe()` points at a libtest harness while unit tests run (and at an
/// integration-test harness when the library is called from one). Running
/// the worker arguments against that harness makes libtest exit successfully
/// without ever decoding a PNG. Prefer Cargo's sibling application binary
/// for a harness; when tests are run without building the binary target, use
/// the in-process decoder so texture tests still exercise the actual codec.
fn ktx2_worker_executable() -> Result<Option<PathBuf>, TextureError> {
    // Unit tests compile the library into a libtest harness. Even when a stale
    // sibling application binary happens to exist, it may not match the test
    // build, so exercise the codec directly rather than dispatching to it.
    #[cfg(test)]
    {
        return Ok(None);
    }
    #[cfg(not(test))]
    {
        let executable = std::env::current_exe()
            .map_err(|error| TextureError::Worker { operation: "KTX2 decoder process", detail: error.to_string() })?;
        let in_cargo_deps = executable
            .parent()
            .and_then(|path| path.file_name())
            .is_some_and(|name| name == std::ffi::OsStr::new("deps"));
        if !in_cargo_deps {
            return Ok(Some(executable));
        }
        let Some(target_dir) = executable.parent().and_then(Path::parent) else {
            return Ok(None);
        };
        let binary_name = if cfg!(windows) { "msfs2xp.exe" } else { "msfs2xp" };
        let application = target_dir.join(binary_name);
        Ok(application.is_file().then_some(application))
    }
}

/// Convert a KTX2 file to a full-resolution, top-row-first RGBA PNG. Decoding
/// happens in a killable helper process; on timeout only this source is
/// quarantined, so a single damaged KTX2 cannot stall the airport conversion
/// or disable unrelated KTX2 files.
pub fn convert_ktx2_file_to_png(
    input: &Path,
    output: Option<&Path>,
) -> Result<PathBuf, TextureError> {
    if image_path_is_disabled(input) {
        return Err(TextureError::Quarantined(input.display().to_string()));
    }
    if !is_ktx2_path(input) {
        return Err(TextureError::Unsupported(format!("{} is not a KTX2 file", input.display())));
    }
    validate_image_file_size(input)?;
    let output = output.map(Path::to_path_buf).unwrap_or_else(|| input.with_extension("png"));
    if !output.extension().is_some_and(|extension| extension.to_string_lossy().eq_ignore_ascii_case("png")) {
        return Err(TextureError::Unsupported("the output path must use the .png extension".into()));
    }
    let input_identity = input.canonicalize().unwrap_or_else(|_| input.to_path_buf());
    let output_identity = output.canonicalize().unwrap_or_else(|_| output.to_path_buf());
    if input_identity == output_identity {
        return Err(TextureError::Unsupported("the PNG output must not overwrite the source KTX2 file".into()));
    }
    let parent = output.parent().filter(|path| !path.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent)
        .map_err(|error| TextureError::Unsupported(format!("{}: {error}", parent.display())))?;
    let temporary_directory = temporary_ktx2_directory()?;
    let temporary_png = temporary_directory.join("decoded.png");
    let worker_log = temporary_directory.join("worker.log");
    let output_name = output.file_name().and_then(|name| name.to_str()).unwrap_or("texture.png");
    let stage_nonce = KTX2_WORKER_NONCE.fetch_add(1, Ordering::Relaxed);
    // Stage beside the final destination so the final rename also works when
    // the selected destination is on another volume (for example an external
    // drive on Windows or macOS).
    let staged_output = parent.join(format!(".{output_name}.msfs2xp-{}-{stage_nonce}.tmp", std::process::id()));
    let result = (|| {
        if let Some(executable) = ktx2_worker_executable()? {
            let stderr = std::fs::File::create(&worker_log)
                .map_err(|error| TextureError::Unsupported(format!("{}: {error}", worker_log.display())))?;
            let mut child = Command::new(executable)
                .arg("__decode-ktx2-png-worker")
                .arg(input)
                .arg(&temporary_png)
                .stdout(Stdio::null())
                .stderr(Stdio::from(stderr))
                .stdin(Stdio::null())
                .spawn()
                .map_err(|error| TextureError::Worker { operation: "KTX2 decoder process", detail: error.to_string() })?;
            let started = Instant::now();
            let _watchdog_pause = crate::watchdog::pause_current(format!(
                "waiting for isolated KTX2 decoder for {} (hard deadline {:.0}s)",
                input.display(),
                KTX2_PROCESS_TIMEOUT.as_secs_f64(),
            ));
            let status = loop {
                match child.try_wait() {
                    Ok(Some(status)) => break status,
                    Ok(None) if started.elapsed() < KTX2_PROCESS_TIMEOUT => {
                        std::thread::sleep(Duration::from_millis(40));
                    }
                    Ok(None) => {
                        let _ = child.kill();
                        let _ = child.wait();
                        quarantine_image_path_only(input);
                        tracing::warn!(
                            "KTX2 decode: {} exceeded the {:.0}s child-process deadline; terminated and quarantined this texture, then continuing with other inputs",
                            input.display(),
                            KTX2_PROCESS_TIMEOUT.as_secs_f64(),
                        );
                        return Err(TextureError::Timeout {
                            operation: "isolated KTX2 decode",
                            seconds: KTX2_PROCESS_TIMEOUT.as_secs(),
                        });
                    }
                    Err(error) => {
                        let _ = child.kill();
                        let _ = child.wait();
                        return Err(TextureError::Worker { operation: "KTX2 decoder process", detail: error.to_string() });
                    }
                }
            };
            if !status.success() {
                let detail = std::fs::read_to_string(&worker_log).unwrap_or_default();
                quarantine_image_path_only(input);
                let detail = detail.trim();
                return Err(TextureError::Unsupported(if detail.is_empty() {
                    format!("KTX2 decoder exited with {status}")
                } else {
                    format!("KTX2 decoder exited with {status}: {}", detail.chars().take(1200).collect::<String>())
                }));
            }
        } else {
            // Inline decoding is permitted only in unit tests. In a packaged
            // application, falling back to an in-process Basis decoder would
            // defeat the hard deadline and can leave an airport conversion
            // apparently stuck forever on one damaged KTX2. Fail this source
            // promptly instead; the caller quarantines only this file and
            // continues with sibling textures.
            #[cfg(test)]
            decode_ktx2_file_to_png_worker(input, &temporary_png)?;
            #[cfg(not(test))]
            {
                quarantine_image_path_only(input);
                return Err(TextureError::Worker {
                    operation: "KTX2 decoder process",
                    detail: "could not locate the MSFS2XP executable for isolated KTX2 decoding; skipped this texture rather than risk an unbounded in-process decode".into(),
                });
            }
        }
        if !temporary_png.is_file() {
            quarantine_image_path_only(input);
            return Err(TextureError::Worker { operation: "KTX2 decoder process", detail: "worker exited successfully without writing a PNG".into() });
        }
        // Copy to a temporary file beside the requested destination first;
        // never remove an existing PNG until the decoded file is fully staged.
        std::fs::copy(&temporary_png, &staged_output)
            .map_err(|error| TextureError::Unsupported(format!("{}: {error}", staged_output.display())))?;
        if output.exists() {
            std::fs::remove_file(&output)
                .map_err(|error| TextureError::Unsupported(format!("{}: {error}", output.display())))?;
        }
        std::fs::rename(&staged_output, &output)
            .map_err(|error| TextureError::Unsupported(format!("{}: {error}", output.display())))?;
        Ok(output.clone())
    })();
    let _ = std::fs::remove_file(&staged_output);
    let _ = std::fs::remove_dir_all(&temporary_directory);
    result
}

/// Normalize already-read KTX2 bytes using the same killable child-process
/// path as file-based decoding. Several material transforms operate on bytes
/// after planning, so they must not invoke Basis transcoding on a worker thread.
fn convert_ktx2_bytes_to_png(data: &[u8]) -> Result<Vec<u8>, TextureError> {
    if detect(data) != SourceFormat::Ktx2 {
        return Err(TextureError::Unsupported("not a KTX2 texture".into()));
    }
    let directory = temporary_ktx2_directory()?;
    let input = directory.join("source.ktx2");
    let output = directory.join("decoded.png");
    let result = (|| {
        std::fs::write(&input, data)
            .map_err(|error| TextureError::Unsupported(format!("{}: {error}", input.display())))?;
        convert_ktx2_file_to_png(&input, Some(&output))?;
        std::fs::read(&output)
            .map_err(|error| TextureError::Unsupported(format!("{}: {error}", output.display())))
    })();
    let _ = std::fs::remove_dir_all(&directory);
    result
}

/// Read one source image and apply an image operation under a bounded deadline.
/// KTX2 decoding has its own killable 20-second process deadline; regular image
/// reads/transforms use the bounded worker deadline. A failed source path is
/// quarantined so later planning passes skip it rather than retrying it.
pub fn process_image_file_with_timeout<T, F>(
    path: &Path,
    operation: &'static str,
    work: F,
) -> Result<T, TextureError>
where
    T: Send + 'static,
    F: FnOnce(&[u8]) -> Result<T, TextureError> + Send + 'static,
{
    crate::watchdog::activity(format!("image process: {operation}: {}", path.display()));
    tracing::info!("image process: {operation}: source {}", path.display());
    if image_path_is_disabled(path) {
        return Err(TextureError::Quarantined(path.display().to_string()));
    }
    // Never run a KTX2/Basis native decoder in a detached thread. Decode it in
    // a child that can be killed, then pass the normalised PNG bytes to the
    // caller's image operation. This also covers probing/classification paths
    // which do not use the main planned-texture writer.
    if is_ktx2_path(path) {
        let directory = temporary_ktx2_directory()?;
        let png_path = directory.join("source.png");
        let result = (|| {
            convert_ktx2_file_to_png(path, Some(&png_path))?;
            let data = std::fs::read(&png_path)
                .map_err(|error| TextureError::Unsupported(format!("{}: {error}", png_path.display())))?;
            run_image_operation(operation, move || work(&data))
        })();
        let _ = std::fs::remove_dir_all(&directory);
        if let Err(error) = &result {
            tracing::warn!(
                "image process: {operation}: {} failed ({error}); this source is quarantined and conversion will continue",
                path.display(),
            );
            quarantine_image_path_only(path);
        }
        return result;
    }
    let owned = path.to_path_buf();
    let result = run_image_operation(operation, move || {
        let metadata = std::fs::metadata(&owned)
            .map_err(|error| TextureError::Unsupported(format!("{}: {error}", owned.display())))?;
        if metadata.len() > MAX_OTHER_SOURCE_IMAGE_BYTES {
            return Err(TextureError::Malformed {
                container: "image",
                detail: format!("source file is {} bytes; safety limit is {} bytes", metadata.len(), MAX_OTHER_SOURCE_IMAGE_BYTES),
            });
        }
        let data = std::fs::read(&owned)
            .map_err(|error| TextureError::Unsupported(format!("{}: {error}", owned.display())))?;
        work(&data)
    });
    if let Err(error) = &result {
        tracing::warn!(
            "image process: {operation}: {} failed ({error}); this source is quarantined and conversion will continue",
            path.display(),
        );
        if error.should_quarantine_image() {
            quarantine_image_path(path);
        }
    }
    result
}

/// Read the original encoded bytes of a source image without decoding or
/// normalising it. Used for content-identity checks (for example, two
/// same-named package texture copies): KTX2 files must be compared as source
/// bytes there, not transcoded to PNG just to decide whether they are copies.
/// The file read itself still runs under the regular image-worker deadline.
pub fn read_source_image_bytes_with_timeout(path: &Path) -> Result<Vec<u8>, TextureError> {
    if image_path_is_disabled(path) {
        return Err(TextureError::Quarantined(path.display().to_string()));
    }
    validate_image_file_size(path)?;
    let owned = path.to_path_buf();
    let result = run_image_operation("texture source byte read", move || {
        let metadata = std::fs::metadata(&owned)
            .map_err(|error| TextureError::Unsupported(format!("{}: {error}", owned.display())))?;
        let limit = if path_is_ktx2(&owned) { MAX_KTX2_SOURCE_BYTES } else { MAX_OTHER_SOURCE_IMAGE_BYTES };
        if metadata.len() > limit {
            return Err(TextureError::Malformed {
                container: if path_is_ktx2(&owned) { "KTX2" } else { "image" },
                detail: format!("source file is {} bytes; safety limit is {limit} bytes", metadata.len()),
            });
        }
        std::fs::read(&owned)
            .map_err(|error| TextureError::Unsupported(format!("{}: {error}", owned.display())))
    });
    if let Err(error) = &result {
        tracing::warn!(
            "texture source identity read: {} failed ({error}); retaining this copy separately and continuing",
            path.display(),
        );
        if error.should_quarantine_image() {
            quarantine_image_path(path);
        }
    }
    result
}

pub fn read_image_file_with_timeout(path: &Path) -> Result<Vec<u8>, TextureError> {
    process_image_file_with_timeout(path, "image file read", |data| Ok(data.to_vec()))
}

/// Read and decode one source image with bounded processing.
/// The source bytes are returned as well, for callers that need a digest or
/// to inspect the format. KTX2 inputs are returned as the normalized PNG bytes
/// produced by the isolated decoder process; other formats retain their bytes.
pub fn read_and_decode_image_file_with_timeout(
    path: &Path,
    max_side: u32,
) -> Result<(Vec<u8>, u32, u32, Vec<u8>), TextureError> {
    process_image_file_with_timeout(path, "texture file read/decode", move |data| {
        let (width, height, rgba) = decode_within_inner(data, max_side)?;
        Ok((data.to_vec(), width, height, rgba))
    })
}

/// Test whether one candidate can be decoded, with read + decode sharing one
/// 30-second deadline and a timeout associated with the source path.
pub fn image_file_is_decodable_with_timeout(path: &Path, max_side: u32) -> Result<(), TextureError> {
    read_and_decode_image_file_with_timeout(path, max_side).map(|_| ())
}

/// Decode a source image identified by its path, quarantining it after a
/// timeout so later scans don't repeatedly open the same stalled KTX2.
pub fn decode_image_file_within(path: &Path, max_side: u32) -> Result<(u32, u32, Vec<u8>), TextureError> {
    process_image_file_with_timeout(path, "texture file decode", move |data| {
        decode_within_inner(data, max_side)
    })
}

/// Decode already-read bytes while associating any failure with their source
/// path. KTX2 bytes are first normalized by the isolated decoder process.
pub fn decode_within_for_path(path: &Path, data: &[u8], max_side: u32) -> Result<(u32, u32, Vec<u8>), TextureError> {
    if image_path_is_quarantined(path) {
        return Err(TextureError::Quarantined(path.display().to_string()));
    }
    let is_ktx2 = detect(data) == SourceFormat::Ktx2;
    let result = decode_within(data, max_side);
    if (is_ktx2 && result.is_err()) || result.as_ref().is_err_and(TextureError::should_quarantine_image) {
        quarantine_image_path_only(path);
    }
    result
}

impl TextureError {
    pub fn should_quarantine_image(&self) -> bool {
        matches!(self, Self::Timeout { .. })
            || (matches!(self, Self::WorkerLimit)
                && ABANDONED_IMAGE_WORKERS.load(Ordering::Acquire) >= MAX_ABANDONED_IMAGE_WORKERS)
    }
}

/// Worker state: 0 = running under a caller slot, 1 = caller timed out,
/// 2 = worker finished. The caller can release its slot at timeout without
/// double-decrementing when a detached decoder eventually exits.
struct ImageWorkerSlot(Arc<AtomicU8>);
fn release_image_worker_slot(abandoned: bool) {
    let (lock, available) = IMAGE_WORKER_SLOTS.get_or_init(|| (Mutex::new(()), Condvar::new()));
    let _guard = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    ACTIVE_IMAGE_WORKERS.fetch_sub(1, Ordering::AcqRel);
    if abandoned {
        ABANDONED_IMAGE_WORKERS.fetch_add(1, Ordering::AcqRel);
    }
    available.notify_all();
}

fn finish_abandoned_image_worker() {
    let (lock, available) = IMAGE_WORKER_SLOTS.get_or_init(|| (Mutex::new(()), Condvar::new()));
    let _guard = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    ABANDONED_IMAGE_WORKERS.fetch_sub(1, Ordering::AcqRel);
    available.notify_all();
}

impl Drop for ImageWorkerSlot {
    fn drop(&mut self) {
        match self.0.swap(2, Ordering::AcqRel) {
            0 => release_image_worker_slot(false),
            1 => finish_abandoned_image_worker(),
            _ => {}
        }
    }
}

/// Reserve one of the bounded live-worker slots. Queue wait has no per-image
/// decode deadline: the deadline starts only after a worker slot is reserved.
/// The package's texture planner submits images in parallel, and timing out
/// while queued would otherwise quarantine a good image before it even ran.
fn acquire_image_worker_slot() -> Result<(), TextureError> {
    let (lock, available) = IMAGE_WORKER_SLOTS.get_or_init(|| (Mutex::new(()), Condvar::new()));
    let mut guard = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    loop {
        if ABANDONED_IMAGE_WORKERS.load(Ordering::Acquire) >= MAX_ABANDONED_IMAGE_WORKERS {
            return Err(TextureError::WorkerLimit);
        }
        if ACTIVE_IMAGE_WORKERS.load(Ordering::Acquire) < MAX_DETACHED_IMAGE_WORKERS {
            // Acquisitions are serialized by `lock`; worker drops may lower
            // the count concurrently, which only creates extra capacity.
            ACTIVE_IMAGE_WORKERS.fetch_add(1, Ordering::AcqRel);
            return Ok(());
        }
        // Queue wait is deliberately outside the per-image decode deadline.
        // Parallel texture planning can enqueue many ordinary files; they
        // must not be quarantined simply because earlier files occupied the
        // bounded worker pool. Timed-out operations release their slots and
        // notify this condition variable.
        guard = available
            .wait(guard)
            .unwrap_or_else(|poisoned| poisoned.into_inner());
    }
}

pub(crate) fn run_image_operation<T, F>(operation: &'static str, work: F) -> Result<T, TextureError>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, TextureError> + Send + 'static,
{
    run_image_operation_with_timeout(operation, IMAGE_OPERATION_TIMEOUT, work)
}

fn run_image_operation_with_timeout<T, F>(
    operation: &'static str,
    timeout: Duration,
    work: F,
) -> Result<T, TextureError>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, TextureError> + Send + 'static,
{
    if IN_IMAGE_WORKER.with(std::cell::Cell::get) {
        return work();
    }
    // Queueing waits for other workers that each have their own hard
    // deadline. Suspend the parent stage watchdog during this bounded queue
    // wait; otherwise a healthy texture queued behind a slow sibling could
    // cause the whole airport/package to be abandoned at the same deadline.
    let queue_pause = crate::watchdog::pause_current(format!(
        "waiting for an image worker slot for '{operation}' (other workers have {:.1}s deadlines)",
        timeout.as_secs_f64(),
    ));
    let slot_result = acquire_image_worker_slot();
    drop(queue_pause);
    slot_result?;
    // Start the per-image deadline only after a worker slot is available.
    let remaining = timeout;
    tracing::info!(
        "image worker: starting {operation}; completion deadline {}s",
        timeout.as_secs_f64(),
    );
    if remaining.is_zero() {
        release_image_worker_slot(false);
        return Err(TextureError::Timeout { operation, seconds: timeout.as_secs() });
    }

    let (sender, receiver) = mpsc::sync_channel(1);
    let state = Arc::new(AtomicU8::new(0));
    let worker_state = Arc::clone(&state);
    let spawn = std::thread::Builder::new()
        .name("msfs2xp-texture-worker".to_owned())
        .spawn(move || {
            let _slot = ImageWorkerSlot(worker_state);
            let was_active = IN_IMAGE_WORKER.with(|active| active.replace(true));
            let result = work();
            IN_IMAGE_WORKER.with(|active| active.set(was_active));
            let _ = sender.send(result);
        });
    if let Err(error) = spawn {
        release_image_worker_slot(false);
        return Err(TextureError::Worker { operation, detail: error.to_string() });
    }

    // The image worker has its own hard deadline. Suspend only the enclosing
    // package/object inactivity timer while waiting for that bounded child;
    // once the child returns (or times out), the parent timer resumes.
    let _watchdog_pause = crate::watchdog::pause_current(format!(
        "waiting for bounded image worker '{operation}' (hard deadline {:.1}s)",
        timeout.as_secs_f64(),
    ));
    match receiver.recv_timeout(remaining) {
        Ok(result) => {
            tracing::info!("image worker: completed {operation}");
            result
        }
        Err(mpsc::RecvTimeoutError::Timeout) => {
            if state.compare_exchange(0, 1, Ordering::AcqRel, Ordering::Acquire).is_ok() {
                release_image_worker_slot(true);
            }
            tracing::warn!(
                "image worker: {operation} did not complete within {:.1}s; its input will be quarantined by the caller and conversion will continue",
                timeout.as_secs_f64(),
            );
            Err(TextureError::Timeout {
                operation,
                seconds: timeout.as_secs(),
            })
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => Err(TextureError::Worker {
            operation,
            detail: "worker exited without returning a result".to_owned(),
        }),
    }
}

pub fn detect(data: &[u8]) -> SourceFormat {
    if data.starts_with(&KTX2_ID) {
        SourceFormat::Ktx2
    } else if data.starts_with(b"DDS ") {
        SourceFormat::Dds
    } else if data.starts_with(&[0x89, b'P', b'N', b'G']) {
        SourceFormat::Png
    } else {
        SourceFormat::Unknown
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PixelFormat {
    Bc1,
    Bc2,
    Bc3,
    Bc4,
    /// BC4 holding signed values (-1..1).
    Bc4s,
    Bc5,
    /// BC5 holding signed values, as MSFS normal maps do.
    Bc5s,
    Bc6h,
    Bc7,
    Rgba8,
    /// Four unsigned-normalized 16-bit channels (Vulkan format 91).
    Rgba16Unorm,
    /// ASTC LDR 2D block compression (Vulkan formats 157–184).
    Astc { block_width: u8, block_height: u8 },
}

impl PixelFormat {
    /// Bytes per compressed block (4x4 for BCn, the stored ASTC dimensions
    /// for ASTC), or `None` for uncompressed data.
    pub fn block_bytes(self) -> Option<usize> {
        match self {
            PixelFormat::Bc1 | PixelFormat::Bc4 | PixelFormat::Bc4s => Some(8),
            PixelFormat::Rgba8 | PixelFormat::Rgba16Unorm => None,
            PixelFormat::Astc { .. } => Some(16),
            _ => Some(16),
        }
    }
}

/// Raw texture levels, largest first, in the source's row order (top first).
#[derive(Debug, Clone)]
pub struct TextureImage {
    pub width: u32,
    pub height: u32,
    pub format: PixelFormat,
    pub mips: Vec<Vec<u8>>,
}

fn level_dims(w: u32, h: u32, level: usize) -> (u32, u32) {
    ((w >> level).max(1), (h >> level).max(1))
}

fn level_size(fmt: PixelFormat, w: u32, h: u32) -> usize {
    match fmt {
        PixelFormat::Astc { block_width, block_height } => {
            w.div_ceil(u32::from(block_width)) as usize
                * h.div_ceil(u32::from(block_height)) as usize
                * 16
        }
        PixelFormat::Rgba8 => w as usize * h as usize * 4,
        PixelFormat::Rgba16Unorm => w as usize * h as usize * 8,
        other => {
            let bb = other.block_bytes().expect("compressed formats have a block size");
            w.div_ceil(4) as usize * h.div_ceil(4) as usize * bb
        }
    }
}

fn vk_format(vk: u32) -> Option<PixelFormat> {
    Some(match vk {
        131..=134 => PixelFormat::Bc1,
        135 | 136 => PixelFormat::Bc2,
        137 | 138 => PixelFormat::Bc3,
        139 => PixelFormat::Bc4,
        140 => PixelFormat::Bc4s,
        141 => PixelFormat::Bc5,
        142 => PixelFormat::Bc5s,
        143 | 144 => PixelFormat::Bc6h,
        145 | 146 => PixelFormat::Bc7,
        37 | 43 => PixelFormat::Rgba8,
        91 => PixelFormat::Rgba16Unorm, // VK_FORMAT_R16G16B16A16_UNORM
        // Vulkan ASTC LDR formats are paired UNORM/SRGB entries from 157
        // through 184, in this block-size order.
        157..=184 => {
            const BLOCKS: [(u8, u8); 14] = [
                (4, 4), (5, 4), (5, 5), (6, 5), (6, 6), (8, 5), (8, 6),
                (8, 8), (10, 5), (10, 6), (10, 8), (10, 10), (12, 10), (12, 12),
            ];
            let (block_width, block_height) = BLOCKS[((vk - 157) / 2) as usize];
            PixelFormat::Astc { block_width, block_height }
        }
        _ => return None,
    })
}

/// KTX2 metadata which changes how the texels are sampled. The default is
/// top-left orientation and an identity RGBA swizzle.
#[derive(Debug, Clone, Copy)]
struct KtxMetadata {
    flip_x: bool,
    flip_y: bool,
    swizzle: [u8; 4],
}

impl Default for KtxMetadata {
    fn default() -> Self {
        Self {
            flip_x: false,
            flip_y: false,
            swizzle: *b"rgba",
        }
    }
}

/// Read KTX2 key/value metadata. Each entry is a 32-bit byte count followed
/// by key NUL value NUL and 4-byte padding.
fn ktx2_metadata(data: &[u8]) -> Result<KtxMetadata, TextureError> {
    const C: &str = "KTX2";
    let offset = u32_at(data, 56, C)? as usize;
    let length = u32_at(data, 60, C)? as usize;
    let end = offset.checked_add(length).ok_or_else(|| TextureError::Malformed {
        container: C,
        detail: "key/value data range overflows".into(),
    })?;
    if length == 0 {
        return Ok(KtxMetadata::default());
    }
    // Verify the whole metadata region before walking its entries.
    slice_at(data, offset, length, C)?;
    let mut meta = KtxMetadata::default();
    let mut pos = offset;
    while pos < end {
        if end - pos < 4 {
            return Err(TextureError::Malformed {
                container: C,
                detail: "truncated key/value entry length".into(),
            });
        }
        let entry_len = u32_at(data, pos, C)? as usize;
        let value_start = pos.checked_add(4).ok_or_else(|| TextureError::Malformed {
            container: C,
            detail: "key/value entry offset overflows".into(),
        })?;
        let value_end = value_start.checked_add(entry_len).ok_or_else(|| TextureError::Malformed {
            container: C,
            detail: "key/value entry length overflows".into(),
        })?;
        if value_end > end {
            return Err(TextureError::Malformed {
                container: C,
                detail: "key/value entry extends past its section".into(),
            });
        }
        let entry = slice_at(data, value_start, entry_len, C)?;
        if let Some(nul) = entry.iter().position(|&b| b == 0) {
            let key = &entry[..nul];
            let mut value = &entry[nul + 1..];
            while value.last() == Some(&0) {
                value = &value[..value.len() - 1];
            }
            if key == b"KTXorientation" {
                if value.len() != 2 || !matches!(value[0], b'r' | b'l') || !matches!(value[1], b'd' | b'u') {
                    return Err(TextureError::Malformed {
                        container: C,
                        detail: "invalid KTXorientation metadata".into(),
                    });
                }
                meta.flip_x = value[0] == b'l';
                meta.flip_y = value[1] == b'u';
            } else if key == b"KTXswizzle" {
                if value.len() != 4 || value.iter().any(|b| !matches!(*b, b'r' | b'g' | b'b' | b'a' | b'0' | b'1')) {
                    return Err(TextureError::Malformed {
                        container: C,
                        detail: "invalid KTXswizzle metadata".into(),
                    });
                }
                meta.swizzle.copy_from_slice(value);
            }
        }
        let padded_len = entry_len.checked_add(3).ok_or_else(|| TextureError::Malformed {
            container: C,
            detail: "key/value padding overflows".into(),
        })? & !3;
        pos = value_start.checked_add(padded_len).ok_or_else(|| TextureError::Malformed {
            container: C,
            detail: "key/value next offset overflows".into(),
        })?;
        if pos > end {
            return Err(TextureError::Malformed {
                container: C,
                detail: "key/value padding extends past its section".into(),
            });
        }
    }
    Ok(meta)
}

/// Apply KTX orientation and component swizzle after decoding. Non-default
/// metadata forces PNG output because a DDS block stream cannot carry these
/// sampling operations with it.
fn apply_ktx_metadata(img: TextureImage, meta: KtxMetadata) -> Result<TextureImage, TextureError> {
    if !meta.flip_x && !meta.flip_y && meta.swizzle == *b"rgba" {
        return Ok(img);
    }
    let mut mips = Vec::with_capacity(img.mips.len());
    for level in 0..img.mips.len() {
        let (w, h) = level_dims(img.width, img.height, level);
        let source = decode_rgba8(&img, level)?;
        let mut target = vec![0u8; source.len()];
        for y in 0..h as usize {
            for x in 0..w as usize {
                let sx = if meta.flip_x { w as usize - 1 - x } else { x };
                let sy = if meta.flip_y { h as usize - 1 - y } else { y };
                let src = (sy * w as usize + sx) * 4;
                let dst = (y * w as usize + x) * 4;
                let pixel = &source[src..src + 4];
                for channel in 0..4 {
                    target[dst + channel] = match meta.swizzle[channel] {
                        b'r' => pixel[0],
                        b'g' => pixel[1],
                        b'b' => pixel[2],
                        b'a' => pixel[3],
                        b'0' => 0,
                        b'1' => 255,
                        _ => unreachable!("KTXswizzle is validated while parsing"),
                    };
                }
            }
        }
        mips.push(target);
    }
    Ok(TextureImage {
        width: img.width,
        height: img.height,
        format: PixelFormat::Rgba8,
        mips,
    })
}

/// Decode standard Basis Universal KTX2 payloads to RGBA8. LDR payloads
/// are supported; HDR-only payloads are rejected because scenery output is
/// currently an 8-bit LDR pipeline.
/// The transcode is deliberately to pixels rather than a GPU-specific block
/// format: X-Plane's output pipeline can then apply texture caps, channel
/// swizzles and normal-map processing consistently.
fn load_basis_ktx2(data: &[u8], meta: KtxMetadata) -> Result<TextureImage, TextureError> {
    const C: &str = "KTX2 Basis";
    let transcoder = basisu::Transcoder::new(data).map_err(|e| {
        TextureError::Unsupported(format!("Basis Universal KTX2 decoder: {e:?}"))
    })?;
    if transcoder.is_video() {
        return Err(TextureError::Unsupported("Basis KTX2 video textures".into()));
    }
    if transcoder.layer_count() > 1 || transcoder.face_count() != 1 {
        return Err(TextureError::Unsupported("Basis KTX2 arrays and cubemaps".into()));
    }
    let levels = transcoder.level_count().max(1) as usize;
    if levels > 16 {
        return Err(TextureError::Unsupported(format!("Basis KTX2 has {levels} mip levels; maximum supported is 16")));
    }
    let (width, height) = transcoder.base_dimensions();
    if width == 0 || height == 0 || width > MAX_KTX2_DIMENSION || height > MAX_KTX2_DIMENSION {
        return Err(TextureError::Malformed { container: C, detail: format!("unsafe texture dimensions {width}x{height}") });
    }
    if !transcoder.supports(basisu::TargetFormat::Rgba32) {
        return Err(TextureError::Unsupported(format!(
            "Basis KTX2 source format {:?} cannot be decoded to 8-bit RGBA (HDR textures are not supported here)",
            transcoder.source_format()
        )));
    }
    let mut mips = Vec::with_capacity(levels);
    let mut total_decoded_bytes = 0usize;
    for level in 0..levels {
        let info = transcoder.image_level_info(level as u32).map_err(|e| {
            TextureError::Malformed { container: C, detail: format!("mip {level} metadata: {e:?}") }
        })?;
        let expected = (info.width as usize)
            .checked_mul(info.height as usize)
            .and_then(|n| n.checked_mul(4))
            .ok_or_else(|| TextureError::Malformed {
                container: C, detail: format!("mip {level} dimensions overflow"),
            })?;
        total_decoded_bytes = total_decoded_bytes.checked_add(expected).ok_or_else(|| TextureError::Malformed {
            container: C, detail: "mip payload size overflows".into(),
        })?;
        if total_decoded_bytes > MAX_KTX2_DECODE_BYTES {
            return Err(TextureError::Malformed {
                container: C,
                detail: format!("Basis mip payload exceeds the {} MiB decode safety limit", MAX_KTX2_DECODE_BYTES / (1024 * 1024)),
            });
        }
        let rgba = transcoder.transcode(
            level as u32,
            basisu::TargetFormat::Rgba32,
            basisu::DecodeFlags::NONE,
        ).map_err(|e| {
            TextureError::Unsupported(format!("Basis KTX2 mip {level} transcode failed: {e:?}"))
        })?;
        if rgba.len() != expected {
            return Err(TextureError::Malformed {
                container: C,
                detail: format!("mip {level} decoder returned {} bytes, expected {expected}", rgba.len()),
            });
        }
        mips.push(rgba);
    }
    apply_ktx_metadata(
        TextureImage { width, height, format: PixelFormat::Rgba8, mips },
        meta,
    )
}

/// Parse a KTX2 container.
pub fn load_ktx2(data: &[u8]) -> Result<TextureImage, TextureError> {
    const C: &str = "KTX2";
    if !data.starts_with(&KTX2_ID) {
        return Err(TextureError::Malformed {
            container: C,
            detail: "bad identifier".into(),
        });
    }
    let vk = u32_at(data, 12, C)?;
    let type_size = u32_at(data, 16, C)?;
    let width = u32_at(data, 20, C)?;
    let height = u32_at(data, 24, C)?.max(1);
    let depth = u32_at(data, 28, C)?;
    let layers = u32_at(data, 32, C)?;
    let faces = u32_at(data, 36, C)?;
    let levels = u32_at(data, 40, C)?.max(1) as usize;
    let scheme = u32_at(data, 44, C)?;
    if depth > 1 || layers > 1 || faces != 1 {
        return Err(TextureError::Unsupported("KTX2 arrays, cubes and volumes".into()));
    }
    if width == 0 || width > MAX_KTX2_DIMENSION || height > MAX_KTX2_DIMENSION || levels > 16 {
        return Err(TextureError::Malformed {
            container: C,
            detail: format!("unsafe dimensions/levels {width}x{height} with {levels} levels"),
        });
    }
    let meta = ktx2_metadata(data)?;

    // KTX2 uses vkFormat=UNDEFINED for Basis Universal payloads. These need
    // transcoding; treating their level payload as ordinary BC data
    // would produce garbage or a missing texture.
    if vk == 0 {
        if (0x10000..=0x1ffff).contains(&scheme) {
            return Err(TextureError::Unsupported(format!(
                "KTX2 uses vendor-specific supercompression scheme {scheme}; its decoder is not available"
            )));
        }
        if !matches!(scheme, 0 | 1 | 2 | 4) {
            let name = match scheme {
                3 => "ZLIB supercompression (not implemented)",
                _ => "unsupported Basis/KTX2 supercompression",
            };
            return Err(TextureError::Unsupported(format!(
                "KTX2 Basis payload uses scheme {scheme}: {name}"
            )));
        }
        return load_basis_ktx2(data, meta);
    }

    if !matches!(scheme, 0 | 2) {
        let name = match scheme {
            1 => "BasisLZ (requires vkFormat=0 and a Basis Universal payload)",
            3 => "ZLIB (not implemented)",
            4 => "UASTC HDR 6x6 intermediate (not supported by the LDR scenery pipeline)",
            0x10000..=0x1ffff => "vendor-specific supercompression (requires its vendor decoder)",
            _ => "unsupported supercompression scheme",
        };
        return Err(TextureError::Unsupported(format!(
            "KTX2 supercompression {scheme} ({name})"
        )));
    }
    let format = vk_format(vk).ok_or_else(|| TextureError::Unsupported(format!("KTX2 vkFormat {vk}")))?;
    let expected_type_size = match format {
        PixelFormat::Rgba16Unorm => 2,
        _ => 1,
    };
    if type_size != expected_type_size {
        return Err(TextureError::Malformed {
            container: C,
            detail: format!("vkFormat {vk} requires typeSize {expected_type_size}, got {type_size}"),
        });
    }
    let mut mips = Vec::with_capacity(levels);
    let mut total_decoded_bytes = 0usize;
    for i in 0..levels {
        let entry = 80 + i * 24;
        let offset = as_usize(u64_at(data, entry, C)?, C, "level offset")?;
        let length = as_usize(u64_at(data, entry + 8, C)?, C, "level length")?;
        let uncompressed_len = as_usize(u64_at(data, entry + 16, C)?, C, "uncompressed level length")?;
        let (w, h) = level_dims(width, height, i);
        let expected = level_size(format, w, h);
        total_decoded_bytes = total_decoded_bytes.checked_add(expected).ok_or_else(|| TextureError::Malformed {
            container: C, detail: "mip payload size overflows".into(),
        })?;
        if total_decoded_bytes > MAX_KTX2_DECODE_BYTES {
            return Err(TextureError::Malformed {
                container: C,
                detail: format!("mip payload exceeds the {} MiB decode safety limit", MAX_KTX2_DECODE_BYTES / (1024 * 1024)),
            });
        }
        if uncompressed_len != expected {
            return Err(TextureError::Malformed {
                container: C,
                detail: format!("level {i} declares {uncompressed_len} uncompressed bytes, needs {expected}"),
            });
        }
        let stored = slice_at(data, offset, length, C)?;
        let raw = match scheme {
            0 => {
                if length != expected {
                    return Err(TextureError::Malformed {
                        container: C,
                        detail: format!("level {i} stores {length} bytes, needs {expected}"),
                    });
                }
                stored.to_vec()
            }
            2 => {
                let mut decoder = ruzstd::decoding::StreamingDecoder::new(stored)
                    .map_err(|e| TextureError::Malformed {
                        container: C,
                        detail: format!("level {i} Zstandard header: {e}"),
                    })?;
                let mut out = Vec::with_capacity(expected);
                (&mut decoder)
                    .take(expected as u64 + 1)
                    .read_to_end(&mut out)
                    .map_err(|e| TextureError::Malformed {
                        container: C,
                        detail: format!("level {i} Zstandard decode: {e}"),
                    })?;
                if out.len() != expected {
                    return Err(TextureError::Malformed {
                        container: C,
                        detail: format!("level {i} inflates to {} bytes, expected {expected}", out.len()),
                    });
                }
                out
            }
            _ => unreachable!("supercompression scheme checked above"),
        };
        mips.push(raw);
    }
    apply_ktx_metadata(
        TextureImage {
            width,
            height,
            format,
            mips,
        },
        meta,
    )
}

/// Parse a DDS file (classic header, optionally with the DX10 extension).
pub fn load_dds(data: &[u8]) -> Result<TextureImage, TextureError> {
    const C: &str = "DDS";
    if !data.starts_with(b"DDS ") || u32_at(data, 4, C)? != 124 {
        return Err(TextureError::Malformed {
            container: C,
            detail: "bad header".into(),
        });
    }
    let height = u32_at(data, 12, C)?.max(1);
    let width = u32_at(data, 16, C)?.max(1);
    let mip_count = (u32_at(data, 28, C)?.max(1) as usize).min(16);
    let pf_flags = u32_at(data, 80, C)?;
    let four_cc = slice_at(data, 84, 4, C)?;
    let mut start = 128;
    let (format, bgra) = if pf_flags & 0x4 != 0 {
        match four_cc {
            b"DXT1" => (PixelFormat::Bc1, false),
            b"DXT2" | b"DXT3" => (PixelFormat::Bc2, false),
            b"DXT4" | b"DXT5" => (PixelFormat::Bc3, false),
            b"ATI1" | b"BC4U" => (PixelFormat::Bc4, false),
            b"BC4S" => (PixelFormat::Bc4s, false),
            b"ATI2" | b"BC5U" => (PixelFormat::Bc5, false),
            b"BC5S" => (PixelFormat::Bc5s, false),
            b"DX10" => {
                start = 148;
                let dxgi = u32_at(data, 128, C)?;
                match dxgi {
                    70..=72 => (PixelFormat::Bc1, false),
                    73..=75 => (PixelFormat::Bc2, false),
                    76..=78 => (PixelFormat::Bc3, false),
                    79 | 80 => (PixelFormat::Bc4, false),
                    81 => (PixelFormat::Bc4s, false),
                    82 | 83 => (PixelFormat::Bc5, false),
                    84 => (PixelFormat::Bc5s, false),
                    94..=96 => (PixelFormat::Bc6h, false),
                    97..=99 => (PixelFormat::Bc7, false),
                    27..=29 => (PixelFormat::Rgba8, false),
                    87 | 91 => (PixelFormat::Rgba8, true),
                    other => return Err(TextureError::Unsupported(format!("DDS DXGI format {other}"))),
                }
            }
            other => {
                return Err(TextureError::Unsupported(format!(
                    "DDS FourCC {:?}",
                    String::from_utf8_lossy(other)
                )))
            }
        }
    } else if u32_at(data, 88, C)? == 32 {
        // Uncompressed 32-bit: the red mask says whether it is RGBA or BGRA.
        (PixelFormat::Rgba8, u32_at(data, 92, C)? == 0x00FF_0000)
    } else {
        return Err(TextureError::Unsupported("DDS pixel format".into()));
    };

    let mut mips = Vec::with_capacity(mip_count);
    let mut pos = start;
    for i in 0..mip_count {
        let (w, h) = level_dims(width, height, i);
        let n = level_size(format, w, h);
        let Ok(level) = slice_at(data, pos, n, C) else {
            if i == 0 {
                return Err(TextureError::Truncated {
                    container: C,
                    offset: pos,
                    need: n,
                    len: data.len(),
                });
            }
            break; // a short mip chain is still a usable texture
        };
        let mut level = level.to_vec();
        if bgra {
            for px in level.chunks_exact_mut(4) {
                px.swap(0, 2);
            }
        }
        mips.push(level);
        pos += n;
    }
    Ok(TextureImage {
        width,
        height,
        format,
        mips,
    })
}

/// Parse either container.
pub fn load(data: &[u8]) -> Result<TextureImage, TextureError> {
    match detect(data) {
        SourceFormat::Ktx2 => load_ktx2(data),
        SourceFormat::Dds => load_dds(data),
        SourceFormat::Png => Err(TextureError::Unsupported("PNG needs no conversion".into())),
        SourceFormat::Unknown => Err(TextureError::Unsupported("not a KTX2, DDS or PNG file".into())),
    }
}

/// Decode one level to RGBA8, top row first. BC1 is read as MSFS (Direct3D)
/// draws it: index 3 of a three-colour block is see-through black.
pub fn decode_rgba8(img: &TextureImage, level: usize) -> Result<Vec<u8>, TextureError> {
    let data = img
        .mips
        .get(level)
        .ok_or_else(|| TextureError::Unsupported(format!("no mip level {level}")))?;
    let (w, h) = level_dims(img.width, img.height, level);
    let (w, h) = (w as usize, h as usize);
    match img.format {
        PixelFormat::Rgba8 => return Ok(data.clone()),
        PixelFormat::Rgba16Unorm => {
            let required = w * h * 8;
            if data.len() < required {
                return Err(TextureError::Truncated {
                    container: "texture level",
                    offset: 0,
                    need: required,
                    len: data.len(),
                });
            }
            let mut out = Vec::with_capacity(w * h * 4);
            for px in data[..required].chunks_exact(8) {
                for c in 0..4 {
                    let v = u16::from_le_bytes([px[c * 2], px[c * 2 + 1]]) as u32;
                    out.push(((v * 255 + 32767) / 65535) as u8);
                }
            }
            return Ok(out);
        }
        PixelFormat::Astc { block_width, block_height } => {
            let mut pixels = vec![0u32; w * h];
            texture2ddecoder::decode_astc(
                data,
                w,
                h,
                usize::from(block_width),
                usize::from(block_height),
                &mut pixels,
            )
            .map_err(|e| TextureError::Malformed {
                container: "ASTC texture level",
                detail: e.into(),
            })?;
            let mut out = Vec::with_capacity(w * h * 4);
            for pixel in pixels {
                // texture2ddecoder packs its pixels as little-endian B, G, R, A.
                let [b, g, r, a] = pixel.to_le_bytes();
                out.extend_from_slice(&[r, g, b, a]);
            }
            return Ok(out);
        }
        _ => {}
    }
    let bb = img.format.block_bytes().expect("compressed formats have a block size");
    // One- and two-channel formats are decoded here, signed ones included.
    let channels = match img.format {
        PixelFormat::Bc4 => Some((1, false)),
        PixelFormat::Bc4s => Some((1, true)),
        PixelFormat::Bc5 => Some((2, false)),
        PixelFormat::Bc5s => Some((2, true)),
        _ => None,
    };
    if let Some((n, signed)) = channels {
        let (bw, bh) = (w.div_ceil(4), h.div_ceil(4));
        let mut out = vec![0u8; w * h * 4];
        for by in 0..bh {
            for bx in 0..bw {
                let at = (by * bw + bx) * bb;
                let Some(src) = data.get(at..at + bb) else {
                    return Err(TextureError::Truncated {
                        container: "texture level",
                        offset: at,
                        need: bb,
                        len: data.len(),
                    });
                };
                let r = bc4_block(&src[0..8], signed);
                let g = if n == 2 { bc4_block(&src[8..16], signed) } else { r };
                for py in 0..4 {
                    for px in 0..4 {
                        let (x, y) = (bx * 4 + px, by * 4 + py);
                        if x < w && y < h {
                            let (i, o) = (py * 4 + px, (y * w + x) * 4);
                            let b = if n == 1 { r[i] } else { 0 };
                            out[o..o + 4].copy_from_slice(&[r[i], g[i], b, 255]);
                        }
                    }
                }
            }
        }
        return Ok(out);
    }
    let decode: fn(&[u8], &mut [u32]) = match img.format {
        PixelFormat::Bc1 => texture2ddecoder::decode_bc1a_block,
        PixelFormat::Bc2 => texture2ddecoder::decode_bc2_block,
        PixelFormat::Bc3 => texture2ddecoder::decode_bc3_block,
        PixelFormat::Bc4 | PixelFormat::Bc4s | PixelFormat::Bc5 | PixelFormat::Bc5s => unreachable!("decoded above"),
        PixelFormat::Bc6h => texture2ddecoder::decode_bc6_block_unsigned,
        PixelFormat::Bc7 => texture2ddecoder::decode_bc7_block,
        PixelFormat::Rgba8 | PixelFormat::Rgba16Unorm | PixelFormat::Astc { .. } => unreachable!("handled above"),
    };
    let (bw, bh) = (w.div_ceil(4), h.div_ceil(4));
    let mut out = vec![0u8; w * h * 4];
    let mut block = [0u32; 16];
    for by in 0..bh {
        for bx in 0..bw {
            let at = (by * bw + bx) * bb;
            let Some(src) = data.get(at..at + bb) else {
                return Err(TextureError::Truncated {
                    container: "texture level",
                    offset: at,
                    need: bb,
                    len: data.len(),
                });
            };
            decode(src, &mut block);
            for py in 0..4 {
                for px in 0..4 {
                    let (x, y) = (bx * 4 + px, by * 4 + py);
                    if x < w && y < h {
                        // The decoder packs pixels as little-endian B, G, R, A.
                        let [b, g, r, a] = block[py * 4 + px].to_le_bytes();
                        let o = (y * w + x) * 4;
                        out[o..o + 4].copy_from_slice(&[r, g, b, a]);
                    }
                }
            }
        }
    }
    Ok(out)
}

/// Decode one BC4 block (one channel) to 16 values. Signed data is mapped so
/// that -1 is 0 and +1 is 255.
fn bc4_block(b: &[u8], signed: bool) -> [u8; 16] {
    let raw = |x: u8| if signed { x as i8 as i16 } else { x as i16 };
    let unit = |x: u8| {
        if signed {
            (x as i8 as f32 / 127.0).max(-1.0)
        } else {
            x as f32 / 255.0
        }
    };
    let (e0, e1) = (unit(b[0]), unit(b[1]));
    let mut pal = [e0, e1, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0];
    if raw(b[0]) > raw(b[1]) {
        for i in 1..7 {
            pal[i + 1] = ((7 - i) as f32 * e0 + i as f32 * e1) / 7.0;
        }
    } else {
        for i in 1..5 {
            pal[i + 1] = ((5 - i) as f32 * e0 + i as f32 * e1) / 5.0;
        }
        pal[6] = if signed { -1.0 } else { 0.0 };
        pal[7] = 1.0;
    }
    let mut bits = 0u64;
    for (i, &x) in b[2..8].iter().enumerate() {
        bits |= (x as u64) << (8 * i);
    }
    let mut out = [0u8; 16];
    for (p, o) in out.iter_mut().enumerate() {
        let v = pal[((bits >> (3 * p)) & 7) as usize];
        let v = if signed { v * 0.5 + 0.5 } else { v };
        *o = (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    }
    out
}

/// Flip the first `rows` pixel rows of a 64-bit BC1-style colour block.
fn flip_colour_block(b: &mut [u8], rows: usize) {
    b[4..4 + rows].reverse(); // one index byte per pixel row
}

/// Flip the first `rows` pixel rows of a BC3 alpha block: 3-bit indices, 12
/// bits per pixel row.
fn flip_bc3_alpha(b: &mut [u8], rows: usize) {
    let mut bits = 0u64;
    for (i, &byte) in b[2..8].iter().enumerate() {
        bits |= (byte as u64) << (8 * i);
    }
    let mut all: Vec<u64> = (0..4).map(|r| (bits >> (12 * r)) & 0xFFF).collect();
    all[..rows].reverse();
    let mut flipped = 0u64;
    for (r, row) in all.iter().enumerate() {
        flipped |= row << (12 * r);
    }
    for (i, byte) in b[2..8].iter_mut().enumerate() {
        *byte = (flipped >> (8 * i)) as u8;
    }
}

/// How many pixel rows (or columns) of every block a side of `n` pixels uses,
/// when all blocks use the same number: four for whole blocks, `n` for a side
/// shorter than a block (the smallest mip levels).
fn block_span(n: u32) -> Option<usize> {
    match n {
        1..=3 => Some(n as usize),
        _ if n % 4 == 0 => Some(4),
        _ => None,
    }
}

/// Vertically flip one level of BC1/BC2/BC3 data without decoding it.
///
/// Only possible when the height is a whole number of blocks or less than
/// one; otherwise the padding rows of the last block would move into view.
pub fn flip_bc_level(fmt: PixelFormat, data: &[u8], w: u32, h: u32) -> Option<Vec<u8>> {
    if !matches!(fmt, PixelFormat::Bc1 | PixelFormat::Bc2 | PixelFormat::Bc3) {
        return None;
    }
    let rows = block_span(h)?;
    let bb = fmt.block_bytes()?;
    let (bw, bh) = (w.div_ceil(4) as usize, h.div_ceil(4) as usize);
    let row_bytes = bw * bb;
    if data.len() < row_bytes * bh {
        return None;
    }
    let mut out = Vec::with_capacity(row_bytes * bh);
    for row in (0..bh).rev() {
        let mut blocks = data[row * row_bytes..(row + 1) * row_bytes].to_vec();
        for b in blocks.chunks_exact_mut(bb) {
            match fmt {
                PixelFormat::Bc1 => flip_colour_block(b, rows),
                PixelFormat::Bc2 => {
                    // Explicit 4-bit alpha, two bytes per pixel row, then colour.
                    let alpha: Vec<[u8; 2]> =
                        b[0..2 * rows].chunks_exact(2).map(|c| [c[0], c[1]]).rev().collect();
                    for (i, pair) in alpha.iter().enumerate() {
                        b[i * 2..i * 2 + 2].copy_from_slice(pair);
                    }
                    flip_colour_block(&mut b[8..16], rows);
                }
                PixelFormat::Bc3 => {
                    flip_bc3_alpha(&mut b[0..8], rows);
                    flip_colour_block(&mut b[8..16], rows);
                }
                _ => return None,
            }
        }
        out.extend_from_slice(&blocks);
    }
    Some(out)
}

/// Mirror the first `cols` of the four `bits`-wide fields of a block row,
/// keeping the rest.
fn mirror_fields(row: u64, bits: usize, cols: usize) -> u64 {
    let mask = (1u64 << bits) - 1;
    let mut out = row;
    for x in 0..cols {
        let to = bits * (cols - 1 - x);
        out = (out & !(mask << to)) | (((row >> (bits * x)) & mask) << to);
    }
    out
}

/// Mirror the first `cols` columns of a BC1-style colour block left to right:
/// two bits per pixel, one index byte per row.
fn mirror_colour_block(b: &mut [u8], cols: usize) {
    for byte in &mut b[4..8] {
        *byte = mirror_fields(*byte as u64, 2, cols) as u8;
    }
}

/// Mirror a BC2 explicit alpha block: four bits per pixel, a u16 per row.
fn mirror_bc2_alpha(b: &mut [u8], cols: usize) {
    for r in 0..4 {
        let v = u16::from_le_bytes([b[2 * r], b[2 * r + 1]]);
        let o = mirror_fields(v as u64, 4, cols) as u16;
        b[2 * r..2 * r + 2].copy_from_slice(&o.to_le_bytes());
    }
}

/// Mirror a BC3 alpha block: three-bit indices, 12 bits per pixel row.
fn mirror_bc3_alpha(b: &mut [u8], cols: usize) {
    let mut bits = 0u64;
    for (i, &byte) in b[2..8].iter().enumerate() {
        bits |= (byte as u64) << (8 * i);
    }
    let mut out = 0u64;
    for r in 0..4 {
        out |= mirror_fields((bits >> (12 * r)) & 0xFFF, 3, cols) << (12 * r);
    }
    for (i, byte) in b[2..8].iter_mut().enumerate() {
        *byte = (out >> (8 * i)) as u8;
    }
}

/// Mirror one level of BC1/BC2/BC3 data left to right without decoding it.
/// Only possible when the width is a whole number of blocks or less than one.
pub fn mirror_bc_level(fmt: PixelFormat, data: &[u8], w: u32, h: u32) -> Option<Vec<u8>> {
    if !matches!(fmt, PixelFormat::Bc1 | PixelFormat::Bc2 | PixelFormat::Bc3) {
        return None;
    }
    let cols = block_span(w)?;
    let bb = fmt.block_bytes()?;
    let (bw, bh) = (w.div_ceil(4) as usize, h.div_ceil(4) as usize);
    let row_bytes = bw * bb;
    if data.len() < row_bytes * bh {
        return None;
    }
    let mut out = Vec::with_capacity(row_bytes * bh);
    for row in 0..bh {
        let blocks = &data[row * row_bytes..(row + 1) * row_bytes];
        for block in blocks.chunks_exact(bb).rev() {
            let mut b = block.to_vec();
            match fmt {
                PixelFormat::Bc1 => mirror_colour_block(&mut b, cols),
                PixelFormat::Bc2 => {
                    mirror_bc2_alpha(&mut b[0..8], cols);
                    mirror_colour_block(&mut b[8..16], cols);
                }
                _ => {
                    mirror_bc3_alpha(&mut b[0..8], cols);
                    mirror_colour_block(&mut b[8..16], cols);
                }
            }
            out.extend_from_slice(&b);
        }
    }
    Some(out)
}

/// Flip a converted texture file (the DDS or PNG this converter writes)
/// top to bottom and/or left to right. DDS data is rearranged block by
/// block, losslessly, every level of it (the small ones too); a level whose
/// side is neither whole blocks nor under one block ends the chain.
pub fn transform_texture_file_with_timeout(data: &[u8], flip_v: bool, flip_h: bool) -> Result<Vec<u8>, TextureError> {
    let bytes = data.to_vec();
    run_image_operation("texture transform", move || transform_texture_file(&bytes, flip_v, flip_h))
}

pub fn transform_texture_file(data: &[u8], flip_v: bool, flip_h: bool) -> Result<Vec<u8>, TextureError> {
    if !flip_v && !flip_h {
        return Ok(data.to_vec());
    }
    if detect(data) == SourceFormat::Ktx2 {
        let png = convert_ktx2_bytes_to_png(data)?;
        return transform_texture_file(&png, flip_v, flip_h);
    }
    match detect(data) {
        SourceFormat::Png => {
            let mut img = image::load_from_memory_with_format(data, image::ImageFormat::Png)
                .map_err(|e| TextureError::Png(e.to_string()))?
                .to_rgba8();
            if flip_v {
                img = image::imageops::flip_vertical(&img);
            }
            if flip_h {
                img = image::imageops::flip_horizontal(&img);
            }
            let (w, h) = img.dimensions();
            let mut out = Vec::new();
            let encoder = image::codecs::png::PngEncoder::new(&mut out);
            image::ImageEncoder::write_image(encoder, img.as_raw(), w, h, image::ExtendedColorType::Rgba8)
                .map_err(|e| TextureError::Png(e.to_string()))?;
            Ok(out)
        }
        SourceFormat::Dds => {
            let img = load_dds(data)?;
            let mut levels = Vec::new();
            for (i, level) in img.mips.iter().enumerate() {
                let (w, h) = level_dims(img.width, img.height, i);
                let mut l = Some(level.clone());
                if flip_v {
                    l = l.and_then(|d| flip_bc_level(img.format, &d, w, h));
                }
                if flip_h {
                    l = l.and_then(|d| mirror_bc_level(img.format, &d, w, h));
                }
                match l {
                    Some(d) => levels.push(d),
                    None if i == 0 => {
                        return Err(TextureError::Unsupported(format!(
                            "{}x{} {:?} cannot be flipped block by block",
                            img.width, img.height, img.format
                        )))
                    }
                    None => break,
                }
            }
            // Same header, with the mip count of what is left.
            let mut out = data[..128].to_vec();
            out[28..32].copy_from_slice(&(levels.len() as u32).to_le_bytes());
            for l in levels {
                out.extend_from_slice(&l);
            }
            Ok(out)
        }
        _ => Err(TextureError::Unsupported("only converted DDS and PNG textures can be flipped".into())),
    }
}

/// Write BC1/BC2/BC3 data as a DDS X-Plane loads: every level, block for
/// block, top row first as in the source.
pub fn to_xplane_dds(img: &TextureImage) -> Result<Vec<u8>, TextureError> {
    let four_cc: &[u8; 4] = match img.format {
        PixelFormat::Bc1 => b"DXT1",
        PixelFormat::Bc2 => b"DXT3",
        PixelFormat::Bc3 => b"DXT5",
        other => {
            return Err(TextureError::Unsupported(format!(
                "{other:?} cannot be written as legacy DDS"
            )))
        }
    };
    // A level too short for its size ends the chain.
    let levels: Vec<&Vec<u8>> = img
        .mips
        .iter()
        .enumerate()
        .take_while(|&(i, data)| {
            let (w, h) = level_dims(img.width, img.height, i);
            data.len() >= level_size(img.format, w, h)
        })
        .map(|(_, data)| data)
        .collect();
    if levels.is_empty() {
        return Err(TextureError::Unsupported(format!(
            "{}x{} has no complete top level",
            img.width, img.height
        )));
    }
    let mut out = Vec::with_capacity(128 + levels.iter().map(|l| l.len()).sum::<usize>());
    let put = |out: &mut Vec<u8>, v: u32| out.extend_from_slice(&v.to_le_bytes());
    out.extend_from_slice(b"DDS ");
    put(&mut out, 124);
    // CAPS | HEIGHT | WIDTH | PIXELFORMAT | MIPMAPCOUNT | LINEARSIZE
    put(&mut out, 0x1 | 0x2 | 0x4 | 0x1000 | 0x20000 | 0x80000);
    put(&mut out, img.height);
    put(&mut out, img.width);
    put(&mut out, levels[0].len() as u32);
    put(&mut out, 0); // depth
    put(&mut out, levels.len() as u32);
    out.extend_from_slice(&[0u8; 44]); // reserved
    put(&mut out, 32); // pixel format size
    put(&mut out, 0x4); // FOURCC
    out.extend_from_slice(four_cc);
    out.extend_from_slice(&[0u8; 20]); // bit count and masks
    let caps = 0x1000 | if levels.len() > 1 { 0x8 | 0x40_0000 } else { 0 };
    put(&mut out, caps);
    out.extend_from_slice(&[0u8; 16]); // caps2-4, reserved
    debug_assert_eq!(out.len(), 128);
    for l in levels {
        out.extend_from_slice(l);
    }
    Ok(out)
}

/// Encode level 0 as a PNG (top row first, as PNG always is).
pub fn to_png(img: &TextureImage) -> Result<Vec<u8>, TextureError> {
    let rgba = decode_rgba8(img, 0)?;
    let mut out = Vec::new();
    let encoder = image::codecs::png::PngEncoder::new(&mut out);
    image::ImageEncoder::write_image(encoder, &rgba, img.width, img.height, image::ExtendedColorType::Rgba8)
        .map_err(|e| TextureError::Png(e.to_string()))?;
    Ok(out)
}

/// A converted texture and the file extension to give it.
#[derive(Debug, Clone)]
pub struct Converted {
    pub bytes: Vec<u8>,
    pub extension: &'static str,
    /// Roughly what the texture occupies in video memory, mip chain included.
    pub vram_bytes: usize,
}

/// Convert any MSFS texture into something X-Plane 12 loads.
pub fn convert_for_xplane(data: &[u8]) -> Result<Converted, TextureError> {
    convert_for_xplane_capped(data, u32::MAX)
}

/// Whether a texture goes out as DDS: BC1-3 with power-of-two sides (which
/// dropping levels keeps at any cap) and the whole mip chain, down to 1x1.
/// X-Plane 12 refuses a DDS with fewer levels: Dubai's three
/// OMDB_EMIRATES_*_EMIS night textures, BC1 with one level, were reported
/// missing while every DDS of the pack with its whole chain loaded. Of the
/// 17,540 BC1-3 power-of-two textures in the 27 measured packs, 8 lack
/// levels (3 at 2048); they go out as PNG.
fn writes_dds(img: &TextureImage) -> bool {
    matches!(img.format, PixelFormat::Bc1 | PixelFormat::Bc2 | PixelFormat::Bc3)
        && img.width.is_power_of_two()
        && img.height.is_power_of_two()
        && img.mips.len() == 1 + img.width.max(img.height).ilog2() as usize
}

/// The extension [`convert_for_xplane_capped`] gives this texture at any cap,
/// so objects can name a texture before it is written.
pub fn output_extension(data: &[u8]) -> Result<&'static str, TextureError> {
    match detect(data) {
        SourceFormat::Png => Ok("png"),
        // Planning previously called `load_ktx2`, which could transcode every
        // Basis mip merely to learn whether the output filename needed .dds
        // or .png. That happened before the per-image conversion timeout and
        // was a common cause of a conversion appearing frozen on one KTX2.
        // Decide from the bounded KTX2 header/metadata only; full decoding is
        // deferred to the isolated, timed image worker.
        SourceFormat::Ktx2 => ktx2_output_extension(data),
        SourceFormat::Dds => Ok(if writes_dds(&load_dds(data)?) { "dds" } else { "png" }),
        SourceFormat::Unknown => Err(TextureError::Unsupported("not a KTX2, DDS or PNG file".into())),
    }
}

/// Determine the X-Plane output extension from the original source container.
/// Path-based KTX2 reads are normalized to PNG before callers receive their
/// bytes, so asking `output_extension` on those normalized bytes would lose
/// the source's BC1/BC2/BC3 metadata and incorrectly name a DDS output `.png`.
/// This reads the bounded source file but never transcodes/decompresses it.
pub fn output_extension_for_file(path: &Path) -> Result<&'static str, TextureError> {
    validate_image_file_size(path)?;
    let data = std::fs::read(path)
        .map_err(|error| TextureError::Unsupported(format!("{}: {error}", path.display())))?;
    output_extension(&data)
}

/// Read enough KTX2 metadata to name an output file without decompressing
/// or transcoding image levels. This is intentionally cheap and bounded: it
/// runs during planning, before the per-image conversion stage.
fn ktx2_header_format(data: &[u8]) -> Result<(PixelFormat, bool), TextureError> {
    const C: &str = "KTX2";
    if !data.starts_with(&KTX2_ID) {
        return Err(TextureError::Malformed { container: C, detail: "bad identifier".into() });
    }
    let vk = u32_at(data, 12, C)?;
    let type_size = u32_at(data, 16, C)?;
    let width = u32_at(data, 20, C)?;
    let height = u32_at(data, 24, C)?.max(1);
    let depth = u32_at(data, 28, C)?;
    let layers = u32_at(data, 32, C)?;
    let faces = u32_at(data, 36, C)?;
    let levels = u32_at(data, 40, C)?.max(1);
    if depth > 1 || layers > 1 || faces != 1 {
        return Err(TextureError::Unsupported("KTX2 arrays, cubes and volumes".into()));
    }
    if width == 0 || width > MAX_KTX2_DIMENSION || height > MAX_KTX2_DIMENSION || levels > 16 {
        return Err(TextureError::Malformed {
            container: C,
            detail: format!("unsafe dimensions/levels {width}x{height}, {levels} levels"),
        });
    }
    // Basis Universal is always transcoded to RGBA8 by this converter.
    if vk == 0 {
        return Ok((PixelFormat::Rgba8, true));
    }
    let format = vk_format(vk).ok_or_else(|| TextureError::Unsupported(format!("KTX2 vkFormat {vk}")))?;
    let expected_type_size = if format == PixelFormat::Rgba16Unorm { 2 } else { 1 };
    if type_size != expected_type_size {
        return Err(TextureError::Malformed {
            container: C,
            detail: format!("vkFormat {vk} requires typeSize {expected_type_size}, got {type_size}"),
        });
    }
    let meta = ktx2_metadata(data)?;
    let transformed = meta.flip_x || meta.flip_y || meta.swizzle != *b"rgba";
    Ok((format, transformed))
}

fn ktx2_output_extension(data: &[u8]) -> Result<&'static str, TextureError> {
    const C: &str = "KTX2";
    let (format, transformed) = ktx2_header_format(data)?;
    if transformed || format == PixelFormat::Rgba8 {
        return Ok("png");
    }
    let width = u32_at(data, 20, C)?;
    let height = u32_at(data, 24, C)?.max(1);
    let levels = u32_at(data, 40, C)?.max(1) as usize;
    let full_mip_count = 1 + width.max(height).ilog2() as usize;
    Ok(if matches!(format, PixelFormat::Bc1 | PixelFormat::Bc2 | PixelFormat::Bc3)
        && width.is_power_of_two() && height.is_power_of_two() && levels == full_mip_count
    { "dds" } else { "png" })
}

/// Convert any source texture for X-Plane on an isolated worker with its own
/// 30-second deadline. Used by early painted-line conversion as well as the
/// later planned-texture writer.
pub fn convert_for_xplane_capped_with_timeout(
    data: &[u8], max_side: u32,
) -> Result<Converted, TextureError> {
    let bytes = data.to_vec();
    run_image_operation("texture conversion", move || convert_for_xplane_capped(&bytes, max_side))
}

/// Read and convert a source texture under one deadline, retaining the source
/// path so a bad KTX2 can be quarantined and skipped by subsequent passes.
pub fn convert_image_file_for_xplane_with_timeout(
    path: &Path,
    max_side: u32,
) -> Result<Converted, TextureError> {
    process_image_file_with_timeout(path, "texture file read/conversion", move |data| {
        convert_for_xplane_capped(data, max_side)
    })
}

/// The first level whose longer side fits `max_side`, or the smallest level.
fn first_level_within(img: &TextureImage, max_side: u32) -> usize {
    let mut best = 0;
    for i in 0..img.mips.len() {
        let (w, h) = level_dims(img.width, img.height, i);
        best = i;
        if w.max(h) <= max_side {
            break;
        }
    }
    best
}

/// The last level at least `size` on both sides, or the first level.
fn last_level_covering(img: &TextureImage, size: (u32, u32)) -> usize {
    (1..img.mips.len())
        .take_while(|&i| {
            let (w, h) = level_dims(img.width, img.height, i);
            w >= size.0 && h >= size.1
        })
        .last()
        .unwrap_or(0)
}

/// The image from level `first` down.
fn from_level(img: &TextureImage, first: usize) -> TextureImage {
    let (width, height) = level_dims(img.width, img.height, first);
    TextureImage {
        width,
        height,
        format: img.format,
        mips: img.mips[first..].to_vec(),
    }
}

/// The size a `w` x `h` texture is written at: each side the nearer power of
/// two (on a log scale, so no side grows or shrinks by more than 1.41 times),
/// then both halved until the longer fits `max_side`. X-Plane 12 refuses DDS
/// files of other sizes and wants normal maps that way too; UVs are
/// normalised, so sides stretched by different amounts still map right.
fn pot_within(w: u32, h: u32, max_side: u32) -> (u32, u32) {
    let nearer = |x: u32| {
        let x = x.max(1);
        let up = x.checked_next_power_of_two().unwrap_or(1 << 31);
        if 2 * (x as u64).pow(2) < (up as u64).pow(2) {
            up / 2
        } else {
            up
        }
    };
    let (mut w, mut h) = (nearer(w), nearer(h));
    while w.max(h) > max_side.max(1) {
        (w, h) = ((w / 2).max(1), (h / 2).max(1));
    }
    (w, h)
}

/// Decode a texture to RGBA8 at the size it is written at (see
/// [`pot_within`]), from the smallest level still that large, so detail the
/// source has is scaled down rather than stretched up from a smaller level.
fn decode_pot(img: &TextureImage, max_side: u32) -> Result<(u32, u32, Vec<u8>), TextureError> {
    let size = pot_within(img.width, img.height, max_side);
    let small = from_level(img, last_level_covering(img, size));
    let rgba = decode_rgba8(&small, 0)?;
    Ok(shrink(rgba, small.width, small.height, max_side, Some(size)))
}

/// [`decode_pot`] for any texture file, PNG included.
fn decode_pot_within(data: &[u8], max_side: u32) -> Result<(u32, u32, Vec<u8>), TextureError> {
    if detect(data) == SourceFormat::Ktx2 {
        let png = convert_ktx2_bytes_to_png(data)?;
        return decode_pot_within(&png, max_side);
    }
    if detect(data) == SourceFormat::Png {
        let img = image::load_from_memory_with_format(data, image::ImageFormat::Png)
            .map_err(|e| TextureError::Png(e.to_string()))?
            .to_rgba8();
        let (w, h) = img.dimensions();
        return Ok(shrink(img.into_raw(), w, h, max_side, Some(pot_within(w, h, max_side))));
    }
    decode_pot(&load(data)?, max_side)
}

/// Encode RGBA8 as PNG, resized to the size it is written at (see
/// [`pot_within`]) when it is not that already.
pub(crate) fn png_within(rgba: Vec<u8>, w: u32, h: u32, max_side: u32) -> Result<Converted, TextureError> {
    let mut img = image::RgbaImage::from_raw(w, h, rgba)
        .ok_or_else(|| TextureError::Unsupported("pixel data does not match its size".into()))?;
    let (nw, nh) = pot_within(w, h, max_side);
    if (nw, nh) != (w, h) {
        img = image::imageops::resize(&img, nw, nh, image::imageops::FilterType::Triangle);
    }
    let (w, h) = img.dimensions();
    let mut out = Vec::new();
    let encoder = image::codecs::png::PngEncoder::new(&mut out);
    image::ImageEncoder::write_image(encoder, img.as_raw(), w, h, image::ExtendedColorType::Rgba8)
        .map_err(|e| TextureError::Png(e.to_string()))?;
    Ok(Converted {
        bytes: out,
        extension: "png",
        // X-Plane compresses PNGs as it loads them, to about a byte a pixel.
        vram_bytes: w as usize * h as usize * 4 / 3,
    })
}

/// Shrink RGBA8 pixels to fit `max_side`, or to exactly `size` when given.
fn shrink(rgba: Vec<u8>, w: u32, h: u32, max_side: u32, size: Option<(u32, u32)>) -> (u32, u32, Vec<u8>) {
    let target = size.unwrap_or_else(|| {
        if w.max(h) <= max_side {
            (w, h)
        } else {
            let k = max_side as f64 / w.max(h) as f64;
            (((w as f64 * k).round() as u32).max(1), ((h as f64 * k).round() as u32).max(1))
        }
    });
    if target == (w, h) {
        return (w, h, rgba);
    }
    match image::RgbaImage::from_raw(w, h, rgba) {
        Some(img) => {
            let out = image::imageops::resize(&img, target.0, target.1, image::imageops::FilterType::Triangle);
            (target.0, target.1, out.into_raw())
        }
        None => (target.0, target.1, vec![0; (target.0 * target.1 * 4) as usize]),
    }
}

/// Decode any texture to RGBA8, top row first, at most `max_side` on its
/// longer side (from a smaller mip level where there is one).
pub fn decode_within(data: &[u8], max_side: u32) -> Result<(u32, u32, Vec<u8>), TextureError> {
    if detect(data) == SourceFormat::Ktx2 {
        let png = convert_ktx2_bytes_to_png(data)?;
        return decode_within(&png, max_side);
    }
    let bytes = data.to_vec();
    run_image_operation("texture decode", move || decode_within_inner(&bytes, max_side))
}

fn decode_within_inner(data: &[u8], max_side: u32) -> Result<(u32, u32, Vec<u8>), TextureError> {
    if detect(data) == SourceFormat::Png {
        let img = image::load_from_memory_with_format(data, image::ImageFormat::Png)
            .map_err(|e| TextureError::Png(e.to_string()))?
            .to_rgba8();
        let (w, h) = img.dimensions();
        return Ok(shrink(img.into_raw(), w, h, max_side, None));
    }
    let img = load(data)?;
    let small = from_level(&img, first_level_within(&img, max_side));
    let rgba = decode_rgba8(&small, 0)?;
    Ok(shrink(rgba, small.width, small.height, max_side, None))
}

/// An X-Plane normal map in its NORMAL_METALNESS layout, from an MSFS normal
/// map and, when there is one, its occlusion/roughness/metalness texture.
/// Red and green carry the normal; green is inverted, because MSFS packs
/// DirectX-style normals (green pointing down the image, along V) and X-Plane
/// reads green as up the image (along T = 1 - V). The image itself is kept top
/// row first, like every texture written. Blue is the
/// metalness and alpha the smoothness (X-Plane: white is smooth; MSFS keeps
/// roughness in green). X-Plane wants normal maps uncompressed, as PNG, with
/// power-of-two sides.
///
/// `scale` is the material's metallicFactor and roughnessFactor as 8-bit
/// values (255 is 1), which multiply the texture's metalness and roughness
/// as glTF defines them. A material with a metal/roughness texture but no
/// normal map gets a flat normal map (straight out of the surface) the size
/// of that texture, so X-Plane still draws its metalness.
///
/// `normal_scale` is the material's normalTexture.scale as an 8-bit value
/// (255 is 1), the strength of its normal map: red and green are bent toward
/// the flat 128 by it, `128 + (c - 128) * scale`, after the green inversion,
/// so 0 is flat and 255 leaves every value as it is. MSFS rides the Dubai
/// Freezone's glass ripple at 0.03; at full strength it showed as blotches.
pub fn normal_metal_png(
    normal: Option<&[u8]>,
    comp: Option<&[u8]>,
    scale: [u8; 2],
    normal_scale: u8,
    max_side: u32,
) -> Result<Converted, TextureError> {
    let (w, h, n) = match (normal, comp) {
        (Some(normal), _) => {
            let (w, h, n) = decode_pot_within(normal, max_side)?;
            (w, h, Some(n))
        }
        (None, Some(comp)) => {
            let (w, h, _) = decode_pot_within(comp, max_side)?;
            (w, h, None)
        }
        (None, None) => return Err(TextureError::Unsupported("neither a normal map nor a metal/roughness texture".into())),
    };
    let comp = match comp {
        Some(c) => {
            let (cw, ch, c) = decode_within(c, max_side)?;
            Some(shrink(c, cw, ch, max_side, Some((w, h))).2)
        }
        None => None,
    };
    let times = |v: u8, t: u8| ((v as u32 * t as u32 + 127) / 255) as u8;
    // Toward 128 by the normal scale, rounded to nearest; 255 is exact.
    let bend = |c: u8| {
        let d = (c as i32 - 128) * normal_scale as i32;
        (128 + (d + if d >= 0 { 127 } else { -127 }) / 255) as u8
    };
    let mut out = vec![0u8; (w * h * 4) as usize];
    for (i, px) in out.chunks_exact_mut(4).enumerate() {
        // A flat normal is 128, 128 in either convention.
        let (r, g) = n.as_ref().map_or((128, 128), |n| (bend(n[i * 4]), bend(255 - n[i * 4 + 1])));
        let (metal, smooth) = comp.as_ref().map_or((0, 128), |c| {
            (times(c[i * 4 + 2], scale[0]), 255 - times(c[i * 4 + 1], scale[1]))
        });
        px.copy_from_slice(&[r, g, metal, smooth]);
    }
    let mut bytes = Vec::new();
    let encoder = image::codecs::png::PngEncoder::new(&mut bytes);
    image::ImageEncoder::write_image(encoder, &out, w, h, image::ExtendedColorType::Rgba8)
        .map_err(|e| TextureError::Png(e.to_string()))?;
    Ok(Converted {
        bytes,
        extension: "png",
        // Uncompressed, four bytes a pixel, plus mips.
        vram_bytes: w as usize * h as usize * 4 * 4 / 3,
    })
}

/// Whether a BC1 block is in three-colour mode (colour0 <= colour1) and uses
/// index 3, which a DXT1 texture with one-bit alpha draws see-through.
fn bc1_punch_through(b: &[u8]) -> bool {
    u16::from_le_bytes([b[0], b[1]]) <= u16::from_le_bytes([b[2], b[3]])
        && b[4..8].iter().any(|&row| (0..4).any(|x| (row >> (2 * x)) & 3 == 3))
}

/// Whether a texture, as written for X-Plane, has see-through texels in any
/// level. In BC1 only the index-3 texels of three-colour blocks are
/// see-through, as DDS or decoded; every other format is decoded and its
/// alpha read.
pub fn has_transparency(data: &[u8]) -> Result<bool, TextureError> {
    // Inspect the source KTX2 mip chain directly. Decoding it to a level-0
    // PNG first missed BC1 punch-through texels which occur only in a smaller
    // mip, and needlessly discarded block-format metadata.
    if detect(data) == SourceFormat::Png {
        let img = image::load_from_memory_with_format(data, image::ImageFormat::Png)
            .map_err(|e| TextureError::Png(e.to_string()))?
            .to_rgba8();
        return Ok(img.pixels().any(|p| p.0[3] < 255));
    }
    let img = load(data)?;
    if img.format == PixelFormat::Bc1 {
        return Ok(img.mips.iter().any(|l| l.chunks_exact(8).any(bc1_punch_through)));
    }
    for level in 0..img.mips.len() {
        if decode_rgba8(&img, level)?.chunks_exact(4).any(|p| p[3] < 255) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Make every texel of a BC1/BC2/BC3 level opaque, keeping its colour. BC2
/// and BC3 get solid alpha blocks. A three-colour BC1 block has no alpha to
/// set, so its see-through index 3 (black in MSFS, where OPAQUE materials
/// ignore alpha) takes the palette colour nearest black; the block stays in
/// three-colour mode, so every other texel keeps its exact colour.
fn make_opaque_level(fmt: PixelFormat, level: &mut [u8]) {
    match fmt {
        PixelFormat::Bc1 => {
            for block in level.chunks_exact_mut(8).filter(|b| bc1_punch_through(b)) {
                let rgb = |lo: u8, hi: u8| {
                    let c = u16::from_le_bytes([lo, hi]) as i32;
                    let (r, g, b) = (c >> 11, (c >> 5) & 63, c & 31);
                    [(r << 3) | (r >> 2), (g << 2) | (g >> 4), (b << 3) | (b >> 2)]
                };
                let (c0, c1) = (rgb(block[0], block[1]), rgb(block[2], block[3]));
                let palette = [c0, c1, [0, 1, 2].map(|k| (c0[k] + c1[k]) / 2)];
                let darkest = (0..3u8)
                    .min_by_key(|&i| palette[i as usize].iter().map(|v| v * v).sum::<i32>())
                    .unwrap_or(0);
                for row in &mut block[4..8] {
                    for x in 0..4 {
                        if (*row >> (2 * x)) & 3 == 3 {
                            *row = (*row & !(3 << (2 * x))) | (darkest << (2 * x));
                        }
                    }
                }
            }
        }
        PixelFormat::Bc2 => level.chunks_exact_mut(16).for_each(|b| b[..8].fill(0xFF)),
        // Both endpoints 255 and every index 0.
        PixelFormat::Bc3 => level
            .chunks_exact_mut(16)
            .for_each(|b| b[..8].copy_from_slice(&[0xFF, 0xFF, 0, 0, 0, 0, 0, 0])),
        _ => {}
    }
}

/// Convert any MSFS texture, keeping its longer side at most `max_side` and
/// both sides powers of two. Block-compressed textures written as DDS drop
/// their largest mip levels, which costs nothing beyond the lower resolution;
/// everything else is resized (see `pot_within`).
pub fn convert_for_xplane_capped(data: &[u8], max_side: u32) -> Result<Converted, TextureError> {
    convert_capped(data, max_side, false)
}

/// Inverse of X-Plane 12's measured brightness response for draped ground
/// textures. A draped texture copied byte-for-byte from MSFS appears too bright
/// in X-Plane (the same response the model::xp_colour helper compensates for
/// when writing tint colours). Apply the inverse per albedo channel while
/// preserving alpha, grain and the source image's texel layout.
fn ground_write_channel(wanted: u8) -> u8 {
    let t = f64::from(wanted);
    let written = if t <= 160.0 {
        t / 1.39
    } else if t < 250.0 {
        115.0 - 69.2 * ((256.0 - t) / 96.15).ln()
    } else {
        255.0
    };
    written.round().clamp(0.0, 255.0) as u8
}

fn compensate_ground_brightness(rgba: &mut [u8]) {
    for pixel in rgba.chunks_exact_mut(4) {
        for channel in &mut pixel[..3] {
            *channel = ground_write_channel(*channel);
        }
    }
}

/// Convert an untinted MSFS ground albedo for an X-Plane draped polygon.
/// Unlike model textures, draped ground textures are displayed brighter by
/// X-Plane; this writes the inverse response to keep the on-screen concrete
/// and asphalt closer to the original MSFS shade. Always writes PNG because
/// compressed BC/KTX blocks must be decoded to adjust their colour channels.
pub fn convert_ground_capped(data: &[u8], max_side: u32) -> Result<Converted, TextureError> {
    let (w, h, mut rgba) = decode_pot_within(data, max_side)?;
    compensate_ground_brightness(&mut rgba);
    png_within(rgba, w, h, max_side)
}

/// [`convert_for_xplane_capped`] for materials that ignore alpha (glTF
/// OPAQUE), which X-Plane would still alpha-test: every texel comes out
/// opaque with its colour kept (see `make_opaque_level` for BC1), in the
/// format [`output_extension`] names.
pub fn convert_opaque_capped(data: &[u8], max_side: u32) -> Result<Converted, TextureError> {
    convert_capped(data, max_side, true)
}

fn convert_capped(data: &[u8], max_side: u32, opaque: bool) -> Result<Converted, TextureError> {
    // Keep directly encoded KTX2 block formats in their native container until
    // `load` below. BC1/BC2/BC3 with a complete mip chain can be copied to DDS
    // without transcoding; normalizing every KTX2 to PNG here discarded that
    // information and made planned `.dds` files contain PNG bytes. Basis and
    // other formats still take the decode-to-PNG path through `load` and
    // `decode_pot` as appropriate. File-based Basis work is isolated by the
    // planner's KTX2 preparation stage before this function is called.
    if detect(data) == SourceFormat::Png {
        // Size from the IHDR chunk; a PNG already at the size it is written
        // at (and kept as it is), or whose size cannot be read, passes
        // through untouched.
        let dims = (data.len() >= 24).then(|| {
            (
                u32::from_be_bytes([data[16], data[17], data[18], data[19]]),
                u32::from_be_bytes([data[20], data[21], data[22], data[23]]),
            )
        });
        let (w, h) = match dims {
            Some((w, h)) if opaque || pot_within(w, h, max_side) != (w, h) => (w, h),
            _ => {
                return Ok(Converted {
                    bytes: data.to_vec(),
                    extension: "png",
                    vram_bytes: dims.map_or(0, |(w, h)| w as usize * h as usize * 4 / 3),
                })
            }
        };
        let mut rgba = image::load_from_memory_with_format(data, image::ImageFormat::Png)
            .map_err(|e| TextureError::Png(e.to_string()))?
            .to_rgba8()
            .into_raw();
        if opaque {
            rgba.chunks_exact_mut(4).for_each(|p| p[3] = 255);
        }
        return png_within(rgba, w, h, max_side);
    }
    let img = load(data)?;
    if writes_dds(&img) {
        let mut small = from_level(&img, first_level_within(&img, max_side));
        if opaque {
            for level in &mut small.mips {
                make_opaque_level(small.format, level);
            }
        }
        let bytes = to_xplane_dds(&small)?;
        let vram_bytes = bytes.len().saturating_sub(128);
        return Ok(Converted {
            bytes,
            extension: "dds",
            vram_bytes,
        });
    }
    let (w, h, mut rgba) = decode_pot(&img, max_side)?;
    if opaque {
        rgba.chunks_exact_mut(4).for_each(|p| p[3] = 255);
    }
    png_within(rgba, w, h, max_side)
}

/// A 4x4 texture of one colour, for materials with a colour (glTF
/// baseColorFactor) but no texture: X-Plane draws an object without a
/// TEXTURE line white.
pub fn solid_png(rgba: [u8; 4]) -> Result<Converted, TextureError> {
    png_within(rgba.repeat(16), 4, 4, 4)
}

/// The fade of the soft ring of a flat-colour runway piece (see
/// `decals::soft_ring`): a texture 4 texels wide and 64 high, every texel of
/// the one colour `colour`, its alpha running linearly from `alpha` on the top
/// row (PNG row 0, X-Plane's t = 1, where the ring meets the piece) to 0 on the
/// bottom row (t = 0, the ring's outer edge). The colour is the same in every
/// texel, so a mip of it bleeds nothing; one texture serves every ring of that
/// colour and alpha, and a ring of another alpha has a texture of its own (a
/// mip would average the two).
pub fn ramp_png(colour: [u8; 3], alpha: u8) -> Result<Converted, TextureError> {
    const W: u32 = 4;
    const H: u32 = 64;
    let mut rgba = Vec::with_capacity((W * H * 4) as usize);
    for y in 0..H {
        let a = (f64::from(alpha) * f64::from(H - 1 - y) / f64::from(H - 1)).round() as u8;
        for _ in 0..W {
            rgba.extend_from_slice(&[colour[0], colour[1], colour[2], a]);
        }
    }
    png_within(rgba, W, H, H)
}

/// Rooms on a side of [`glass_lit_png`]: each is one 3 m bay of one 4 m
/// floor, so the texture repeats every 384 m along a facade and 512 m up it,
/// more than any building of the measured packs spans.
pub const GLASS_LIT_CELLS: u32 = 128;

/// The share of rooms lit at night in [`glass_lit_png`]: about one in five,
/// what a city facade shows (Laminar's own facade night textures light a
/// median 8% of their area, roughly a fifth of their windows). The texture
/// as written lights 3682 of its 16384 rooms (0.2247), 6 floors of them whole.
pub const LIT_ROOM_SHARE: f64 = 0.22;

/// The tints of lit rooms in [`glass_lit_png`], sRGB at full brightness, with
/// the share of lit rooms each takes: cool white, neutral and warm.
const GLASS_LIT_TINTS: [([f64; 3], f64); 3] =
    [([105.0, 112.0, 120.0], 0.45), ([110.0, 110.0, 105.0], 0.35), ([120.0, 105.0, 85.0], 0.20)];

/// The night texture given to building glass that has none of its own: lit
/// floors seen through the panes, after Laminar's lit windows (bodies around
/// sRGB 95-105, ceiling light strips near 190). A 2048x2048 RGBA grid of
/// [`GLASS_LIT_CELLS`] rooms a side, 16 texels each, top row first: in each
/// room rows 0-5 are the floor slab and spandrel, columns 0-1 the mullion,
/// and the rest the pane, whose top two rows are the ceiling strip over the
/// room's body.
///
/// Rooms light by floor, the same way on every run: one floor in 20 is lit
/// whole; along the others a two-state walk lights runs of rooms (a dark bay
/// turns lit with probability 0.073, a lit one dark with 1/3, so runs average
/// 3 bays). Together they light [`LIT_ROOM_SHARE`] of the rooms (the seed
/// is picked so the texture lands near it). Each lit
/// room takes a tint of [`GLASS_LIT_TINTS`] and a brightness between 0.5 and
/// 1, drawn toward 1 so the mean body (sRGB about 96) stays in Laminar's
/// range; its ceiling strip is 1.85 times its body.
///
/// Lit panes (body and ceiling strip) have alpha 255; dark rooms, slabs and
/// mullions are black and clear. X-Plane 12 adds a night texture's alpha to
/// the day texture's, so over glass at 100% (the only opacity glass glows
/// at, see `model3d::obj8::glass_alpha`) the alpha changes nothing.
pub fn glass_lit_png() -> Result<Converted, TextureError> {
    const CELL: u32 = 16;
    const SIDE: u32 = GLASS_LIT_CELLS * CELL;
    const FULL_FLOOR: f64 = 1.0 / 20.0;
    const P_ON: f64 = 0.073;
    const P_OFF: f64 = 1.0 / 3.0;
    let n = GLASS_LIT_CELLS as u64;
    // splitmix64: a fixed seed and the room's index give its four draws.
    let draw = |room: u64, k: u64| {
        let mut z = 0x6d73_6673_3278_7008u64 ^ (room * 4 + k).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        (z ^ (z >> 31)) as f64 / u64::MAX as f64
    };
    // The body colour of every room, floor by floor from the top; None when dark.
    let mut bodies: Vec<Option<[f64; 3]>> = Vec::with_capacity((n * n) as usize);
    for floor in 0..n {
        let whole = draw(floor * n, 3) < FULL_FLOOR;
        let mut on = false;
        for bay in 0..n {
            let room = floor * n + bay;
            let u = draw(room, 0);
            // The walk starts in its steady state, lit P_ON / (P_ON + P_OFF) of the time.
            on = whole
                || match (bay, on) {
                    (0, _) => u < P_ON / (P_ON + P_OFF),
                    (_, true) => u >= P_OFF,
                    (_, false) => u < P_ON,
                };
            bodies.push(on.then(|| {
                let mut t = draw(room, 1);
                let tint = GLASS_LIT_TINTS.iter().find(|(_, share)| {
                    t -= share;
                    t < 0.0
                });
                let f = 1.0 - 0.5 * draw(room, 2).powi(3);
                tint.unwrap_or(&GLASS_LIT_TINTS[2]).0.map(|v| v * f)
            }));
        }
    }
    let shade = |c: [f64; 3], f: f64| c.map(|v| (v * f).round().clamp(0.0, 255.0) as u8);
    let mut rgba = vec![0u8; (SIDE * SIDE * 4) as usize];
    for y in 0..SIDE {
        for x in 0..SIDE {
            let (cx, cy) = (x % CELL, y % CELL);
            // Dark rooms, slabs and mullions stay black and clear.
            let Some(body) = bodies[((y / CELL) * GLASS_LIT_CELLS + x / CELL) as usize] else {
                continue;
            };
            if cy < 6 || cx < 2 {
                continue;
            }
            let [r, g, b] = shade(body, if cy < 8 { 1.85 } else { 1.0 });
            let i = ((y * SIDE + x) * 4) as usize;
            rgba[i..i + 4].copy_from_slice(&[r, g, b, 255]);
        }
    }
    png_within(rgba, SIDE, SIDE, SIDE)
}

/// The even glow of textured glass in [`glass_glow_png`], sRGB: a lit window
/// body of Laminar's (sRGB 95-105), near the mean body of [`glass_lit_png`].
const GLASS_LIT_BODY: [u8; 3] = [95, 105, 100];

/// The night texture of textured glass, which shares its UVs
/// with the day texture, so it cannot take the room pattern of
/// [`glass_lit_png`]: an even glow of that pattern's body colour wherever the
/// day texture is at least half its mean luminance (the panes) and black
/// elsewhere (frames and mullions, which glass textures draw darker). RGB
/// without alpha, and sized with the normal PNG image cap.
pub fn glass_glow_png(data: &[u8], max_side: u32) -> Result<Converted, TextureError> {
    let (w, h, rgba) = decode_pot_within(data, max_side)?;
    let luminance = |p: &[u8]| 0.2126 * p[0] as f64 + 0.7152 * p[1] as f64 + 0.0722 * p[2] as f64;
    let texels = rgba.len() / 4;
    let mean = rgba.chunks_exact(4).map(luminance).sum::<f64>() / texels.max(1) as f64;
    let rgb: Vec<u8> = rgba
        .chunks_exact(4)
        .flat_map(|p| if luminance(p) >= mean / 2.0 { GLASS_LIT_BODY } else { [0; 3] })
        .collect();
    rgb_png(&rgb, w, h)
}

/// RGB8 pixels as a PNG without alpha.
fn rgb_png(rgb: &[u8], w: u32, h: u32) -> Result<Converted, TextureError> {
    let mut out = Vec::new();
    let encoder = image::codecs::png::PngEncoder::new(&mut out);
    image::ImageEncoder::write_image(encoder, rgb, w, h, image::ExtendedColorType::Rgb8)
        .map_err(|e| TextureError::Png(e.to_string()))?;
    Ok(Converted {
        bytes: out,
        extension: "png",
        // X-Plane compresses PNGs as it loads them, to about a byte a pixel.
        vram_bytes: w as usize * h as usize * 4 / 3,
    })
}

/// The share of its surface an X-Plane night texture lights: the median of
/// 16 night textures of X-Plane's default scenery measured 22% (a lit
/// texture is added to a surface already dark, so most of it is black). A
/// scenery night texture lighting more is dimmed uniformly (see [`night_lit_png`]).
pub const NIGHT_LIT_SHARE: f64 = 0.22;

/// The mean brightness of those 16 X-Plane night textures over the whole
/// image, black included: 23.4 of 255 (Rec. 709 luma of the sRGB bytes).
/// With [`NIGHT_LIT_SHARE`] lit, their lit parts average 23.4 / 0.22 = 106,
/// the level every night texture made here lights at, times
/// [`NIGHT_BRIGHTNESS_FACTOR`].
pub const NIGHT_BRIGHTNESS: f64 = 23.4;

/// How bright night textures are made and dimmed, as a factor on X-Plane's
/// measured level ([`NIGHT_BRIGHTNESS`]; 1.0 lights windows at 106 and a
/// glow at 23.4). Fixed at 0.7, chosen by the user by eye in X-Plane 12
/// ("perfect"): a bit dimmer than the measured level, which X-Plane's night
/// exposure shows brighter than its own autogen; 0.4 was too dim. Windows
/// made from day textures light at 106 x 0.7 = 74.5 over their lit texels (a
/// scenery night texture lighting more than the share is dimmed uniformly to
/// a whole-image mean of 23.4 x 0.7), a
/// glow at 23.4 x 0.7 = 16.4 over the whole image. Passed to
/// [`night_from_day_png`] and [`night_lit_png`] as their `brightness`.
pub const NIGHT_BRIGHTNESS_FACTOR: f64 = 0.7;

/// How much more colourful a glow is than its day texture
/// ([`night_from_day_png`], [`NightShape::Glow`] only): a wall's colour
/// dimmed to the glow level keeps its hue in the numbers but reads grey in
/// X-Plane's night, so the glow keeps the hue and doubles the distance of
/// each channel from the texel's luma (luma unchanged); a wall grey by day
/// stays grey. Applied to the day colour, before [`NIGHT_WARMTH`], so the
/// warmth stays as measured.
pub const NIGHT_GLOW_CHROMA: f64 = 2.0;

/// The most of its surface a night texture made from the day texture may
/// light ([`night_from_day_png`]). The level is raised until the share is
/// at most this, because building textures are full of flat bands that come
/// in whole: aiming at a fifth took 55% of a real facade in at once.
pub const NIGHT_MAX_LIT: f64 = 0.25;

/// Under this share of lit texels a day texture has no windows worth
/// lighting, and its night texture is an even glow instead.
pub const NIGHT_MIN_LIT: f64 = 0.02;

/// How regular the lit texels of a night texture made from the day texture
/// must be, along both axes, to light as windows ([`window_grid`]): lit
/// windows repeat at a fixed pitch across and up a facade, while weathering
/// blotches, mottled stone, streaked metal and lettering do not, and lit
/// they showed in X-Plane as glowing dust. The score of an axis is the
/// highest autocorrelation of the lit texels' projection on it after its
/// first dip. Measured on Riyadh's 139 textures lit as windows (rule: the
/// lower of the two scores at least this): the window facades the user
/// liked scored 0.70 (GLASSDAMAC), 0.68 (BASEKINGDOMTOWER) and 0.63
/// (GLASSFRAMENATIONALDEV); the dust scored at most 0.41 (SOLARPANELPIFTOWER
/// 0.41, STEALRAJHI 0.39, STEALDAMAC 0.20, PILLARSHOLDINGBASERAJHI 0.15,
/// DAMACLOGO 0.11, and 0 for CONCERTERAJHI, BASERAJHILOGO, 2TOWERHAMAD and
/// TOWER1CRYSTALTOWERS). This is the middle of that gap.
pub const NIGHT_GRID_SCORE: f64 = 0.52;

/// How far above a texture's median rounded luma over every texel (luma
/// levels of 255) the level a night texture lights at must be
/// ([`night_from_day_png`]). Nearer, the brightest
/// fifth is compression dither, not detail, and the texture is flat: one
/// level is what block compression dithers a flat colour by (the Ministry's
/// facades are 75% at 160 and 25% at 161). The grain of concrete and metal
/// stands two or more above and lights, as v3.3 lit it and the user prefers:
/// a threshold of 10 was tried and left whole towers as dark slabs.
pub const NIGHT_MIN_CONTRAST: f64 = 2.0;

/// A night texture lighting (luma over [`NIGHT_FLOOR`]) at least this share
/// of its surface is a sign or a logo, lit all over by design, with no glow
/// between windows to drop: it is left as it is whatever its contrast
/// ([`night_lit_png`]). Four Riyadh logos at 100% lit carried a slight
/// gradient that [`NIGHT_MIN_CONTRAST`] let through, and holding them to
/// their brightest fifth left signs with holes.
pub const NIGHT_SIGN_SHARE: f64 = 0.95;

/// How bright a texel of a night texture must be to give off light at all
/// (luma, of 255): compression leaves the black of a night texture speckled
/// a few levels over zero, which is noise, not light.
pub const NIGHT_FLOOR: f64 = 8.0;

/// How much warmer than the day texture a night texture made from it is,
/// red over blue: the median of 12 MSFS night textures against their day
/// textures, barely warm rather than orange.
pub const NIGHT_WARMTH: f64 = 1.08;

/// What a night texture made from the day texture lights ([`night_from_day_png`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NightShape {
    /// The day texture's brightest texels, at most [`NIGHT_MAX_LIT`] of it.
    Windows,
    /// Every opaque texel, dimly: the texture is too flat to pick anything out.
    Glow,
}

/// Rec. 709 luma of an sRGB texel, of 255.
fn luma(p: &[u8]) -> f64 {
    0.2126 * p[0] as f64 + 0.7152 * p[1] as f64 + 0.0722 * p[2] as f64
}

/// [`luma`] of an unrounded colour.
fn luma_of(c: &[f64; 3]) -> f64 {
    0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2]
}

/// [`luma`] rounded to a whole level, 0 to 255: the bin of a texel in a
/// [`LumaHistogram`], and what a night texture's level is compared with.
fn luma_bin(p: &[u8]) -> usize {
    (luma(p).round() as usize).min(255)
}

/// How many texels of a texture there are at each rounded luma
/// ([`luma_bin`]): every texel counted, so a percentile and the share at or
/// above a level are exact without sorting millions of texels.
struct LumaHistogram {
    /// `below[v]`: how many texels have a rounded luma under `v`, 0 to 256.
    below: [usize; 257],
}

impl LumaHistogram {
    /// The histogram of these counts per rounded luma.
    fn of(counts: &[usize; 256]) -> LumaHistogram {
        let mut below = [0; 257];
        for (v, &n) in counts.iter().enumerate() {
            below[v + 1] = below[v] + n;
        }
        LumaHistogram { below }
    }

    /// How many texels are counted.
    fn len(&self) -> usize {
        self.below[256]
    }

    /// How many texels have a rounded luma at or above `level`.
    fn at_or_above(&self, level: usize) -> usize {
        self.len() - self.below[level.min(256)]
    }

    /// The rounded luma at index `k` of the texels sorted by it: the
    /// smallest `v` with more than `k` texels at or under it.
    fn nth(&self, k: usize) -> usize {
        self.below[1..].partition_point(|&n| n <= k)
    }

    /// The 50th percentile: the rounded luma at index floor((n - 1) / 2).
    fn median(&self) -> usize {
        self.nth(self.len().saturating_sub(1) / 2)
    }
}

/// The levels a night texture's lit texels are picked by, darkest first:
/// the rounded lumas of `hist` at percentiles 78.0, 78.5, ... 99.5 (from 100
/// times one less [`NIGHT_LIT_SHARE`]), each the value at index
/// floor(p / 100 (n - 1)) of every texel sorted by it.
fn night_levels(hist: &LumaHistogram) -> impl Iterator<Item = usize> + '_ {
    let last = hist.len().saturating_sub(1) as f64;
    (156..=199u32)
        .filter(|_| hist.len() > 0)
        .map(move |half| hist.nth((half as f64 / 200.0 * last).floor() as usize))
}

/// `colours` where `lit` and black elsewhere, all scaled by one factor so
/// the mean luma is `target` over the lit texels (`over_lit`) or over the
/// whole image; clamped to 255 and rounded. Colours are only scaled, so
/// their hue is kept.
fn night_rgb(colours: &[[f64; 3]], lit: &[bool], target: f64, over_lit: bool) -> Vec<u8> {
    let lit_luma: f64 = colours.iter().zip(lit).filter(|(_, &l)| l).map(|(c, _)| luma_of(c)).sum();
    let count = if over_lit { lit.iter().filter(|&&l| l).count() } else { colours.len() };
    let k = if lit_luma > 0.0 { target * count as f64 / lit_luma } else { 1.0 };
    colours
        .iter()
        .zip(lit)
        .flat_map(|(c, &l)| if l { c.map(|v| (v * k).clamp(0.0, 255.0).round() as u8) } else { [0; 3] })
        .collect()
}

/// How strongly `p` repeats: with its mean taken off, the autocorrelation
/// r(lag) = sum p[i] p[i + lag] / sum p[i]^2 over lags 1 to a third of its
/// length, and the highest r after the first lag where r stops falling. A
/// single blob's r only decays (0, or what little it rises after); a grid's
/// rises again at its pitch. 0 when r never stops falling or `p` is flat.
fn periodicity(p: &[f64]) -> f64 {
    let n = p.len();
    let mean = p.iter().sum::<f64>() / n.max(1) as f64;
    let p: Vec<f64> = p.iter().map(|v| v - mean).collect();
    let power: f64 = p.iter().map(|v| v * v).sum();
    if power <= 0.0 {
        return 0.0;
    }
    let r: Vec<f64> = (1..=n / 3).map(|lag| p.iter().zip(&p[lag..]).map(|(a, b)| a * b).sum::<f64>() / power).collect();
    match r.windows(2).position(|w| w[1] >= w[0]) {
        Some(dip) => r[dip + 1..].iter().copied().fold(0.0, f64::max),
        None => 0.0,
    }
}

/// Whether the lit texels of a `w` x `h` mask (row by row) are laid out
/// like windows: lit counts per column and per row both repeat at a pitch,
/// the lower [`periodicity`] of the two at least [`NIGHT_GRID_SCORE`].
fn window_grid(lit: &[bool], w: u32, h: u32) -> bool {
    let (w, h) = (w as usize, h as usize);
    let (mut columns, mut rows) = (vec![0.0; w], vec![0.0; h]);
    for (i, _) in lit.iter().enumerate().take(w * h).filter(|(_, &l)| l) {
        columns[i % w] += 1.0;
        rows[i / w] += 1.0;
    }
    periodicity(&columns).min(periodicity(&rows)) >= NIGHT_GRID_SCORE
}

/// The night texture of a building part that has none, made from its day
/// texture the way MSFS2XP v3.3 made it, in the shape of X-Plane's own:
/// mostly black, the brightest fifth lit.
///
/// The level is the 78th percentile of the rounded luma of every texel
/// ([`LumaHistogram`]), raised in half-point steps until at most
/// [`NIGHT_MAX_LIT`] of the texels are at or above it (at or above, so a
/// flat band of windows comes in whole or not at all). The search is exact
/// over every texel: v3.3 sampled every fourth texel each way, and on fine
/// regular patterns (a gold mesh, brushed metal) the sample missed most
/// bright texels and lit up to 48% of a wall. The texels at or above the
/// level that are not see-through (alpha 0) light: [`NightShape::Windows`].
/// When no level gets there, the level is less than [`NIGHT_MIN_CONTRAST`]
/// above the median rounded luma of every texel (compression dither on a
/// flat colour), or fewer than [`NIGHT_MIN_LIT`] of the texels light, the
/// texture is flat and every opaque texel glows: [`NightShape::Glow`]. So
/// it does when the texels that would light are not laid out like windows
/// ([`window_grid`]): lit windows are many cells repeating at a pitch both
/// ways, while weathering, mottling, streaks and lettering lit as dust.
///
/// Lit texels keep their colour (a glow's made [`NIGHT_GLOW_CHROMA`] times
/// as colourful), warmed by [`NIGHT_WARMTH`] red over blue, scaled by one
/// factor to X-Plane's level times `brightness` (1.0 is the level measured,
/// [`NIGHT_BRIGHTNESS_FACTOR`] what the converter passes): a mean luma
/// over the lit texels of [`NIGHT_BRIGHTNESS`] / [`NIGHT_LIT_SHARE`] x
/// `brightness` (106 at 1.0) for windows, over the whole image of
/// [`NIGHT_BRIGHTNESS`] x `brightness` (23.4 at 1.0) for a glow, so a flat
/// wall is as bright from afar as any other building. RGB without alpha,
/// sized as [`glass_glow_png`] sizes it; drawn without `GLOBAL_luminance`.
pub fn night_from_day_png(data: &[u8], max_side: u32, brightness: f64) -> Result<(Converted, NightShape), TextureError> {
    let (w, h, rgba) = decode_pot_within(data, max_side)?;
    let bins: Vec<usize> = rgba.chunks_exact(4).map(luma_bin).collect();
    let mut counts = [0; 256];
    for &b in &bins {
        counts[b] += 1;
    }
    let hist = LumaHistogram::of(&counts);
    let texels = bins.len();
    let share = |n: usize| n as f64 / texels.max(1) as f64;
    let median = hist.median() as f64;
    let level = night_levels(&hist)
        .find(|&level| share(hist.at_or_above(level)) <= NIGHT_MAX_LIT)
        .filter(|&level| level as f64 - median >= NIGHT_MIN_CONTRAST);
    let windows = level
        .map(|level| rgba.chunks_exact(4).zip(&bins).map(|(p, &b)| p[3] > 0 && b >= level).collect::<Vec<bool>>())
        .filter(|lit| lit.iter().filter(|&&l| l).count() as f64 >= NIGHT_MIN_LIT * texels as f64)
        .filter(|lit| window_grid(lit, w, h));
    let (shape, lit) = match windows {
        Some(lit) => (NightShape::Windows, lit),
        None => (NightShape::Glow, rgba.chunks_exact(4).map(|p| p[3] > 0).collect()),
    };
    let warm = [NIGHT_WARMTH.sqrt(), 1.0, 1.0 / NIGHT_WARMTH.sqrt()];
    // A glow's colour is pushed away from its luma (NIGHT_GLOW_CHROMA) so it
    // does not read grey; windows keep the day colour.
    let glow = shape == NightShape::Glow;
    let colours: Vec<[f64; 3]> = rgba
        .chunks_exact(4)
        .map(|p| {
            let mut day = [p[0] as f64, p[1] as f64, p[2] as f64];
            if glow {
                let y = luma_of(&day);
                day = day.map(|v| (y + NIGHT_GLOW_CHROMA * (v - y)).clamp(0.0, 255.0));
            }
            [0, 1, 2].map(|k| day[k] * warm[k])
        })
        .collect();
    let rgb = match shape {
        NightShape::Windows => night_rgb(&colours, &lit, NIGHT_BRIGHTNESS / NIGHT_LIT_SHARE * brightness, true),
        NightShape::Glow => night_rgb(&colours, &lit, NIGHT_BRIGHTNESS * brightness, false),
    };
    Ok((rgb_png(&rgb, w, h)?, shape))
}

/// How a scenery night texture lit over [`NIGHT_LIT_SHARE`] was dimmed by
/// [`night_lit_png`]: its whole-image mean luma (Rec. 709 luma of the sRGB
/// bytes, black included, as [`NIGHT_BRIGHTNESS`] was measured) before and
/// after.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NightDim {
    pub before: f64,
    pub after: f64,
}

impl NightDim {
    /// The one scalar every texel and channel is multiplied by, under 1.
    pub fn scale(&self) -> f64 {
        self.after / self.before
    }
}

/// Whether an 8-bit emissive factor draws the night texture as it is: every
/// channel within 1/255 of 1.
pub fn night_factor_is_identity(factor: [u8; 3]) -> bool {
    factor.iter().all(|&c| c >= 254)
}

/// `rgba` times a material's emissive factor, as glTF draws an emissive
/// texture: each colour channel times the factor's, in linear light, which
/// with the 2.2 gamma of the 8-bit factor is the
/// product of the 8-bit values. Alpha is left alone.
fn apply_night_factor(rgba: &mut [u8], factor: [u8; 3]) {
    for p in rgba.chunks_exact_mut(4) {
        for (v, &t) in p.iter_mut().zip(&factor) {
            *v = ((*v as u32 * t as u32 + 127) / 255) as u8;
        }
    }
}

/// How the texels `rgba` of a scenery night texture (the factor already
/// applied) are dimmed: `None` when they light (luma over [`NIGHT_FLOOR`])
/// at most [`NIGHT_LIT_SHARE`] of the surface (as X-Plane's own do), at
/// least [`NIGHT_SIGN_SHARE`] (a sign or a logo, lit all over by design), or
/// when their mean luma is already at or below
/// [`NIGHT_BRIGHTNESS`] x `brightness`. Otherwise MSFS lights a whole facade
/// that X-Plane, which adds a night texture straight onto the day one,
/// would draw far brighter than its own: the mean it comes down to.
fn night_dim_of(rgba: &[u8], brightness: f64) -> Option<NightDim> {
    let texels = rgba.len() / 4;
    if texels == 0 {
        return None;
    }
    let lit = rgba.chunks_exact(4).filter(|p| luma(p) > NIGHT_FLOOR).count() as f64 / texels as f64;
    if lit <= NIGHT_LIT_SHARE || lit >= NIGHT_SIGN_SHARE {
        return None;
    }
    let before = rgba.chunks_exact(4).map(luma).sum::<f64>() / texels as f64;
    let after = NIGHT_BRIGHTNESS * brightness;
    (before > after).then_some(NightDim { before, after })
}

/// A night texture of the scenery's own as X-Plane draws it: the texture
/// times the material's emissive factor, and dimmed where it still lights
/// most of its surface. MSFS lights whole facades and its renderer holds
/// them down, while X-Plane adds a night texture straight onto the day one.
///
/// `factor` is the material's emissiveFactor as an 8-bit colour with a 2.2
/// gamma (see `model3d::obj8::emissive_factor_bytes`); each texel is
/// multiplied by it per channel ([`apply_night_factor`]). A factor of 1 in
/// every channel ([`night_factor_is_identity`]) leaves the texture as it is.
///
/// Then a texture lighting (luma over [`NIGHT_FLOOR`]) more than
/// [`NIGHT_LIT_SHARE`] and less than [`NIGHT_SIGN_SHARE`] of its surface is
/// scaled by one scalar on every texel and channel ([`night_dim_of`]) so its
/// mean luma comes down to [`NIGHT_BRIGHTNESS`] x `brightness` (23.4 x 0.7
/// at the fixed factor); never scaled up. No texel is set black by a level:
/// the author's layout, dither and colours stay, only fainter. Every other
/// texture, and a sign lit all over, is written as it is. A texture neither
/// factored nor dimmed is converted as it is ([`convert_for_xplane_capped`])
/// and comes with `None`; any other is RGB without alpha, with `Some` of the
/// dim when it was dimmed.
pub fn night_lit_png(
    data: &[u8],
    max_side: u32,
    brightness: f64,
    factor: [u8; 3],
) -> Result<(Converted, Option<NightDim>), TextureError> {
    night_lit_png_with(data, max_side, brightness, factor, true)
}

/// [`night_lit_png`], dimming only when `dim` is true: with false the texture
/// is written times its factor and nothing else (a texture whose meshes use
/// only its unlit-filler-free part, judged by `objects::Planner::night_verdict`
/// over the texels they cover, not over the whole image).
pub fn night_lit_png_with(
    data: &[u8],
    max_side: u32,
    brightness: f64,
    factor: [u8; 3],
    dim: bool,
) -> Result<(Converted, Option<NightDim>), TextureError> {
    let identity = night_factor_is_identity(factor);
    let (w, h, mut rgba) = decode_pot_within(data, max_side)?;
    if !identity {
        apply_night_factor(&mut rgba, factor);
    }
    let dim = if dim { night_dim_of(&rgba, brightness) } else { None };
    if identity && dim.is_none() {
        return Ok((convert_for_xplane_capped(data, max_side)?, None));
    }
    let k = dim.map_or(1.0, |d| d.scale());
    let rgb: Vec<u8> = rgba
        .chunks_exact(4)
        .flat_map(|p| [0, 1, 2].map(|c| (p[c] as f64 * k).clamp(0.0, 255.0).round() as u8))
        .collect();
    Ok((rgb_png(&rgb, w, h)?, dim))
}

/// The scalar [`night_lit_png`] dims a scenery night texture by once the
/// emissive `factor` is applied, `None` when it is not dimmed, judged from a
/// copy at most 256 px a side (the planner reads each texture once; the
/// written copy is made at its own size by the same rule).
pub fn night_dim_scale(data: &[u8], factor: [u8; 3], brightness: f64) -> Result<Option<f64>, TextureError> {
    let (_, _, mut rgba) = decode_within(data, 256)?;
    if !night_factor_is_identity(factor) {
        apply_night_factor(&mut rgba, factor);
    }
    Ok(night_dim_of(&rgba, brightness).map(|d| d.scale()))
}

/// The side of the grid a model's UV cover is kept on (`model3d::obj8::UvCover`).
pub const COVER_GRID: usize = 64;

/// A scenery night texture the whole-image rule dims, kept at most 256 px a
/// side as the lumas of its texels (the factor applied), so the planner can
/// judge it again over the texels a model's meshes use ([`NightProbe::dims_over`])
/// without decoding it twice.
#[derive(Debug)]
pub struct NightProbe {
    w: usize,
    h: usize,
    luma: Vec<f64>,
}

/// The probe of a night texture times its emissive `factor`, `None` when the
/// whole-image rule ([`night_dim_scale`]) leaves it as it is.
pub fn night_dim_probe(data: &[u8], factor: [u8; 3], brightness: f64) -> Result<Option<NightProbe>, TextureError> {
    let (w, h, mut rgba) = decode_within(data, 256)?;
    if !night_factor_is_identity(factor) {
        apply_night_factor(&mut rgba, factor);
    }
    if night_dim_of(&rgba, brightness).is_none() {
        return Ok(None);
    }
    Ok(Some(NightProbe { w: w as usize, h: h as usize, luma: rgba.chunks_exact(4).map(luma).collect() }))
}

impl NightProbe {
    /// Whether the dim rule ([`night_dim_of`]) still dims the texture when
    /// only the texels the cover marks are judged (their lit share and
    /// their mean luma), `cover` being a [`COVER_GRID`] square bit grid over
    /// the image, one `u64` a row, bit `c` of row `r` the cell at column `c`.
    /// A texel is used when any cell it touches is marked. A cover marking
    /// every cell or none judges the whole image, as before.
    pub fn dims_over(&self, brightness: f64, cover: &[u64; COVER_GRID]) -> bool {
        if cover.iter().all(|&r| r == u64::MAX) || cover.iter().all(|&r| r == 0) {
            return true;
        }
        let g = COVER_GRID;
        let span = |i: usize, n: usize| (i * g / n, ((i + 1) * g - 1) / n);
        let masks: Vec<u64> = (0..self.w)
            .map(|x| {
                let (c0, c1) = span(x, self.w);
                (c0..=c1).fold(0u64, |m, c| m | 1u64 << c)
            })
            .collect();
        let (mut texels, mut lit, mut sum) = (0usize, 0usize, 0.0f64);
        for y in 0..self.h {
            let (r0, r1) = span(y, self.h);
            let row = (r0..=r1).fold(0u64, |m, r| m | cover[r]);
            for (x, &mask) in masks.iter().enumerate() {
                if row & mask != 0 {
                    let l = self.luma[y * self.w + x];
                    texels += 1;
                    lit += usize::from(l > NIGHT_FLOOR);
                    sum += l;
                }
            }
        }
        let share = lit as f64 / texels as f64;
        if share <= NIGHT_LIT_SHARE || share >= NIGHT_SIGN_SHARE {
            return false;
        }
        sum / texels as f64 > NIGHT_BRIGHTNESS * brightness
    }

    /// The share of the texels the cover marks that light, and of the whole
    /// image, for a log line: `(covered, whole)`.
    pub fn lit_shares(&self, cover: &[u64; COVER_GRID]) -> (f64, f64) {
        let whole = self.luma.iter().filter(|&&l| l > NIGHT_FLOOR).count() as f64 / self.luma.len() as f64;
        let g = COVER_GRID;
        let (mut texels, mut lit) = (0usize, 0usize);
        for y in 0..self.h {
            for x in 0..self.w {
                let (r0, r1) = (y * g / self.h, ((y + 1) * g - 1) / self.h);
                let (c0, c1) = (x * g / self.w, ((x + 1) * g - 1) / self.w);
                if (r0..=r1).any(|r| (c0..=c1).any(|c| cover[r] >> c & 1 == 1)) {
                    texels += 1;
                    lit += usize::from(self.luma[y * self.w + x] > NIGHT_FLOOR);
                }
            }
        }
        (if texels == 0 { whole } else { lit as f64 / texels as f64 }, whole)
    }
}

/// Decode and resize a source image to PNG without changing its RGBA pixels.
/// Used when a generated PNG is required for container/format reasons only.
pub fn convert_png_capped(data: &[u8], max_side: u32) -> Result<Converted, TextureError> {
    let (w, h, rgba) = decode_pot_within(data, max_side)?;
    png_within(rgba, w, h, max_side)
}

/// Make the material-specific copy required by blended glass. RGB remains
/// unchanged; only the alpha pattern is scaled to the selected glass opacity.
pub fn convert_glass_capped(
    data: &[u8],
    max_side: u32,
    target_alpha: u8,
) -> Result<Converted, TextureError> {
    let (w, h, mut rgba) = decode_pot_within(data, max_side)?;
    scale_alpha(&mut rgba, target_alpha);
    png_within(rgba, w, h, max_side)
}

/// Which copy of a texture a faded copy is made from (see
/// [`convert_faded_capped`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FadeBase {
    /// The texture as [`convert_for_xplane_capped`] sizes it.
    Plain,
    /// An untinted apron/grime texture with the inverse X-Plane drape-brightness
    /// response applied before its alpha is faded.
    Ground,
    /// The marking copy of [`convert_decal_capped`]: its clear texels bled.
    Decal,
}

/// Scale the alpha of RGBA8 texels by `factor` / 255, rounded: the faded copy of
/// a textured piece's texture (rule A2). RGB is left as it is (not premultiplied).
pub fn fade_alpha(rgba: &mut [u8], factor: u8) {
    for p in rgba.chunks_exact_mut(4) {
        p[3] = ((u32::from(p[3]) * u32::from(factor) + 127) / 255) as u8;
    }
}

/// A faded copy of a texture, for a piece MSFS draws at an opacity below 255:
/// the copy `base` names with every texel's alpha scaled by `factor` / 255 (see
/// [`fade_alpha`]), written as PNG whatever the source (a DDS has no encoder
/// here), at the size the unfaded copy has: the planner sizes every copy of a
/// texture and colour, plain or faded at any level, for the largest piece
/// drawing any of them (`objects::decal_radii`), and a marking's at the source
/// size.
pub fn convert_faded_capped(
    data: &[u8],
    max_side: u32,
    base: FadeBase,
    factor: u8,
) -> Result<Converted, TextureError> {
    let (w, h, mut rgba) = match base {
        FadeBase::Plain => decode_pot_within(data, max_side)?,
        FadeBase::Ground => {
            let (w, h, mut rgba) = decode_pot_within(data, max_side)?;
            compensate_ground_brightness(&mut rgba);
            (w, h, rgba)
        }
        FadeBase::Decal => {
            let (w, h, mut rgba) = decode_pot_within(data, max_side)?;
            if has_alpha_channel(data)? {
                bleed_clear_texels(&mut rgba, w, h);
            }
            (w, h, rgba)
        }
    };
    fade_alpha(&mut rgba, factor);
    png_within(rgba, w, h, max_side)
}

/// The least alpha of a texel that counts as ink when the clear texels of a
/// decal texture are bled (see [`bleed_clear_texels`]).
const BLEED_SOURCE_ALPHA: u8 = 128;

/// How many texels in from a clear one an ink texel must lie to give its
/// colour (see [`bleed_clear_texels`]): the width of a 4 x 4 block less one.
const BLEED_EDGE_DEPTH: usize = 3;

/// For each texel, its distance (in texels, a step to any of the eight
/// neighbours counting one) to the nearest texel that is not ink, 0 for a
/// texel that is not ink; capped at `u16::MAX`. The edge of the image is not
/// a non-ink texel. Two sweeps, forward and back, are exact for this metric.
fn depth_in_ink(is_ink: &[bool], w: usize, h: usize) -> Vec<u16> {
    let mut d: Vec<u16> = is_ink.iter().map(|&k| if k { u16::MAX } else { 0 }).collect();
    let at = |d: &[u16], x: isize, y: isize| {
        if x < 0 || y < 0 || x >= w as isize || y >= h as isize {
            u16::MAX
        } else {
            d[y as usize * w + x as usize]
        }
    };
    for y in 0..h as isize {
        for x in 0..w as isize {
            let best = [(-1, 0), (-1, -1), (0, -1), (1, -1)].iter().map(|&(dx, dy)| at(&d, x + dx, y + dy)).min();
            let i = y as usize * w + x as usize;
            d[i] = d[i].min(best.unwrap_or(u16::MAX).saturating_add(1));
        }
    }
    for y in (0..h as isize).rev() {
        for x in (0..w as isize).rev() {
            let best = [(1, 0), (1, 1), (0, 1), (-1, 1)].iter().map(|&(dx, dy)| at(&d, x + dx, y + dy)).min();
            let i = y as usize * w + x as usize;
            d[i] = d[i].min(best.unwrap_or(u16::MAX).saturating_add(1));
        }
    }
    d
}

/// One-dimensional squared Euclidean distance transform. `cost[i]` is zero
/// at a feature and infinity elsewhere, or is an already-computed squared
/// horizontal distance for the vertical pass. The caller reuses the supplied
/// workspace buffers across rows/columns to avoid repeated heap allocation.
fn squared_distance_transform_1d(
    cost: &[i64],
    distance: &mut Vec<i64>,
    source: &mut Vec<usize>,
    vertices: &mut Vec<usize>,
    boundaries: &mut Vec<f64>,
) {
    const INF: i64 = i64::MAX / 16;
    let n = cost.len();
    distance.resize(n, INF);
    distance.fill(INF);
    source.resize(n, usize::MAX);
    source.fill(usize::MAX);
    vertices.resize(n, 0);
    boundaries.resize(n + 1, 0.0);
    let Some(first) = cost.iter().position(|&value| value < INF) else {
        return;
    };
    let mut k = 0usize;
    vertices[0] = first;
    boundaries[0] = f64::NEG_INFINITY;
    boundaries[1] = f64::INFINITY;

    for q in first + 1..n {
        if cost[q] >= INF { continue; }
        let intersection;
        loop {
            let p = vertices[k];
            let q_i = q as i128;
            let p_i = p as i128;
            let numerator = (cost[q] as i128 + q_i * q_i)
                - (cost[p] as i128 + p_i * p_i);
            let candidate = numerator as f64 / (2 * (q - p)) as f64;
            if candidate > boundaries[k] || k == 0 {
                intersection = candidate;
                break;
            }
            k -= 1;
        }
        k += 1;
        vertices[k] = q;
        boundaries[k] = intersection;
        boundaries[k + 1] = f64::INFINITY;
    }

    k = 0;
    for q in 0..n {
        while boundaries[k + 1] < q as f64 { k += 1; }
        let p = vertices[k];
        let delta = q as i64 - p as i64;
        distance[q] = cost[p] + delta * delta;
        source[q] = p;
    }
}

/// Give every fully clear texel (alpha 0) the colour of the nearest ink texel,
/// alpha untouched. MSFS stores the clear texels of a decal in an unrelated
/// background colour, which can bleed into filtered/mipmapped edges.
///
/// The nearest source is found with a separable exact squared-Euclidean
/// distance transform in O(width*height), rather than repeated full-image
/// relaxation sweeps. This matters for large 4K/8K albedos: the former bounded
/// iterative propagation could visit every texel dozens of times and make the
/// RGB-colour texture stage appear stuck even when the input was already PNG.
pub(crate) fn bleed_clear_texels(rgba: &mut [u8], w: u32, h: u32) {
    const INF: i64 = i64::MAX / 16;
    let (w, h) = (w as usize, h as usize);
    let n = w.saturating_mul(h);
    if n == 0 || rgba.len() != n.saturating_mul(4) {
        return;
    }
    let clear_count = rgba.chunks_exact(4).filter(|pixel| pixel[3] == 0).count();
    // A PNG may have an alpha channel without any fully transparent pixels.
    // In that case there are no RGB texels to bleed; skip the distance work.
    if clear_count == 0 {
        return;
    }
    const NONE: u32 = u32::MAX;
    let alpha_of = |i: usize| rgba[i * 4 + 3];
    let (solid, inked) = (0..n).fold((0usize, 0usize), |(s, k), i| {
        (s + usize::from(alpha_of(i) == 255), k + usize::from(alpha_of(i) >= BLEED_SOURCE_ALPHA))
    });
    let least = if solid * 2 >= inked { 255 } else { BLEED_SOURCE_ALPHA };
    let is_ink: Vec<bool> = (0..n).map(|i| alpha_of(i) >= least).collect();
    if inked == 0 || is_ink.iter().all(|&k| k) {
        return;
    }

    let depth = depth_in_ink(&is_ink, w, h);
    let deep = depth.iter().any(|&d| usize::from(d) > BLEED_EDGE_DEPTH);
    let source_mask: Vec<bool> = (0..n)
        .map(|i| is_ink[i] && (!deep || usize::from(depth[i]) > BLEED_EDGE_DEPTH))
        .collect();
    if !source_mask.iter().any(|&is_source| is_source) {
        return;
    }

    // Horizontal pass: nearest source x and squared horizontal distance.
    // u16 is sufficient because KTX2/image dimensions are capped at 32768.
    let mut horizontal_distance = vec![u32::MAX; n];
    let mut horizontal_source_x = vec![u16::MAX; n];
    let mut cost = vec![INF; w.max(h)];
    let mut distances = Vec::with_capacity(w.max(h));
    let mut sources = Vec::with_capacity(w.max(h));
    let mut vertices = Vec::with_capacity(w.max(h));
    let mut boundaries = Vec::with_capacity(w.max(h) + 1);
    for y in 0..h {
        let offset = y * w;
        for x in 0..w {
            cost[x] = if source_mask[offset + x] { 0 } else { INF };
        }
        squared_distance_transform_1d(
            &cost[..w], &mut distances, &mut sources, &mut vertices, &mut boundaries,
        );
        for x in 0..w {
            if sources[x] != usize::MAX {
                horizontal_distance[offset + x] = distances[x].min(u32::MAX as i64 - 1) as u32;
                horizontal_source_x[offset + x] = sources[x] as u16;
            }
        }
    }

    // Vertical pass: add squared vertical distance, then recover the selected
    // row's horizontal source x to obtain the exact nearest 2-D ink texel.
    for x in 0..w {
        for y in 0..h {
            let d = horizontal_distance[y * w + x];
            cost[y] = if d == u32::MAX { INF } else { i64::from(d) };
        }
        squared_distance_transform_1d(
            &cost[..h], &mut distances, &mut sources, &mut vertices, &mut boundaries,
        );
        for y in 0..h {
            let pixel = y * w + x;
            if rgba[pixel * 4 + 3] != 0 { continue; }
            let sy = sources[y];
            if sy == usize::MAX { continue; }
            let sx = horizontal_source_x[sy * w + x];
            if sx == u16::MAX { continue; }
            let source_pixel = (sy * w + usize::from(sx)) * 4;
            let colour = [rgba[source_pixel], rgba[source_pixel + 1], rgba[source_pixel + 2]];
            rgba[pixel * 4..pixel * 4 + 3].copy_from_slice(&colour);
        }
    }
}

/// Whether a texture has an alpha channel (a PNG of colour type 4 or 6, a
/// block texture of BC2, BC3 or BC7, uncompressed RGBA), from its header or
/// format alone.
pub fn has_alpha_channel(data: &[u8]) -> Result<bool, TextureError> {
    match detect(data) {
        SourceFormat::Png => Ok(data.get(25).is_some_and(|t| matches!(t, 4 | 6))),
        SourceFormat::Ktx2 => {
            let (format, transformed) = ktx2_header_format(data)?;
            // Basis payloads and textures with orientation/swizzle transforms
            // decode to RGBA8 in the existing pipeline. Treat them as alpha
            // capable so decal planning chooses the PNG path without running
            // a full transcode during planning.
            Ok(transformed || matches!(format,
                PixelFormat::Bc2 | PixelFormat::Bc3 | PixelFormat::Bc7 |
                PixelFormat::Rgba8 | PixelFormat::Rgba16Unorm | PixelFormat::Astc { .. }))
        }
        SourceFormat::Dds => Ok(matches!(load_dds(data)?.format,
            PixelFormat::Bc2 | PixelFormat::Bc3 | PixelFormat::Bc7 |
            PixelFormat::Rgba8 | PixelFormat::Rgba16Unorm | PixelFormat::Astc { .. })),
        SourceFormat::Unknown => Err(TextureError::Unsupported("not a KTX2, DDS or PNG file".into())),
    }
}

/// [`output_extension`] for a decal texture written by
/// [`convert_decal_capped`]: a texture with alpha is written as PNG whatever
/// its source, since its clear texels are rewritten (the crate has no block
/// encoder to put them back in a DDS).
pub fn decal_output_extension(data: &[u8]) -> Result<&'static str, TextureError> {
    if has_alpha_channel(data)? {
        Ok("png")
    } else {
        output_extension(data)
    }
}

/// A decal texture (a glyph or marking painted on the ground) written at its
/// source size within `max_side`: one with alpha is decoded, its clear texels
/// bled (see [`bleed_clear_texels`]) and written as PNG, one without goes
/// through [`convert_for_xplane_capped`].
pub fn convert_decal_capped(data: &[u8], max_side: u32) -> Result<Converted, TextureError> {
    if !has_alpha_channel(data)? {
        return convert_for_xplane_capped(data, max_side);
    }
    let (w, h, mut rgba) = decode_pot_within(data, max_side)?;
    bleed_clear_texels(&mut rgba, w, h);
    png_within(rgba, w, h, max_side)
}

/// How far a texel may lie from the mean of a texture, per channel, and the
/// texture still count as one flat colour (see [`flat_colour`]).
const FLAT_SPREAD: f64 = 4.0;

/// The least alpha of a texel in a flat texture (see [`flat_colour`]).
const FLAT_ALPHA_MIN: u8 = 250;

/// The colour of a texture that is one colour: its top level (the full size,
/// not a small mip, which would call a grained texture flat) has no texel
/// under alpha 250 and every texel within 4 levels of the mean in every
/// channel. `None` for any other, and for one with no texels.
pub fn flat_colour(data: &[u8]) -> Result<Option<[u8; 3]>, TextureError> {
    let (_, _, rgba) = decode_within(data, u32::MAX)?;
    let texels = (rgba.len() / 4) as f64;
    if texels == 0.0 || rgba.chunks_exact(4).any(|p| p[3] < FLAT_ALPHA_MIN) {
        return Ok(None);
    }
    let mut mean = [0.0f64; 3];
    for p in rgba.chunks_exact(4) {
        for (m, &v) in mean.iter_mut().zip(p) {
            *m += f64::from(v);
        }
    }
    let mean = mean.map(|m| m / texels);
    let spread = rgba
        .chunks_exact(4)
        .flat_map(|p| (0..3).map(move |c| (f64::from(p[c]) - mean[c]).abs()))
        .fold(0.0f64, f64::max);
    Ok((spread <= FLAT_SPREAD).then(|| mean.map(|m| m.round() as u8)))
}

/// The side, in texels, a texture is read at for its mean (see [`mean_colour`]):
/// a smaller mip has the same mean to within a level.
const MEAN_MAX_SIDE: u32 = 512;

/// The alpha-weighted mean colour of RGBA8 texels and their mean alpha:
/// `sum(alpha x c) / sum(alpha)` per channel (black when no texel has any alpha),
/// `sum(alpha) / texels` for the alpha.
fn mean_of(rgba: &[u8]) -> ([u8; 3], u8) {
    let (mut sum, mut weight, mut texels) = ([0.0f64; 3], 0.0f64, 0.0f64);
    for p in rgba.chunks_exact(4) {
        let a = f64::from(p[3]);
        for (s, &v) in sum.iter_mut().zip(p) {
            *s += a * f64::from(v);
        }
        weight += a;
        texels += 1.0;
    }
    if weight == 0.0 {
        return ([0; 3], 0);
    }
    (sum.map(|s| (s / weight).round() as u8), (weight / texels).round() as u8)
}

/// The mean of a texture as a ramp ring draws it (rule C2): the colour weighted
/// by alpha, so the clear texels around a glyph or in a grime pattern do not
/// pull it, and the mean alpha over all texels. Read from a mip within
/// [`MEAN_MAX_SIDE`]. Black and 0 for a texture with no alpha at all.
pub fn mean_colour(data: &[u8]) -> Result<([u8; 3], u8), TextureError> {
    let (_, _, rgba) = decode_within(data, MEAN_MAX_SIDE)?;
    Ok(mean_of(&rgba))
}

/// The least alpha of a texel in a glass copy, as a share of the glass alpha
/// the copy is scaled to (see [`scale_alpha`]). X-Plane draws no reflection
/// on blended glass, and the copy's alpha stands in for it: MSFS glass reads
/// as glass even where its base alpha is near zero (the SDK's windshields
/// sit at 0.01), so no texel may fall below half the chosen opacity. Before
/// glass copies kept their texture's pattern, every texel was drawn at the
/// chosen opacity, which the user accepted at Heathrow and Doha; Heathrow's
/// Terminal 5 panes (alpha 0 to 31 in their texture) would otherwise have
/// all but vanished.
const GLASS_ALPHA_FLOOR_SHARE: f64 = 0.5;

/// The highest alpha at which a texel of a glass texture still counts as
/// clear (see [`scale_alpha`]): levels 0 to 2, under 1 %. MSFS shows them
/// all as nothing, and in a texture that is near clear they are compression
/// noise, which scaled up with the rest would become solid specks (a texture
/// at 0 and 2, 70 % and 30 % of its texels, came out at 51 and 221).
const GLASS_ALPHA_CLEAR_MAX: u8 = 2;

/// Scale the alpha of RGBA8 texels to average `target` with the texture's
/// pattern kept: each alpha times one factor, held between a floor of
/// [`GLASS_ALPHA_FLOOR_SHARE`] of `target` and 255, the factor found (by
/// bisection) so the mean over all texels is `target`, to rounding. Texels
/// at or below [`GLASS_ALPHA_CLEAR_MAX`] count as clear. Glass textures draw
/// their panes faint and their frames darker: Frankfurt's facade glass
/// (`EDDF_GLASS_FACADES_ALBD`) has panes at 18 % and frames at 25 to 60 %,
/// and set flat at 40 % panes and frames alike were one white layer that
/// read as frosted panels. Frames held at 255 do not lower the mean, the
/// factor grows instead (Heathrow's British Airways glass, faint panes and a
/// few solid frames: the factor of the mean over non-clear texels left the
/// copy at a mean of 80). At 255 every texel is 255: glass at 100 % is solid
/// and drawn opaque, and a custom jetway's glass is always (a pane left
/// translucent let the rear jetway flicker through the front one).
///
/// Bounds: with the factor at 0 every texel is at the floor, below
/// `target`; at 255 every texel not clear is solid and the clear ones are
/// at the floor. When even that averages less than `target` (a texture
/// clear all over or nearly so), the clear texels are raised above the
/// floor until the mean is `target`: one clear all over is drawn at
/// `target`, as every glass copy was.
fn scale_alpha(rgba: &mut [u8], target: u8) {
    if target == 255 {
        rgba.chunks_exact_mut(4).for_each(|p| p[3] = 255);
        return;
    }
    let level_of = |a: u8| if a <= GLASS_ALPHA_CLEAR_MAX { 0 } else { usize::from(a) };
    let mut counts = [0u64; 256];
    for p in rgba.chunks_exact(4) {
        counts[level_of(p[3])] += 1;
    }
    let texels = counts.iter().sum::<u64>();
    if texels == 0 {
        return;
    }
    let target = f64::from(target);
    let level = |a: usize, factor: f64, floor: f64| (a as f64 * factor).clamp(floor, 255.0);
    let mean = |factor: f64, floor: f64| {
        let sum: f64 = counts.iter().enumerate().map(|(a, &n)| n as f64 * level(a, factor, floor)).sum();
        sum / texels as f64
    };
    let floor = target * GLASS_ALPHA_FLOOR_SHARE;
    let (factor, floor) = if mean(255.0, floor) < target {
        // Every texel not clear solid; the clear ones (there are some, or
        // the mean would be 255) make up the rest.
        let clear = counts[0] as f64;
        (255.0, (target * texels as f64 - 255.0 * (texels as f64 - clear)) / clear)
    } else {
        let (mut low, mut high) = (0.0, 255.0);
        for _ in 0..32 {
            let mid = (low + high) / 2.0;
            if mean(mid, floor) < target {
                low = mid;
            } else {
                high = mid;
            }
        }
        (high, floor)
    };
    let alphas: Vec<u8> = (0..256).map(|a| level(a, factor, floor).round() as u8).collect();
    for p in rgba.chunks_exact_mut(4) {
        p[3] = alphas[level_of(p[3])];
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Deterministic pseudo-random bytes.
    fn noise(n: usize, seed: u32) -> Vec<u8> {
        let mut x = seed;
        (0..n)
            .map(|_| {
                x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (x >> 24) as u8
            })
            .collect()
    }

    fn ktx2(vk: u32, w: u32, h: u32, levels: &[Vec<u8>], scheme: u32) -> Vec<u8> {
        let mut out = KTX2_ID.to_vec();
        for v in [vk, 1, w, h, 0, 0, 1, levels.len() as u32, scheme] {
            out.extend_from_slice(&v.to_le_bytes());
        }
        out.resize(80, 0);
        let mut offset = 80 + levels.len() * 24;
        for l in levels {
            out.extend_from_slice(&(offset as u64).to_le_bytes());
            out.extend_from_slice(&(l.len() as u64).to_le_bytes());
            out.extend_from_slice(&(l.len() as u64).to_le_bytes());
            offset += l.len();
        }
        for l in levels {
            out.extend_from_slice(l);
        }
        out
    }

    /// A minimal Zstandard frame containing one raw block; sufficient for
    /// deterministic parser tests without an encoder dependency.
    fn zstd_raw_frame(data: &[u8]) -> Vec<u8> {
        assert!(data.len() <= 255);
        let mut out = vec![0x28, 0xB5, 0x2F, 0xFD, 0x20, data.len() as u8];
        let block_header = ((data.len() as u32) << 3) | 1; // last, raw block
        out.extend_from_slice(&block_header.to_le_bytes()[..3]);
        out.extend_from_slice(data);
        out
    }

    fn ktx2_zstd(vk: u32, type_size: u32, w: u32, h: u32, levels: &[Vec<u8>]) -> Vec<u8> {
        let compressed: Vec<Vec<u8>> = levels.iter().map(|l| zstd_raw_frame(l)).collect();
        let mut out = KTX2_ID.to_vec();
        for v in [vk, type_size, w, h, 0, 0, 1, levels.len() as u32, 2] {
            out.extend_from_slice(&v.to_le_bytes());
        }
        out.resize(80, 0);
        let mut offset = 80 + levels.len() * 24;
        for (encoded, raw) in compressed.iter().zip(levels) {
            out.extend_from_slice(&(offset as u64).to_le_bytes());
            out.extend_from_slice(&(encoded.len() as u64).to_le_bytes());
            out.extend_from_slice(&(raw.len() as u64).to_le_bytes());
            offset += encoded.len();
        }
        for level in compressed {
            out.extend_from_slice(&level);
        }
        out
    }

    fn ktx_kv_entry(key: &str, value: &str) -> Vec<u8> {
        let mut entry = key.as_bytes().to_vec();
        entry.push(0);
        entry.extend_from_slice(value.as_bytes());
        entry.push(0);
        let mut out = (entry.len() as u32).to_le_bytes().to_vec();
        out.extend_from_slice(&entry);
        while out.len() % 4 != 0 {
            out.push(0);
        }
        out
    }

    fn ktx2_with_metadata(vk: u32, w: u32, h: u32, pixels: &[u8], metadata: &[u8]) -> Vec<u8> {
        let mut out = KTX2_ID.to_vec();
        for v in [vk, 1, w, h, 0, 0, 1, 1, 0] {
            out.extend_from_slice(&v.to_le_bytes());
        }
        out.resize(80, 0);
        let level_offset = 80 + 24 + metadata.len();
        out.extend_from_slice(&(level_offset as u64).to_le_bytes());
        out.extend_from_slice(&(pixels.len() as u64).to_le_bytes());
        out.extend_from_slice(&(pixels.len() as u64).to_le_bytes());
        out[56..60].copy_from_slice(&(104u32).to_le_bytes());
        out[60..64].copy_from_slice(&(metadata.len() as u32).to_le_bytes());
        out.extend_from_slice(metadata);
        out.extend_from_slice(pixels);
        out
    }

    #[test]
    fn source_byte_reader_compares_ktx2_without_transcoding_it() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source.ktx2");
        let bytes = b"not-a-valid-ktx2-but-source-byte-comparison-does-not-decode";
        std::fs::write(&source, bytes).unwrap();
        assert_eq!(read_source_image_bytes_with_timeout(&source).unwrap(), bytes);
    }

    #[test]
    fn malformed_ktx2_is_quarantined_without_disabling_sibling_ktx2() {
        let dir = tempfile::tempdir().unwrap();
        // MSFS packages can contain KTX2 payloads with a misleading suffix.
        let malformed = dir.path().join("broken.gltx");
        std::fs::write(&malformed, KTX2_ID).unwrap();
        assert!(is_ktx2_path(&malformed), "KTX2 must be identified by its file signature, not only its suffix");
        let error = read_and_decode_image_file_with_timeout(&malformed, 4)
            .expect_err("a truncated KTX2 must be rejected");
        // The fixture contains the complete 12-byte KTX2 identifier but no
        // 80-byte KTX2 header or level index. The parser correctly reports a
        // typed truncation (rather than malformed field values). Either
        // typed container error, or an isolated-worker failure/timeout, is a
        // valid rejection; the important contract is path-local quarantine.
        assert!(matches!(error,
            TextureError::Truncated { container: "KTX2", .. }
                | TextureError::Malformed { container: "KTX2", .. }
                | TextureError::Unsupported(_)
                | TextureError::Worker { .. }
                | TextureError::Timeout { .. }
        ));
        assert!(image_path_is_disabled(&malformed),
            "a known-bad KTX2 must not be re-opened during later planner passes");
        let sibling = dir.path().join("other.KTX2");
        assert!(!image_path_is_quarantined(&sibling),
            "a fast parse failure is path-local; it must not trip the conversion-wide timeout breaker");
    }

    #[test]
    fn ktx2_file_conversion_writes_png_when_called_from_a_test_harness() {
        let dir = tempfile::tempdir().unwrap();
        let pixels = vec![255u8, 24, 12, 255, 7, 8, 9, 128];
        let data = ktx2(37, 2, 1, &[pixels], 0);
        let input = dir.path().join("source.ktx2");
        let output = dir.path().join("decoded.png");
        std::fs::write(&input, data).unwrap();
        let written = convert_ktx2_file_to_png(&input, Some(&output)).unwrap();
        assert_eq!(written, output);
        let decoded = image::open(&output).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (2, 1));
    }

    #[test]
    fn ktx2_suffix_does_not_override_a_real_dds_signature() {
        let dir = tempfile::tempdir().unwrap();
        let block = [0x00, 0xf8, 0, 0, 0, 0, 0, 0];
        let image = TextureImage {
            width: 8,
            height: 8,
            format: PixelFormat::Bc1,
            mips: vec![block.repeat(4), block.to_vec(), block.to_vec(), block.to_vec()],
        };
        let dds = to_xplane_dds(&image).unwrap();
        let path = dir.path().join("X.PNG.KTX2");
        std::fs::write(&path, &dds).unwrap();
        assert!(!is_ktx2_path(&path), "the actual DDS signature must win over the misleading suffix");
        assert_eq!(output_extension_for_file(&path).unwrap(), "dds");
    }

    #[test]
    fn output_extension_for_ktx2_uses_the_original_header_metadata() {
        let dir = tempfile::tempdir().unwrap();
        let block = vec![0u8; 8];
        let data = ktx2(131, 8, 8, &[block.repeat(4), block.clone(), block.clone(), block], 0);
        let path = dir.path().join("X.PNG.KTX2");
        std::fs::write(&path, &data).unwrap();
        assert_eq!(output_extension_for_file(&path).unwrap(), "dds");
    }

    #[test]
    fn ktx2_output_extension_does_not_transcode_basis_during_planning() {
        // A Basis KTX2 header can be named as PNG without invoking its
        // potentially expensive transcoder; actual pixel conversion is timed.
        let mut data = KTX2_ID.to_vec();
        for value in [0u32, 1, 1024, 1024, 0, 0, 1, 1, 1] {
            data.extend_from_slice(&value.to_le_bytes());
        }
        data.resize(104, 0);
        assert_eq!(output_extension(&data).unwrap(), "png");
        assert!(has_alpha_channel(&data).unwrap());
    }

    #[test]
    fn decode_timeout_returns_without_waiting_for_a_stalled_worker() {
        use std::time::Instant;
        let started = Instant::now();
        let result = run_image_operation_with_timeout("test decode", Duration::from_millis(50), move || {
            std::thread::sleep(Duration::from_millis(150));
            Ok(())
        });
        assert!(matches!(result, Err(TextureError::Timeout { seconds: 0, .. })));
        assert!(started.elapsed() < Duration::from_millis(120),
            "the caller must be released at the timeout instead of waiting for the decoder thread");
    }

    #[test]
    fn image_worker_queue_wait_does_not_consume_the_decode_deadline() {
        let mut reserved = 0usize;
        while reserved < MAX_DETACHED_IMAGE_WORKERS {
            acquire_image_worker_slot().unwrap();
            reserved += 1;
        }
        let releaser = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(80));
            for _ in 0..MAX_DETACHED_IMAGE_WORKERS {
                release_image_worker_slot(false);
            }
        });
        let started = std::time::Instant::now();
        let result = run_image_operation_with_timeout(
            "queued test image", Duration::from_millis(50), || Ok(()),
        );
        releaser.join().unwrap();
        assert!(result.is_ok(), "a queued image must receive its own full decode deadline: {result:?}");
        assert!(started.elapsed() >= Duration::from_millis(70),
            "the test must have waited for a worker slot before beginning its short image operation");
    }

    #[test]
    fn zstandard_supercompressed_ktx2_levels_are_inflated() {
        let pixels = [255u8, 12, 34, 255, 7, 8, 9, 128].to_vec(); // 2x1 RGBA8
        let data = ktx2_zstd(37, 1, 2, 1, &[pixels.clone()]);
        let img = load_ktx2(&data).unwrap();
        assert_eq!((img.width, img.height, img.format), (2, 1, PixelFormat::Rgba8));
        assert_eq!(decode_rgba8(&img, 0).unwrap(), pixels);
    }

    #[test]
    fn vk_astc_format_range_maps_to_the_correct_block_sizes() {
        let blocks = [
            (4, 4), (5, 4), (5, 5), (6, 5), (6, 6), (8, 5), (8, 6),
            (8, 8), (10, 5), (10, 6), (10, 8), (10, 10), (12, 10), (12, 12),
        ];
        for (i, &(block_width, block_height)) in blocks.iter().enumerate() {
            let unorm = 157 + (i as u32) * 2;
            let srgb = unorm + 1;
            let expected = PixelFormat::Astc { block_width, block_height };
            assert_eq!(vk_format(unorm), Some(expected), "vkFormat {unorm}");
            assert_eq!(vk_format(srgb), Some(expected), "vkFormat {srgb}");
        }
        assert_eq!(level_size(PixelFormat::Astc { block_width: 5, block_height: 4 }, 6, 5), 64);
    }

    #[test]
    fn astc_ktx2_void_extent_decodes_to_rgba8() {
        // ASTC LDR void-extent block: constant RGBA16 UNORM colour.
        // The first eight bytes are the 0xFC 0xFD void-extent header and
        // all-ones sentinel extents; each colour channel is a little-endian
        // 16-bit value (8-bit values expanded by multiplying by 257).
        let block = [
            0xfc, 0xfd, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
            230, 230, 17, 17, 29, 29, 255, 255,
        ];
        let data = ktx2(157, 4, 4, &[block.to_vec()], 0);
        let img = load_ktx2(&data).unwrap();
        assert_eq!(img.format, PixelFormat::Astc { block_width: 4, block_height: 4 });
        let rgba = decode_rgba8(&img, 0).unwrap();
        assert_eq!(&rgba[..4], &[230, 17, 29, 255]);
        assert_eq!(rgba.len(), 4 * 4 * 4);
        assert_eq!(output_extension(&data).unwrap(), "png");
    }

    #[test]
    fn vk_format_91_rgba16_unorm_decodes_without_channel_reordering() {
        let words = [65535u16, 0, 32896, 65535, 0, 32768, 65535, 65535];
        let raw: Vec<u8> = words.into_iter().flat_map(u16::to_le_bytes).collect();
        let mut data = ktx2(91, 2, 1, &[raw], 0);
        data[16..20].copy_from_slice(&2u32.to_le_bytes()); // typeSize is two bytes per component
        let img = load_ktx2(&data).unwrap();
        assert_eq!(img.format, PixelFormat::Rgba16Unorm);
        assert_eq!(decode_rgba8(&img, 0).unwrap(), [255, 0, 128, 255, 0, 128, 255, 255]);
        assert_eq!(output_extension(&data).unwrap(), "png");
    }

    #[test]
    fn ktx_orientation_and_swizzle_are_applied_before_export() {
        // Two distinct pixels, mirrored left/right and swizzled to BGRA.
        let pixels = [10u8, 20, 30, 255, 40, 50, 60, 255];
        let mut metadata = ktx_kv_entry("KTXorientation", "lu");
        metadata.extend_from_slice(&ktx_kv_entry("KTXswizzle", "bgra"));
        let data = ktx2_with_metadata(37, 2, 1, &pixels, &metadata);
        let img = load_ktx2(&data).unwrap();
        assert_eq!(img.format, PixelFormat::Rgba8, "metadata-normalized output cannot be passed through as DDS");
        assert_eq!(decode_rgba8(&img, 0).unwrap(), [60, 50, 40, 255, 30, 20, 10, 255]);
    }

    #[test]
    fn ktx_swizzle_constants_are_respected() {
        let pixels = [12u8, 34, 56, 78];
        let metadata = ktx_kv_entry("KTXswizzle", "rg01");
        let data = ktx2_with_metadata(37, 1, 1, &pixels, &metadata);
        let img = load_ktx2(&data).unwrap();
        assert_eq!(decode_rgba8(&img, 0).unwrap(), [12, 34, 0, 255]);
    }

    #[test]
    fn signed_bc5_decodes_to_normal_map_values() {
        // Red: endpoints +127 and -127, every pixel index 0, so +1 (255).
        // Green: both endpoints 0, so 0 (the middle, 128).
        let block = [0x7F, 0x81, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        let img = TextureImage {
            width: 4,
            height: 4,
            format: PixelFormat::Bc5s,
            mips: vec![block.to_vec()],
        };
        let px = decode_rgba8(&img, 0).unwrap();
        assert_eq!(&px[0..4], &[255, 128, 0, 255]);
        assert!(px.chunks(4).all(|p| p == [255, 128, 0, 255]));
        let unsigned = TextureImage {
            format: PixelFormat::Bc5,
            ..img
        };
        assert_eq!(&decode_rgba8(&unsigned, 0).unwrap()[0..2], &[127, 0]);
    }

    #[test]
    fn normal_maps_take_the_x_plane_channel_layout() {
        // One 4x4 level each: normal (R 255, G 128), and a COMP texture
        // (occlusion 10, roughness 200, metalness 100).
        let normal = ktx2(37, 4, 4, &[[255u8, 128, 0, 255].repeat(16)], 0);
        let comp = ktx2(37, 4, 4, &[[10u8, 200, 100, 255].repeat(16)], 0);
        let c = normal_metal_png(Some(&normal), Some(&comp), [255; 2], 255, 1024).unwrap();
        let img = image::load_from_memory_with_format(&c.bytes, image::ImageFormat::Png).unwrap().to_rgba8();
        assert_eq!(img.get_pixel(0, 0).0, [255, 127, 100, 55], "green inverted, metal in blue, smoothness in alpha");
        let bare = normal_metal_png(Some(&normal), None, [255; 2], 255, 1024).unwrap();
        let img = image::load_from_memory_with_format(&bare.bytes, image::ImageFormat::Png).unwrap().to_rgba8();
        assert_eq!(img.get_pixel(0, 0).0, [255, 127, 0, 128]);
    }

    #[test]
    fn metallic_and_roughness_factors_scale_the_comp_channels() {
        // metallicFactor 0.5 (128) and roughnessFactor 0.25 (64) times
        // metalness 100 and roughness 200: metal 50, roughness 50, smooth 205.
        let normal = ktx2(37, 4, 4, &[[255u8, 128, 0, 255].repeat(16)], 0);
        let comp = ktx2(37, 4, 4, &[[10u8, 200, 100, 255].repeat(16)], 0);
        let c = normal_metal_png(Some(&normal), Some(&comp), [128, 64], 255, 1024).unwrap();
        let img = image::load_from_memory_with_format(&c.bytes, image::ImageFormat::Png).unwrap().to_rgba8();
        assert_eq!(img.get_pixel(0, 0).0, [255, 127, 50, 205]);
    }

    #[test]
    fn the_normal_scale_bends_the_normal_toward_flat() {
        // normalTexture.scale 0.03 (8 of 255) on a normal of R 255, G 128:
        // red 128 + 127 * 8 / 255 = 132, inverted green 127 stays 128; metal
        // and smoothness are untouched. Scale 0 is flat; 1 is today's output.
        let normal = ktx2(37, 4, 4, &[[255u8, 128, 0, 255].repeat(16)], 0);
        let comp = ktx2(37, 4, 4, &[[10u8, 200, 100, 255].repeat(16)], 0);
        let px = |normal_scale: u8| {
            let c = normal_metal_png(Some(&normal), Some(&comp), [255; 2], normal_scale, 1024).unwrap();
            image::load_from_memory_with_format(&c.bytes, image::ImageFormat::Png).unwrap().to_rgba8().get_pixel(0, 0).0
        };
        assert_eq!(px(8), [132, 128, 100, 55]);
        assert_eq!(px(0), [128, 128, 100, 55]);
        assert_eq!(px(255), [255, 127, 100, 55]);
        // A normal pointing the other way (R 0, and G 255, inverted to 0)
        // bends to 124 at 8.
        let low = ktx2(37, 4, 4, &[[0u8, 255, 0, 255].repeat(16)], 0);
        let c = normal_metal_png(Some(&low), None, [255; 2], 8, 1024).unwrap();
        let img = image::load_from_memory_with_format(&c.bytes, image::ImageFormat::Png).unwrap().to_rgba8();
        assert_eq!(img.get_pixel(0, 0).0, [124, 124, 0, 128]);
        // A flat normal map (metal/roughness texture only) is flat at any scale.
        let flat = normal_metal_png(None, Some(&comp), [255; 2], 8, 1024).unwrap();
        let img = image::load_from_memory_with_format(&flat.bytes, image::ImageFormat::Png).unwrap().to_rgba8();
        assert_eq!(img.get_pixel(0, 0).0, [128, 128, 100, 55]);
    }

    #[test]
    fn comp_without_a_normal_map_gets_a_flat_one() {
        // Dubai's DM_UTS_Metal_Plates_03 has only a COMP texture: its normal
        // map points straight out of the surface and carries the metalness.
        let comp = ktx2(37, 8, 4, &[[10u8, 40, 230, 255].repeat(32)], 0);
        let c = normal_metal_png(None, Some(&comp), [255; 2], 255, 1024).unwrap();
        let img = image::load_from_memory_with_format(&c.bytes, image::ImageFormat::Png).unwrap().to_rgba8();
        assert_eq!(img.dimensions(), (8, 4));
        assert!(img.pixels().all(|p| p.0 == [128, 128, 230, 215]), "{:?}", img.get_pixel(0, 0));
        let small = normal_metal_png(None, Some(&comp), [255; 2], 255, 4).unwrap();
        let img = image::load_from_memory_with_format(&small.bytes, image::ImageFormat::Png).unwrap().to_rgba8();
        assert_eq!(img.dimensions(), (4, 2), "capped like any normal map");
        assert!(normal_metal_png(None, None, [255; 2], 255, 1024).is_err());
    }

    fn mirrored(px: &[u8], w: usize, h: usize) -> Vec<u8> {
        (0..h)
            .flat_map(|y| (0..w).rev().flat_map(move |x| (0..4).map(move |c| (y, x, c))))
            .map(|(y, x, c)| px[(y * w + x) * 4 + c])
            .collect()
    }

    #[test]
    fn block_mirroring_matches_a_pixel_mirror() {
        for (fmt, seed) in [(PixelFormat::Bc1, 7), (PixelFormat::Bc2, 8), (PixelFormat::Bc3, 9)] {
            let (w, h) = (16u32, 8u32);
            let img = TextureImage {
                width: w,
                height: h,
                format: fmt,
                mips: vec![noise(level_size(fmt, w, h), seed)],
            };
            let before = decode_rgba8(&img, 0).unwrap();
            let flipped = TextureImage {
                mips: vec![mirror_bc_level(fmt, &img.mips[0], w, h).unwrap()],
                ..img
            };
            let after = decode_rgba8(&flipped, 0).unwrap();
            assert_eq!(after, mirrored(&before, w as usize, h as usize), "{fmt:?}");
        }
    }

    #[test]
    fn converted_files_flip_both_ways() {
        let levels: Vec<Vec<u8>> = [(16, 4), (8, 5), (4, 6), (2, 7), (1, 8)]
            .iter()
            .map(|&(side, seed)| noise(level_size(PixelFormat::Bc3, side, side), seed))
            .collect();
        let dds = convert_for_xplane(&ktx2(137, 16, 16, &levels, 0)).unwrap().bytes;
        let px = |bytes: &[u8]| decode_rgba8(&load_dds(bytes).unwrap(), 0).unwrap();
        let before = px(&dds);
        let turned = transform_texture_file(&dds, true, true).unwrap();
        let back = transform_texture_file(&turned, true, true).unwrap();
        assert_eq!(px(&back), before, "turning twice gives the original back");
        let h = transform_texture_file(&dds, false, true).unwrap();
        assert_eq!(px(&h), mirrored(&before, 16, 16));
        assert_eq!(u32::from_le_bytes(h[28..32].try_into().unwrap()), 5, "all five levels kept");

        let img = image::RgbaImage::from_raw(2, 1, vec![1, 2, 3, 255, 9, 9, 9, 255]).unwrap();
        let mut png = Vec::new();
        img.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).unwrap();
        let out = transform_texture_file(&png, false, true).unwrap();
        let back = image::load_from_memory(&out).unwrap().to_rgba8();
        assert_eq!(back.get_pixel(0, 0).0, [9, 9, 9, 255]);
    }

    #[test]
    fn capped_textures_drop_their_largest_levels() {
        let levels: Vec<Vec<u8>> = [(16, 1), (8, 2), (4, 3), (2, 4), (1, 5)]
            .iter()
            .map(|&(side, seed)| noise(level_size(PixelFormat::Bc1, side, side), seed))
            .collect();
        let data = ktx2(131, 16, 16, &levels, 0);
        let full = convert_for_xplane(&data).unwrap();
        let small = convert_for_xplane_capped(&data, 8).unwrap();
        assert_eq!((full.extension, small.extension), ("dds", "dds"));
        assert_eq!(output_extension(&data).unwrap(), "dds");
        let dims = |b: &[u8]| {
            let at = |o: usize| u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]]);
            (at(16), at(12), at(28))
        };
        assert_eq!(dims(&full.bytes), (16, 16, 5));
        assert_eq!(dims(&small.bytes), (8, 8, 4), "the 16 px level is dropped");
        assert!(small.vram_bytes < full.vram_bytes);
    }

    #[test]
    fn capped_uncompressed_textures_are_resized() {
        let data = ktx2(37, 8, 4, &[noise(8 * 4 * 4, 5)], 0);
        let c = convert_for_xplane_capped(&data, 4).unwrap();
        assert_eq!(c.extension, "png");
        let img = image::load_from_memory_with_format(&c.bytes, image::ImageFormat::Png).unwrap();
        assert_eq!((img.width(), img.height()), (4, 2));
    }

    /// The pixel size of a converted DDS or PNG file.
    fn file_dims(bytes: &[u8]) -> (u32, u32) {
        if detect(bytes) == SourceFormat::Dds {
            let img = load_dds(bytes).unwrap();
            return (img.width, img.height);
        }
        let img = image::load_from_memory_with_format(bytes, image::ImageFormat::Png).unwrap();
        (img.width(), img.height())
    }

    fn png_of(w: u32, h: u32, rgba: Vec<u8>) -> Vec<u8> {
        let img = image::RgbaImage::from_raw(w, h, rgba).unwrap();
        let mut out = Vec::new();
        img.write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png).unwrap();
        out
    }

    #[test]
    fn npot_block_textures_become_power_of_two_pngs() {
        // X-Plane 12 refuses a DDS whose sides are not powers of two, and
        // dropping mip levels never makes them so. These go out as PNG, named
        // that way before they are written.
        for (vk, fmt, (w, h), want) in [
            (131, PixelFormat::Bc1, (12, 24), (16, 32)),
            (137, PixelFormat::Bc3, (20, 20), (16, 16)),
        ] {
            let data = ktx2(vk, w, h, &[noise(level_size(fmt, w, h), w)], 0);
            let out = convert_for_xplane(&data).unwrap();
            assert_eq!(out.extension, "png", "{fmt:?} {w}x{h}");
            assert_eq!(detect(&out.bytes), SourceFormat::Png, "{fmt:?} {w}x{h}");
            assert_eq!(output_extension(&data).unwrap(), out.extension, "{fmt:?} {w}x{h}");
            assert_eq!(file_dims(&out.bytes), want, "{fmt:?} {w}x{h}");
        }
    }

    #[test]
    fn power_of_two_block_textures_stay_dds() {
        let levels = [(8, 32, 11), (4, 16, 12), (2, 8, 13), (1, 4, 14), (1, 2, 15), (1, 1, 16)]
            .map(|(w, h, seed)| noise(level_size(PixelFormat::Bc1, w, h), seed));
        let data = ktx2(131, 8, 32, &levels, 0);
        let out = convert_for_xplane(&data).unwrap();
        assert_eq!((out.extension, output_extension(&data).unwrap()), ("dds", "dds"));
        assert_eq!(out.bytes, to_xplane_dds(&load(&data).unwrap()).unwrap(), "blocks written as before");
    }

    #[test]
    fn rectangular_power_of_two_textures_keep_their_aspect_and_are_valid_for_xplane() {
        assert_eq!(pot_within(4096, 2048, 4096), (4096, 2048));
        assert_eq!(pot_within(8192, 4096, 4096), (4096, 2048));
        assert_eq!(pot_within(4096, 2048, 2048), (2048, 1024));
    }

    #[test]
    fn each_side_goes_to_the_nearer_power_of_two() {
        // Nearer on a log scale, so no side is stretched or squeezed by more
        // than a factor of 1.41.
        for ((w, h), want) in [((5, 6), (4, 8)), ((11, 12), (8, 16)), ((3, 1), (4, 1)), ((1, 1), (1, 1))] {
            let data = ktx2(37, w, h, &[noise((w * h * 4) as usize, w)], 0);
            let out = convert_for_xplane(&data).unwrap();
            assert_eq!((out.extension, file_dims(&out.bytes)), ("png", want), "{w}x{h}");
        }
    }

    #[test]
    fn npot_png_sources_are_rounded_to_powers_of_two() {
        let npot = png_of(12, 24, noise(12 * 24 * 4, 3));
        let out = convert_for_xplane(&npot).unwrap();
        assert_eq!((out.extension, file_dims(&out.bytes)), ("png", (16, 32)));
        assert_eq!(output_extension(&npot).unwrap(), "png");
        let capped = convert_for_xplane_capped(&npot, 16).unwrap();
        assert_eq!(file_dims(&capped.bytes), (8, 16), "the cap halves both sides");
        let pot = png_of(16, 8, noise(16 * 8 * 4, 4));
        assert_eq!(convert_for_xplane(&pot).unwrap().bytes, pot, "a power-of-two PNG that fits passes through");
    }

    #[test]
    fn npot_textures_fit_every_size_tier_as_powers_of_two() {
        // SAWC's CALAF_VIDRIOLARGO (768x4096 BC1 with mips) and CALAF_INTERIOR2
        // (1600x1600 BC3) at the terminal, hangar, vehicle and people caps of
        // `objects::texture_cap`.
        let vidrio: Vec<Vec<u8>> = [(768, 4096), (384, 2048), (192, 1024)]
            .iter()
            .map(|&(w, h)| noise(level_size(PixelFormat::Bc1, w, h), w))
            .collect();
        let vidrio = ktx2(131, 768, 4096, &vidrio, 0);
        let interior = ktx2(137, 1600, 1600, &[noise(level_size(PixelFormat::Bc3, 1600, 1600), 5)], 0);
        for (cap, vidrio_dims, interior_dims) in [
            (2048, (512, 2048), (2048, 2048)),
            (1024, (256, 1024), (1024, 1024)),
            (512, (128, 512), (512, 512)),
            (256, (64, 256), (256, 256)),
        ] {
            for (data, want) in [(&vidrio, vidrio_dims), (&interior, interior_dims)] {
                let out = convert_for_xplane_capped(data, cap).unwrap();
                assert_eq!(out.extension, output_extension(data).unwrap(), "cap {cap}");
                assert_eq!((out.extension, file_dims(&out.bytes)), ("png", want), "cap {cap}");
            }
        }
    }

    #[test]
    fn npot_textures_are_scaled_down_from_a_level_at_least_as_large() {
        // 24x24 goes out at 16x16 under a cap of 16: from the white 24 px
        // level, not by stretching the black 12 px one.
        let data = ktx2(37, 24, 24, &[[255u8; 4].repeat(24 * 24), [0, 0, 0, 255].repeat(12 * 12)], 0);
        let out = convert_for_xplane_capped(&data, 16).unwrap();
        let img = image::load_from_memory_with_format(&out.bytes, image::ImageFormat::Png).unwrap().to_rgba8();
        assert_eq!(img.dimensions(), (16, 16));
        assert_eq!(img.get_pixel(8, 8).0, [255, 255, 255, 255]);
    }

    #[test]
    fn normal_maps_come_out_power_of_two() {
        // X-Plane: normal maps "have to be a power of 2".
        let normal = ktx2(37, 12, 24, &[[255u8, 128, 0, 255].repeat(12 * 24)], 0);
        let comp = ktx2(37, 6, 6, &[[10u8, 200, 100, 255].repeat(6 * 6)], 0);
        let c = normal_metal_png(Some(&normal), Some(&comp), [255; 2], 255, 512).unwrap();
        let img = image::load_from_memory_with_format(&c.bytes, image::ImageFormat::Png).unwrap().to_rgba8();
        assert_eq!(img.dimensions(), (16, 32));
        assert_eq!(img.get_pixel(5, 20).0, [255, 127, 100, 55], "the companion is stretched to match");
    }

    /// A square BC2 or BC3 level of noisy colour whose blocks all carry the
    /// given eight alpha bytes.
    fn with_alpha(fmt: PixelFormat, side: u32, alpha: [u8; 8]) -> Vec<u8> {
        noise(level_size(fmt, side, side), side)
            .chunks_exact(16)
            .flat_map(|b| alpha.into_iter().chain(b[8..16].iter().copied()))
            .collect()
    }

    #[test]
    fn opaque_bc2_and_bc3_textures_lose_their_alpha_in_every_level() {
        // SAWC's CALAF_PARALLAXM1 is DXT5 with alpha 64 everywhere, on OPAQUE
        // materials; X-Plane alpha-tests it away.
        for (vk, fmt, alpha) in [
            (137, PixelFormat::Bc3, [64, 64, 0, 0, 0, 0, 0, 0]),
            (135, PixelFormat::Bc2, [0x44; 8]),
        ] {
            let levels: Vec<Vec<u8>> = [16, 8, 4, 2, 1].iter().map(|&side| with_alpha(fmt, side, alpha)).collect();
            let data = ktx2(vk, 16, 16, &levels, 0);
            let kept = load_dds(&convert_for_xplane(&data).unwrap().bytes).unwrap();
            let out = convert_opaque_capped(&data, u32::MAX).unwrap();
            assert_eq!((out.extension, output_extension(&data).unwrap()), ("dds", "dds"), "{fmt:?}");
            let solid = load_dds(&out.bytes).unwrap();
            assert_eq!(solid.mips.len(), 5, "{fmt:?}");
            for level in 0..5 {
                let (a, b) = (decode_rgba8(&kept, level).unwrap(), decode_rgba8(&solid, level).unwrap());
                assert!(a.chunks(4).all(|p| p[3] < 128), "{fmt:?}: the copy with alpha keeps it");
                for (p, q) in a.chunks(4).zip(b.chunks(4)) {
                    assert_eq!(q, [p[0], p[1], p[2], 255], "{fmt:?} level {level}");
                }
            }
        }
    }

    /// Decode a BC1 level the way a DXT1 texture with one-bit alpha is drawn:
    /// index 3 of a three-colour block is see-through black.
    fn decode_dxt1a(img: &TextureImage, level: usize) -> Vec<u8> {
        let (w, h) = level_dims(img.width, img.height, level);
        let (w, h, bw) = (w as usize, h as usize, w.div_ceil(4) as usize);
        let mut out = vec![0u8; w * h * 4];
        let mut block = [0u32; 16];
        for (i, b) in img.mips[level].chunks_exact(8).enumerate() {
            texture2ddecoder::decode_bc1a_block(b, &mut block);
            for (t, px) in block.iter().enumerate() {
                let (x, y) = ((i % bw) * 4 + t % 4, (i / bw) * 4 + t / 4);
                if x < w && y < h {
                    let [b, g, r, a] = px.to_le_bytes();
                    out[(y * w + x) * 4..(y * w + x) * 4 + 4].copy_from_slice(&[r, g, b, a]);
                }
            }
        }
        out
    }

    #[test]
    fn opaque_bc1_punch_through_texels_become_solid() {
        // Blue and red endpoints in three-colour order (colour0 <= colour1),
        // every block row using indices 0, 1, 2 and 3; index 3 is see-through
        // black. MSFS shows it black under an OPAQUE material, so it takes the
        // palette colour nearest black: here the half-way purple (index 2),
        // the texel to its left.
        let punch = vec![0x1F, 0x00, 0x00, 0xF8, 0xE4, 0xE4, 0xE4, 0xE4];
        let four_colour = |seed| {
            let mut b = noise(8, seed);
            b[0..4].copy_from_slice(&[0xFF, 0xFF, 0, 0]);
            b
        };
        let top = [punch.clone(), four_colour(1), four_colour(2), punch.clone()].concat();
        // The 2x2 and 1x1 levels hold no see-through texel; they complete
        // the chain a DDS needs.
        let data = ktx2(133, 8, 8, &[top, punch.clone(), punch.clone(), punch], 0);
        let src = load(&data).unwrap();
        let out = convert_opaque_capped(&data, u32::MAX).unwrap();
        assert_eq!(out.extension, "dds");
        let solid = load_dds(&out.bytes).unwrap();
        assert_eq!(solid.mips.len(), 4);
        for level in 0..2 {
            let before = decode_dxt1a(&src, level);
            let after = decode_dxt1a(&solid, level);
            assert!(before.chunks(4).any(|p| p[3] == 0), "level {level} has see-through texels");
            for (i, (p, q)) in before.chunks(4).zip(after.chunks(4)).enumerate() {
                let want = if p[3] == 255 { p } else { &before[(i - 1) * 4..i * 4] };
                assert_eq!(q, want, "level {level} texel {i}");
            }
        }
    }

    #[test]
    fn npot_bc1_cut_outs_keep_their_holes_as_png() {
        // A DXT1 cut-out whose sides are not powers of two goes out as PNG.
        // MSFS draws index 3 of a three-colour block see-through, so under a
        // MASK or BLEND material the holes must stay see-through, not turn
        // black. Here the middle block of nine is all holes.
        let solid = [0xFF, 0xFF, 0, 0, 0, 0, 0, 0];
        let hole = [0x1F, 0x00, 0x00, 0xF8, 0xFF, 0xFF, 0xFF, 0xFF];
        let blocks: Vec<u8> = (0..9).flat_map(|i| if i == 4 { hole } else { solid }).collect();
        let out = convert_for_xplane(&ktx2(133, 12, 12, &[blocks], 0)).unwrap();
        assert_eq!(out.extension, "png");
        let img = image::load_from_memory(&out.bytes).unwrap().to_rgba8();
        assert_eq!(img.dimensions(), (16, 16));
        assert_eq!(img.get_pixel(8, 8).0, [0, 0, 0, 0], "the hole");
        assert_eq!(img.get_pixel(0, 0).0, [255, 255, 255, 255], "around it");
    }

    #[test]
    fn opaque_textures_written_as_png_get_full_alpha() {
        // Uncompressed, BC7, BC3 and BC1 whose sides are not powers of two,
        // and PNG sources as they are and resized: colour exactly as the copy
        // with alpha has it, alpha 255.
        let mut bc7 = noise(32, 9);
        for b in bc7.chunks_exact_mut(16) {
            b[0] = (b[0] & 0x80) | 0x40; // mode 6, which carries alpha
        }
        let sources = [
            ("rgba", ktx2(37, 8, 4, &[noise(8 * 4 * 4, 1)], 0)),
            ("bc7", ktx2(145, 8, 4, &[bc7], 0)),
            ("npot bc3", ktx2(137, 12, 12, &[with_alpha(PixelFormat::Bc3, 12, [64, 64, 0, 0, 0, 0, 0, 0])], 0)),
            ("npot bc1", ktx2(133, 12, 12, &[[0x1F, 0x00, 0x00, 0xF8, 0xE4, 0xE4, 0xE4, 0xE4].repeat(9)], 0)),
            ("png", png_of(4, 4, noise(4 * 4 * 4, 2))),
            ("npot png", png_of(12, 24, noise(12 * 24 * 4, 3))),
        ];
        for (name, data) in &sources {
            let kept = image::load_from_memory(&convert_for_xplane(data).unwrap().bytes).unwrap().to_rgba8();
            let out = convert_opaque_capped(data, u32::MAX).unwrap();
            assert_eq!(out.extension, "png", "{name}");
            let solid = image::load_from_memory(&out.bytes).unwrap().to_rgba8();
            assert_eq!(solid.dimensions(), kept.dimensions(), "{name}");
            assert!(kept.pixels().any(|p| p.0[3] < 255), "{name}: the copy with alpha keeps it");
            for (p, q) in kept.pixels().zip(solid.pixels()) {
                assert_eq!(q.0, [p.0[0], p.0[1], p.0[2], 255], "{name}");
            }
        }
    }

    #[test]
    fn solid_textures_are_one_colour_with_small_power_of_two_sides() {
        let c = solid_png([130, 130, 130, 255]).unwrap();
        assert_eq!(c.extension, "png");
        let img = image::load_from_memory_with_format(&c.bytes, image::ImageFormat::Png).unwrap().to_rgba8();
        let (w, h) = img.dimensions();
        assert!(w.is_power_of_two() && h.is_power_of_two() && w.max(h) <= 8, "{w}x{h}");
        assert!(img.pixels().all(|p| p.0 == [130, 130, 130, 255]));
        let glass = solid_png([84, 86, 90, 51]).unwrap();
        let img = image::load_from_memory(&glass.bytes).unwrap().to_rgba8();
        assert!(img.pixels().all(|p| p.0 == [84, 86, 90, 51]), "alpha kept");
    }

    #[test]
    fn a_ramp_texture_is_four_by_sixty_four_clear_at_the_bottom_and_the_alpha_at_the_top() {
        for alpha in [77u8, 138, 255] {
            let c = ramp_png([29, 28, 28], alpha).unwrap();
            assert_eq!(c.extension, "png");
            let img = image::load_from_memory_with_format(&c.bytes, image::ImageFormat::Png).unwrap().to_rgba8();
            assert_eq!(img.dimensions(), (4, 64), "alpha {alpha}");
            assert!(img.pixels().all(|p| p.0[..3] == [29, 28, 28]), "the colour is the same everywhere: no bleed in a mip");
            let row = |y: u32| -> u8 {
                let a = img.get_pixel(0, y).0[3];
                assert!((0..4).all(|x| img.get_pixel(x, y).0[3] == a), "row {y} is not even");
                a
            };
            // Row 0 is the top of the image (t = 1, the piece's outline), row 63 the bottom (t = 0).
            assert_eq!((row(0), row(63)), (alpha, 0), "alpha {alpha}");
            assert!((1..64).all(|y| row(y) <= row(y - 1)), "alpha {alpha}: monotonic");
            // Linear: the middle is about half.
            assert!((i32::from(row(32)) - i32::from(alpha) / 2).abs() <= 2, "alpha {alpha}: {}", row(32));
        }
    }

    #[test]
    fn the_glass_night_texture_shows_lit_floors() {
        // Laminar's lit windows: neutral to cool white, bodies around sRGB
        // 80-125, ceiling strips; most rooms dark, lit by floor and in runs
        // along a floor.
        let c = glass_lit_png().unwrap();
        assert_eq!(c.extension, "png");
        assert_eq!(glass_lit_png().unwrap().bytes, c.bytes, "deterministic");
        let img = image::load_from_memory_with_format(&c.bytes, image::ImageFormat::Png).unwrap();
        assert_eq!(img.color(), image::ColorType::Rgba8, "alpha: lit rooms cover, the rest is clear");
        let img = img.to_rgba8();
        let n = GLASS_LIT_CELLS;
        assert_eq!(n, 128, "a repeat of 384 m across and 512 m up");
        assert_eq!(img.dimensions(), (2048, 2048));
        let cell = 2048 / n;
        // Every texel is lit and opaque, or black and clear.
        for p in img.pixels() {
            assert!(p.0 == [0, 0, 0, 0] || (p.0[3] == 255 && p.0[..3].iter().any(|&v| v > 0)), "{:?}", p.0);
        }
        // Lit rooms floor by floor from the top, and their body colours.
        let mut lit = vec![false; (n * n) as usize];
        let mut bodies: Vec<[u8; 3]> = Vec::new();
        for cy in 0..n {
            for cx in 0..n {
                let at = |x: u32, y: u32| img.get_pixel(cx * cell + x, cy * cell + y).0;
                // Slab and spandrel (rows 0-5) and mullion (columns 0-1) are
                // clear in every room, lit or dark.
                for y in 0..cell {
                    for x in 0..cell {
                        if y < 6 || x < 2 {
                            assert_eq!(at(x, y), [0, 0, 0, 0], "room ({cx}, {cy}) at ({x}, {y})");
                        }
                    }
                }
                if at(2, 6) == [0, 0, 0, 0] {
                    for (x, y) in (6..cell).flat_map(|y| (2..cell).map(move |x| (x, y))) {
                        assert_eq!(at(x, y), [0, 0, 0, 0], "dark rooms are black and clear: ({cx}, {cy}) at ({x}, {y})");
                    }
                    continue;
                }
                // A lit pane: a ceiling strip in rows 6-7 over the body in 8-15.
                let (strip, body) = (at(2, 6), at(2, 8));
                for (x, y) in (6..cell).flat_map(|y| (2..cell).map(move |x| (x, y))) {
                    assert_eq!(at(x, y), if y < 8 { strip } else { body }, "room ({cx}, {cy}) at ({x}, {y})");
                }
                assert!(strip[..3].iter().zip(&body[..3]).all(|(s, b)| s > b), "strip {strip:?}, body {body:?}");
                lit[(cy * n + cx) as usize] = true;
                bodies.push([body[0], body[1], body[2]]);
            }
        }
        let rooms = (n * n) as f64;
        let share = bodies.len() as f64 / rooms;
        let full = (0..n).filter(|&y| (0..n).all(|x| lit[(y * n + x) as usize])).count();
        // Mean length of the runs of lit rooms along each line `a`.
        let mean_run = |is_lit: &dyn Fn(u32, u32) -> bool| {
            let (mut runs, mut lit_rooms) = (0, 0);
            for a in 0..n {
                for b in 0..n {
                    if is_lit(a, b) {
                        lit_rooms += 1;
                        runs += usize::from(b == 0 || !is_lit(a, b - 1));
                    }
                }
            }
            lit_rooms as f64 / runs as f64
        };
        let along = mean_run(&|floor, bay| lit[(floor * n + bay) as usize]);
        let up = mean_run(&|bay, floor| lit[(floor * n + bay) as usize]);
        println!(
            "glass_lit_png: {} bytes, lit share {share:.4} ({} of {rooms}), {full} fully lit floors, mean lit run {along:.2} along floors, {up:.2} up columns",
            c.bytes.len(),
            bodies.len()
        );
        assert!((0.20..=0.24).contains(&share), "lit share {share}");
        assert!((LIT_ROOM_SHARE - share).abs() <= 0.02, "lit share {share}");
        assert!((4..=10).contains(&full), "{full} fully lit floors");
        assert!(along >= 2.0 && along > up, "runs: {along} along floors, {up} up columns");
        // Body means within Laminar's range, channel by channel.
        let mean = |k: usize| bodies.iter().map(|p| p[k] as f64).sum::<f64>() / bodies.len() as f64;
        for k in 0..3 {
            assert!((80.0..=125.0).contains(&mean(k)), "body channel {k}: {}", mean(k));
        }
        // Three tints (nearest by chromaticity), each on a good share of rooms.
        let tints = [[105.0, 112.0, 120.0], [110.0, 110.0, 105.0], [120.0, 105.0, 85.0]];
        let chroma = |c: [f64; 3]| c.map(|v| v / c.iter().sum::<f64>());
        let tint_of = |b: &[u8; 3]| {
            let b = chroma(b.map(f64::from));
            let dist = |t: [f64; 3]| chroma(t).iter().zip(b).map(|(t, b)| (t - b).powi(2)).sum::<f64>();
            (0..3).min_by(|&i, &j| dist(tints[i]).total_cmp(&dist(tints[j]))).unwrap()
        };
        let mut per_tint = [0usize; 3];
        bodies.iter().for_each(|b| per_tint[tint_of(b)] += 1);
        println!("tints (cool, neutral, warm): {per_tint:?}; body means {:.1} {:.1} {:.1}", mean(0), mean(1), mean(2));
        assert!(per_tint.iter().all(|&k| k * 10 >= bodies.len()), "three tints: {per_tint:?}");
        // Brightness varies from room to room.
        let distinct: std::collections::HashSet<_> = bodies.iter().collect();
        assert!(distinct.len() >= 50, "{} distinct bodies", distinct.len());
    }

    #[test]
    fn textured_glass_glows_where_its_panes_are_and_not_on_its_frames() {
        // OMAA's INI_OMAA_JETWAY_GLASS_ALBD-style glass: panes and dark
        // frames in one texture, which the night texture shares UVs with.
        let texels = [[10u8, 10, 10, 255], [120, 140, 160, 20], [100, 110, 120, 20], [60, 70, 80, 20]];
        let mut png = Vec::new();
        image::RgbaImage::from_raw(2, 2, texels.concat())
            .unwrap()
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let c = glass_glow_png(&png, 256).unwrap();
        let img = image::load_from_memory(&c.bytes).unwrap();
        assert_eq!(img.color(), image::ColorType::Rgb8, "no alpha");
        let img = img.to_rgb8();
        assert_eq!(img.dimensions(), (2, 2));
        let got: Vec<[u8; 3]> = img.pixels().map(|p| p.0).collect();
        assert_eq!(got, vec![[0, 0, 0], [95, 105, 100], [95, 105, 100], [95, 105, 100]]);
    }

    /// A night texture as written: its RGB texels and their Rec. 709 lumas.
    fn night_of(c: &Converted) -> (u32, u32, Vec<[u8; 3]>, Vec<f64>) {
        let img = image::load_from_memory_with_format(&c.bytes, image::ImageFormat::Png).unwrap();
        assert_eq!(img.color(), image::ColorType::Rgb8, "RGB without alpha");
        let img = img.to_rgb8();
        let texels: Vec<[u8; 3]> = img.pixels().map(|p| p.0).collect();
        let lumas = texels
            .iter()
            .map(|p| 0.2126 * p[0] as f64 + 0.7152 * p[1] as f64 + 0.0722 * p[2] as f64)
            .collect();
        (img.width(), img.height(), texels, lumas)
    }

    /// Whether texel `i` of a 16x16 wall is a window: 2x2 texels on a
    /// 4-texel pitch both ways, a quarter of the wall.
    fn in_window(i: usize) -> bool {
        i % 16 % 4 < 2 && i / 16 % 4 < 2
    }

    /// A building: a 16x16 wall of 60 with windows of 220 ([`in_window`]).
    fn wall_with_windows() -> Vec<u8> {
        (0..256).flat_map(|i| if in_window(i) { [220, 220, 220, 255] } else { [60, 60, 60, 255] }).collect()
    }

    /// A `side` x `side` mask lit where `lit(x, y)`.
    fn mask(side: usize, lit: impl Fn(usize, usize) -> bool) -> Vec<bool> {
        (0..side * side).map(|i| lit(i % side, i / side)).collect()
    }

    /// 8x8 squares on a 16-texel pitch both ways, each moved right and down
    /// by `jitter(square)` texels.
    fn squares(jitter: impl Fn(usize) -> (usize, usize)) -> Vec<bool> {
        let mut lit = vec![false; 128 * 128];
        for s in 0..64 {
            let (dx, dy) = jitter(s);
            let (x0, y0) = (s % 8 * 16 + dx, s / 8 * 16 + dy);
            for y in y0..(y0 + 8).min(128) {
                for x in x0..(x0 + 8).min(128) {
                    lit[y * 128 + x] = true;
                }
            }
        }
        lit
    }

    #[test]
    fn a_grid_of_windows_is_window_like_and_blotches_grain_and_streaks_are_not() {
        assert!(window_grid(&squares(|_| (0, 0)), 128, 128), "8x8 squares on a 16 pitch");
        // Each square moved by up to 6 texels each way at random: the
        // projections still repeat at the 16-texel pitch, blurred, so these
        // windows (a facade drawn by hand) still light.
        let jitter = noise(128, 7);
        let jittered = squares(|s| (jitter[2 * s] as usize % 7, jitter[2 * s + 1] as usize % 7));
        assert!(window_grid(&jittered, 128, 128), "squares jittered by up to 6 texels");
        assert!(!window_grid(&mask(128, |x, y| (30..90).contains(&x) && (30..90).contains(&y)), 128, 128), "one blob");
        let specks = noise(128 * 128, 3);
        assert!(!window_grid(&specks.iter().map(|&v| v < 26).collect::<Vec<_>>(), 128, 128), "grain");
        let rows = noise(128, 11);
        assert!(!window_grid(&mask(128, |_, y| rows[y] < 40), 128, 128), "streaks along whole rows");
    }

    #[test]
    fn a_wall_with_a_grid_of_windows_lights_them_and_one_with_a_blotch_glows() {
        let wall = |lit: &[bool]| -> Vec<u8> {
            lit.iter().flat_map(|&l| if l { [220, 220, 220, 255] } else { [60, 60, 60, 255] }).collect()
        };
        let grid = squares(|_| (0, 0));
        let (c, shape) = night_from_day_png(&png_of(128, 128, wall(&grid)), 256, NIGHT_BRIGHTNESS_FACTOR).unwrap();
        assert_eq!(shape, NightShape::Windows);
        assert!(night_of(&c).2.iter().zip(&grid).all(|(p, &l)| l == (*p != [0, 0, 0])), "the windows light");
        let blotch = mask(128, |x, y| x < 64 && y < 64);
        let (_, shape) = night_from_day_png(&png_of(128, 128, wall(&blotch)), 256, NIGHT_BRIGHTNESS_FACTOR).unwrap();
        assert_eq!(shape, NightShape::Glow, "a quarter in one blotch");
    }

    /// A 32x32 night texture lighting `rows` rows from the top at `level`,
    /// the rest black.
    fn night_rows(rows: usize, level: u8) -> Vec<u8> {
        let mut rgba = [level, level, level, 255].repeat(32 * rows);
        rgba.extend([0, 0, 0, 255].repeat(32 * (32 - rows)));
        rgba
    }

    /// The mean of the lumas over [`NIGHT_FLOOR`] and how many there are.
    fn lit_mean(lumas: &[f64]) -> (f64, usize) {
        let lit: Vec<f64> = lumas.iter().copied().filter(|&l| l > NIGHT_FLOOR).collect();
        (lit.iter().sum::<f64>() / lit.len().max(1) as f64, lit.len())
    }

    #[test]
    fn the_night_texture_lights_the_brightest_fifth_of_the_day_texture() {
        // At a brightness of 1.0 the windows light at X-Plane's level (lit
        // parts 23.4 / 0.22 = 106), barely warm; the wall stays black. The
        // fixed 0.7 scales the lit mean to 74.5, lighting the same texels.
        for (brightness, tolerance) in [(1.0, 2.0), (NIGHT_BRIGHTNESS_FACTOR, 1.4)] {
            let (c, shape) = night_from_day_png(&png_of(16, 16, wall_with_windows()), 256, brightness).unwrap();
            assert_eq!(shape, NightShape::Windows);
            let (w, h, texels, lumas) = night_of(&c);
            assert_eq!((w, h), (16, 16));
            for (i, p) in texels.iter().enumerate() {
                assert_eq!(in_window(i), *p != [0, 0, 0], "texel {i}: {p:?}");
            }
            let (mean, lit) = lit_mean(&lumas);
            assert_eq!(lit, 64, "a quarter of the texture");
            assert!((mean - NIGHT_BRIGHTNESS / NIGHT_LIT_SHARE * brightness).abs() < tolerance, "{brightness}: {mean}");
            let [r, _, b] = texels[0];
            assert!(r > b && (r as f64 / b as f64) < 1.25, "warm, not orange: {:?}", texels[0]);
        }
    }

    #[test]
    fn a_flat_day_texture_glows_evenly_at_x_planes_brightness() {
        // No level picks out a fifth of a flat grey: every texel glows in
        // its own colour, the whole image at X-Plane's mean of 23.4 at a
        // brightness of 1.0, and 16.4 at the fixed 0.7.
        for (brightness, tolerance) in [(1.0, 1.0), (NIGHT_BRIGHTNESS_FACTOR, 0.7)] {
            let flat = png_of(16, 16, [100, 100, 100, 255].repeat(256));
            let (c, shape) = night_from_day_png(&flat, 256, brightness).unwrap();
            assert_eq!(shape, NightShape::Glow);
            let (_, _, texels, lumas) = night_of(&c);
            assert!(texels.iter().all(|p| *p == texels[0]), "one colour: {:?}", texels[0]);
            assert!(texels[0][0] > texels[0][2], "warm: {:?}", texels[0]);
            let mean = lumas.iter().sum::<f64>() / lumas.len() as f64;
            assert!((mean - NIGHT_BRIGHTNESS * brightness).abs() < tolerance, "{brightness}: {mean}");
        }
    }

    #[test]
    fn a_glow_keeps_the_walls_colour_stronger_and_a_grey_wall_grey() {
        // A beige wall glows beige, its colour pushed twice as far from its
        // luma, at the same whole-image mean. Scaled plainly (warmed, one
        // factor to the mean) its red would stand only half as far over blue.
        let one_colour = |rgb: [u8; 3]| -> [u8; 3] {
            let (c, shape) =
                night_from_day_png(&png_of(16, 16, [rgb[0], rgb[1], rgb[2], 255].repeat(256)), 256, NIGHT_BRIGHTNESS_FACTOR)
                    .unwrap();
            assert_eq!(shape, NightShape::Glow);
            let (_, _, texels, lumas) = night_of(&c);
            assert!(texels.iter().all(|p| *p == texels[0]), "one colour: {:?}", texels[0]);
            let mean = lumas.iter().sum::<f64>() / lumas.len() as f64;
            assert!((mean - NIGHT_BRIGHTNESS * NIGHT_BRIGHTNESS_FACTOR).abs() < 0.5, "{rgb:?}: {mean}");
            texels[0]
        };
        let beige = [200u8, 180, 150];
        let warm = [NIGHT_WARMTH.sqrt(), 1.0, 1.0 / NIGHT_WARMTH.sqrt()];
        let warmed: [f64; 3] = [0, 1, 2].map(|k| beige[k] as f64 * warm[k]);
        let k = NIGHT_BRIGHTNESS * NIGHT_BRIGHTNESS_FACTOR / luma_of(&warmed);
        let plain = warmed.map(|v| (v * k).round());
        let [r, _, b] = one_colour(beige);
        let (got, was) = (r as f64 - b as f64, plain[0] - plain[2]);
        assert!(got >= 1.6 * was, "red over blue {got} against {was} plainly");
        // Grey by day stays grey (but for the usual slight warmth).
        let [r, g, b] = one_colour([120, 120, 120]);
        assert!(r.abs_diff(g) <= 1 && g.abs_diff(b) <= 1, "{:?}", [r, g, b]);
    }

    #[test]
    fn see_through_texels_never_light_at_night() {
        // The left half of every window is see-through: it stays black and
        // is not among the lit texels whose mean is held at X-Plane's level.
        let mut rgba = wall_with_windows();
        for (i, p) in rgba.chunks_exact_mut(4).enumerate() {
            if i % 16 % 4 == 0 {
                p[3] = 0;
            }
        }
        let (c, shape) = night_from_day_png(&png_of(16, 16, rgba), 256, NIGHT_BRIGHTNESS_FACTOR).unwrap();
        assert_eq!(shape, NightShape::Windows);
        let (_, _, texels, lumas) = night_of(&c);
        for (i, p) in texels.iter().enumerate() {
            assert_eq!(in_window(i) && i % 16 % 4 == 1, *p != [0, 0, 0], "texel {i}: {p:?}");
        }
        let (mean, lit) = lit_mean(&lumas);
        assert_eq!(lit, 32);
        assert!((mean - NIGHT_BRIGHTNESS / NIGHT_LIT_SHARE * NIGHT_BRIGHTNESS_FACTOR).abs() < 1.4, "{mean}");
        // Nothing opaque at all: all black.
        let (c, shape) = night_from_day_png(&png_of(16, 16, [200, 200, 200, 0].repeat(256)), 256, NIGHT_BRIGHTNESS_FACTOR).unwrap();
        assert_eq!(shape, NightShape::Glow);
        assert!(night_of(&c).2.iter().all(|p| *p == [0, 0, 0]));
    }

    /// The mean luma of a written night texture over every texel, black
    /// included.
    fn whole_mean(lumas: &[f64]) -> f64 {
        lumas.iter().sum::<f64>() / lumas.len() as f64
    }

    #[test]
    fn a_night_texture_lighting_most_of_its_surface_is_scaled_uniformly_to_x_planes_mean() {
        // 28 of 32 rows lit at 200, the top 4 of them at 250 (87.5% lit,
        // mean 181): every texel is multiplied by one scalar so the whole
        // image averages X-Plane's 23.4 x 0.7 = 16.38. Nothing lit goes
        // black, black stays black, and the two levels keep their ratio.
        let mut rgba = night_rows(28, 200);
        rgba[..32 * 4 * 4].copy_from_slice(&[250, 250, 250, 255].repeat(32 * 4));
        let png = png_of(32, 32, rgba);
        let (c, dim) = night_lit_png(&png, 256, NIGHT_BRIGHTNESS_FACTOR, [255; 3]).unwrap();
        let dim = dim.unwrap();
        assert!((dim.before - 181.25).abs() < 1e-9, "{dim:?}");
        assert!((dim.after - 16.38).abs() < 1e-9, "{dim:?}");
        let (w, h, texels, lumas) = night_of(&c);
        assert_eq!((w, h), (32, 32));
        assert!((whole_mean(&lumas) - 16.38).abs() < 0.3, "{}", whole_mean(&lumas));
        assert!(texels[..128].iter().all(|p| p[0] > 0 && p[0] == p[1] && p[1] == p[2]), "grey stays grey");
        assert!(texels[..896].iter().all(|p| p[0] > 0), "every lit texel is still lit");
        assert!(texels[896..].iter().all(|p| *p == [0, 0, 0]), "black stays black");
        let ratio = texels[0][0] as f64 / texels[200][0] as f64;
        assert!((ratio - 1.25).abs() < 0.07, "uniform: {ratio}");
        // Brightness 1.0 comes down to the measured 23.4.
        let (_, dim) = night_lit_png(&png, 256, 1.0, [255; 3]).unwrap();
        assert!((dim.unwrap().after - NIGHT_BRIGHTNESS).abs() < 1e-9);
    }

    #[test]
    fn a_dithered_facade_is_dimmed_not_cut() {
        // 28 rows lit with a checkerboard of 150 and 170 (87.5% lit): the
        // old level cut kept one of the two and wrote the other black, a
        // speckle. Now both survive, in their ratio.
        let rgba: Vec<u8> = (0..32 * 32)
            .flat_map(|i| match (i / 32, (i % 32 + i / 32) % 2) {
                (r, _) if r >= 28 => [0, 0, 0, 255],
                (_, 0) => [150, 150, 150, 255],
                _ => [170, 170, 170, 255],
            })
            .collect();
        let (c, dim) = night_lit_png(&png_of(32, 32, rgba), 256, NIGHT_BRIGHTNESS_FACTOR, [255; 3]).unwrap();
        assert!(dim.is_some());
        let (_, _, texels, lumas) = night_of(&c);
        assert!(texels[..32 * 28].iter().all(|p| p[0] > 0), "no lit texel is black");
        let levels: std::collections::BTreeSet<u8> = texels[..32 * 28].iter().map(|p| p[0]).collect();
        assert_eq!(levels.len(), 2, "{levels:?}");
        assert!((whole_mean(&lumas) - 16.38).abs() < 0.3);
    }

    #[test]
    fn a_night_texture_within_x_planes_share_is_left_as_it_is() {
        let png = png_of(32, 32, night_rows(2, 200));
        let (c, dim) = night_lit_png(&png, 256, NIGHT_BRIGHTNESS_FACTOR, [255; 3]).unwrap();
        assert_eq!(dim, None);
        assert_eq!(c.bytes, png, "the plain conversion, which passes the PNG through");
        // Compression noise is not light: black speckled at 3 is unlit.
        let (_, dim) = night_lit_png(&png_of(32, 32, night_rows(32, 3)), 256, NIGHT_BRIGHTNESS_FACTOR, [255; 3]).unwrap();
        assert_eq!(dim, None);
    }

    #[test]
    fn a_night_texture_lit_all_over_is_a_sign_and_is_left_as_it_is() {
        // Lit all over at one level, or with a gradient, or with one level
        // of dither: a sign or a logo, written as it is.
        let gradient: Vec<u8> = (0..32usize)
            .flat_map(|r| {
                let v = (100.0 + 155.0 * r as f64 / 31.0).round() as u8;
                [v, v, v, 255].repeat(32)
            })
            .collect();
        let dither: Vec<u8> =
            (0..32 * 32).flat_map(|i| if i / 32 % 5 == 0 { [201, 201, 201, 255] } else { [200, 200, 200, 255] }).collect();
        for rgba in [night_rows(32, 200), gradient, dither] {
            let png = png_of(32, 32, rgba);
            let (c, dim) = night_lit_png(&png, 256, NIGHT_BRIGHTNESS_FACTOR, [255; 3]).unwrap();
            assert_eq!(dim, None);
            assert_eq!(c.bytes, convert_for_xplane_capped(&png, 256).unwrap().bytes, "the plain conversion");
            assert_eq!(night_dim_scale(&png, [255; 3], NIGHT_BRIGHTNESS_FACTOR).unwrap(), None);
        }
    }

    #[test]
    fn a_night_texture_already_at_or_below_the_mean_is_never_scaled_up() {
        // 87.5% lit at 15: over the share, but its mean (13) is under 16.38.
        let png = png_of(32, 32, night_rows(28, 15));
        let (c, dim) = night_lit_png(&png, 256, NIGHT_BRIGHTNESS_FACTOR, [255; 3]).unwrap();
        assert_eq!(dim, None);
        assert_eq!(c.bytes, png);
    }

    #[test]
    fn the_emissive_factor_multiplies_each_channel_in_the_gamma_convention() {
        // Lit all over (a sign: no dim), so only the factor acts. The 8-bit
        // product stands for the product in linear light, as for a base
        // colour's tint: 200 x 128/255 = 100, 100 x 255/255, 50 x 255/255.
        let rgba = [200, 100, 50, 255].repeat(32 * 32);
        let (c, dim) = night_lit_png(&png_of(32, 32, rgba), 256, NIGHT_BRIGHTNESS_FACTOR, [128, 255, 255]).unwrap();
        assert_eq!(dim, None);
        let (_, _, texels, _) = night_of(&c);
        assert!(texels.iter().all(|p| *p == [100, 100, 50]), "{:?}", texels[0]);
        // All three channels: 200, 100, 50 x 26/255 = 20, 10, 5.
        let rgba = [200, 100, 50, 255].repeat(32 * 32);
        let (c, _) = night_lit_png(&png_of(32, 32, rgba), 256, NIGHT_BRIGHTNESS_FACTOR, [26, 26, 26]).unwrap();
        let (_, _, texels, _) = night_of(&c);
        assert!(texels.iter().all(|p| *p == [20, 10, 5]), "{:?}", texels[0]);
    }

    #[test]
    fn a_night_texture_is_judged_over_the_texels_a_model_uses() {
        // 64 x 64, lit at 200 in its top 42 rows (65.6%, dimmed as a whole),
        // black below: the sign atlas with an unused unlit part.
        let rgba: Vec<u8> =
            (0..64 * 64).flat_map(|i| if i / 64 < 42 { [200, 200, 200, 255] } else { [0, 0, 0, 255] }).collect();
        let png = png_of(64, 64, rgba);
        let probe = night_dim_probe(&png, [255; 3], NIGHT_BRIGHTNESS_FACTOR).unwrap().expect("dimmed as a whole");
        let band = |from: usize, to: usize| {
            let mut c = [0u64; COVER_GRID];
            c[from..to].fill(u64::MAX);
            c
        };
        let b = NIGHT_BRIGHTNESS_FACTOR;
        assert!(!probe.dims_over(b, &band(0, 42)), "the used rows are all lit: a sign");
        assert!(!probe.dims_over(b, &band(0, 43)), "42 of 43 rows lit is over the sign share");
        assert!(probe.dims_over(b, &band(0, 60)), "70% lit: dimmed");
        assert!(!probe.dims_over(b, &band(44, 64)), "nothing lit within the share");
        assert!(probe.dims_over(b, &band(0, 64)), "the whole image, as before");
        assert!(probe.dims_over(b, &[0; COVER_GRID]), "no cover judges the whole image");
        let (covered, whole) = probe.lit_shares(&band(0, 42));
        assert!((covered - 1.0).abs() < 1e-9 && (whole - 42.0 / 64.0).abs() < 1e-9, "{covered} {whole}");
        // A texture the whole-image rule leaves alone has no probe.
        let sign = png_of(64, 64, [200, 200, 200, 255].repeat(64 * 64));
        assert!(night_dim_probe(&sign, [255; 3], b).unwrap().is_none());
    }

    #[test]
    fn a_night_texture_written_undimmed_is_the_texture_times_its_factor() {
        let png = png_of(32, 32, night_rows(28, 200));
        let (c, dim) = night_lit_png_with(&png, 256, NIGHT_BRIGHTNESS_FACTOR, [255; 3], false).unwrap();
        assert_eq!((c.bytes == png, dim), (true, None), "a factor of 1 and no dim: the texture itself");
        let (c, dim) = night_lit_png_with(&png, 256, NIGHT_BRIGHTNESS_FACTOR, [128; 3], false).unwrap();
        let (_, _, texels, _) = night_of(&c);
        assert_eq!((dim, texels[0]), (None, [100, 100, 100]));
        let (_, dim) = night_lit_png_with(&png, 256, NIGHT_BRIGHTNESS_FACTOR, [255; 3], true).unwrap();
        assert!(dim.is_some(), "dimmed when asked to");
    }

    #[test]
    fn a_factor_of_one_is_the_texture_itself() {
        assert!(night_factor_is_identity([255; 3]));
        assert!(night_factor_is_identity([254, 255, 254]), "within 1/255");
        assert!(!night_factor_is_identity([253, 255, 255]));
        let png = png_of(32, 32, night_rows(2, 200));
        for factor in [[255; 3], [254; 3]] {
            let (c, dim) = night_lit_png(&png, 256, NIGHT_BRIGHTNESS_FACTOR, factor).unwrap();
            assert_eq!((c.bytes == png, dim), (true, None));
        }
    }

    #[test]
    fn the_factor_is_applied_before_the_share_and_the_mean_are_judged() {
        // 87.5% lit at 200 is dimmed at factor 1; at a factor of 10/255 it
        // is 8 and lights nothing: within the share, so it is just the
        // factored texture, not dimmed.
        let png = png_of(32, 32, night_rows(28, 200));
        assert!(night_dim_scale(&png, [255; 3], NIGHT_BRIGHTNESS_FACTOR).unwrap().is_some());
        let (c, dim) = night_lit_png(&png, 256, NIGHT_BRIGHTNESS_FACTOR, [10; 3]).unwrap();
        assert_eq!(dim, None);
        let (_, _, texels, _) = night_of(&c);
        assert_eq!(texels[0], [8, 8, 8]);
        assert_eq!(night_dim_scale(&png, [10; 3], NIGHT_BRIGHTNESS_FACTOR).unwrap(), None);
    }

    #[test]
    fn the_planners_256_px_decision_agrees_with_the_full_size_one() {
        // 512 x 512: the top eighth at 250, three quarters at 200, the
        // bottom eighth black. Judged from the 256 px copy and written at
        // full size, it is dimmed by the same scalar (the rows are whole
        // bands, so the scaling loses nothing).
        let rgba: Vec<u8> = (0..512 * 512)
            .flat_map(|i| match i / 512 {
                r if r < 64 => [250, 250, 250, 255],
                r if r < 448 => [200, 200, 200, 255],
                _ => [0, 0, 0, 255],
            })
            .collect();
        let png = png_of(512, 512, rgba);
        let planned = night_dim_scale(&png, [255; 3], NIGHT_BRIGHTNESS_FACTOR).unwrap().unwrap();
        let (_, full) = night_lit_png(&png, 4096, NIGHT_BRIGHTNESS_FACTOR, [255; 3]).unwrap();
        assert!((planned - full.unwrap().scale()).abs() < 0.002, "{planned} {full:?}");
        // And on a texture that is not dimmed.
        let small = png_of(512, 512, [0, 0, 0, 255].repeat(512 * 512));
        assert_eq!(night_dim_scale(&small, [255; 3], NIGHT_BRIGHTNESS_FACTOR).unwrap(), None);
        assert_eq!(night_lit_png(&small, 4096, NIGHT_BRIGHTNESS_FACTOR, [255; 3]).unwrap().1, None);
    }

    #[test]
    fn a_fine_pattern_a_sample_would_miss_lights_exactly_its_bright_texels() {
        // A wall of 40 with texels of 220 in every fourth column, from the
        // second, on every other row: v3.3's sample of every fourth texel
        // saw none of them and lit the whole wall. The exact search lights
        // exactly those.
        let bright = |i: usize| i % 64 % 4 == 1 && i / 64 % 2 == 0;
        let rgba: Vec<u8> =
            (0..64 * 64).flat_map(|i| if bright(i) { [220, 220, 220, 255] } else { [40, 40, 40, 255] }).collect();
        let (c, shape) = night_from_day_png(&png_of(64, 64, rgba), 256, NIGHT_BRIGHTNESS_FACTOR).unwrap();
        assert_eq!(shape, NightShape::Windows);
        let (_, _, texels, lumas) = night_of(&c);
        for (i, p) in texels.iter().enumerate() {
            assert_eq!(bright(i), *p != [0, 0, 0], "texel {i}: {p:?}");
        }
        let (mean, lit) = lit_mean(&lumas);
        assert_eq!(lit, 512, "an eighth of the texture");
        assert!((mean - NIGHT_BRIGHTNESS / NIGHT_LIT_SHARE * NIGHT_BRIGHTNESS_FACTOR).abs() < 1.4, "{mean}");
    }

    #[test]
    fn a_wall_dithered_by_one_level_is_flat_and_glows() {
        // Block compression dithers a flat grey of 160 by one level: a
        // quarter of the texels at 161 is no window, and the wall glows.
        let rgba: Vec<u8> =
            (0..64 * 64).flat_map(|i| if i % 4 == 0 { [161, 161, 161, 255] } else { [160, 160, 160, 255] }).collect();
        let (c, shape) = night_from_day_png(&png_of(64, 64, rgba), 256, NIGHT_BRIGHTNESS_FACTOR).unwrap();
        assert_eq!(shape, NightShape::Glow);
        let (_, _, texels, lumas) = night_of(&c);
        assert!(texels.iter().all(|p| *p == texels[0]), "one colour: {:?}", texels[0]);
        let mean = lumas.iter().sum::<f64>() / lumas.len() as f64;
        assert!((mean - NIGHT_BRIGHTNESS * NIGHT_BRIGHTNESS_FACTOR).abs() < 0.7, "{mean}");
    }

    #[test]
    fn grain_two_levels_above_the_wall_lights_as_windows() {
        // A wall of 144 with a quarter of its texels at 146 (STEALWAZARA's
        // grain): two levels is detail, not dither, and lights as v3.3 lit
        // it (a threshold of 10 left whole towers as dark slabs). The grain
        // is regular here (every other texel both ways), so it is a grid.
        let bright = |i: usize| i % 2 == 0 && i / 64 % 2 == 0;
        let rgba: Vec<u8> =
            (0..64 * 64).flat_map(|i| if bright(i) { [146, 146, 146, 255] } else { [144, 144, 144, 255] }).collect();
        let (c, shape) = night_from_day_png(&png_of(64, 64, rgba), 256, NIGHT_BRIGHTNESS_FACTOR).unwrap();
        assert_eq!(shape, NightShape::Windows);
        let (_, _, texels, lumas) = night_of(&c);
        for (i, p) in texels.iter().enumerate() {
            assert_eq!(bright(i), *p != [0, 0, 0], "texel {i}: {p:?}");
        }
        let (_, lit) = lit_mean(&lumas);
        assert_eq!(lit as f64 / 4096.0, 0.25);
    }

    #[test]
    fn panels_sixteen_levels_above_the_wall_light_as_windows() {
        // The same wall with its quarter at 160: real detail, lit.
        let bright = |i: usize| i % 2 == 0 && i / 64 % 2 == 0;
        let rgba: Vec<u8> =
            (0..64 * 64).flat_map(|i| if bright(i) { [160, 160, 160, 255] } else { [144, 144, 144, 255] }).collect();
        let (c, shape) = night_from_day_png(&png_of(64, 64, rgba), 256, NIGHT_BRIGHTNESS_FACTOR).unwrap();
        assert_eq!(shape, NightShape::Windows);
        let (_, _, texels, lumas) = night_of(&c);
        for (i, p) in texels.iter().enumerate() {
            assert_eq!(bright(i), *p != [0, 0, 0], "texel {i}: {p:?}");
        }
        let (mean, lit) = lit_mean(&lumas);
        assert_eq!(lit as f64 / 4096.0, 0.25);
        assert!((mean - NIGHT_BRIGHTNESS / NIGHT_LIT_SHARE * NIGHT_BRIGHTNESS_FACTOR).abs() < 1.4, "{mean}");
    }

    /// An 8 x 8 PNG with these texels, row by row.
    fn png_8x8(texel: impl Fn(usize) -> [u8; 4]) -> Vec<u8> {
        png_of(8, 8, (0..64).flat_map(texel).collect())
    }

    /// The texels of a converted PNG, row by row.
    fn texels_of(out: &Converted) -> Vec<[u8; 4]> {
        assert_eq!(out.extension, "png");
        let img = image::load_from_memory_with_format(&out.bytes, image::ImageFormat::Png).unwrap().to_rgba8();
        img.pixels().map(|p| p.0).collect()
    }

    /// A 4x4 RGBA image: the top-left 2x2 ink of `ink`, the rest clear and
    /// of `clear`.
    fn quarter_ink(ink: [u8; 3], clear: [u8; 3]) -> Vec<u8> {
        (0..16)
            .flat_map(|i| {
                if i % 4 < 2 && i / 4 < 2 {
                    [ink[0], ink[1], ink[2], 255]
                } else {
                    [clear[0], clear[1], clear[2], 0]
                }
            })
            .collect()
    }

    #[test]
    fn a_clear_corner_takes_the_neighbouring_ink_and_stays_clear() {
        let mut rgba = quarter_ink([250, 250, 250], [189, 189, 189]);
        bleed_clear_texels(&mut rgba, 4, 4);
        for (i, t) in rgba.chunks_exact(4).enumerate() {
            let ink = i % 4 < 2 && i / 4 < 2;
            assert_eq!(t, [250, 250, 250, if ink { 255 } else { 0 }], "texel {i}");
        }
    }

    #[test]
    fn each_clear_texel_takes_the_nearest_ink_and_half_clear_ones_keep_their_colour() {
        // Red ink on the left, blue on the right, a half-clear texel between
        // that is neither ink nor overwritten.
        let mut rgba: Vec<u8> = (0..8)
            .flat_map(|x| match x {
                0 => [255, 0, 0, 255],
                7 => [0, 0, 255, 255],
                3 => [9, 8, 7, 100],
                _ => [1, 1, 1, 0],
            })
            .collect();
        bleed_clear_texels(&mut rgba, 8, 1);
        let t = |x: usize| rgba[x * 4..x * 4 + 4].to_vec();
        assert_eq!([t(1), t(2)], [[255, 0, 0, 0], [255, 0, 0, 0]]);
        assert_eq!(t(3), [9, 8, 7, 100], "alpha 1 to 127 is left alone");
        assert_eq!([t(5), t(6)], [[0, 0, 255, 0], [0, 0, 255, 0]]);
    }

    #[test]
    fn edge_texels_blended_with_the_clear_colour_do_not_colour_the_clear_ones() {
        // White ink (255) with one edge texel of alpha 200 whose colour is a
        // blend with the clear colour: the clear texels take the white, not
        // the blend, while the mostly-opaque test holds.
        let mut rgba: Vec<u8> = (0..8)
            .flat_map(|x| match x {
                0..=3 => [255, 255, 255, 255],
                4 => [200, 200, 200, 200],
                _ => [100, 100, 100, 0],
            })
            .collect();
        bleed_clear_texels(&mut rgba, 8, 1);
        assert_eq!(&rgba[16..20], [200, 200, 200, 200], "the edge texel keeps its colour");
        assert!(rgba[20..].chunks_exact(4).all(|t| t == [255, 255, 255, 0]), "{:?}", &rgba[20..]);
        // A translucent texture (no fully opaque texel) takes its ink at 128+.
        let mut soft: Vec<u8> = (0..8).flat_map(|x| if x < 3 { [10, 20, 30, 200] } else { [9, 9, 9, 0] }).collect();
        bleed_clear_texels(&mut soft, 8, 1);
        assert!(soft[12..].chunks_exact(4).all(|t| t == [10, 20, 30, 0]), "{:?}", &soft[12..]);
    }

    #[test]
    fn ink_texels_within_a_block_of_the_edge_do_not_give_their_colour_when_deeper_ones_exist() {
        // An 8 x 8 opaque block in a 12 x 12 image: white in its core, grey
        // 219 within three texels of the edge (what a BC1 block leaves).
        let (w, h) = (12usize, 12usize);
        let mut rgba: Vec<u8> = (0..w * h).flat_map(|_| [100, 100, 100, 0]).collect();
        for y in 2..10 {
            for x in 2..10 {
                let core = (5..=6).contains(&x) && (5..=6).contains(&y);
                let c = if core { 255 } else { 219 };
                rgba[(y * w + x) * 4..(y * w + x) * 4 + 4].copy_from_slice(&[c, c, c, 255]);
            }
        }
        bleed_clear_texels(&mut rgba, w as u32, h as u32);
        for (i, t) in rgba.chunks_exact(4).enumerate() {
            let (x, y) = (i % w, i / w);
            if (2..10).contains(&x) && (2..10).contains(&y) {
                continue;
            }
            assert_eq!(t, [255, 255, 255, 0], "clear texel {x},{y}");
        }
        // A strip too thin to have a core still bleeds from what it has.
        let mut thin: Vec<u8> = (0..8 * 8).flat_map(|i| if i / 8 == 3 { [219, 219, 219, 255] } else { [1, 1, 1, 0] }).collect();
        bleed_clear_texels(&mut thin, 8, 8);
        assert!(thin.chunks_exact(4).all(|t| t[..3] == [219; 3]));
    }

    #[test]
    fn a_fully_clear_or_fully_ink_image_is_unchanged() {
        let clear: Vec<u8> = (0..16).flat_map(|_| [9, 8, 7, 0]).collect();
        let mut a = clear.clone();
        bleed_clear_texels(&mut a, 4, 4);
        assert_eq!(a, clear);
        let ink: Vec<u8> = (0..16).flat_map(|_| [9, 8, 7, 255]).collect();
        let mut b = ink.clone();
        bleed_clear_texels(&mut b, 4, 4);
        assert_eq!(b, ink);
        // A size that does not match the data is left alone too.
        let mut c = vec![1, 2, 3, 0, 4, 5, 6, 255];
        bleed_clear_texels(&mut c, 3, 3);
        assert_eq!(c, vec![1, 2, 3, 0, 4, 5, 6, 255]);
    }

    #[test]
    fn bleed_skips_images_without_fully_transparent_texels() {
        let mut rgba: Vec<u8> = (0..64)
            .flat_map(|i| [i as u8, 100, 120, if i % 3 == 0 { 128 } else { 255 }])
            .collect();
        let original = rgba.clone();
        bleed_clear_texels(&mut rgba, 8, 8);
        assert_eq!(rgba, original);
    }

    #[test]
    fn the_far_corner_of_a_wide_image_is_reached() {
        // Ink in one corner only: every clear texel gets its colour whatever
        // the sweep order.
        for (ix, iy) in [(0usize, 0usize), (15, 0), (0, 9), (15, 9)] {
            let mut rgba: Vec<u8> = (0..16 * 10).flat_map(|_| [3, 3, 3, 0]).collect();
            rgba[(iy * 16 + ix) * 4..(iy * 16 + ix) * 4 + 4].copy_from_slice(&[200, 100, 50, 255]);
            bleed_clear_texels(&mut rgba, 16, 10);
            assert!(rgba.chunks_exact(4).all(|t| t[..3] == [200, 100, 50]), "ink at {ix},{iy}");
        }
    }

    #[test]
    fn ground_albedo_compensation_inverts_the_measured_xplane_drape_curve() {
        let display = |written: u8| {
            let w = f64::from(written);
            let shown = if w <= 115.0 {
                1.39 * w
            } else {
                256.0 - 96.15 * ((115.0 - w) / 69.2).exp()
            };
            shown.round().clamp(0.0, 255.0) as u8
        };
        for wanted in [40u8, 85, 120, 160, 200, 230] {
            let written = ground_write_channel(wanted);
            assert!(display(written).abs_diff(wanted) <= 1, "wanted {wanted}, wrote {written}, displayed {}", display(written));
        }
    }

    #[test]
    fn ground_conversion_corrects_rgb_but_preserves_alpha() {
        let src = png_8x8(|i| [40 + i as u8, 85, 200, [255, 128, 0, 64][i % 4]]);
        let out = convert_ground_capped(&src, u32::MAX).unwrap();
        let texels = texels_of(&out);
        assert_eq!(texels[0], [ground_write_channel(40), ground_write_channel(85), ground_write_channel(200), 255]);
        assert_eq!(texels[1][3], 128);
        assert_eq!(texels[2][3], 0);
        assert_eq!(texels[3][3], 64);
        assert_eq!(out.extension, "png");
    }

    #[test]
    fn a_faded_ground_copy_keeps_its_brightness_correction() {
        let src = png_8x8(|_| [100, 125, 150, 255]);
        let out = convert_faded_capped(&src, u32::MAX, FadeBase::Ground, 128).unwrap();
        let texels = texels_of(&out);
        assert_eq!(texels[0], [ground_write_channel(100), ground_write_channel(125), ground_write_channel(150), 128]);
    }

    #[test]
    fn a_faded_copy_scales_every_alpha_and_keeps_the_rgb() {
        let src = png_8x8(|i| [(i * 3) as u8, 200 - i as u8, 17, [255, 200, 100, 3, 0][i % 5]]);
        for factor in [32u8, 128, 159, 223] {
            let out = convert_faded_capped(&src, u32::MAX, FadeBase::Plain, factor).unwrap();
            assert_eq!(file_dims(&out.bytes), (8, 8));
            for (i, t) in texels_of(&out).iter().enumerate() {
                let a = [255u32, 200, 100, 3, 0][i % 5];
                let want = [(i * 3) as u8, 200 - i as u8, 17, ((a * u32::from(factor) + 127) / 255) as u8];
                assert_eq!(*t, want, "texel {i} at factor {factor}");
            }
        }
        // 255 changes no alpha.
        let same = convert_faded_capped(&src, u32::MAX, FadeBase::Plain, 255).unwrap();
        assert_eq!(texels_of(&same)[0][3], 255);
    }

    #[test]
    fn a_faded_marking_copy_keeps_its_size_and_its_bled_texels() {
        let big = png_of(8, 8, (0..64).flat_map(|i| if i < 8 { [250, 250, 250, 255] } else { [10, 10, 10, 0] }).collect());
        let out = convert_faded_capped(&big, u32::MAX, FadeBase::Decal, 159).unwrap();
        assert_eq!(file_dims(&out.bytes), (8, 8));
        let texels = texels_of(&out);
        assert!(texels.iter().all(|t| t[..3] == [250; 3]), "the clear texels are bled");
        assert_eq!(texels.iter().map(|t| t[3]).max(), Some(159));
        assert_eq!(texels.iter().filter(|t| t[3] == 0).count(), 56);
    }

    #[test]
    fn a_decal_png_with_alpha_is_bled_and_one_without_is_not() {
        let with = png_of(4, 4, quarter_ink([250; 3], [189; 3]));
        assert!(has_alpha_channel(&with).unwrap());
        assert_eq!(decal_output_extension(&with).unwrap(), "png");
        let out = convert_decal_capped(&with, u32::MAX).unwrap();
        let texels = texels_of(&out);
        assert!(texels.iter().all(|t| t[..3] == [250; 3]));
        assert_eq!(texels.iter().filter(|t| t[3] == 0).count(), 12);
        // Capped, it is shrunk like any other PNG.
        let big = png_of(8, 8, (0..64).flat_map(|i| if i < 8 { [250, 250, 250, 255] } else { [10, 10, 10, 0] }).collect());
        assert_eq!(file_dims(&convert_decal_capped(&big, 4).unwrap().bytes), (4, 4));
        let rgb = image::RgbImage::from_raw(2, 2, vec![5; 12]).unwrap();
        let mut png = Vec::new();
        rgb.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).unwrap();
        assert!(!has_alpha_channel(&png).unwrap());
    }

    #[test]
    fn a_decal_block_texture_with_alpha_goes_out_as_png_with_bled_texels() {
        // BC3, 8x8, whole chain: the top-left block opaque white, the others
        // clear and grey (RGB565 0x8410), the way a glyph's clear texels are
        // stored in another colour.
        let opaque = [255, 255, 0, 0, 0, 0, 0, 0, 0xFF, 0xFF, 0xFF, 0xFF, 0, 0, 0, 0];
        let clear = [0, 0, 0, 0, 0, 0, 0, 0, 0x10, 0x84, 0x10, 0x84, 0, 0, 0, 0];
        let top: Vec<u8> = [opaque, clear, clear, clear].concat();
        let lower: Vec<Vec<u8>> = (0..3).map(|_| opaque.to_vec()).collect();
        let data = ktx2(137, 8, 8, &[vec![top], lower].concat(), 0);
        assert!(has_alpha_channel(&data).unwrap());
        assert_eq!(output_extension(&data).unwrap(), "dds", "the plain route would pass the blocks through");
        assert_eq!(decal_output_extension(&data).unwrap(), "png");
        let out = convert_decal_capped(&data, u32::MAX).unwrap();
        assert_eq!(out.extension, "png");
        let texels = texels_of(&out);
        assert_eq!(texels.len(), 64);
        assert!(texels.iter().all(|t| t[..3] == [255, 255, 255]), "{:?}", texels[63]);
        assert_eq!(texels.iter().filter(|t| t[3] == 0).count(), 48);
        // A block texture without alpha stays what it was.
        let blocks = [0x10, 0x84, 0x10, 0x84, 0, 0, 0, 0].repeat(4);
        let one = vec![0x10, 0x84, 0x10, 0x84, 0, 0, 0, 0];
        let flat = ktx2(131, 8, 8, &[blocks, one.clone(), one.clone(), one], 0);
        assert!(!has_alpha_channel(&flat).unwrap());
        assert_eq!(decal_output_extension(&flat).unwrap(), output_extension(&flat).unwrap());
        assert_eq!(convert_decal_capped(&flat, u32::MAX).unwrap().extension, output_extension(&flat).unwrap());
    }

    #[test]
    fn flat_colour_finds_a_texture_of_one_colour() {
        assert_eq!(flat_colour(&png_8x8(|_| [226, 226, 226, 255])).unwrap(), Some([226, 226, 226]));
        assert_eq!(flat_colour(&png_8x8(|_| [10, 200, 90, 250])).unwrap(), Some([10, 200, 90]));
        // Within 4 levels of the mean, per channel: 222 and 230 around 226
        // are, 221 and 231 are not.
        let near = png_8x8(|i| if i % 2 == 0 { [222, 226, 226, 255] } else { [230, 226, 226, 255] });
        assert_eq!(flat_colour(&near).unwrap(), Some([226, 226, 226]));
        let far = png_8x8(|i| if i % 2 == 0 { [221, 226, 226, 255] } else { [231, 226, 226, 255] });
        assert_eq!(flat_colour(&far).unwrap(), None);
        // Two values far apart (mean 75), and any texel under alpha 250.
        let grain = png_8x8(|i| if i % 2 == 0 { [50, 50, 50, 255] } else { [100, 100, 100, 255] });
        assert_eq!(flat_colour(&grain).unwrap(), None);
        let holed = png_8x8(|i| [226, 226, 226, if i == 63 { 249 } else { 255 }]);
        assert_eq!(flat_colour(&holed).unwrap(), None);
    }

    #[test]
    fn mean_colour_weights_the_colour_by_alpha_and_gives_the_mean_alpha() {
        // Half the texels (200,100,0) at alpha 255, half (0,0,200) at alpha 85: the second pair
        // weighs a third of the first, so the colour is (200 x 255, 100 x 255, 200 x 85) / 340.
        let two = png_8x8(|i| if i % 2 == 0 { [200, 100, 0, 255] } else { [0, 0, 200, 85] });
        assert_eq!(mean_colour(&two).unwrap(), ([150, 75, 50], 170));
        // A clear texel counts for nothing in the colour and everything in the alpha.
        let grime = png_8x8(|i| if i % 2 == 0 { [110, 108, 105, 70] } else { [0, 0, 0, 0] });
        assert_eq!(mean_colour(&grime).unwrap(), ([110, 108, 105], 35));
        // No texel with any alpha: black, alpha 0.
        assert_eq!(mean_colour(&png_8x8(|_| [9, 9, 9, 0])).unwrap(), ([0, 0, 0], 0));
    }

    #[test]
    fn flat_colour_reads_a_block_texture_at_full_size() {
        let blocks = [0x10, 0x84, 0x10, 0x84, 0, 0, 0, 0].repeat(4);
        let data = ktx2(131, 8, 8, &[blocks], 0);
        let want = decode_rgba8(&load(&data).unwrap(), 0).unwrap();
        assert_eq!(flat_colour(&data).unwrap(), Some([want[0], want[1], want[2]]));
        // Noise is not flat.
        let noisy = ktx2(131, 8, 8, &[noise(level_size(PixelFormat::Bc1, 8, 8), 4)], 0);
        assert_eq!(flat_colour(&noisy).unwrap(), None);
    }

    /// A 128 x 128 BC1 texture with a full mip chain down to 4 x 4: `top` is
    /// level 0, every smaller level is `small(blocks)` for its block count.
    fn mip_chain(top: Vec<u8>, small: impl Fn(usize) -> Vec<u8>) -> Vec<u8> {
        let mut levels = vec![top];
        for side in [64u32, 32, 16, 8, 4] {
            levels.push(small(level_size(PixelFormat::Bc1, side, side) / 8));
        }
        ktx2(131, 128, 128, &levels, 0)
    }

    #[test]
    fn flat_colour_judges_the_top_level_not_a_small_mip() {
        // A flat BC1 block (colour 565 0x8410 in both endpoints, every index
        // 0), and the grain of a coloured ground texture.
        let flat = |blocks: usize| [0x10, 0x84, 0x10, 0x84, 0, 0, 0, 0].repeat(blocks);
        let grain = |blocks: usize| noise(blocks * 8, 9);
        // Grained at full size, flat in every smaller level (a grained
        // texture seen from far away): not a flat colour. Reading any level
        // under 128 px (64 px included) would call it flat.
        let grained = mip_chain(noise(level_size(PixelFormat::Bc1, 128, 128), 4), flat);
        assert_eq!(flat_colour(&grained).unwrap(), None);
        // Flat at full size, grained in every smaller level: one colour.
        let top = flat(level_size(PixelFormat::Bc1, 128, 128) / 8);
        let want = decode_rgba8(&load(&mip_chain(top.clone(), grain)).unwrap(), 0).unwrap();
        let plain = mip_chain(top, grain);
        assert_eq!(flat_colour(&plain).unwrap(), Some([want[0], want[1], want[2]]));
    }

    /// The alphas of an alpha-only glass copy of a `w` x `h` PNG with these
    /// source alphas; source RGB must be retained exactly.
    fn copy_alphas(w: u32, h: u32, alphas: &[u8], target_alpha: u8) -> Vec<u8> {
        let rgba = alphas.iter().flat_map(|&a| [200, 150, 100, a]).collect();
        let out = convert_glass_capped(&png_of(w, h, rgba), u32::MAX, target_alpha).unwrap();
        let img = image::load_from_memory_with_format(&out.bytes, image::ImageFormat::Png).unwrap().to_rgba8();
        assert_eq!(img.dimensions(), (w, h));
        assert!(img.pixels().all(|p| p.0[..3] == [200, 150, 100]), "colour kept");
        img.pixels().map(|p| p.0[3]).collect()
    }

    /// The mean of these alphas.
    fn mean_of(alphas: &[u8]) -> f64 {
        alphas.iter().map(|&a| f64::from(a)).sum::<f64>() / alphas.len() as f64
    }

    #[test]
    fn scaled_alpha_keeps_the_textures_pattern_at_the_chosen_mean() {
        // Frankfurt's EDDF_GLASS_FACADES_ALBD: panes at alpha 32-63 and
        // frames darker at 64-150. Each alpha times target / mean (here
        // 102 / 90, no texel near the floor or the cap): the panes stay
        // fainter than the frames, and the mean is the target.
        assert_eq!(copy_alphas(2, 2, &[60, 120, 60, 120], 102), [68, 136, 68, 136]);
    }

    #[test]
    fn scaled_alpha_is_flat_at_full_opacity() {
        // Glass at 100 % is solid and drawn opaque, the custom jetways' glass
        // always (`JETWAY_GLASS_OPACITY` in objects.rs): a pane left
        // translucent let the rear jetway flicker through the front one.
        assert_eq!(copy_alphas(2, 2, &[0, 3, 128, 250], 255), [255; 4]);
    }

    #[test]
    fn uniform_alpha_scales_to_the_flat_value() {
        // A uniform texture comes out exactly as 0.5.0 wrote it
        // (OTHH_TRAIN_GLASS 152 -> 102).
        assert_eq!(copy_alphas(2, 2, &[200; 4], 102), [102; 4]);
    }

    #[test]
    fn scaled_alpha_is_clamped() {
        // Heathrow's British Airways glass: faint panes and a few solid
        // frames. The frames are held at 255, and the panes go higher so
        // the mean is still the target: 14 panes at 10 and 2 frames at 250
        // come out at 80 and 255, mean 101.9 (the factor of the plain mean,
        // 102 / 40, gave panes at 26 and a mean of 55).
        let mut alphas = [10; 16];
        alphas[..2].fill(250);
        let out = copy_alphas(4, 4, &alphas, 102);
        assert_eq!(out[..2], [255, 255]);
        assert!(out[2..].iter().all(|&a| a == 80), "{out:?}");
        assert!((mean_of(&out) - 102.0).abs() <= 0.5, "{}", mean_of(&out));
    }

    #[test]
    fn clear_texels_come_out_at_the_floor() {
        // Every texel at half the target at least, clear ones too, and the
        // mean over all of them is the target.
        assert_eq!(copy_alphas(2, 2, &[0, 80, 0, 80], 102), [51, 153, 51, 153]);
        // A texture clear all over takes the target everywhere, as every
        // glass copy did; one nearly so has its clear texels raised above the
        // floor to make up the mean (7 at the floor and 1 at 255: 76.5).
        assert_eq!(copy_alphas(2, 2, &[0; 4], 102), [102; 4]);
        let out = copy_alphas(4, 2, &[0, 0, 0, 0, 0, 0, 0, 10], 102);
        assert_eq!(out, [80, 80, 80, 80, 80, 80, 80, 255]);
        assert!((mean_of(&out) - 102.0).abs() <= 0.5, "{}", mean_of(&out));
    }

    #[test]
    fn near_clear_texels_count_as_clear() {
        // Alpha 1 and 2 are compression noise in a near-clear texture, which
        // MSFS shows as nothing: a texture at 0 and 2 is clear all over and
        // drawn at the target, not 0 at the floor and 2 scaled to solid
        // specks; 3 is alpha, and gets that (51 and 214 here).
        let mut alphas = [0; 16];
        alphas[11..].fill(2);
        assert_eq!(copy_alphas(4, 4, &alphas, 102), [102; 16]);
        alphas[11..].fill(3);
        let mut specks = [51; 16];
        specks[11..].fill(214);
        assert_eq!(copy_alphas(4, 4, &alphas, 102), specks);
        // Beside real alpha, 1 and 2 are held at the floor as 0 is.
        assert_eq!(copy_alphas(2, 2, &[2, 1, 80, 80], 102), [51, 51, 153, 153]);
    }

    #[test]
    fn faint_texels_are_held_at_half_the_target() {
        // Heathrow's Terminal 5 glass: most texels clear or faint (here 0,
        // 15 and 31, 12 % at most), a quarter solid. X-Plane draws no
        // reflection, so the faint panes come out at the floor (51 at 40 %)
        // rather than all but invisible, the solid ones stay solid, and the
        // mean is the target.
        let alphas = [0, 0, 0, 0, 31, 31, 31, 31, 31, 31, 15, 15, 255, 255, 255, 255];
        let out = copy_alphas(4, 4, &alphas, 102);
        assert_eq!(out[..12], [51; 12]);
        assert_eq!(out[12..], [255; 4]);
        assert_eq!(mean_of(&out), 102.0);
    }

    #[test]
    fn plain_png_conversion_keeps_rgb_and_alpha_unchanged() {
        let rgba = vec![200, 150, 100, 0, 40, 50, 60, 128, 1, 2, 3, 255, 4, 5, 6, 2];
        let out = convert_png_capped(&png_of(2, 2, rgba.clone()), u32::MAX).unwrap();
        let img = image::load_from_memory_with_format(&out.bytes, image::ImageFormat::Png).unwrap().to_rgba8();
        assert_eq!(img.into_raw(), rgba);
    }

    #[test]
    fn see_through_texels_are_found_in_any_level() {
        let bc1 = |c0: u16, c1: u16, indices: u8| [&c0.to_le_bytes()[..], &c1.to_le_bytes(), &[indices; 4]].concat();
        let see_through = |data: &[u8]| has_transparency(data).unwrap();
        // BC1: only index 3 of a three-colour block (colour0 <= colour1) is
        // see-through, whether it goes out as DDS or is decoded to PNG (sides
        // not powers of two).
        assert!(!see_through(&ktx2(133, 4, 4, &[bc1(0xFFFF, 0, 0xFF)], 0)), "four-colour");
        assert!(!see_through(&ktx2(133, 4, 4, &[bc1(0, 0xFFFF, 0xA4)], 0)), "three-colour, no index 3");
        assert!(see_through(&ktx2(133, 4, 4, &[bc1(0, 0xFFFF, 0xFF)], 0)));
        assert!(see_through(&ktx2(133, 12, 12, &[bc1(0, 0xFFFF, 0xFF).repeat(9)], 0)), "decoded");
        assert!(!see_through(&ktx2(133, 12, 12, &[bc1(0, 0xFFFF, 0xA4).repeat(9)], 0)), "decoded, no index 3");
        let bc3 = |alpha: [u8; 8]| ktx2(137, 4, 4, &[with_alpha(PixelFormat::Bc3, 4, alpha)], 0);
        assert!(!see_through(&bc3([255, 255, 0, 0, 0, 0, 0, 0])));
        assert!(see_through(&bc3([64, 64, 0, 0, 0, 0, 0, 0])));
        // One texel of 254, in the second level.
        let mut small = [255u8; 4].repeat(4);
        assert!(!see_through(&ktx2(37, 4, 4, &[[255u8; 4].repeat(16), small.clone()], 0)));
        small[7] = 254;
        assert!(see_through(&ktx2(37, 4, 4, &[[255u8; 4].repeat(16), small], 0)));
        assert!(!see_through(&png_of(2, 1, vec![1, 2, 3, 255, 4, 5, 6, 255])));
        assert!(see_through(&png_of(2, 1, vec![1, 2, 3, 255, 4, 5, 6, 0])));
    }

    fn vflip(rgba: &[u8], w: usize, h: usize) -> Vec<u8> {
        (0..h)
            .rev()
            .flat_map(|y| rgba[y * w * 4..(y + 1) * w * 4].to_vec())
            .collect()
    }

    #[test]
    fn detects_containers() {
        assert_eq!(detect(&KTX2_ID), SourceFormat::Ktx2);
        assert_eq!(detect(b"DDS xxxx"), SourceFormat::Dds);
        assert_eq!(detect(&[0x89, b'P', b'N', b'G', 1]), SourceFormat::Png);
        assert_eq!(detect(b"nope"), SourceFormat::Unknown);
    }

    #[test]
    fn loads_a_bc7_ktx2_like_msfs_ships() {
        let data = ktx2(145, 8, 8, &[noise(64, 1), noise(16, 2)], 0);
        let img = load(&data).unwrap();
        assert_eq!((img.width, img.height, img.format), (8, 8, PixelFormat::Bc7));
        assert_eq!(img.mips.len(), 2);
        assert_eq!(img.mips[1], noise(16, 2));
    }

    #[test]
    fn rejects_supercompressed_and_unknown_formats() {
        let e = load(&ktx2(145, 4, 4, &[noise(16, 1)], 1)).unwrap_err();
        assert!(e.to_string().contains("BasisLZ"), "{e}");
        let e = load(&ktx2(999, 4, 4, &[noise(16, 1)], 0)).unwrap_err();
        assert!(e.to_string().contains("999"), "{e}");
    }

    #[test]
    fn truncated_files_error_instead_of_panicking() {
        let mut data = ktx2(133, 8, 8, &[noise(32, 1)], 0);
        data.truncate(data.len() - 5);
        assert!(load(&data).is_err());
        assert!(load(&data[..30]).is_err());
        assert!(load_dds(b"DDS \x7c\x00\x00\x00short").is_err());
    }

    #[test]
    fn block_flips_match_a_decoded_flip() {
        // For every format the DDS path uses, flipping the blocks must give the
        // same pixels as decoding and flipping the image.
        for (fmt, bb) in [(PixelFormat::Bc1, 8), (PixelFormat::Bc2, 16), (PixelFormat::Bc3, 16)] {
            let (w, h) = (8u32, 12u32);
            let data = noise(2 * 3 * bb, 7 + bb as u32);
            let img = TextureImage {
                width: w,
                height: h,
                format: fmt,
                mips: vec![data.clone()],
            };
            let flipped = TextureImage {
                mips: vec![flip_bc_level(fmt, &data, w, h).unwrap()],
                ..img.clone()
            };
            let expected = vflip(&decode_rgba8(&img, 0).unwrap(), w as usize, h as usize);
            assert_eq!(decode_rgba8(&flipped, 0).unwrap(), expected, "{fmt:?}");
        }
    }

    #[test]
    fn heights_that_are_not_whole_blocks_cannot_be_flipped() {
        assert!(flip_bc_level(PixelFormat::Bc1, &noise(16, 1), 4, 6).is_none());
        assert!(mirror_bc_level(PixelFormat::Bc1, &noise(16, 1), 6, 4).is_none());
        assert!(flip_bc_level(PixelFormat::Bc7, &noise(16, 1), 4, 4).is_none());
    }

    #[test]
    fn bc1_becomes_a_dds_that_reads_back() {
        let data = ktx2(133, 8, 8, &[noise(32, 3), noise(8, 4), noise(8, 5), noise(8, 6)], 0);
        let out = convert_for_xplane(&data).unwrap();
        assert_eq!(out.extension, "dds");
        let back = load_dds(&out.bytes).unwrap();
        assert_eq!((back.width, back.height, back.format), (8, 8, PixelFormat::Bc1));
        // The whole chain, the 2x2 and 1x1 levels included.
        assert_eq!(back.mips.len(), 4);
    }

    #[test]
    fn dds_keeps_the_source_row_order() {
        // X-Plane 12 draws a DDS top row first, as MSFS does, so the blocks go
        // out as they came in: the top row stays the top row.
        for (vk, fmt) in [(131, PixelFormat::Bc1), (135, PixelFormat::Bc2), (137, PixelFormat::Bc3)] {
            let levels: Vec<Vec<u8>> = [(16, 8), (8, 4), (4, 2), (2, 1), (1, 1)]
                .iter()
                .map(|&(w, h)| noise(level_size(fmt, w, h), w * 10 + vk))
                .collect();
            let data = ktx2(vk, 16, 8, &levels, 0);
            let out = convert_for_xplane(&data).unwrap();
            assert_eq!(out.extension, "dds", "{fmt:?}");
            let (src, back) = (load(&data).unwrap(), load_dds(&out.bytes).unwrap());
            assert_eq!(back.mips, src.mips, "{fmt:?}: every level byte for byte");
            assert_eq!(decode_rgba8(&back, 0).unwrap()[..16 * 4], decode_rgba8(&src, 0).unwrap()[..16 * 4], "{fmt:?}");
        }
    }

    #[test]
    fn dds_keeps_the_full_mip_chain_from_the_chosen_level() {
        let sides = [16, 8, 4, 2, 1];
        let levels: Vec<Vec<u8>> = sides.iter().map(|&s| noise(level_size(PixelFormat::Bc3, s, s), s)).collect();
        let data = ktx2(137, 16, 16, &levels, 0);
        let mips = |b: &[u8]| u32::from_le_bytes(b[28..32].try_into().unwrap());
        assert_eq!(mips(&convert_for_xplane(&data).unwrap().bytes), 5, "16 down to 1");
        let small = convert_for_xplane_capped(&data, 8).unwrap().bytes;
        assert_eq!(mips(&small), 4, "8 down to 1");
        assert_eq!(load_dds(&small).unwrap().mips, levels[1..], "from the chosen level on, unchanged");
        // Power-of-two textures shorter than a block are DDS too.
        let short = ktx2(131, 8, 2, &[noise(16, 1), noise(8, 2), noise(8, 3), noise(8, 4)], 0);
        let out = convert_for_xplane(&short).unwrap();
        assert_eq!((out.extension, output_extension(&short).unwrap()), ("dds", "dds"));
        assert_eq!(load_dds(&out.bytes).unwrap().mips.len(), 4);
    }

    #[test]
    fn bc_textures_without_their_whole_mip_chain_become_png() {
        // Dubai's OMDB_EMIRATES_*_EMIS night textures are BC1 with one level,
        // and X-Plane 12 refuses such a DDS. 8x8 BC1, red top block row.
        let (red, blue) = ([0x00, 0xF8, 0, 0, 0, 0, 0, 0], [0x1F, 0x00, 0, 0, 0, 0, 0, 0]);
        let top: Vec<u8> = [red, red, blue, blue].concat();
        let one = ktx2(131, 8, 8, std::slice::from_ref(&top), 0);
        let out = convert_for_xplane(&one).unwrap();
        assert_eq!((out.extension, output_extension(&one).unwrap()), ("png", "png"), "one level");
        let img = image::load_from_memory(&out.bytes).unwrap().to_rgba8();
        assert_eq!(img.dimensions(), (8, 8));
        assert_eq!((img.get_pixel(4, 0).0, img.get_pixel(4, 7).0), ([255, 0, 0, 255], [0, 0, 255, 255]));
        let short = ktx2(131, 8, 8, &[top.clone(), noise(8, 1), noise(8, 2)], 0);
        assert_eq!(output_extension(&short).unwrap(), "png", "3 of 4 levels");
        let full = ktx2(131, 8, 8, &[top, noise(8, 1), noise(8, 2), noise(8, 3)], 0);
        let out = convert_for_xplane(&full).unwrap();
        assert_eq!((out.extension, output_extension(&full).unwrap()), ("dds", "dds"), "the whole chain");
    }

    #[test]
    fn npot_block_pngs_keep_the_top_row_first() {
        // The same orientation as the DDS files: the source's top row at the
        // top of the PNG. 12x12 BC1, red top block row, blue below.
        let (red, blue) = ([0x00, 0xF8, 0, 0, 0, 0, 0, 0], [0x1F, 0x00, 0, 0, 0, 0, 0, 0]);
        let blocks: Vec<u8> = (0..9).flat_map(|i| if i < 3 { red } else { blue }).collect();
        let out = convert_for_xplane(&ktx2(131, 12, 12, &[blocks], 0)).unwrap();
        assert_eq!(out.extension, "png");
        let img = image::load_from_memory(&out.bytes).unwrap().to_rgba8();
        assert_eq!(img.dimensions(), (16, 16));
        assert_eq!(img.get_pixel(8, 0).0, [255, 0, 0, 255], "top");
        assert_eq!(img.get_pixel(8, 15).0, [0, 0, 255, 255], "bottom");
    }

    #[test]
    fn flips_of_converted_dds_are_relative_to_the_file_and_keep_every_level() {
        // A hand-made fix turns the file as it is, every level of it, the
        // ones smaller than a block included.
        for (vk, fmt) in [(131, PixelFormat::Bc1), (135, PixelFormat::Bc2), (137, PixelFormat::Bc3)] {
            let dims = [(8u32, 8u32), (4, 4), (2, 2), (1, 1)];
            let levels: Vec<Vec<u8>> = dims.iter().map(|&(w, h)| noise(level_size(fmt, w, h), w + vk)).collect();
            let dds = convert_for_xplane(&ktx2(vk, 8, 8, &levels, 0)).unwrap().bytes;
            let before = load_dds(&dds).unwrap();
            for (v, h) in [(true, false), (false, true), (true, true)] {
                let after = load_dds(&transform_texture_file(&dds, v, h).unwrap()).unwrap();
                assert_eq!(after.mips.len(), 4, "{fmt:?} {v} {h}");
                for (level, &(w, ht)) in dims.iter().enumerate() {
                    let (w, ht) = (w as usize, ht as usize);
                    let mut want = decode_rgba8(&before, level).unwrap();
                    if v {
                        want = vflip(&want, w, ht);
                    }
                    if h {
                        want = mirrored(&want, w, ht);
                    }
                    assert_eq!(decode_rgba8(&after, level).unwrap(), want, "{fmt:?} {v} {h} level {level}");
                }
            }
        }
    }

    #[test]
    fn bc7_becomes_a_png_of_the_right_size() {
        let data = ktx2(145, 8, 4, &[noise(32, 9)], 0);
        let out = convert_for_xplane(&data).unwrap();
        assert_eq!(out.extension, "png");
        let decoded = image::load_from_memory(&out.bytes).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (8, 4));
    }

    #[test]
    fn png_passes_through() {
        let png = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        assert_eq!(convert_for_xplane(&png).unwrap().bytes, png);
    }

    /// Convert every texture in `MSFS2XP_TEXTURES` and report the split.
    #[test]
    #[ignore]
    fn real_textures_convert() {
        let Ok(dir) = std::env::var("MSFS2XP_TEXTURES") else {
            return;
        };
        let (mut dds, mut png, mut failed) = (0, 0, 0);
        for entry in std::fs::read_dir(&dir).unwrap().filter_map(Result::ok) {
            let p = entry.path();
            if !p.to_string_lossy().to_ascii_lowercase().ends_with(".ktx2") {
                continue;
            }
            match convert_for_xplane(&std::fs::read(&p).unwrap()) {
                Ok(c) if c.extension == "dds" => dds += 1,
                Ok(_) => png += 1,
                Err(e) => {
                    failed += 1;
                    eprintln!("{}: {e}", p.display());
                }
            }
        }
        eprintln!("dds {dds}, png {png}, failed {failed}");
        assert_eq!(failed, 0);
    }
}
