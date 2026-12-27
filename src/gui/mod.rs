//! The window: msfs2xp.exe started without arguments opens it (see `main`).
//! Convert packages, fix converted textures, and validate, preview or inspect
//! files.

// The window code is built on Windows only; elsewhere the platform-free
// logic is kept for its tests and nothing calls it.
#![cfg_attr(not(windows), allow(dead_code))]

pub mod logic;

#[cfg(windows)]
pub mod app;
#[cfg(windows)]
pub mod theme;

#[cfg(target_os = "macos")]
pub mod macos;
