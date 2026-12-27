//! Embeds the window's manifest (`src/gui/msfs2xp.manifest`)
//! in msfs2xp.exe (the command line and the window are one program), built
//! with the GNU toolchain; other toolchains keep the linker's default.
//!
//! The window needs Common Controls 6 for themed controls. native-windows-gui
//! asks for them at run time by making a manifest the process default, which
//! fails once the exe carries a manifest of its own, and MinGW's gcc links
//! one into every exe when `default-manifest.o` is installed (MSYS2's
//! `mingw-w64-x86_64-windows-default-manifest`): the window then opened with
//! unthemed classic controls. So the window carries a manifest that is that
//! default one plus the Common Controls dependency; GNU ld keeps it and drops
//! the default one.
//!
//! The manifest is compiled with `windres` (MinGW's, beside its gcc). The
//! `embed-manifest` crate would need no tool, but it links its object into
//! every binary of the package (`cargo:rustc-link-arg-bins`). Without
//! `windres` the window is built without the manifest, with a warning.

use std::path::PathBuf;
use std::process::Command;

const MANIFEST: &str = "src/gui/msfs2xp.manifest";

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed={MANIFEST}");
    let windows = std::env::var_os("CARGO_CFG_WINDOWS").is_some();
    let gnu = std::env::var("CARGO_CFG_TARGET_ENV").is_ok_and(|e| e == "gnu");
    if !(windows && gnu) {
        return;
    }
    let (Some(out), Some(root)) = (std::env::var_os("OUT_DIR"), std::env::var_os("CARGO_MANIFEST_DIR")) else {
        return;
    };
    let out = PathBuf::from(out);
    let manifest = PathBuf::from(root).join(MANIFEST);
    // Resource 1 of type 24 (RT_MANIFEST), the one Windows reads for an exe.
    let rc = out.join("msfs2xp.rc");
    let line = format!("1 24 \"{}\"\n", manifest.display().to_string().replace('\\', "/"));
    if let Err(e) = std::fs::write(&rc, line) {
        println!("cargo:warning=could not write {}: {e}; msfs2xp.exe is built without its manifest", rc.display());
        return;
    }
    let object = out.join("msfs2xp-manifest.o");
    let made = Command::new("windres")
        .arg("--input")
        .arg(&rc)
        .arg("--output")
        .arg(&object)
        .arg("--output-format=coff")
        .status();
    match made {
        Ok(status) if status.success() => println!("cargo:rustc-link-arg-bin=msfs2xp={}", object.display()),
        Ok(status) => println!("cargo:warning=windres failed ({status}); msfs2xp.exe is built without its manifest"),
        Err(e) => println!("cargo:warning=windres not found ({e}); msfs2xp.exe is built without its manifest"),
    }
}
