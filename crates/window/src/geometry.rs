//! Restore the launch window before its first frame. Keep the last normal bounds in
//! memory so closing a fullscreen or minimized window doesn't replace them.

use std::fs::{self, File};
use std::io::{self, BufReader, Read, Write};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use winit::dpi::{LogicalPosition, LogicalSize, PhysicalPosition, Position};
use winit::event_loop::ActiveEventLoop;
use winit::window::{Window, WindowAttributes};

#[derive(Deserialize, Serialize)]
struct Geometry {
    // All lengths are logical pixels. The display origin identifies the display in
    // winit's physical coordinate space, including monitors to the left of the primary.
    inner: [f64; 2],
    decorations: [f64; 2],
    placement: Option<Placement>,
}

#[derive(Deserialize, Serialize)]
struct Placement {
    display: [i32; 2],
    offset: [f64; 2],
}

/// Optional persistence for the first window only.
pub struct GeometryFile {
    path: PathBuf,
    saved: Option<Geometry>,
    last_normal: Option<Geometry>,
    dirty: bool,
}

impl GeometryFile {
    /// A missing, corrupt or inaccessible file leaves the app's initial size in effect.
    pub fn load(path: PathBuf) -> Self {
        let saved = fs::symlink_metadata(&path)
            .ok()
            .filter(|metadata| metadata.is_file() && metadata.len() <= 4096)
            .and_then(|_| File::open(&path).ok())
            .and_then(|file| serde_json::from_reader(BufReader::new(file.take(4096))).ok())
            .filter(Geometry::valid);
        Self {
            path,
            saved,
            last_normal: None,
            dirty: true,
        }
    }

    /// The caller must disable initial cell fitting when restoring a pixel size.
    pub fn restoring(&self) -> bool {
        self.saved.is_some()
    }

    pub(crate) fn restore(
        &self,
        events: &ActiveEventLoop,
        attributes: WindowAttributes,
    ) -> WindowAttributes {
        let Some(saved) = &self.saved else {
            return attributes;
        };
        let monitor = saved
            .placement
            .as_ref()
            .and_then(|placement| {
                events.available_monitors().find(|monitor| {
                    let origin = monitor.position();
                    [origin.x, origin.y] == placement.display
                })
            })
            .or_else(|| events.primary_monitor())
            .or_else(|| events.available_monitors().next());
        let Some(monitor) = monitor else {
            return attributes.with_inner_size(LogicalSize::new(saved.inner[0], saved.inner[1]));
        };
        let scale = monitor.scale_factor();
        let size = monitor.size().to_logical(scale);
        let (inner, offset) = saved.fit([size.width, size.height]);
        let attributes = attributes.with_inner_size(LogicalSize::new(inner[0], inner[1]));
        #[cfg(all(unix, not(target_os = "macos")))]
        if winit::platform::wayland::ActiveEventLoopExtWayland::is_wayland(events) {
            return attributes;
        }
        let Some([x, y]) = offset else {
            return attributes;
        };
        let origin = monitor.position().to_logical::<f64>(scale);
        let at = LogicalPosition::new(origin.x + x, origin.y + y);
        // On macOS winit expects the content origin in points during creation.
        // On Windows and X11 it expects the frame origin in desktop coordinates.
        let position = if cfg!(target_os = "macos") {
            Position::Logical(LogicalPosition::new(at.x, at.y + saved.decorations[1]))
        } else {
            Position::Physical(at.to_physical(scale))
        };
        attributes.with_position(position)
    }

    pub(crate) fn mark_changed(&mut self) {
        self.dirty = true;
    }

    pub(crate) fn observe_if_changed(&mut self, window: &Window) {
        if !std::mem::take(&mut self.dirty) {
            return;
        }
        let size = window.inner_size();
        if size.width == 0
            || size.height == 0
            || window.fullscreen().is_some()
            || window.is_minimized() == Some(true)
            || window.is_maximized()
        {
            return;
        }
        let scale = window.scale_factor();
        let inner = size.to_logical::<f64>(scale);
        let outer = window.outer_size().to_logical::<f64>(scale);
        let placement =
            if let (Ok(at), Some(monitor)) = (window.outer_position(), window.current_monitor()) {
                let PhysicalPosition { x, y } = monitor.position();
                // On X11 winit only tracks fullscreen requests the app made itself.
                // A window manager can also make the client cover the entire display.
                #[cfg(all(unix, not(target_os = "macos")))]
                if at == monitor.position() && size == monitor.size() {
                    return;
                }
                Some(Placement {
                    display: [x, y],
                    offset: [
                        (f64::from(at.x) - f64::from(x)) / scale,
                        (f64::from(at.y) - f64::from(y)) / scale,
                    ],
                })
            } else {
                None
            };
        self.last_normal = Some(Geometry {
            inner: [inner.width, inner.height],
            decorations: [
                (outer.width - inner.width).max(0.0),
                (outer.height - inner.height).max(0.0),
            ],
            placement,
        });
    }

    // Independent launches may share a path. Replace the whole record in one rename.
    pub(crate) fn save(&self) -> io::Result<()> {
        let Some(geometry) = &self.last_normal else {
            return Ok(());
        };
        let data = serde_json::to_vec(geometry)?;
        let tmp = self
            .path
            .with_added_extension(format!("{}.tmp", std::process::id()));
        let mut file = File::create_new(&tmp)?;
        let written = file.write_all(&data);
        drop(file);
        let result = written.and_then(|()| fs::rename(&tmp, &self.path));
        if result.is_err() {
            let _ = fs::remove_file(tmp);
        }
        result
    }
}

impl Geometry {
    fn valid(&self) -> bool {
        self.inner
            .iter()
            .all(|length| (1.0..=65_536.0).contains(length))
            && self
                .decorations
                .iter()
                .all(|length| (0.0..=1024.0).contains(length))
    }

    fn fit(&self, display: [f64; 2]) -> ([f64; 2], Option<[f64; 2]>) {
        let available: [f64; 2] =
            std::array::from_fn(|i| (display[i] - self.decorations[i]).max(1.0));
        let inner = std::array::from_fn(|i| self.inner[i].min(available[i]));
        let offset = self
            .placement
            .as_ref()
            .map(|p| std::array::from_fn(|i| p.offset[i].clamp(0.0, available[i] - inner[i])));
        (inner, offset)
    }
}

#[cfg(test)]
#[allow(clippy::float_cmp)]
mod tests {
    use super::{Geometry, GeometryFile, Placement};

    #[test]
    fn invalid_geometry_keeps_cell_sizing_and_a_later_close_repairs_it() -> std::io::Result<()> {
        let dir = std::env::temp_dir().join(format!("lipan-geometry-{}", std::process::id()));
        std::fs::create_dir(&dir)?;
        let path = dir.join("window.json");
        std::fs::write(
            &path,
            r#"{"inner":[0,600],"decorations":[0,0],"placement":null}"#,
        )?;
        let mut file = GeometryFile::load(path.clone());
        assert!(!file.restoring());
        file.last_normal = Some(Geometry {
            inner: [801.5, 550.0],
            decorations: [0.0, 0.0],
            placement: None,
        });
        file.save()?;
        let restored = GeometryFile::load(path.clone());
        std::fs::remove_file(path)?;
        std::fs::remove_dir(dir)?;
        assert_eq!(restored.saved.map(|g| g.inner), Some([801.5, 550.0]));
        Ok(())
    }

    #[test]
    fn laptop_screen_fits_the_whole_frame_after_undocking() {
        let saved = Geometry {
            inner: [1800.0, 700.0],
            decorations: [8.0, 32.0],
            placement: Some(Placement {
                display: [-3840, 0],
                offset: [40.0, 300.0],
            }),
        };
        assert_eq!(
            saved.fit([1920.0, 1080.0]),
            ([1800.0, 700.0], Some([40.0, 300.0]))
        );
        assert_eq!(
            saved.fit([1280.0, 800.0]),
            ([1272.0, 700.0], Some([0.0, 68.0]))
        );
    }
}
