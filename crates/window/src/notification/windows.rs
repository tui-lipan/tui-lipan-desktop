#![allow(unsafe_code)]
//! The registration Windows needs before it shows an unpackaged app's toasts.

use windows::Win32::System::Registry::{HKEY_CURRENT_USER, REG_SZ, RegSetKeyValueW};
use windows::core::{HSTRING, w};

/// Register `aumid` for the current user, showing `display_name` on its toasts. Windows accepts the
/// toasts of an AUMID nothing registered and shows none of them.
pub(super) fn register(aumid: &str, display_name: &str) -> windows::core::Result<()> {
    let key = HSTRING::from(format!(r"Software\Classes\AppUserModelId\{aumid}"));
    let value: Vec<u16> = display_name.encode_utf16().chain([0]).collect();
    let size = u32::try_from(value.len() * 2).map_err(|_| windows::core::Error::empty())?;
    // SAFETY: `value` is a NUL-terminated UTF-16 string of `size` bytes that outlives the call,
    // and the key and value names are NUL-terminated wide strings.
    unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            &key,
            w!("DisplayName"),
            REG_SZ.0,
            Some(value.as_ptr().cast()),
            size,
        )
    }
    .ok()
}
