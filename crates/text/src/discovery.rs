//! Which families the system offers.

use cosmic_text::fontdb::Database;

/// The fonts installed on the system.
pub(crate) fn system_database() -> Database {
    let mut database = Database::new();
    database.load_system_fonts();
    database
}

/// Monospace families in the system's order of preference, installed or not.
pub(crate) fn monospace_families() -> Vec<String> {
    let mut families = configured_monospace();
    families.extend(PLATFORM_MONOSPACE.iter().map(ToString::to_string));
    families
}

/// Families with color emoji, best first, installed or not.
pub(crate) const EMOJI_FAMILIES: &[&str] = &[
    "Apple Color Emoji",
    "Segoe UI Emoji",
    "Noto Color Emoji",
    "Twitter Color Emoji",
    "Twemoji",
    "JoyPixels",
];

#[cfg(target_os = "macos")]
const PLATFORM_MONOSPACE: &[&str] = &["Menlo", "Monaco", "Courier New"];

#[cfg(target_os = "windows")]
const PLATFORM_MONOSPACE: &[&str] = &["Cascadia Mono", "Consolas", "Courier New"];

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
const PLATFORM_MONOSPACE: &[&str] = &[
    "DejaVu Sans Mono",
    "Noto Sans Mono",
    "Liberation Mono",
    "FreeMono",
];

#[cfg(not(all(unix, not(target_os = "macos"), not(target_os = "android"))))]
fn configured_monospace() -> Vec<String> {
    Vec::new()
}

/// What fontconfig answers for `monospace`. Asking its own tool is the only way to get the user's
/// rules right: the Rust parser rejects files that use newer syntax, and fontdb reads no rules.
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "android")))]
fn configured_monospace() -> Vec<String> {
    let output = std::process::Command::new("fc-match")
        .args(["--format", "%{family[0]}", "monospace"])
        .stdin(std::process::Stdio::null())
        .output();
    output
        .ok()
        .filter(|output| output.status.success())
        .and_then(|output| String::from_utf8(output.stdout).ok())
        .filter(|family| !family.is_empty())
        .into_iter()
        .collect()
}
