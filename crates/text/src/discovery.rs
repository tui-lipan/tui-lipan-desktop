//! Which families the system offers.

use std::sync::{Arc, RwLock};

use cosmic_text::fontdb::Database;

/// The installed fonts shared by a desktop renderer and its application's font picker.
///
/// Clones share discovery. Refresh before listing fonts to include recent installations.
#[derive(Clone, Debug)]
pub struct SystemFonts(Arc<RwLock<Arc<Database>>>);

/// An immutable view of the installed fonts at one point in time.
///
/// Snapshots compare equal when they come from the same discovery pass.
#[derive(Clone, Debug)]
pub struct SystemFontSnapshot(pub(crate) Arc<Database>);

impl PartialEq for SystemFontSnapshot {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for SystemFontSnapshot {}

impl SystemFonts {
    /// Discover installed fonts.
    pub fn discover() -> Self {
        Self(Arc::new(RwLock::new(Arc::new(system_database()))))
    }

    /// Rescan installed fonts and return monospace families with basic Latin letters and digits.
    /// Existing renderers keep their current faces until their font is reapplied.
    pub fn refresh_monospace_families(&self) -> Vec<String> {
        self.refresh(system_database())
    }

    fn refresh(&self, database: Database) -> Vec<String> {
        let families = monospace_families(&database);
        *self
            .0
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Arc::new(database);
        families
    }

    /// Capture the current discovery so it remains available after a subsequent refresh.
    pub fn snapshot(&self) -> SystemFontSnapshot {
        SystemFontSnapshot(Arc::clone(
            &self
                .0
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        ))
    }
}

pub(crate) fn system_database() -> Database {
    let mut database = Database::new();
    database.load_system_fonts();
    database
}

fn monospace_families(database: &Database) -> Vec<String> {
    let mut families = database
        .faces()
        .filter(|face| face.monospaced)
        .filter(|face| {
            // Fixed-pitch metadata alone also admits emoji and symbol-only fonts.
            database.with_face_data(face.id, |bytes, index| {
                swash::FontRef::from_index(bytes, index as usize).is_some_and(|font| {
                    let charmap = font.charmap();
                    ['A', 'a', '0'].into_iter().all(|ch| charmap.map(ch) != 0)
                })
            }) == Some(true)
        })
        .filter_map(|face| face.families.first().map(|(name, _)| name.clone()))
        .collect::<Vec<_>>();
    families.sort_by_cached_key(|name| name.to_lowercase());
    families.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{FontConfig, Fonts, ScaleFactor};

    #[test]
    fn newly_discovered_monospace_family_can_be_rendered() -> Result<(), crate::FontError> {
        let mut initial = Database::new();
        initial.load_font_data(include_bytes!("../tests/fonts/NotoSansCJK.otf").to_vec());
        let catalog = SystemFonts(Arc::new(RwLock::new(Arc::new(initial.clone()))));
        let renderer_catalog = catalog.clone();
        let startup_snapshot = catalog.snapshot();
        let config = FontConfig {
            families: vec!["Noto Sans CJK JP".into(), "JetBrains Mono".into()],
            ..FontConfig::default()
        };
        let mut discovered = initial;
        discovered
            .load_font_data(include_bytes!("../tests/fonts/JetBrainsMono-Regular.ttf").to_vec());
        discovered.load_font_data(include_bytes!("../tests/fonts/Icons.ttf").to_vec());

        let offered = catalog.refresh(discovered);
        let fresh = Fonts::with_system_fonts(config.clone(), ScaleFactor(1.0), &renderer_catalog)?;
        let original =
            Fonts::with_system_font_snapshot(config, ScaleFactor(1.5), &startup_snapshot)?;

        assert_eq!(offered, ["JetBrains Mono"]);
        assert!(fresh.missing_families().is_empty());
        assert_eq!(original.missing_families(), ["JetBrains Mono"]);
        Ok(())
    }
}
