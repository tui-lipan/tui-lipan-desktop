use tui_lipan::host::ActivationToken;
use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use winit::window::Window;
use x11rb::connection::Connection;
use x11rb::protocol::xproto::{
    AtomEnum, ClientMessageEvent, ConnectionExt, CreateWindowAux, EventMask, PropMode, WindowClass,
};
use x11rb::wrapper::ConnectionExt as _;

x11rb::atom_manager! {
    Atoms: AtomsCookie {
        active_window: b"_NET_ACTIVE_WINDOW".as_slice(),
        startup_id: b"_NET_STARTUP_ID".as_slice(),
        info: b"_NET_STARTUP_INFO".as_slice(),
        begin: b"_NET_STARTUP_INFO_BEGIN".as_slice(),
    }
}

pub(super) fn activate(window: &Window, token: ActivationToken, focus: bool) -> bool {
    let Some(timestamp) = startup_timestamp(token.as_str()) else {
        return false;
    };
    let Ok(handle) = window.window_handle() else {
        return false;
    };
    let id = match handle.as_raw() {
        RawWindowHandle::Xlib(handle) => u32::try_from(handle.window).ok(),
        RawWindowHandle::Xcb(handle) => Some(handle.window.get()),
        _ => None,
    };
    let Some(id) = id else {
        return false;
    };
    if focus {
        window.set_minimized(false);
    }
    std::thread::Builder::new()
        .name("x11-activation".into())
        .spawn(move || {
            let _ = send_activation(id, token.as_str(), timestamp, focus);
        })
        .is_ok()
}

fn startup_timestamp(token: &str) -> Option<u32> {
    let (id, timestamp) = token.rsplit_once("_TIME")?;
    let timestamp = timestamp.parse().ok()?;
    (!id.is_empty() && timestamp != x11rb::CURRENT_TIME).then_some(timestamp)
}

fn send_activation(
    window: u32,
    token: &str,
    timestamp: u32,
    focus: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    let (conn, _) = x11rb::connect(None)?;
    let atoms = Atoms::new(&conn)?.reply()?;
    let root = conn.get_geometry(window)?.reply()?.root;
    conn.change_property8(
        PropMode::REPLACE,
        window,
        atoms.startup_id,
        AtomEnum::STRING,
        token.as_bytes(),
    )?;
    if focus {
        conn.send_event(
            false,
            root,
            EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
            ClientMessageEvent::new(32, window, atoms.active_window, [1, timestamp, 0, 0, 0]),
        )?;
    }

    // Startup-notification messages use an independent sender ID to identify the chunks.
    let sender = conn.generate_id()?;
    conn.create_window(
        0,
        sender,
        root,
        0,
        0,
        1,
        1,
        0,
        WindowClass::INPUT_ONLY,
        0,
        &CreateWindowAux::new(),
    )?;
    let quoted = token.replace('\\', "\\\\").replace('"', "\\\"");
    let completed = format!("remove: ID=\"{quoted}\"\0");
    let mut kind = atoms.begin;
    for chunk in completed.as_bytes().chunks(20) {
        let mut bytes = [0; 20];
        bytes[..chunk.len()].copy_from_slice(chunk);
        conn.send_event(
            false,
            root,
            EventMask::PROPERTY_CHANGE,
            ClientMessageEvent::new(8, sender, kind, bytes),
        )?;
        kind = atoms.info;
    }
    conn.destroy_window(sender)?;
    conn.get_input_focus()?.reply()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::startup_timestamp;

    #[test]
    fn uses_the_timestamp_of_an_x11_startup_id() {
        assert_eq!(startup_timestamp("rozi-launch_TIME123456"), Some(123_456));
        assert_eq!(startup_timestamp("opaque-wayland-token"), None);
        assert_eq!(startup_timestamp("rozi-launch_TIME0"), None);
    }
}
