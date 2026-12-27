//! The window carries its own manifest, asking for Common Controls 6 (see
//! build.rs): without it the window is drawn with unthemed classic controls.
// build.rs embeds the manifest on the GNU target only; MSVC's linker handles manifests itself.
#![cfg(all(windows, target_env = "gnu"))]

/// The bytes of a PE file's `.rsrc` section, found through its section
/// table.
fn rsrc(exe: &[u8]) -> &[u8] {
    let u16_at = |o: usize| u16::from_le_bytes([exe[o], exe[o + 1]]) as usize;
    let u32_at = |o: usize| u32::from_le_bytes([exe[o], exe[o + 1], exe[o + 2], exe[o + 3]]) as usize;
    let pe = u32_at(0x3c);
    assert_eq!(&exe[pe..pe + 4], b"PE\0\0", "not a PE file");
    let (sections, optional) = (u16_at(pe + 6), u16_at(pe + 20));
    let table = pe + 24 + optional;
    (0..sections)
        .map(|i| table + 40 * i)
        .find(|&s| &exe[s..s + 8] == b".rsrc\0\0\0")
        .map(|s| {
            // SizeOfRawData and PointerToRawData.
            let (size, at) = (u32_at(s + 16), u32_at(s + 20));
            &exe[at..at + size]
        })
        .expect("no .rsrc section: the window carries no manifest")
}

#[test]
fn the_window_asks_for_common_controls_6() {
    let exe = std::fs::read(env!("CARGO_BIN_EXE_msfs2xp")).unwrap();
    let text = String::from_utf8_lossy(rsrc(&exe));
    // The manifest's text, without the resource directory before it and
    // the padding after it, for the messages.
    let xml = text.find("<?xml").map_or(&text[..], |i| &text[i..]).trim_end_matches('\0');
    assert_eq!(text.matches("manifestVersion").count(), 1, "one manifest: {xml}");
    assert!(text.contains("Microsoft.Windows.Common-Controls"), "{xml}");
    assert!(text.contains(r#"level="asInvoker""#), "{xml}");
}
