//! Opening a window at the pointer, on platforms that let an app place its windows.
//!
//! Wayland does not tell an app where the pointer is on screen or let it place windows, and X11
//! leaves placement to the window manager: there the request is ignored.

use winit::dpi::Position;
use winit::event_loop::ActiveEventLoop;

/// A rectangle as `[x, y, width, height]`.
type Rect = [f64; 4];

/// Where a window of `logical_size` opens with its top-left corner at the pointer, moved back
/// onto the pointer's monitor where it would cross its edge.
#[cfg_attr(
    not(any(windows, target_os = "macos")),
    allow(clippy::missing_const_for_fn, unused_variables)
)]
pub(crate) fn at_pointer(event_loop: &ActiveEventLoop, logical_size: [f64; 2]) -> Option<Position> {
    #[cfg(windows)]
    {
        use windows::Win32::Foundation::POINT;
        use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;
        let mut point = POINT::default();
        // SAFETY: writes the cursor position into a local.
        #[allow(unsafe_code)]
        unsafe { GetCursorPos(&raw mut point) }.ok()?;
        // Physical pixels, the space winit's monitors share on Windows.
        let monitors: Vec<(Rect, f64)> = event_loop
            .available_monitors()
            .map(|monitor| {
                let (at, size) = (monitor.position(), monitor.size());
                (
                    [
                        f64::from(at.x),
                        f64::from(at.y),
                        f64::from(size.width),
                        f64::from(size.height),
                    ],
                    monitor.scale_factor(),
                )
            })
            .collect();
        let pointer = [f64::from(point.x), f64::from(point.y)];
        let [x, y] = place(pointer, &monitors, logical_size);
        return Some(winit::dpi::PhysicalPosition::new(x, y).into());
    }
    #[cfg(target_os = "macos")]
    {
        // Points from the bottom-left of the main display; winit places windows in points from
        // its top-left.
        let point = objc2_app_kit::NSEvent::mouseLocation();
        let main = event_loop.primary_monitor()?;
        let main_height = f64::from(main.size().height) / main.scale_factor();
        let monitors: Vec<(Rect, f64)> = event_loop
            .available_monitors()
            .map(|monitor| {
                let scale = monitor.scale_factor();
                let (at, size) = (monitor.position(), monitor.size());
                (
                    [
                        f64::from(at.x) / scale,
                        f64::from(at.y) / scale,
                        f64::from(size.width) / scale,
                        f64::from(size.height) / scale,
                    ],
                    1.0,
                )
            })
            .collect();
        let [x, y] = place([point.x, main_height - point.y], &monitors, logical_size);
        return Some(winit::dpi::LogicalPosition::new(x, y).into());
    }
    #[allow(unreachable_code)]
    None
}

/// The top-left corner for a window of `logical_size` at `pointer`, kept on the monitor under the
/// pointer. Each monitor comes with how many units of the pointer's space a logical pixel takes.
#[cfg_attr(not(any(windows, target_os = "macos", test)), allow(dead_code))]
fn place(pointer: [f64; 2], monitors: &[(Rect, f64)], logical_size: [f64; 2]) -> [f64; 2] {
    let contains = |[x, y, width, height]: Rect| {
        (x..x + width).contains(&pointer[0]) && (y..y + height).contains(&pointer[1])
    };
    let Some(&([x, y, width, height], scale)) = monitors.iter().find(|(rect, _)| contains(*rect))
    else {
        return pointer;
    };
    let size = [logical_size[0] * scale, logical_size[1] * scale];
    // A window wider than the monitor keeps its left edge on it.
    let left = pointer[0].min(x + width - size[0]).max(x);
    let top = pointer[1].min(y + height - size[1]).max(y);
    [left, top]
}

#[cfg(test)]
#[allow(clippy::float_cmp)] // Whole numbers, exact in f64.
mod tests {
    use super::place;

    #[test]
    fn a_window_opens_at_the_pointer_and_stays_on_its_monitor() {
        let monitors = [
            ([0.0, 0.0, 1000.0, 800.0], 1.0),
            ([1000.0, 0.0, 2000.0, 1600.0], 2.0),
        ];
        assert_eq!(
            place([100.0, 50.0], &monitors, [300.0, 200.0]),
            [100.0, 50.0]
        );
        assert_eq!(
            place([900.0, 700.0], &monitors, [300.0, 200.0]),
            [700.0, 600.0],
            "pulled back from the right and bottom edges"
        );
        assert_eq!(
            place([2900.0, 100.0], &monitors, [300.0, 200.0]),
            [2400.0, 100.0],
            "sized by the scale of the monitor it opens on"
        );
        assert_eq!(
            place([100.0, 50.0], &monitors, [3000.0, 200.0]),
            [0.0, 50.0]
        );
    }
}
