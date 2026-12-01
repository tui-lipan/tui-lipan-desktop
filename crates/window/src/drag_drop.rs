use std::path::PathBuf;

use winit::raw_window_handle::{HasDisplayHandle, RawDisplayHandle};
use winit::window::Window;

/// Drag-and-drop capability of the active windowing backend.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DragDropSupport {
    /// The active backend does not deliver drag-and-drop events (for example, winit 0.30 on Wayland).
    Unsupported,
    /// The active backend delivers file hover, cancel and drop events without coordinates or text drops.
    FilesOnly,
}

/// Drag-and-drop lifecycle event delivered for the window.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DragDrop {
    /// One or more files are being hovered over the window.
    HoveredFiles(Vec<PathBuf>),
    /// A hovered drag left the window without dropping.
    Cancelled,
    /// One or more files were dropped onto the window.
    DroppedFiles(Vec<PathBuf>),
}

/// Determines drag-and-drop support from the window's active display backend.
pub(crate) fn detect_support(window: &Window) -> DragDropSupport {
    match window.display_handle().map(|handle| handle.as_raw()) {
        Ok(
            RawDisplayHandle::Xlib(_)
            | RawDisplayHandle::Xcb(_)
            | RawDisplayHandle::AppKit(_)
            | RawDisplayHandle::Windows(_),
        ) => DragDropSupport::FilesOnly,
        // winit 0.30 does not implement Wayland wl_data_device drag-and-drop.
        Ok(_) | Err(_) => DragDropSupport::Unsupported,
    }
}

enum PendingBatch {
    Hovered(Vec<PathBuf>),
    Dropped(Vec<PathBuf>),
}

/// Coalesces per-file `winit` drag-and-drop events within a frame into batched `DragDrop` events.
#[derive(Default)]
pub(crate) struct DragDropBatcher {
    pending: Option<PendingBatch>,
    hover_active: bool,
}

impl DragDropBatcher {
    pub(crate) fn hovered(&mut self, path: PathBuf) -> Option<DragDrop> {
        self.hover_active = true;
        if let Some(PendingBatch::Hovered(paths)) = &mut self.pending {
            paths.push(path);
            None
        } else {
            let flushed = self.flush();
            self.pending = Some(PendingBatch::Hovered(vec![path]));
            flushed
        }
    }

    pub(crate) fn dropped(&mut self, path: PathBuf) -> Option<DragDrop> {
        self.hover_active = false;
        if let Some(PendingBatch::Dropped(paths)) = &mut self.pending {
            paths.push(path);
            None
        } else {
            let flushed = self.flush();
            self.pending = Some(PendingBatch::Dropped(vec![path]));
            flushed
        }
    }

    pub(crate) fn cancelled(&mut self) -> (Option<DragDrop>, Option<DragDrop>) {
        let flushed = self.flush();
        let cancel = if self.hover_active {
            self.hover_active = false;
            Some(DragDrop::Cancelled)
        } else {
            None
        };
        (flushed, cancel)
    }

    pub(crate) fn flush(&mut self) -> Option<DragDrop> {
        match self.pending.take()? {
            PendingBatch::Hovered(paths) => Some(DragDrop::HoveredFiles(paths)),
            PendingBatch::Dropped(paths) => Some(DragDrop::DroppedFiles(paths)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coalesces_multi_file_hover_and_drop_in_order() {
        let mut batcher = DragDropBatcher::default();

        assert_eq!(batcher.hovered(PathBuf::from("/tmp/a.txt")), None);
        assert_eq!(batcher.hovered(PathBuf::from("/tmp/b.txt")), None);
        // Transitioning from hover to drop flushes the hover batch first.
        assert_eq!(
            batcher.dropped(PathBuf::from("/tmp/a.txt")),
            Some(DragDrop::HoveredFiles(vec![
                PathBuf::from("/tmp/a.txt"),
                PathBuf::from("/tmp/b.txt"),
            ]))
        );
        assert_eq!(batcher.dropped(PathBuf::from("/tmp/b.txt")), None);
        assert_eq!(
            batcher.flush(),
            Some(DragDrop::DroppedFiles(vec![
                PathBuf::from("/tmp/a.txt"),
                PathBuf::from("/tmp/b.txt"),
            ]))
        );
        assert_eq!(batcher.flush(), None);
        // A spurious cancel after a completed drop is ignored.
        assert_eq!(batcher.cancelled(), (None, None));
    }

    #[test]
    fn cancel_after_hover_emits_hover_then_cancelled() {
        let mut batcher = DragDropBatcher::default();

        assert_eq!(batcher.hovered(PathBuf::from("/tmp/only.txt")), None);
        assert_eq!(
            batcher.cancelled(),
            (
                Some(DragDrop::HoveredFiles(vec![PathBuf::from("/tmp/only.txt")])),
                Some(DragDrop::Cancelled),
            )
        );
        // Hover state is cleared so a second cancel produces nothing.
        assert_eq!(batcher.cancelled(), (None, None));
    }
}
