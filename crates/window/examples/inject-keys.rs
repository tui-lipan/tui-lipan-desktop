//! Type a script through a Wayland virtual keyboard that carries a real XKB keymap, so a window
//! receives what a physical keyboard with that layout would send. Used by
//! `scripts/record-key-fixtures` in a headless compositor of its own.
//!
//! ```text
//! inject-keys KEYMAP_FILE SCRIPT_FILE
//! ```
//!
//! Prints `press CODE UNIX_US` for each press, with the time just before it was sent.
//!
//! A script has one step per line: `tap CODE`, `press CODE`, `release CODE` (evdev key codes) or
//! `wait MS`. `#` starts a comment. Shift (42, 54), Control (29, 97), Alt (56), `AltGr` (100 with a
//! level-three layout), Super (125), Caps Lock (58) and Num Lock (69) set the modifier masks of a
//! standard XKB keymap.

#[cfg(all(unix, not(target_os = "macos")))]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    wayland::run()
}

#[cfg(not(all(unix, not(target_os = "macos"))))]
fn main() -> std::io::Result<()> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "inject-keys needs Wayland",
    ))
}

#[cfg(all(unix, not(target_os = "macos")))]
mod wayland {
    use std::io::{Seek, Write};
    use std::os::fd::AsFd;
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    use wayland_client::protocol::{wl_registry, wl_seat};
    use wayland_client::{Connection, Dispatch, QueueHandle, delegate_noop};
    use wayland_protocols_misc::zwp_virtual_keyboard_v1::client::{
        zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1,
        zwp_virtual_keyboard_v1::ZwpVirtualKeyboardV1,
    };

    #[derive(Default)]
    struct State {
        seat: Option<wl_seat::WlSeat>,
        manager: Option<ZwpVirtualKeyboardManagerV1>,
    }

    impl Dispatch<wl_registry::WlRegistry, ()> for State {
        fn event(
            state: &mut Self,
            registry: &wl_registry::WlRegistry,
            event: wl_registry::Event,
            (): &(),
            _: &Connection,
            queue: &QueueHandle<Self>,
        ) {
            if let wl_registry::Event::Global {
                name, interface, ..
            } = event
            {
                match interface.as_str() {
                    "wl_seat" => state.seat = Some(registry.bind(name, 1, queue, ())),
                    "zwp_virtual_keyboard_manager_v1" => {
                        state.manager = Some(registry.bind(name, 1, queue, ()));
                    }
                    _ => {}
                }
            }
        }
    }

    delegate_noop!(State: ignore wl_seat::WlSeat);
    delegate_noop!(State: ZwpVirtualKeyboardManagerV1);
    delegate_noop!(State: ZwpVirtualKeyboardV1);

    const SHIFT: u32 = 1;
    const LOCK: u32 = 2;
    const CONTROL: u32 = 4;
    const ALT: u32 = 8;
    const NUM_LOCK: u32 = 16;
    const SUPER: u32 = 64;
    const LEVEL_THREE: u32 = 128;

    pub(super) fn run() -> Result<(), Box<dyn std::error::Error>> {
        let mut args = std::env::args().skip(1);
        let keymap = std::fs::read(args.next().ok_or("KEYMAP_FILE")?)?;
        let script = std::fs::read_to_string(args.next().ok_or("SCRIPT_FILE")?)?;
        // Right Alt is AltGr where the layout gives it level three.
        let text = String::from_utf8_lossy(&keymap);
        let level_three = text
            .split("key <RALT>")
            .nth(1)
            .and_then(|rest| rest.split("};").next())
            .is_some_and(|ralt| ralt.contains("ISO_Level3_Shift"));

        let connection = Connection::connect_to_env()?;
        let mut queue = connection.new_event_queue();
        let handle = queue.handle();
        connection.display().get_registry(&handle, ());
        let mut state = State::default();
        queue.roundtrip(&mut state)?;
        let seat = state.seat.clone().ok_or("no seat")?;
        let manager = state
            .manager
            .clone()
            .ok_or("the compositor has no virtual keyboards")?;
        let keyboard = manager.create_virtual_keyboard(&seat, &handle, ());

        let mut file = tempfile()?;
        file.write_all(&keymap)?;
        file.write_all(&[0])?;
        file.rewind()?;
        let size = u32::try_from(keymap.len() + 1)?;
        keyboard.keymap(1, file.as_fd(), size);
        queue.roundtrip(&mut state)?;

        let start = Instant::now();
        let time = || u32::try_from(start.elapsed().as_millis()).unwrap_or(u32::MAX);
        let mut depressed = 0;
        let mut locked = 0;
        let mask = |code: u32| match code {
            42 | 54 => SHIFT,
            29 | 97 => CONTROL,
            100 if level_three => LEVEL_THREE,
            56 | 100 => ALT,
            125 => SUPER,
            _ => 0,
        };
        for line in script.lines() {
            let line = line.split('#').next().unwrap_or_default().trim();
            let mut words = line.split_whitespace();
            let (Some(step), Some(value)) = (words.next(), words.next()) else {
                continue;
            };
            let value: u32 = value.parse()?;
            let mut presses = Vec::new();
            let mut send = |code: u32, pressed: bool| {
                if pressed {
                    let now = SystemTime::now().duration_since(UNIX_EPOCH);
                    presses.push((code, now.unwrap_or_default().as_micros()));
                }
                keyboard.key(time(), code, u32::from(pressed));
                if pressed {
                    depressed |= mask(code);
                    locked ^= match code {
                        58 => LOCK,
                        69 => NUM_LOCK,
                        _ => 0,
                    };
                } else {
                    depressed &= !mask(code);
                }
                keyboard.modifiers(depressed, 0, locked, 0);
            };
            match step {
                "tap" => {
                    send(value, true);
                    send(value, false);
                }
                "press" => send(value, true),
                "release" => send(value, false),
                "wait" => {
                    connection.flush()?;
                    std::thread::sleep(Duration::from_millis(u64::from(value)));
                    continue;
                }
                other => return Err(format!("unknown step {other}").into()),
            }
            connection.flush()?;
            for (code, at) in presses {
                writeln!(std::io::stdout().lock(), "press {code} {at}")?;
            }
            // Give the window each key on its own, as a person types.
            std::thread::sleep(Duration::from_millis(30));
        }
        queue.roundtrip(&mut state)?;
        Ok(())
    }

    fn tempfile() -> std::io::Result<std::fs::File> {
        let dir = std::env::var_os("XDG_RUNTIME_DIR").unwrap_or_else(|| "/tmp".into());
        let path = std::path::Path::new(&dir).join(format!("inject-keys-{}", std::process::id()));
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&path)?;
        std::fs::remove_file(&path)?;
        Ok(file)
    }
}
