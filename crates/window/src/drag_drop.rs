//! Files that winit drops one at a time (on X11, where no native drag-and-drop backend runs yet).

use std::path::PathBuf;

/// The files of a drop that winit reports one event each, until the next input takes them.
#[derive(Default)]
pub(crate) struct DroppedFiles(Vec<PathBuf>);

impl DroppedFiles {
    pub(crate) fn push(&mut self, path: PathBuf) {
        self.0.push(path);
    }

    /// The files gathered since the last call, if any.
    pub(crate) fn take(&mut self) -> Option<Vec<PathBuf>> {
        (!self.0.is_empty()).then(|| std::mem::take(&mut self.0))
    }
}
