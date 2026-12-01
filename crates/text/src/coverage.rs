//! Which installed faces have which characters, for what no configured family covers.

use std::cell::OnceCell;
use std::collections::{HashMap, HashSet};

use cosmic_text::fontdb::{Database, FaceInfo, ID, Stretch, Style, Weight};
use cosmic_text::skrifa::{FontRef, MetadataProvider};

/// One upright regular face of every family, with its characters.
///
/// The characters of a face are read once, when it is first considered: untrusted text must not be
/// able to make every unknown character search the disk.
pub(crate) struct Coverage {
    /// In the system's order of preference, then the others.
    faces: Vec<Covered>,
    /// How many faces the system orders.
    ordered: usize,
}

struct Covered {
    id: ID,
    /// First and last characters of the runs it has, sorted.
    ranges: OnceCell<Vec<(u32, u32)>>,
}

/// Which faces to consider.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Part {
    /// Those the system orders.
    Ordered,
    Others,
}

impl Coverage {
    /// `order` names families, best first.
    pub(crate) fn new(database: &Database, order: &[String]) -> Self {
        let mut ranks = HashMap::new();
        for (rank, family) in order.iter().enumerate() {
            ranks.entry(family.as_str()).or_insert(rank);
        }
        let rank = |face: &FaceInfo| {
            let names = face.families.iter();
            names
                .filter_map(|(name, _)| ranks.get(name.as_str()))
                .min()
                .copied()
                .unwrap_or(usize::MAX)
        };
        let mut faces: Vec<_> = database.faces().collect();
        faces.sort_by_cached_key(|face| {
            (
                rank(face),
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
        Self {
            ordered: faces.partition_point(|face| rank(face) != usize::MAX),
            faces: faces
                .into_iter()
                .map(|face| Covered {
                    id: face.id,
                    ranges: OnceCell::new(),
                })
                .collect(),
        }
    }

    /// The first face that has `ch`, leaving out `skip` faces, and the `skip` that finds the next.
    pub(crate) fn next(
        &self,
        database: &Database,
        part: Part,
        ch: char,
        skip: usize,
    ) -> Option<(ID, usize)> {
        let (ordered, others) = self.faces.split_at(self.ordered);
        let faces = match part {
            Part::Ordered => ordered,
            Part::Others => others,
        };
        let code = u32::from(ch);
        let offset = faces.iter().skip(skip).position(|face| {
            let ranges = face.ranges.get_or_init(|| read(database, face.id));
            let after = ranges.partition_point(|range| range.0 <= code);
            after > 0 && code <= ranges[after - 1].1
        })?;
        let index = skip + offset;
        Some((faces[index].id, index + 1))
    }
}

fn read(database: &Database, id: ID) -> Vec<(u32, u32)> {
    database
        .with_face_data(id, |data, index| {
            let font = FontRef::from_index(data, index).ok()?;
            Some(ranges(font.charmap().mappings().map(|(ch, _)| ch)))
        })
        .flatten()
        .unwrap_or_default()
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
