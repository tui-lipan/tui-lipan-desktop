//! Which families the system offers.

use cosmic_text::fontdb::Database;

/// The fonts installed on the system.
pub(crate) fn system_database() -> Database {
    let mut database = Database::new();
    database.load_system_fonts();
    database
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

/// Monospace families, best first, installed or not.
#[cfg(target_os = "macos")]
pub(crate) const MONOSPACE_FAMILIES: &[&str] = &["Menlo", "Monaco", "Courier New"];

/// Monospace families, best first, installed or not.
#[cfg(target_os = "windows")]
pub(crate) const MONOSPACE_FAMILIES: &[&str] = &["Cascadia Mono", "Consolas", "Courier New"];

/// Monospace families, best first, installed or not.
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
pub(crate) const MONOSPACE_FAMILIES: &[&str] = &[
    "DejaVu Sans Mono",
    "Noto Sans Mono",
    "Liberation Mono",
    "FreeMono",
];

/// The families the system tries after the user's own, in order. Empty where there is no such list.
#[cfg(not(all(unix, not(target_os = "macos"), not(target_os = "android"))))]
pub(crate) fn system_order() -> Vec<String> {
    Vec::new()
}

/// The families fontconfig tries for `monospace`, in order. Empty without fontconfig.
///
/// Asking its own tool is the only way to get the user's rules right: the Rust parser rejects files
/// that use newer syntax, and fontdb reads no rules.
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "android")))]
pub(crate) fn system_order() -> Vec<String> {
    let output = std::process::Command::new("fc-match")
        .args(["--sort", "--format", "%{family[0]}\n", "monospace"])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output();
    let Ok(output) = output else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter(|family| !family.is_empty())
        .map(str::to_string)
        .collect()
}
