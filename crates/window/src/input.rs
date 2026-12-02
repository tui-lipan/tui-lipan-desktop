use tui_lipan::core::event::{
    AltSide, KeyCode, KeyEvent, KeyMods, MouseButton, MouseEvent, MouseKind,
};
use tui_lipan::host::{
    HostKey, HostKeyCode, HostModifiers, HostSemanticAction, KeyEventKind, ModifierKey,
};
use winit::dpi::PhysicalPosition;
use winit::event::{
    ElementState, KeyEvent as WinitKey, Modifiers, MouseButton as WinitButton, MouseScrollDelta,
};
use winit::keyboard::{
    Key, KeyCode as PhysicalCode, KeyLocation, ModifiersKeyState, NamedKey, PhysicalKey,
};

use crate::clipboard::ClipboardEvent;
use crate::drag_drop::DragDrop;
use crate::notification::NotificationEvent;
use crate::services::ColorScheme;
use crate::url::UrlEvent;

/// A platform key translated for `tui-lipan`'s host API.
#[derive(Clone, Debug)]
pub struct NativeKey {
    pub platform: WinitKey,
    pub modifiers: Modifiers,
    pub lipan: Option<KeyEvent>,
    pub host: HostKey,
    /// Multi-scalar text committed by a key press or repeat that does not fit in one `char`.
    pub text: Option<String>,
}

/// A scroll movement in the units reported by the platform. Positive y scrolls up.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ScrollDelta {
    Lines { x: f32, y: f32 },
    Pixels { x: f64, y: f64 },
}

impl From<MouseScrollDelta> for ScrollDelta {
    fn from(delta: MouseScrollDelta) -> Self {
        match delta {
            MouseScrollDelta::LineDelta(x, y) => Self::Lines { x, y },
            MouseScrollDelta::PixelDelta(position) => Self::Pixels {
                x: position.x,
                y: position.y,
            },
        }
    }
}

/// A pointer location in physical pixels relative to the window's content origin.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pointer {
    pub x: f64,
    pub y: f64,
}

impl From<PhysicalPosition<f64>> for Pointer {
    fn from(position: PhysicalPosition<f64>) -> Self {
        Self {
            x: position.x,
            y: position.y,
        }
    }
}

/// A pointer's grid cell and physical pixel offset within that cell.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CellPointer {
    pub column: u16,
    pub row: u16,
    pub offset: Pointer,
}

impl Pointer {
    /// Returns the cell under the pointer. The unused pixels outside the grid have no cell.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    pub fn cell(self, cell_pixels: [u32; 2], grid: [u16; 2]) -> Option<CellPointer> {
        let [width, height] = cell_pixels.map(f64::from);
        let x = (self.x / width).floor();
        let y = (self.y / height).floor();
        if !(0.0..f64::from(grid[0])).contains(&x) || !(0.0..f64::from(grid[1])).contains(&y) {
            return None;
        }
        Some(CellPointer {
            column: x as u16,
            row: y as u16,
            offset: Self {
                x: self.x - x * width,
                y: self.y - y * height,
            },
        })
    }

    pub fn event(
        self,
        cell_pixels: [u32; 2],
        grid: [u16; 2],
        kind: MouseKind,
        mods: KeyMods,
    ) -> Option<MouseEvent> {
        let cell = self.cell(cell_pixels, grid)?;
        Some(MouseEvent {
            x: cell.column,
            y: cell.row,
            kind,
            mods,
        })
    }
}

/// Input in delivery order. Resize and scale are delivered through the window viewport.
#[derive(Clone, Debug)]
pub enum Input {
    Key(NativeKey),
    /// Text committed by an input method.
    TextCommit(String),
    Pointer {
        /// Position may be absent if a button is released after the pointer leaves.
        position: Option<Pointer>,
        kind: MouseKind,
        mods: KeyMods,
    },
    PointerLeft,
    Scroll {
        position: Pointer,
        delta: ScrollDelta,
        mods: KeyMods,
    },
    Focused(bool),
    ColorSchemeChanged(Option<ColorScheme>),
    Clipboard(ClipboardEvent),
    DragDrop(DragDrop),
    UrlOpened(UrlEvent),
    Notification(NotificationEvent),
    SemanticAction(HostSemanticAction),
    CloseRequested,
}

#[derive(Default)]
pub(crate) struct InputTranslator {
    modifiers: Modifiers,
    left_alt: bool,
    right_alt: bool,
    position: Option<Pointer>,
    // Most recently pressed first when choosing a drag button.
    buttons: Vec<MouseButton>,
}

impl InputTranslator {
    pub(crate) fn modifiers_changed(&mut self, modifiers: Modifiers) {
        self.modifiers = modifiers;
        if !modifiers.state().alt_key() {
            self.left_alt = false;
            self.right_alt = false;
        }
    }

    fn mods(&self) -> KeyMods {
        let state = self.modifiers.state();
        let pressed = |side| side == ModifiersKeyState::Pressed;
        let alt_side = match (
            self.left_alt || pressed(self.modifiers.lalt_state()),
            self.right_alt || pressed(self.modifiers.ralt_state()),
        ) {
            (true, false) => AltSide::Left,
            (false, true) => AltSide::Right,
            (true, true) => AltSide::Both,
            (false, false) => AltSide::Unknown,
        };
        KeyMods {
            ctrl: state.control_key(),
            alt: state.alt_key(),
            alt_side: if state.alt_key() {
                alt_side
            } else {
                AltSide::Unknown
            },
            shift: state.shift_key(),
            super_key: state.super_key(),
        }
    }

    pub(crate) fn key(&mut self, platform: WinitKey) -> Input {
        let held = platform.state.is_pressed();
        match platform.physical_key {
            PhysicalKey::Code(PhysicalCode::AltLeft) => self.left_alt = held,
            PhysicalKey::Code(PhysicalCode::AltRight) => self.right_alt = held,
            _ => {}
        }
        let mods = self.mods();
        let lipan = translate_key(&platform.logical_key.as_ref(), mods);
        let (host, text) = translate_host_key(&platform, mods);
        Input::Key(NativeKey {
            platform,
            modifiers: self.modifiers,
            lipan,
            host,
            text,
        })
    }

    pub(crate) fn motion(&mut self, position: Pointer) -> Input {
        self.position = Some(position);
        let kind = self
            .buttons
            .last()
            .copied()
            .map_or(MouseKind::Moved, MouseKind::Drag);
        Input::Pointer {
            position: Some(position),
            kind,
            mods: self.mods(),
        }
    }

    pub(crate) fn leave(&mut self) -> Input {
        self.position = None;
        Input::PointerLeft
    }

    pub(crate) fn button(&mut self, button: WinitButton, state: ElementState) -> Option<Input> {
        let button = match button {
            WinitButton::Left => MouseButton::Left,
            WinitButton::Right => MouseButton::Right,
            WinitButton::Middle => MouseButton::Middle,
            _ => return None,
        };
        self.buttons.retain(|held| *held != button);
        let kind = if state.is_pressed() {
            self.buttons.push(button);
            MouseKind::Down(button)
        } else {
            MouseKind::Up(button)
        };
        Some(Input::Pointer {
            position: self.position,
            kind,
            mods: self.mods(),
        })
    }

    pub(crate) fn scroll(&self, delta: ScrollDelta) -> Option<Input> {
        self.position.map(|position| Input::Scroll {
            position,
            delta,
            mods: self.mods(),
        })
    }

    pub(crate) fn focus(&mut self, focused: bool) -> Input {
        if !focused {
            self.modifiers_changed(Modifiers::default());
            self.buttons.clear();
        }
        Input::Focused(focused)
    }

    pub(crate) fn scale_changed(&mut self, old_scale: f64, new_scale: f64) {
        if old_scale.is_finite()
            && new_scale.is_finite()
            && old_scale > 0.0
            && new_scale > 0.0
            && let Some(position) = &mut self.position
        {
            let ratio = new_scale / old_scale;
            position.x *= ratio;
            position.y *= ratio;
        }
    }
}

fn translate_host_key(platform: &WinitKey, mods: KeyMods) -> (HostKey, Option<String>) {
    let kind = match platform.state {
        ElementState::Pressed if platform.repeat => KeyEventKind::Repeat,
        ElementState::Pressed => KeyEventKind::Press,
        ElementState::Released => KeyEventKind::Release,
    };
    let host_mods = HostModifiers::from(mods);
    let mut text = None;

    let code = match platform.logical_key.as_ref() {
        Key::Character(chars_str) => {
            let mut chars = chars_str.chars();
            match (chars.next(), chars.next()) {
                (Some(ch), None) => HostKeyCode::Key(KeyCode::Char(ch)),
                (Some(_), Some(_)) => {
                    if platform.state.is_pressed() && !mods.ctrl && !mods.alt && !mods.super_key {
                        text = Some(chars_str.to_owned());
                    }
                    HostKeyCode::Other
                }
                _ => HostKeyCode::Other,
            }
        }
        Key::Named(NamedKey::Tab) if mods.shift => HostKeyCode::Key(KeyCode::BackTab),
        Key::Named(named) => {
            if let Some(key) = named_key(named) {
                HostKeyCode::Key(key)
            } else if let Some(modifier) =
                modifier_key(named, platform.location, platform.physical_key)
            {
                HostKeyCode::Modifier(modifier)
            } else {
                HostKeyCode::Other
            }
        }
        _ => {
            if platform.state.is_pressed()
                && !mods.ctrl
                && !mods.alt
                && !mods.super_key
                && let Some(raw) = platform.text.as_deref()
                && !raw.is_empty()
                && !raw.chars().all(char::is_control)
            {
                text = Some(raw.to_owned());
            }
            HostKeyCode::Other
        }
    };

    (HostKey::new(code, kind, host_mods), text)
}

const fn modifier_key(
    key: NamedKey,
    location: KeyLocation,
    physical: PhysicalKey,
) -> Option<ModifierKey> {
    let is_right = matches!(location, KeyLocation::Right)
        || matches!(
            physical,
            PhysicalKey::Code(
                PhysicalCode::ShiftRight
                    | PhysicalCode::ControlRight
                    | PhysicalCode::AltRight
                    | PhysicalCode::SuperRight
            )
        );
    match key {
        NamedKey::Shift => Some(if is_right {
            ModifierKey::RightShift
        } else {
            ModifierKey::LeftShift
        }),
        NamedKey::Control => Some(if is_right {
            ModifierKey::RightControl
        } else {
            ModifierKey::LeftControl
        }),
        NamedKey::Alt => Some(if is_right {
            ModifierKey::RightAlt
        } else {
            ModifierKey::LeftAlt
        }),
        NamedKey::Super | NamedKey::Meta => Some(if is_right {
            ModifierKey::RightSuper
        } else {
            ModifierKey::LeftSuper
        }),
        NamedKey::AltGraph => Some(ModifierKey::AltGraph),
        NamedKey::Hyper | NamedKey::Symbol => Some(ModifierKey::Other),
        _ => None,
    }
}

fn translate_key(key: &Key<&str>, mods: KeyMods) -> Option<KeyEvent> {
    let code = match key {
        Key::Character(text) => {
            let mut chars = text.chars();
            let ch = chars.next()?;
            if chars.next().is_some() {
                return None;
            }
            KeyCode::Char(ch)
        }
        Key::Named(NamedKey::Tab) if mods.shift => KeyCode::BackTab,
        Key::Named(named) => named_key(*named)?,
        _ => return None,
    };
    Some(KeyEvent { code, mods })
}

fn named_key(key: NamedKey) -> Option<KeyCode> {
    use NamedKey as K;
    const EDITING: &[(NamedKey, KeyCode)] = &[
        (K::Space, KeyCode::Char(' ')),
        (K::Insert, KeyCode::Insert),
        (K::Enter, KeyCode::Enter),
        (K::Escape, KeyCode::Esc),
        (K::Tab, KeyCode::Tab),
        (K::Backspace, KeyCode::Backspace),
        (K::Delete, KeyCode::Delete),
        (K::Home, KeyCode::Home),
        (K::End, KeyCode::End),
        (K::PageUp, KeyCode::PageUp),
        (K::PageDown, KeyCode::PageDown),
        (K::ArrowUp, KeyCode::Up),
        (K::ArrowDown, KeyCode::Down),
        (K::ArrowLeft, KeyCode::Left),
        (K::ArrowRight, KeyCode::Right),
    ];
    const FUNCTION: [NamedKey; 35] = [
        K::F1,
        K::F2,
        K::F3,
        K::F4,
        K::F5,
        K::F6,
        K::F7,
        K::F8,
        K::F9,
        K::F10,
        K::F11,
        K::F12,
        K::F13,
        K::F14,
        K::F15,
        K::F16,
        K::F17,
        K::F18,
        K::F19,
        K::F20,
        K::F21,
        K::F22,
        K::F23,
        K::F24,
        K::F25,
        K::F26,
        K::F27,
        K::F28,
        K::F29,
        K::F30,
        K::F31,
        K::F32,
        K::F33,
        K::F34,
        K::F35,
    ];
    EDITING
        .iter()
        .find_map(|&(named, code)| (key == named).then_some(code))
        .or_else(|| {
            let index = FUNCTION.iter().position(|&named| key == named)?;
            Some(KeyCode::F(u8::try_from(index + 1).ok()?))
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use winit::keyboard::ModifiersState;

    #[test]
    fn shifted_tab_and_layout_text_use_logical_keys() {
        let mods = KeyMods::SHIFT;
        assert_eq!(
            translate_key(&Key::Named(NamedKey::Tab), mods),
            Some(KeyEvent {
                code: KeyCode::BackTab,
                mods
            })
        );
        assert_eq!(
            translate_key(&Key::Character("ą"), KeyMods::NONE).map(|key| key.code),
            Some(KeyCode::Char('ą'))
        );
        assert_eq!(
            translate_key(&Key::Character("e\u{301}"), KeyMods::NONE),
            None
        );
    }

    #[test]
    fn drag_and_pixel_scroll_keep_position_and_modifiers_until_focus_loss() {
        let mut input = InputTranslator::default();
        input.modifiers_changed(ModifiersState::SHIFT.into());
        input.motion(Pointer { x: 2.0, y: 1.0 });
        input.button(WinitButton::Left, ElementState::Pressed);
        let position = Pointer { x: 19.5, y: 54.25 };
        let motion = input.motion(position);
        assert!(matches!(
            motion,
            Input::Pointer {
                kind: MouseKind::Drag(MouseButton::Left),
                ..
            }
        ));
        assert_eq!(
            position.cell([8, 18], [5, 5]),
            Some(CellPointer {
                column: 2,
                row: 3,
                offset: Pointer { x: 3.5, y: 0.25 },
            })
        );
        let delta = ScrollDelta::from(MouseScrollDelta::PixelDelta(PhysicalPosition::new(
            1.25, -2.5,
        )));
        assert!(
            matches!(input.scroll(delta), Some(Input::Scroll { position: p, delta: ScrollDelta::Pixels { x: 1.25, y: -2.5 }, mods: KeyMods::SHIFT }) if p == position)
        );
        input.leave();
        assert!(matches!(
            input.button(WinitButton::Left, ElementState::Released),
            Some(Input::Pointer {
                position: None,
                kind: MouseKind::Up(MouseButton::Left),
                ..
            })
        ));
        input.button(WinitButton::Left, ElementState::Pressed);
        input.focus(false);
        assert!(matches!(
            input.motion(position),
            Input::Pointer {
                kind: MouseKind::Moved,
                mods: KeyMods::NONE,
                ..
            }
        ));
        assert!(
            Pointer { x: -0.5, y: 54.25 }
                .cell([8, 18], [5, 5])
                .is_none()
        );
    }

    #[test]
    fn scale_change_rescales_cached_pointer_position_for_scroll() {
        let mut input = InputTranslator::default();
        input.motion(Pointer { x: 40.0, y: 80.0 });
        input.scale_changed(1.0, 1.5);
        assert!(matches!(
            input.scroll(ScrollDelta::Lines { x: 0.0, y: 1.0 }),
            Some(Input::Scroll {
                position: Pointer { x: 60.0, y: 120.0 },
                ..
            })
        ));
        // Invalid scales must not corrupt the stored position.
        input.scale_changed(1.5, 0.0);
        input.scale_changed(1.5, f64::NAN);
        assert!(matches!(
            input.scroll(ScrollDelta::Lines { x: 0.0, y: 1.0 }),
            Some(Input::Scroll {
                position: Pointer { x: 60.0, y: 120.0 },
                ..
            })
        ));
    }
}
