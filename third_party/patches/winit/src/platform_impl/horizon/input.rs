//! libnx HID input for the Horizon backend: touchscreen, USB/Bluetooth mouse and keyboard.
//! Controllers (handheld, Joy-Con, Pro Controller) are not winit's: the game reads them through
//! gilrs, whose Horizon backend (the game's `third_party/gilrs-core`) polls libnx's npad.
//!
//! libnx initializes HID during app startup (`hidInitialize` runs before `main`), so the
//! mouse/keyboard/touch state getters are live from the first frame.
//!
//! Every frame the loop calls [`InputState::poll`], which reads the HID states and diffs them
//! against the previous frame, returning the winit events to emit. Sampling numbers
//! (`sampling_number`) gate the reads: a state whose sampling number was already consumed is
//! skipped, so each HID sample becomes exactly one winit event.

use std::collections::HashMap;

use crate::event::{ElementState, MouseButton, Touch, TouchPhase};
use crate::keyboard::{
    Key, KeyCode, ModifiersState, NamedKey, NativeKey, NativeKeyCode, PhysicalKey,
};

/// `HidTouchState` (switch/services/hid.h).
#[repr(C)]
#[derive(Default, Copy, Clone, Debug)]
struct HidTouchState {
    delta_time: u64,
    attributes: u32,
    finger_id: u32,
    x: u32,
    y: u32,
    diameter_x: u32,
    diameter_y: u32,
    rotation_angle: u32,
    reserved: u32,
}

/// `HidTouchScreenState` (switch/services/hid.h).
#[repr(C)]
#[derive(Default, Copy, Clone, Debug)]
struct HidTouchScreenState {
    sampling_number: u64,
    count: i32,
    reserved: u32,
    touches: [HidTouchState; 16],
}

/// `HidMouseState` (switch/services/hid.h).
#[repr(C)]
#[derive(Default, Copy, Clone, Debug)]
struct HidMouseState {
    sampling_number: u64,
    x: i32,
    y: i32,
    delta_x: i32,
    delta_y: i32,
    wheel_delta_x: i32,
    wheel_delta_y: i32,
    buttons: u32,
    attributes: u32,
}

/// `HidKeyboardState` (switch/services/hid.h): `keys[4]` is a 256-bit HID usage page 0x07 set.
#[repr(C)]
#[derive(Default, Copy, Clone, Debug)]
struct HidKeyboardState {
    sampling_number: u64,
    modifiers: u64,
    keys: [u64; 4],
}

unsafe extern "C" {
    fn hidGetTouchScreenStates(states: *mut HidTouchScreenState, count: usize) -> usize;
    fn hidGetMouseStates(states: *mut HidMouseState, count: usize) -> usize;
    fn hidGetKeyboardStates(states: *mut HidKeyboardState, count: usize) -> usize;
}

/// One frame's worth of winit events produced by [`InputState::poll`].
#[derive(Default, Debug)]
pub struct InputEvents {
    pub keyboard: Vec<KeyboardInput>,
    pub modifiers: Option<ModifiersState>,
    pub cursor_moved: Option<(f64, f64)>,
    pub mouse_motion: Option<(f64, f64)>,
    pub mouse_buttons: Vec<(ElementState, MouseButton)>,
    pub mouse_wheel: Vec<f64>,
    pub touch: Vec<Touch>,
}

/// A key press/release ready to be wrapped in `WindowEvent::KeyboardInput`.
#[derive(Debug)]
pub struct KeyboardInput {
    pub physical_key: PhysicalKey,
    pub logical_key: Key,
    pub text: Option<smol_str::SmolStr>,
    pub state: ElementState,
}

/// libnx `HidKeyboardModifier` bits (switch/services/hid.h).
const HID_MOD_SHIFT: u64 = 1 << 1;
const HID_MOD_CONTROL: u64 = 1 << 0;
const HID_MOD_LEFT_ALT: u64 = 1 << 2;
const HID_MOD_RIGHT_ALT: u64 = 1 << 3;
const HID_MOD_GUI: u64 = 1 << 4;

/// libnx `HidMouseButton` bits (switch/services/hid.h).
const HID_MOUSE_LEFT: u32 = 1 << 0;
const HID_MOUSE_RIGHT: u32 = 1 << 1;
const HID_MOUSE_MIDDLE: u32 = 1 << 2;

/// Maps a HID usage (page 0x07) to a winit physical key. The HID usage IDs for letters, digits,
/// arrows and the common control keys are the same values winit's `KeyCode` numbering was derived
/// from, so the table below is the HID usage -> `KeyCode` mapping for the keys the game uses;
/// unmapped usages become `PhysicalKey::Unidentified` but still carry their `text`.
fn hid_key_to_keycode(usage: u32) -> Option<KeyCode> {
    Some(match usage {
        4 => KeyCode::KeyA,
        5 => KeyCode::KeyB,
        6 => KeyCode::KeyC,
        7 => KeyCode::KeyD,
        8 => KeyCode::KeyE,
        9 => KeyCode::KeyF,
        10 => KeyCode::KeyG,
        11 => KeyCode::KeyH,
        12 => KeyCode::KeyI,
        13 => KeyCode::KeyJ,
        14 => KeyCode::KeyK,
        15 => KeyCode::KeyL,
        16 => KeyCode::KeyM,
        17 => KeyCode::KeyN,
        18 => KeyCode::KeyO,
        19 => KeyCode::KeyP,
        20 => KeyCode::KeyQ,
        21 => KeyCode::KeyR,
        22 => KeyCode::KeyS,
        23 => KeyCode::KeyT,
        24 => KeyCode::KeyU,
        25 => KeyCode::KeyV,
        26 => KeyCode::KeyW,
        27 => KeyCode::KeyX,
        28 => KeyCode::KeyY,
        29 => KeyCode::KeyZ,
        30 => KeyCode::Digit1,
        31 => KeyCode::Digit2,
        32 => KeyCode::Digit3,
        33 => KeyCode::Digit4,
        34 => KeyCode::Digit5,
        35 => KeyCode::Digit6,
        36 => KeyCode::Digit7,
        37 => KeyCode::Digit8,
        38 => KeyCode::Digit9,
        39 => KeyCode::Digit0,
        40 => KeyCode::Enter,
        41 => KeyCode::Escape,
        42 => KeyCode::Backspace,
        43 => KeyCode::Tab,
        44 => KeyCode::Space,
        45 => KeyCode::Minus,
        46 => KeyCode::Equal,
        47 => KeyCode::BracketLeft,
        48 => KeyCode::BracketRight,
        49 => KeyCode::Backslash,
        51 => KeyCode::Semicolon,
        52 => KeyCode::Quote,
        53 => KeyCode::Backquote,
        54 => KeyCode::Comma,
        55 => KeyCode::Period,
        56 => KeyCode::Slash,
        57 => KeyCode::CapsLock,
        58 => KeyCode::F1,
        59 => KeyCode::F2,
        60 => KeyCode::F3,
        61 => KeyCode::F4,
        62 => KeyCode::F5,
        63 => KeyCode::F6,
        64 => KeyCode::F7,
        65 => KeyCode::F8,
        66 => KeyCode::F9,
        67 => KeyCode::F10,
        68 => KeyCode::F11,
        69 => KeyCode::F12,
        73 => KeyCode::Insert,
        74 => KeyCode::Home,
        75 => KeyCode::PageUp,
        76 => KeyCode::Delete,
        77 => KeyCode::End,
        78 => KeyCode::PageDown,
        79 => KeyCode::ArrowRight,
        80 => KeyCode::ArrowLeft,
        81 => KeyCode::ArrowDown,
        82 => KeyCode::ArrowUp,
        83 => KeyCode::NumLock,
        224 => KeyCode::ControlLeft,
        225 => KeyCode::ShiftLeft,
        226 => KeyCode::AltLeft,
        227 => KeyCode::SuperLeft,
        228 => KeyCode::ControlRight,
        229 => KeyCode::ShiftRight,
        230 => KeyCode::AltRight,
        231 => KeyCode::SuperRight,
        _ => return None,
    })
}

/// The printable character for a HID usage with the given shift state applied (US layout). The
/// game reads `KeyEvent::text` for chat and text fields; without this, only `logical_key` would
/// carry it and text entry would depend on the caller reading named keys.
fn hid_key_text(usage: u32, shift: bool) -> Option<smol_str::SmolStr> {
    let ch: char = match usage {
        4..=29 => {
            let base = (b'a' + (usage - 4) as u8) as char;
            if shift { base.to_ascii_uppercase() } else { base }
        },
        30 => if shift { '!' } else { '1' },
        31 => if shift { '@' } else { '2' },
        32 => if shift { '#' } else { '3' },
        33 => if shift { '$' } else { '4' },
        34 => if shift { '%' } else { '5' },
        35 => if shift { '^' } else { '6' },
        36 => if shift { '&' } else { '7' },
        37 => if shift { '*' } else { '8' },
        38 => if shift { '(' } else { '9' },
        39 => if shift { ')' } else { '0' },
        44 => ' ',
        45 => if shift { '_' } else { '-' },
        46 => if shift { '+' } else { '=' },
        47 => if shift { '{' } else { '[' },
        48 => if shift { '}' } else { ']' },
        49 => if shift { '|' } else { '\\' },
        51 => if shift { ':' } else { ';' },
        52 => if shift { '"' } else { '\'' },
        53 => if shift { '~' } else { '`' },
        54 => if shift { '<' } else { ',' },
        55 => if shift { '>' } else { '.' },
        56 => if shift { '?' } else { '/' },
        _ => return None,
    };
    Some(smol_str::SmolStr::new(ch.encode_utf8(&mut [0u8; 4])))
}

/// The `Key::Named` for a HID usage, for `logical_key`.
fn hid_key_named(usage: u32) -> Option<NamedKey> {
    Some(match usage {
        40 => NamedKey::Enter,
        41 => NamedKey::Escape,
        42 => NamedKey::Backspace,
        43 => NamedKey::Tab,
        44 => NamedKey::Space,
        57 => NamedKey::CapsLock,
        58 => NamedKey::F1,
        59 => NamedKey::F2,
        60 => NamedKey::F3,
        61 => NamedKey::F4,
        62 => NamedKey::F5,
        63 => NamedKey::F6,
        64 => NamedKey::F7,
        65 => NamedKey::F8,
        66 => NamedKey::F9,
        67 => NamedKey::F10,
        68 => NamedKey::F11,
        69 => NamedKey::F12,
        73 => NamedKey::Insert,
        74 => NamedKey::Home,
        75 => NamedKey::PageUp,
        76 => NamedKey::Delete,
        77 => NamedKey::End,
        78 => NamedKey::PageDown,
        79 => NamedKey::ArrowRight,
        80 => NamedKey::ArrowLeft,
        81 => NamedKey::ArrowDown,
        82 => NamedKey::ArrowUp,
        83 => NamedKey::NumLock,
        224 | 228 => NamedKey::Control,
        225 | 229 => NamedKey::Shift,
        226 | 230 => NamedKey::Alt,
        227 | 231 => NamedKey::Super,
        _ => return None,
    })
}

/// The HID input state (mouse, keyboard, touch screen) for one event loop. Lives inside
/// `ActiveEventLoop` (behind the same `Mutex` as the window registry), so `poll` runs on the
/// event-loop thread.
pub struct InputState {
    last_mouse_sampling: u64,
    last_mouse_buttons: u32,
    last_kb_sampling: u64,
    last_keys: [u64; 4],
    last_modifiers: u64,
    /// finger_id -> last position, to diff touch samples into Started/Moved/Ended.
    touches: HashMap<u32, (f64, f64)>,
    last_touch_sampling: u64,
}

impl Default for InputState {
    fn default() -> Self {
        Self::new()
    }
}

impl InputState {
    pub fn new() -> Self {
        Self {
            last_mouse_sampling: 0,
            last_mouse_buttons: 0,
            last_kb_sampling: 0,
            last_keys: [0; 4],
            last_modifiers: 0,
            touches: HashMap::new(),
            last_touch_sampling: 0,
        }
    }

    /// Reads every HID source once and diffs it against the previous frame.
    pub fn poll(&mut self) -> InputEvents {
        let mut out = InputEvents::default();
        self.poll_mouse(&mut out);
        self.poll_keyboard(&mut out);
        self.poll_touch(&mut out);
        out
    }

    fn poll_mouse(&mut self, out: &mut InputEvents) {
        // SAFETY: hidGetMouseStates writes into the caller's array; count bounds it.
        unsafe {
            let mut states = [HidMouseState::default(); 8];
            let n = hidGetMouseStates(states.as_mut_ptr(), states.len());
            for state in &states[..n] {
                if state.sampling_number <= self.last_mouse_sampling {
                    continue;
                }
                self.last_mouse_sampling = state.sampling_number;
                if state.delta_x != 0 || state.delta_y != 0 {
                    // Sum the frame's samples.
                    let (dx, dy) = (f64::from(state.delta_x), f64::from(state.delta_y));
                    out.mouse_motion =
                        Some(out.mouse_motion.map_or((dx, dy), |(x, y)| (x + dx, y + dy)));
                }
                if state.x != 0 || state.y != 0 {
                    out.cursor_moved = Some((f64::from(state.x), f64::from(state.y)));
                }
                let changed = state.buttons ^ self.last_mouse_buttons;
                for (bit, button) in [
                    (HID_MOUSE_LEFT, MouseButton::Left),
                    (HID_MOUSE_RIGHT, MouseButton::Right),
                    (HID_MOUSE_MIDDLE, MouseButton::Middle),
                ] {
                    if changed & bit != 0 {
                        out.mouse_buttons.push((
                            if state.buttons & bit != 0 {
                                ElementState::Pressed
                            } else {
                                ElementState::Released
                            },
                            button,
                        ));
                    }
                }
                self.last_mouse_buttons = state.buttons;
                if state.wheel_delta_y != 0 {
                    out.mouse_wheel.push(f64::from(state.wheel_delta_y));
                }
            }
        }
    }

    fn poll_keyboard(&mut self, out: &mut InputEvents) {
        // SAFETY: hidGetKeyboardStates writes into the caller's array; count bounds it.
        unsafe {
            let mut states = [HidKeyboardState::default(); 8];
            let n = hidGetKeyboardStates(states.as_mut_ptr(), states.len());
            for state in &states[..n] {
                if state.sampling_number <= self.last_kb_sampling {
                    continue;
                }
                self.last_kb_sampling = state.sampling_number;
                let shift = state.modifiers & HID_MOD_SHIFT != 0;
                for word in 0..4 {
                    let changed = state.keys[word] ^ self.last_keys[word];
                    if changed == 0 {
                        continue;
                    }
                    for bit in 0..64 {
                        if changed & (1u64 << bit) == 0 {
                            continue;
                        }
                        let usage = (word * 64 + bit) as u32;
                        let pressed = state.keys[word] & (1u64 << bit) != 0;
                        let physical_key = match hid_key_to_keycode(usage) {
                            Some(code) => PhysicalKey::Code(code),
                            None => PhysicalKey::Unidentified(NativeKeyCode::Unidentified),
                        };
                        let logical_key = match hid_key_named(usage) {
                            Some(named) => Key::Named(named),
                            None => match hid_key_text(usage, shift) {
                                Some(t) => Key::Character(t),
                                None => Key::Unidentified(NativeKey::Unidentified),
                            },
                        };
                        out.keyboard.push(KeyboardInput {
                            physical_key,
                            text: if pressed { hid_key_text(usage, shift) } else { None },
                            logical_key,
                            state: if pressed {
                                ElementState::Pressed
                            } else {
                                ElementState::Released
                            },
                        });
                    }
                }
                self.last_keys = state.keys;

                if state.modifiers != self.last_modifiers {
                    self.last_modifiers = state.modifiers;
                    out.modifiers = Some(translate_modifiers(state.modifiers));
                }
            }
        }
    }

    fn poll_touch(&mut self, out: &mut InputEvents) {
        // SAFETY: hidGetTouchScreenStates writes into the caller's array; count bounds it.
        unsafe {
            let mut states = [HidTouchScreenState::default(); 4];
            let n = hidGetTouchScreenStates(states.as_mut_ptr(), states.len());
            for state in &states[..n] {
                if state.sampling_number <= self.last_touch_sampling {
                    continue;
                }
                self.last_touch_sampling = state.sampling_number;
                let count = state.count.clamp(0, 16) as usize;
                let mut seen: Vec<u32> = Vec::with_capacity(count);
                for touch in &state.touches[..count] {
                    let id = touch.finger_id;
                    seen.push(id);
                    let loc = (f64::from(touch.x), f64::from(touch.y));
                    let phase = match self.touches.insert(id, loc) {
                        None => TouchPhase::Started,
                        Some(_) => TouchPhase::Moved,
                    };
                    out.touch.push(Touch {
                        id: u64::from(id),
                        device_id: crate::event::DeviceId::dummy(),
                        phase,
                        location: crate::dpi::PhysicalPosition::new(loc.0, loc.1),
                        force: None,
                    });
                }
                // Fingers that vanished since the last sample ended, at their last position: a
                // lift must not report (0, 0), which would teleport a cursor bridged from touch.
                self.touches.retain(|id, loc| {
                    if seen.contains(id) {
                        true
                    } else {
                        let (x, y) = *loc;
                        out.touch.push(Touch {
                            id: u64::from(*id),
                            device_id: crate::event::DeviceId::dummy(),
                            phase: TouchPhase::Ended,
                            location: crate::dpi::PhysicalPosition::new(x, y),
                            force: None,
                        });
                        false
                    }
                });
            }
        }
    }
}

fn translate_modifiers(hid: u64) -> ModifiersState {
    let mut m = ModifiersState::empty();
    if hid & HID_MOD_SHIFT != 0 {
        m |= ModifiersState::SHIFT;
    }
    if hid & HID_MOD_CONTROL != 0 {
        m |= ModifiersState::CONTROL;
    }
    if hid & (HID_MOD_LEFT_ALT | HID_MOD_RIGHT_ALT) != 0 {
        m |= ModifiersState::ALT;
    }
    if hid & HID_MOD_GUI != 0 {
        m |= ModifiersState::SUPER;
    }
    m
}
