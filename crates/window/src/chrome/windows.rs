#![allow(unsafe_code)]

use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Dwm::{
    DWMWA_CAPTION_COLOR, DWMWA_TEXT_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWINDOWATTRIBUTE,
    DwmSetWindowAttribute,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetSystemMetrics, SM_CXICON, SM_CXSMICON, SYSTEM_METRICS_INDEX,
};
use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use winit::window::Window;

pub(super) fn set_caption(window: &Window, [r, g, b]: [u8; 3], dark: bool) {
    let Ok(handle) = window.window_handle() else {
        return;
    };
    let RawWindowHandle::Win32(handle) = handle.as_raw() else {
        return;
    };
    let hwnd = HWND(handle.hwnd.get() as *mut std::ffi::c_void);
    // COLORREF is 0x00BBGGRR. The flags and both colors are 32-bit Windows scalars.
    let bg = u32::from_le_bytes([r, g, b, 0]);
    let fg = if dark { 0x00ff_ffff } else { 0 };
    set_attribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, u32::from(dark));
    set_attribute(hwnd, DWMWA_CAPTION_COLOR, bg);
    set_attribute(hwnd, DWMWA_TEXT_COLOR, fg);
}

fn set_attribute(hwnd: HWND, attribute: DWMWINDOWATTRIBUTE, value: u32) {
    // SAFETY: Winit owns the live HWND. These DWM attributes copy a four-byte BOOL or COLORREF
    // synchronously; the local value is alive throughout the call.
    let _ = unsafe { DwmSetWindowAttribute(hwnd, attribute, (&raw const value).cast(), 4) };
}

pub(super) fn icon_sides() -> (u32, u32) {
    let side = |index: SYSTEM_METRICS_INDEX, fallback: u32| {
        // SAFETY: GetSystemMetrics only reads a system setting.
        u32::try_from(unsafe { GetSystemMetrics(index) })
            .ok()
            .filter(|&side| side > 0)
            .unwrap_or(fallback)
    };
    (side(SM_CXSMICON, 16), side(SM_CXICON, 32))
}
