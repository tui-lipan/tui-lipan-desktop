use std::time::{Duration, Instant};

use tui_lipan::core::event::{
    KeyCode, KeyEvent, KeyEventKind, KeyLocks, KeyMods, KeyText, MediaKey, ModifierKey,
    ModifierSide, ModifierSides, MouseButton, MouseEvent, MouseKind, PhysicalKey,
};
use tui_lipan::host::HostSemanticAction;
use winit::dpi::PhysicalPosition;
use winit::event::{
    ElementState, KeyEvent as WinitKey, Modifiers, MouseButton as WinitButton, MouseScrollDelta,
};
use winit::keyboard::{
    Key, KeyCode as WinitCode, KeyLocation, ModifiersKeyState, ModifiersState, NamedKey,
    PhysicalKey as WinitPhysical,
};
use winit::platform::modifier_supplement::KeyEventExtModifierSupplement;

use crate::clipboard::ClipboardEvent;
use crate::notification::NotificationEvent;
use crate::services::ColorScheme;
use crate::url::UrlEvent;

/// What a platform reports for one key, as winit tells it: the data key fixtures record.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "key-fixtures", derive(serde::Serialize, serde::Deserialize))]
pub struct KeyReport {
    pub physical_key: WinitPhysical,
    pub logical_key: Key,
    /// What the key typed, with Shift and dead keys applied and Ctrl not.
    pub text: Option<String>,
    pub location: KeyLocation,
    pub state: ElementState,
    pub repeat: bool,
    /// The logical key with no modifier applied.
    pub key_without_modifiers: Key,
}

impl From<&WinitKey> for KeyReport {
    fn from(key: &WinitKey) -> Self {
        Self {
            physical_key: key.physical_key,
            logical_key: key.logical_key.clone(),
            text: key.text.as_ref().map(ToString::to_string),
            location: key.location,
            state: key.state,
            repeat: key.repeat,
            key_without_modifiers: key.key_without_modifiers(),
        }
    }
}

/// The modifiers winit reports, with which sides it knows to be held.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "key-fixtures", derive(serde::Serialize, serde::Deserialize))]
pub struct ModifiersReport {
    pub state: ModifiersState,
    /// Left and right Shift, Control, Alt and Super known to be held, in that order.
    pub sides: [[bool; 2]; 4],
}

impl From<Modifiers> for ModifiersReport {
    fn from(modifiers: Modifiers) -> Self {
        let pressed = |state| state == ModifiersKeyState::Pressed;
        Self {
            state: modifiers.state(),
            sides: [
                [
                    pressed(modifiers.lshift_state()),
                    pressed(modifiers.rshift_state()),
                ],
                [
                    pressed(modifiers.lcontrol_state()),
                    pressed(modifiers.rcontrol_state()),
                ],
                [
                    pressed(modifiers.lalt_state()),
                    pressed(modifiers.ralt_state()),
                ],
                [
                    pressed(modifiers.lsuper_state()),
                    pressed(modifiers.rsuper_state()),
                ],
            ],
        }
    }
}

impl From<ModifiersState> for ModifiersReport {
    fn from(state: ModifiersState) -> Self {
        Self {
            state,
            sides: [[false; 2]; 4],
        }
    }
}

/// Keyboard input as a window received it, recorded for fixtures and replayed through
/// [`InputTranslator::replay`].
#[cfg(feature = "key-fixtures")]
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum RecordedInput {
    Key(KeyReport),
    Modifiers(ModifiersReport),
    Preedit {
        text: String,
        cursor: Option<(usize, usize)>,
    },
    Commit(String),
    ImeDisabled,
}

/// A platform key translated for `tui-lipan`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NativeKey {
    pub key: KeyEvent,
    /// Text the key typed that is too long to travel with it, which goes as entered text instead.
    pub long_text: Option<String>,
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

    /// Returns the cell under the pointer, clamping out-of-bounds coordinates to the nearest edge
    /// pixel of the grid. Used during active pointer drags that travel outside the window.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    pub fn clamped_cell(self, cell_pixels: [u32; 2], grid: [u16; 2]) -> Option<CellPointer> {
        if grid[0] == 0
            || grid[1] == 0
            || cell_pixels[0] == 0
            || cell_pixels[1] == 0
            || !self.x.is_finite()
            || !self.y.is_finite()
        {
            return None;
        }
        let [width, height] = cell_pixels.map(f64::from);
        let max_x = (f64::from(grid[0]) * width - 1.0).max(0.0);
        let max_y = (f64::from(grid[1]) * height - 1.0).max(0.0);
        let clamped = Self {
            x: self.x.clamp(0.0, max_x),
            y: self.y.clamp(0.0, max_y),
        };
        clamped.cell(cell_pixels, grid)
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
    /// What an input method composes, and the byte range of its cursor in it. Empty text clears it.
    Preedit {
        text: String,
        cursor: Option<(usize, usize)>,
    },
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
    TextScaleChanged(f64),
    Clipboard(ClipboardEvent),
    /// Drag and drop through the protocol, or the files dropped on a window outside it (on X11,
    /// the only drops there are).
    DragAndDrop(crate::dnd::DndInput),
    UrlOpened(UrlEvent),
    Notification(NotificationEvent),
    SemanticAction(HostSemanticAction),
    CloseRequested,
}

/// Which macOS Option keys act as Alt shortcuts instead of composing text.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MacosOptionAsAlt {
    /// Let both Option keys compose text.
    #[default]
    None,
    /// Use the left Option key as Alt.
    Left,
    /// Use the right Option key as Alt.
    Right,
    /// Use either Option key as Alt.
    Both,
}

impl MacosOptionAsAlt {
    fn uses_alt(self, side: ModifierSide) -> bool {
        match self {
            Self::None => false,
            Self::Left => matches!(side, ModifierSide::Left | ModifierSide::Both),
            Self::Right => side.right(),
            Self::Both => true,
        }
    }
}

/// Window after toggling native IME during which a compositor keymap reload (e.g. Wayland +
/// fcitx5) may emit a synthetic `ModifiersChanged(empty)` while a modifier key is still held.
const IME_MODIFIER_RESET_WINDOW: Duration = Duration::from_millis(150);

/// winit names the back and forward buttons and passes on the platform's number for any after them:
/// macOS counts those from 5, X11 from 10. Wayland and Windows number neither.
const BUTTON_10: u16 = if cfg!(target_os = "macos") { 5 } else { 10 };
const BUTTON_11: u16 = BUTTON_10 + 1;

const MODIFIER_FLAGS: [ModifiersState; 4] = [
    ModifiersState::SHIFT,
    ModifiersState::CONTROL,
    ModifiersState::ALT,
    ModifiersState::SUPER,
];

#[derive(Default)]
pub struct InputTranslator {
    macos_option_as_alt: Option<MacosOptionAsAlt>,
    modifiers: ModifiersReport,
    preserved_modifiers: ModifiersState,
    /// Modifier keys seen held, by side, for platforms that do not report sides themselves.
    held: [[bool; 2]; 4],
    position: Option<Pointer>,
    // Most recently pressed first when choosing a drag button.
    buttons: Vec<MouseButton>,
    ime_toggled_at: Option<Instant>,
}

impl InputTranslator {
    /// Translate reports from macOS using the window's Option-key setting.
    pub fn with_macos_option_as_alt(option_as_alt: MacosOptionAsAlt) -> Self {
        Self {
            macos_option_as_alt: Some(option_as_alt),
            ..Self::default()
        }
    }

    /// Whether a mouse button or shortcut modifier is currently held.
    ///
    /// Toggling native IME (`zwp_text_input_v3.disable`/`enable`) while a pointer or modifier
    /// gesture is active causes Wayland input methods (such as fcitx5) to swap keymaps and
    /// emit a synthetic `wl_keyboard.modifiers(0)` mid-gesture.
    pub(crate) fn has_active_gesture(&self) -> bool {
        let state = self.modifier_state();
        !self.buttons.is_empty()
            || state.alt_key()
            || state.control_key()
            || state.super_key()
            || self.held[1].iter().any(|&held| held)
            || self.held[2].iter().any(|&held| held)
            || self.held[3].iter().any(|&held| held)
    }

    pub(crate) fn note_ime_toggled(&mut self, now: Instant) {
        self.ime_toggled_at = Some(now);
    }

    pub fn modifiers_changed(&mut self, modifiers: ModifiersReport) {
        self.apply_modifiers(modifiers, false);
    }

    pub(crate) fn modifiers_changed_at(&mut self, modifiers: ModifiersReport, now: Instant) {
        let preserve_held = self
            .ime_toggled_at
            .is_some_and(|at| now.saturating_duration_since(at) <= IME_MODIFIER_RESET_WINDOW);
        self.apply_modifiers(modifiers, preserve_held);
    }

    fn apply_modifiers(&mut self, modifiers: ModifiersReport, preserve_held: bool) {
        self.modifiers = modifiers;
        self.preserved_modifiers = ModifiersState::empty();
        for (index, flag) in MODIFIER_FLAGS.into_iter().enumerate() {
            if modifiers.state.contains(flag) {
                continue;
            }
            if preserve_held && self.held[index].contains(&true) {
                self.preserved_modifiers.insert(flag);
            } else {
                self.held[index] = [false; 2];
            }
        }
    }

    fn modifier_state(&self) -> ModifiersState {
        self.modifiers.state | self.preserved_modifiers
    }

    fn mods(&self) -> KeyMods {
        let state = self.modifier_state();
        KeyMods {
            ctrl: state.control_key(),
            alt: state.alt_key(),
            shift: state.shift_key(),
            super_key: state.super_key(),
            ..KeyMods::NONE
        }
    }

    fn sides(&self) -> ModifierSides {
        let state = self.modifier_state();
        let side = |index: usize, down: bool| {
            if !down {
                return ModifierSide::Unknown;
            }
            let [left, right] = self.modifiers.sides[index];
            let [held_left, held_right] = self.held[index];
            ModifierSide::from_held(left || held_left, right || held_right)
        };
        ModifierSides {
            shift: side(0, state.shift_key()),
            ctrl: side(1, state.control_key()),
            alt: side(2, state.alt_key()),
            super_key: side(3, state.super_key()),
        }
    }

    /// What a window that received `recorded` would hand on.
    #[cfg(feature = "key-fixtures")]
    pub fn replay(&mut self, recorded: &RecordedInput) -> Option<Input> {
        match recorded {
            RecordedInput::Key(report) => Some(self.key(report)),
            RecordedInput::Modifiers(modifiers) => {
                self.modifiers_changed(*modifiers);
                None
            }
            RecordedInput::Preedit { text, cursor } => Some(Input::Preedit {
                text: text.clone(),
                cursor: *cursor,
            }),
            RecordedInput::Commit(text) => {
                (!text.is_empty()).then(|| Input::TextCommit(text.clone()))
            }
            RecordedInput::ImeDisabled => Some(Input::Preedit {
                text: String::new(),
                cursor: None,
            }),
        }
    }

    /// Translate a key. Modifier keys update the sides held before the event is made, so a
    /// modifier's own press carries its side.
    pub fn key(&mut self, report: &KeyReport) -> Input {
        let mut modifier_down = report.state.is_pressed();
        if let WinitPhysical::Code(code) = report.physical_key
            && let Some((index, side)) = modifier_slot(code)
        {
            self.held[index][side] = modifier_down;
            modifier_down = self.held[index].contains(&true);
            if !modifier_down {
                self.preserved_modifiers.remove(MODIFIER_FLAGS[index]);
            }
        }
        let mut mods = self.mods();
        // A platform reports modifier changes after the key. A modifier's own event carries the
        // state it leaves, as the Kitty keyboard protocol reports it.
        if let Key::Named(named) = &report.logical_key {
            match named {
                NamedKey::Shift => mods.shift = modifier_down,
                NamedKey::Control => mods.ctrl = modifier_down,
                NamedKey::Alt => mods.alt = modifier_down,
                NamedKey::Super | NamedKey::Meta => mods.super_key = modifier_down,
                _ => {}
            }
        }
        let sides = self.sides();
        let option_can_compose = self
            .macos_option_as_alt
            .is_some_and(|mode| !mode.uses_alt(sides.alt));
        Input::Key(translate_key(report, mods, sides, option_can_compose))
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

    /// A native drag took the pointer: the buttons held for it are released without a report.
    pub(crate) fn drag_started(&mut self) {
        self.buttons.clear();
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
            WinitButton::Back => MouseButton::Back,
            WinitButton::Forward => MouseButton::Forward,
            WinitButton::Other(BUTTON_10) => MouseButton::Button10,
            WinitButton::Other(BUTTON_11) => MouseButton::Button11,
            WinitButton::Other(_) => return None,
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
            self.ime_toggled_at = None;
            self.modifiers_changed(ModifiersReport::default());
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

/// Which modifier pair and side a physical key is.
const fn modifier_slot(code: WinitCode) -> Option<(usize, usize)> {
    Some(match code {
        WinitCode::ShiftLeft => (0, 0),
        WinitCode::ShiftRight => (0, 1),
        WinitCode::ControlLeft => (1, 0),
        WinitCode::ControlRight => (1, 1),
        WinitCode::AltLeft => (2, 0),
        WinitCode::AltRight => (2, 1),
        WinitCode::SuperLeft => (3, 0),
        WinitCode::SuperRight => (3, 1),
        _ => return None,
    })
}

/// A key as `tui-lipan` is told of it.
///
/// Its text is what winit says it typed, unless Ctrl, Alt or Super made it a shortcut. On Windows
/// `AltGr` is reported as Ctrl with right Alt; a key that typed text with it typed with `AltGr`, so
/// both are dropped from its modifiers. Lock states are known only where a key shows them: a
/// keypad digit typing a digit has Num Lock on, a letter typing against Shift has Caps Lock on.
fn translate_key(
    report: &KeyReport,
    mut mods: KeyMods,
    mut sides: ModifierSides,
    option_can_compose: bool,
) -> NativeKey {
    let kind = match report.state {
        ElementState::Pressed if report.repeat => KeyEventKind::Repeat,
        ElementState::Pressed => KeyEventKind::Press,
        ElementState::Released => KeyEventKind::Release,
    };
    let physical = match report.physical_key {
        WinitPhysical::Code(code) => physical_key(code),
        WinitPhysical::Unidentified(_) => None,
    };
    let typed = report
        .text
        .as_deref()
        .filter(|text| !text.is_empty() && !text.chars().any(char::is_control));
    let altgr = cfg!(windows) && mods.ctrl && mods.alt && sides.alt.right() && typed.is_some();
    if altgr {
        mods.ctrl = false;
        mods.alt = false;
    }
    let option_composed = option_can_compose
        && mods.alt
        && !mods.ctrl
        && !mods.super_key
        && option_changed_text(report, typed);
    if option_composed {
        mods.alt = false;
        sides.alt = ModifierSide::Unknown;
    }
    let shortcut = mods.ctrl || mods.alt || mods.super_key;
    let typed = typed.filter(|_| !shortcut && kind != KeyEventKind::Release);
    let code = logical_key(&report.logical_key, report.location, mods);
    let unshifted = single_char(&report.key_without_modifiers);
    let locks = KeyLocks {
        caps_lock: !option_composed && caps_lock_shown(typed, unshifted, mods),
        num_lock: matches!(
            (physical, &report.logical_key),
            (Some(key), Key::Character(_)) if numpad_digit(key)
        ),
    };
    let (text, long_text) = match typed.map(KeyText::new) {
        Some(Some(text)) => (text, None),
        Some(None) => (KeyText::EMPTY, typed.map(str::to_owned)),
        None => (KeyText::EMPTY, None),
    };
    let key = KeyEvent::new(code, mods)
        .with_kind(kind)
        .with_physical(physical)
        .with_unshifted(unshifted)
        .with_text(text)
        .with_sides(sides)
        .with_locks(locks);
    NativeKey { key, long_text }
}

fn option_changed_text(report: &KeyReport, typed: Option<&str>) -> bool {
    let (Key::Character(logical), Key::Character(base)) =
        (&report.logical_key, &report.key_without_modifiers)
    else {
        return false;
    };
    let composed = if report.state == ElementState::Released {
        logical.as_str()
    } else if let Some(text) = typed {
        text
    } else {
        return false;
    };
    // Shift and Caps Lock can change the case even when Option produced no text.
    !composed.is_empty()
        && !composed.chars().any(char::is_control)
        && composed != base.as_str()
        && !composed
            .chars()
            .eq(base.chars().flat_map(char::to_uppercase))
        && !composed
            .chars()
            .eq(base.chars().flat_map(char::to_lowercase))
}

fn single_char(key: &Key) -> Option<char> {
    let Key::Character(text) = key else {
        return None;
    };
    let mut chars = text.chars();
    let ch = chars.next()?;
    chars.next().is_none().then_some(ch)
}

/// Caps Lock is on when a letter typed upper case without Shift, or lower case with it.
fn caps_lock_shown(typed: Option<&str>, unshifted: Option<char>, mods: KeyMods) -> bool {
    let (Some(typed), Some(unshifted)) = (typed.and_then(|text| text.chars().next()), unshifted)
    else {
        return false;
    };
    if !unshifted.is_alphabetic() || unshifted.to_lowercase().eq(unshifted.to_uppercase()) {
        return false;
    }
    typed.is_uppercase() != mods.shift
}

const fn numpad_digit(key: PhysicalKey) -> bool {
    matches!(
        key,
        PhysicalKey::Numpad0
            | PhysicalKey::Numpad1
            | PhysicalKey::Numpad2
            | PhysicalKey::Numpad3
            | PhysicalKey::Numpad4
            | PhysicalKey::Numpad5
            | PhysicalKey::Numpad6
            | PhysicalKey::Numpad7
            | PhysicalKey::Numpad8
            | PhysicalKey::Numpad9
            | PhysicalKey::NumpadDecimal
    )
}

fn logical_key(key: &Key, location: KeyLocation, mods: KeyMods) -> KeyCode {
    match key {
        Key::Character(text) => {
            let mut chars = text.chars();
            match (chars.next(), chars.next()) {
                (Some(ch), None) => KeyCode::Char(ch),
                _ => KeyCode::Unidentified,
            }
        }
        Key::Named(NamedKey::Tab) if mods.shift => KeyCode::BackTab,
        Key::Named(named) => named_key(*named, location).unwrap_or(KeyCode::Unidentified),
        Key::Dead(_) | Key::Unidentified(_) => KeyCode::Unidentified,
    }
}

fn named_key(key: NamedKey, location: KeyLocation) -> Option<KeyCode> {
    use NamedKey as K;
    const NAMED: &[(NamedKey, KeyCode)] = &[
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
        (K::CapsLock, KeyCode::CapsLock),
        (K::ScrollLock, KeyCode::ScrollLock),
        (K::NumLock, KeyCode::NumLock),
        (K::PrintScreen, KeyCode::PrintScreen),
        (K::Pause, KeyCode::Pause),
        (K::ContextMenu, KeyCode::Menu),
        (K::MediaPlay, KeyCode::Media(MediaKey::Play)),
        (K::MediaPause, KeyCode::Media(MediaKey::Pause)),
        (K::MediaPlayPause, KeyCode::Media(MediaKey::PlayPause)),
        (K::MediaStop, KeyCode::Media(MediaKey::Stop)),
        (K::MediaFastForward, KeyCode::Media(MediaKey::FastForward)),
        (K::MediaRewind, KeyCode::Media(MediaKey::Rewind)),
        (K::MediaTrackNext, KeyCode::Media(MediaKey::TrackNext)),
        (
            K::MediaTrackPrevious,
            KeyCode::Media(MediaKey::TrackPrevious),
        ),
        (K::MediaRecord, KeyCode::Media(MediaKey::Record)),
        (K::AudioVolumeDown, KeyCode::Media(MediaKey::LowerVolume)),
        (K::AudioVolumeUp, KeyCode::Media(MediaKey::RaiseVolume)),
        (K::AudioVolumeMute, KeyCode::Media(MediaKey::MuteVolume)),
        (K::AltGraph, KeyCode::Modifier(ModifierKey::AltGraph)),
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
    let right = location == KeyLocation::Right;
    let modifier = |left, right_key| KeyCode::Modifier(if right { right_key } else { left });
    match key {
        K::Shift => return Some(modifier(ModifierKey::LeftShift, ModifierKey::RightShift)),
        K::Control => {
            return Some(modifier(
                ModifierKey::LeftControl,
                ModifierKey::RightControl,
            ));
        }
        K::Alt => return Some(modifier(ModifierKey::LeftAlt, ModifierKey::RightAlt)),
        K::Super => return Some(modifier(ModifierKey::LeftSuper, ModifierKey::RightSuper)),
        K::Hyper => return Some(modifier(ModifierKey::LeftHyper, ModifierKey::RightHyper)),
        K::Meta => return Some(modifier(ModifierKey::LeftMeta, ModifierKey::RightMeta)),
        _ => {}
    }
    NAMED
        .iter()
        .find_map(|&(named, code)| (key == named).then_some(code))
        .or_else(|| {
            let index = FUNCTION.iter().position(|&named| key == named)?;
            Some(KeyCode::F(u8::try_from(index + 1).ok()?))
        })
}

/// winit's function keys, F1 to F35.
const FUNCTION_KEYS: [WinitCode; 35] = [
    WinitCode::F1,
    WinitCode::F2,
    WinitCode::F3,
    WinitCode::F4,
    WinitCode::F5,
    WinitCode::F6,
    WinitCode::F7,
    WinitCode::F8,
    WinitCode::F9,
    WinitCode::F10,
    WinitCode::F11,
    WinitCode::F12,
    WinitCode::F13,
    WinitCode::F14,
    WinitCode::F15,
    WinitCode::F16,
    WinitCode::F17,
    WinitCode::F18,
    WinitCode::F19,
    WinitCode::F20,
    WinitCode::F21,
    WinitCode::F22,
    WinitCode::F23,
    WinitCode::F24,
    WinitCode::F25,
    WinitCode::F26,
    WinitCode::F27,
    WinitCode::F28,
    WinitCode::F29,
    WinitCode::F30,
    WinitCode::F31,
    WinitCode::F32,
    WinitCode::F33,
    WinitCode::F34,
    WinitCode::F35,
];

/// Where a key is, named as `tui-lipan` names it.
fn physical_key(code: WinitCode) -> Option<PhysicalKey> {
    named_physical_key(code).or_else(|| {
        let index = FUNCTION_KEYS
            .iter()
            .position(|&function| function == code)?;
        Some(PhysicalKey::F(u8::try_from(index + 1).ok()?))
    })
}

/// The keys winit and `tui-lipan` name alike.
macro_rules! alike {
    ($($name:ident),* $(,)?) => {
        const ALIKE: &[(WinitCode, PhysicalKey)] = &[$((WinitCode::$name, PhysicalKey::$name)),*];
    };
}

alike!(
    Backquote,
    Backslash,
    BracketLeft,
    BracketRight,
    Comma,
    Digit0,
    Digit1,
    Digit2,
    Digit3,
    Digit4,
    Digit5,
    Digit6,
    Digit7,
    Digit8,
    Digit9,
    Equal,
    IntlBackslash,
    IntlRo,
    IntlYen,
    KeyA,
    KeyB,
    KeyC,
    KeyD,
    KeyE,
    KeyF,
    KeyG,
    KeyH,
    KeyI,
    KeyJ,
    KeyK,
    KeyL,
    KeyM,
    KeyN,
    KeyO,
    KeyP,
    KeyQ,
    KeyR,
    KeyS,
    KeyT,
    KeyU,
    KeyV,
    KeyW,
    KeyX,
    KeyY,
    KeyZ,
    Minus,
    Period,
    Quote,
    Semicolon,
    Slash,
    AltLeft,
    AltRight,
    Backspace,
    CapsLock,
    ContextMenu,
    ControlLeft,
    ControlRight,
    Enter,
    SuperLeft,
    SuperRight,
    ShiftLeft,
    ShiftRight,
    Space,
    Tab,
    Convert,
    KanaMode,
    Lang1,
    Lang2,
    Lang3,
    Lang4,
    Lang5,
    NonConvert,
    Delete,
    End,
    Help,
    Home,
    Insert,
    PageDown,
    PageUp,
    ArrowDown,
    ArrowLeft,
    ArrowRight,
    ArrowUp,
    NumLock,
    Numpad0,
    Numpad1,
    Numpad2,
    Numpad3,
    Numpad4,
    Numpad5,
    Numpad6,
    Numpad7,
    Numpad8,
    Numpad9,
    NumpadAdd,
    NumpadComma,
    NumpadDecimal,
    NumpadDivide,
    NumpadEnter,
    NumpadEqual,
    NumpadMultiply,
    NumpadSubtract,
    Escape,
    Fn,
    PrintScreen,
    ScrollLock,
    Pause,
    MediaPlayPause,
    MediaStop,
    MediaTrackNext,
    MediaTrackPrevious,
    AudioVolumeDown,
    AudioVolumeMute,
    AudioVolumeUp,
);

fn named_physical_key(code: WinitCode) -> Option<PhysicalKey> {
    ALIKE
        .iter()
        .find_map(|&(winit, key)| (winit == code).then_some(key))
}

#[cfg(test)]
mod tests {
    use super::*;
    use winit::keyboard::ModifiersState;

    fn character(code: WinitCode, base: &str, logical: &str) -> KeyReport {
        KeyReport {
            physical_key: WinitPhysical::Code(code),
            logical_key: Key::Character(logical.into()),
            text: Some(logical.to_owned()),
            location: KeyLocation::Standard,
            state: ElementState::Pressed,
            repeat: false,
            key_without_modifiers: Key::Character(base.into()),
        }
    }

    fn translated(input: &mut InputTranslator, report: &KeyReport) -> KeyEvent {
        let Input::Key(native) = input.key(report) else {
            panic!("expected translated key");
        };
        native.key
    }

    #[test]
    fn macos_option_text_reaches_press_repeat_and_release_without_alt() {
        let mut input = InputTranslator::with_macos_option_as_alt(MacosOptionAsAlt::None);
        for (physical, base, text, shift) in [
            (WinitCode::KeyA, "a", "ą", false),
            (WinitCode::KeyA, "a", "Ą", true),
            (WinitCode::KeyJ, "j", "∆", false),
        ] {
            let mods = ModifiersState::ALT
                | if shift {
                    ModifiersState::SHIFT
                } else {
                    ModifiersState::empty()
                };
            let mut modifiers = ModifiersReport::from(mods);
            modifiers.sides[2] = [true, false];
            input.modifiers_changed(modifiers);
            let mut report = character(physical, base, text);
            let press = translated(&mut input, &report);
            assert_eq!(
                press.code,
                KeyCode::Char(text.chars().next().expect("character"))
            );
            assert_eq!(press.text.as_str(), text);
            assert!(!press.mods.alt);
            assert_eq!(press.sides.alt, ModifierSide::Unknown);
            assert_eq!(press.mods.shift, shift);
            assert!(!press.locks.caps_lock);

            report.repeat = true;
            let repeat = translated(&mut input, &report);
            assert_eq!(repeat.kind, KeyEventKind::Repeat);
            assert_eq!(repeat.text.as_str(), text);
            assert!(!repeat.mods.alt);

            report.state = ElementState::Released;
            report.text = None;
            let release = translated(&mut input, &report);
            assert_eq!(release.kind, KeyEventKind::Release);
            assert_eq!(release.code, press.code);
            assert!(release.text.is_empty());
            assert!(!release.mods.alt);
        }
    }

    #[test]
    fn macos_option_keeps_named_shortcuts_and_other_modifiers() {
        let mut input = InputTranslator::with_macos_option_as_alt(MacosOptionAsAlt::None);
        input.modifiers_changed(ModifiersState::ALT.into());
        let mut enter = character(WinitCode::Enter, "a", "a");
        enter.logical_key = Key::Named(NamedKey::Enter);
        enter.key_without_modifiers = enter.logical_key.clone();
        enter.text = Some("\r".into());
        let key = translated(&mut input, &enter);
        assert_eq!(key.code, KeyCode::Enter);
        assert!(key.mods.alt);
        assert!(key.text.is_empty());

        for state in [ModifiersState::CONTROL, ModifiersState::SUPER] {
            input.modifiers_changed(state.into());
            let key = translated(&mut input, &character(WinitCode::KeyC, "c", "c"));
            assert_eq!(key.code, KeyCode::Char('c'));
            assert_eq!(key.mods.ctrl, state.control_key());
            assert_eq!(key.mods.super_key, state.super_key());
            assert!(key.text.is_empty());
        }

        for state in [
            ModifiersState::SHIFT,
            ModifiersState::ALT | ModifiersState::SHIFT,
        ] {
            input.modifiers_changed(state.into());
            let key = translated(&mut input, &character(WinitCode::KeyA, "a", "A"));
            assert_eq!(key.code, KeyCode::Char('A'));
            assert_eq!(key.mods.alt, state.alt_key());
            assert!(key.mods.shift);
            assert_eq!(key.text.as_str(), if state.alt_key() { "" } else { "A" });
        }
    }

    #[test]
    fn macos_option_as_alt_respects_each_side() {
        for (mode, left_alt, right_alt) in [
            (MacosOptionAsAlt::None, false, false),
            (MacosOptionAsAlt::Left, true, false),
            (MacosOptionAsAlt::Right, false, true),
            (MacosOptionAsAlt::Both, true, true),
        ] {
            let mut input = InputTranslator::with_macos_option_as_alt(mode);
            for (sides, shortcut) in [([true, false], left_alt), ([false, true], right_alt)] {
                let mut modifiers =
                    ModifiersReport::from(ModifiersState::ALT | ModifiersState::SHIFT);
                modifiers.sides[2] = sides;
                input.modifiers_changed(modifiers);
                let logical = if shortcut { "!" } else { "⁄" };
                let key = translated(&mut input, &character(WinitCode::Digit1, "1", logical));
                assert_eq!(key.mods.alt, shortcut, "{mode:?} {sides:?}");
                assert_eq!(key.text.as_str(), if shortcut { "" } else { logical });
            }
        }
        let mut input = InputTranslator::default();
        input.modifiers_changed((ModifiersState::ALT | ModifiersState::SHIFT).into());
        let key = translated(&mut input, &character(WinitCode::Digit1, "1", "!"));
        assert!(key.mods.alt);
        assert!(key.text.is_empty());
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
        // A native drag takes the pointer, and its release never arrives.
        input.button(WinitButton::Left, ElementState::Pressed);
        input.drag_started();
        assert!(matches!(
            input.motion(position),
            Input::Pointer {
                kind: MouseKind::Moved,
                ..
            }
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

    #[test]
    fn ime_toggle_modifier_reset_preserves_physically_held_alt_until_release() {
        let mut input = InputTranslator::default();
        let alt_report = |code, location, state| KeyReport {
            physical_key: WinitPhysical::Code(code),
            logical_key: Key::Named(NamedKey::Alt),
            text: None,
            location,
            state,
            repeat: false,
            key_without_modifiers: Key::Named(NamedKey::Alt),
        };
        assert!(!input.has_active_gesture());

        let left = |state| alt_report(WinitCode::AltLeft, KeyLocation::Left, state);
        let right = |state| alt_report(WinitCode::AltRight, KeyLocation::Right, state);
        input.key(&left(ElementState::Pressed));
        input.key(&right(ElementState::Pressed));
        input.modifiers_changed(ModifiersState::ALT.into());
        assert!(input.has_active_gesture());

        let toggled_at = Instant::now();
        input.note_ime_toggled(toggled_at);
        // Simulate Hyprland/fcitx5 emitting a synthetic `modifiers(0)` after keymap swap while
        // both Alt keys are still physically held down.
        input.modifiers_changed_at(
            ModifiersState::empty().into(),
            toggled_at + Duration::from_millis(15),
        );
        input.motion(Pointer { x: 20.0, y: 20.0 });
        assert!(matches!(
            input.button(WinitButton::Left, ElementState::Pressed),
            Some(Input::Pointer {
                kind: MouseKind::Down(MouseButton::Left),
                mods,
                ..
            }) if mods.alt
        ));
        assert!(input.has_active_gesture());

        input.button(WinitButton::Left, ElementState::Released);
        // The compositor already reported empty and sends no event on physical release.
        let key = character(WinitCode::KeyX, "x", "x");
        assert!(
            translated(&mut input, &left(ElementState::Released))
                .mods
                .alt
        );
        assert!(translated(&mut input, &key).mods.alt);
        assert!(input.has_active_gesture());
        input.key(&right(ElementState::Released));
        assert!(!translated(&mut input, &key).mods.alt);
        assert!(!input.has_active_gesture());
        assert!(matches!(
            input.button(WinitButton::Left, ElementState::Pressed),
            Some(Input::Pointer {
                kind: MouseKind::Down(MouseButton::Left),
                mods,
                ..
            }) if !mods.alt
        ));
    }

    #[test]
    fn side_buttons_are_reported_and_unknown_ones_are_not() {
        let mut input = InputTranslator::default();
        for (button, reported) in [
            (WinitButton::Back, MouseButton::Back),
            (WinitButton::Forward, MouseButton::Forward),
            (WinitButton::Other(super::BUTTON_11), MouseButton::Button11),
        ] {
            assert!(matches!(
                input.button(button, ElementState::Pressed),
                Some(Input::Pointer { kind: MouseKind::Down(down), .. }) if down == reported
            ));
            input.button(button, ElementState::Released);
        }
        // `BTN_TASK`, as Wayland numbers it.
        let unknown = WinitButton::Other(0x117);
        assert!(input.button(unknown, ElementState::Pressed).is_none());
        assert!(!input.has_active_gesture());
    }
}
