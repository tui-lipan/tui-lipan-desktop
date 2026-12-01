//! Which installed faces have which characters, for what no preferred family covers.

use std::collections::HashSet;

use cosmic_text::fontdb::{Database, ID, Stretch, Style, Weight};
use cosmic_text::skrifa::{FontRef, MetadataProvider};

/// One upright regular face of every family, with its characters.
///
/// Reading them takes a moment, so it is done once, when first needed: untrusted text must not be
/// able to make every unknown character search the disk.
pub(crate) struct Coverage {
    faces: Vec<Covered>,
}

struct Covered {
    id: ID,
    /// First and last characters of the runs it has, sorted.
    ranges: Vec<(u32, u32)>,
}

impl Coverage {
    pub(crate) fn read(database: &Database) -> Self {
        let mut faces: Vec<_> = database.faces().collect();
        faces.sort_by_key(|face| {
            (
                !face.monospaced,
                face.style != Style::Normal,
                face.stretch != Stretch::Normal,
                face.weight.0.abs_diff(Weight::NORMAL.0),
                face.id,
            )
        });
        let mut seen = HashSet::new();
        faces.retain(|face| {
            face.families
                .first()
                .is_some_and(|(family, _)| seen.insert(family.clone()))
        });
        let faces = faces
            .into_iter()
            .filter_map(|face| {
                let ranges = database
                    .with_face_data(face.id, |data, index| {
                        let font = FontRef::from_index(data, index).ok()?;
                        Some(ranges(font.charmap().mappings().map(|(ch, _)| ch)))
                    })
                    .flatten()?;
                Some(Covered {
                    id: face.id,
                    ranges,
                })
            })
            .collect();
        Self { faces }
    }

    /// The faces that have `ch`, best first.
    pub(crate) fn faces(&self, ch: char) -> impl Iterator<Item = ID> {
        let code = u32::from(ch);
        self.faces
            .iter()
            .filter(move |face| {
                let after = face.ranges.partition_point(|range| range.0 <= code);
                after > 0 && code <= face.ranges[after - 1].1
            })
            .map(|face| face.id)
    }
}

fn ranges(codes: impl Iterator<Item = u32>) -> Vec<(u32, u32)> {
    let mut codes: Vec<u32> = codes.collect();
    codes.sort_unstable();
    let mut ranges: Vec<(u32, u32)> = Vec::new();
    for code in codes {
        match ranges.last_mut() {
            Some((_, last)) if code <= last.saturating_add(1) => *last = code,
            _ => ranges.push((code, code)),
        }
    }
    ranges
}
