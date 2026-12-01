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

/// What fontconfig replaces `monospace` with.
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "android")))]
fn configured_monospace() -> Vec<String> {
    use std::path::PathBuf;

    use fontconfig_parser::FontConfig;

    let file = std::env::var_os("FONTCONFIG_FILE")
        .map_or_else(|| PathBuf::from("/etc/fonts/fonts.conf"), PathBuf::from);
    let mut config = FontConfig::default();
    if config.merge_config(&file).is_err() {
        return Vec::new();
    }
    let mut families = Vec::new();
    for rule in &config.matches {
        families.extend(monospace_edits(rule));
    }
    for alias in config.aliases {
        if alias.alias == "monospace" {
            families.extend(alias.prefer);
            families.extend(alias.accept);
        }
    }
    families
}

/// The families a match rule puts in front of `monospace`, when that is all it tests for.
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "android")))]
fn monospace_edits(rule: &fontconfig_parser::Match) -> Vec<String> {
    use fontconfig_parser::{EditMode, Expression, Property, TestCompare, Value};

    fn family(property: &Property) -> Option<&str> {
        match property {
            Property::Family(Expression::Simple(Value::String(name))) => Some(name),
            _ => None,
        }
    }

    let [test] = rule.tests.as_slice() else {
        return Vec::new();
    };
    if test.compare != TestCompare::Eq || family(&test.value) != Some("monospace") {
        return Vec::new();
    }
    rule.edits
        .iter()
        .filter(|edit| {
            matches!(
                edit.mode,
                EditMode::Assign
                    | EditMode::AssignReplace
                    | EditMode::Prepend
                    | EditMode::PrependFirst
            )
        })
        .filter_map(|edit| family(&edit.value).map(str::to_string))
        .collect()
}
