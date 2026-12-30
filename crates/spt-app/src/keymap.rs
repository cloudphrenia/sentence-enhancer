use objc2_app_kit::{NSEvent, NSEventModifierFlags};
use winit::keyboard::{KeyCode, ModifiersState, PhysicalKey};

/// Map a `winit` physical key code to the exact Classic Mac OS ADB virtual keycode
/// (`Events.h` / `HIToolbox/Events.h`), including the numeric keypad for 10-key lessons.
pub fn physical_to_mac_keycode(key: PhysicalKey) -> u8 {
    let PhysicalKey::Code(code) = key else {
        return 0;
    };
    match code {
        KeyCode::KeyA => 0x00,
        KeyCode::KeyS => 0x01,
        KeyCode::KeyD => 0x02,
        KeyCode::KeyF => 0x03,
        KeyCode::KeyH => 0x04,
        KeyCode::KeyG => 0x05,
        KeyCode::KeyZ => 0x06,
        KeyCode::KeyX => 0x07,
        KeyCode::KeyC => 0x08,
        KeyCode::KeyV => 0x09,
        KeyCode::KeyB => 0x0B,
        KeyCode::KeyQ => 0x0C,
        KeyCode::KeyW => 0x0D,
        KeyCode::KeyE => 0x0E,
        KeyCode::KeyR => 0x0F,
        KeyCode::KeyY => 0x10,
        KeyCode::KeyT => 0x11,
        KeyCode::Digit1 => 0x12,
        KeyCode::Digit2 => 0x13,
        KeyCode::Digit3 => 0x14,
        KeyCode::Digit4 => 0x15,
        KeyCode::Digit6 => 0x16,
        KeyCode::Digit5 => 0x17,
        KeyCode::Equal => 0x18,
        KeyCode::Digit9 => 0x19,
        KeyCode::Digit7 => 0x1A,
        KeyCode::Minus => 0x1B,
        KeyCode::Digit8 => 0x1C,
        KeyCode::Digit0 => 0x1D,
        KeyCode::BracketRight => 0x1E,
        KeyCode::KeyO => 0x1F,
        KeyCode::KeyU => 0x20,
        KeyCode::BracketLeft => 0x21,
        KeyCode::KeyI => 0x22,
        KeyCode::KeyP => 0x23,
        KeyCode::Enter => 0x24,
        KeyCode::KeyL => 0x25,
        KeyCode::KeyJ => 0x26,
        KeyCode::Quote => 0x27,
        KeyCode::KeyK => 0x28,
        KeyCode::Semicolon => 0x29,
        KeyCode::Backslash => 0x2A,
        KeyCode::Comma => 0x2B,
        KeyCode::Slash => 0x2C,
        KeyCode::KeyN => 0x2D,
        KeyCode::KeyM => 0x2E,
        KeyCode::Period => 0x2F,
        KeyCode::Tab => 0x30,
        KeyCode::Space => 0x31,
        KeyCode::Backquote => 0x32,
        KeyCode::Backspace => 0x33,
        KeyCode::Escape => 0x35,
        KeyCode::NumpadDecimal => 0x41,
        KeyCode::NumpadMultiply => 0x43,
        KeyCode::NumpadAdd => 0x45,
        KeyCode::NumLock => 0x47,
        KeyCode::NumpadDivide => 0x4B,
        KeyCode::NumpadEnter => 0x4C,
        KeyCode::NumpadSubtract => 0x4E,
        KeyCode::NumpadEqual => 0x51,
        KeyCode::Numpad0 => 0x52,
        KeyCode::Numpad1 => 0x53,
        KeyCode::Numpad2 => 0x54,
        KeyCode::Numpad3 => 0x55,
        KeyCode::Numpad4 => 0x56,
        KeyCode::Numpad5 => 0x57,
        KeyCode::Numpad6 => 0x58,
        KeyCode::Numpad7 => 0x59,
        KeyCode::Numpad8 => 0x5B,
        KeyCode::Numpad9 => 0x5C,
        KeyCode::Delete => 0x75,
        KeyCode::ArrowLeft => 0x7B,
        KeyCode::ArrowRight => 0x7C,
        KeyCode::ArrowDown => 0x7D,
        KeyCode::ArrowUp => 0x7E,
        _ => 0x00,
    }
}

/// Map a `winit` key event to its Classic Mac OS ASCII / control character byte.
pub fn event_to_mac_char(key: PhysicalKey, text: Option<&str>) -> Option<u8> {
    if let PhysicalKey::Code(code) = key {
        match code {
            KeyCode::Enter => return Some(0x0D),       // CR
            KeyCode::NumpadEnter => return Some(0x03), // ETX (Mac Enter)
            KeyCode::Tab => return Some(0x09),
            KeyCode::Backspace => return Some(0x08),
            KeyCode::Delete => return Some(0x7F),
            KeyCode::Escape => return Some(0x1B),
            KeyCode::ArrowLeft => return Some(0x1C),
            KeyCode::ArrowRight => return Some(0x1D),
            KeyCode::ArrowUp => return Some(0x1E),
            KeyCode::ArrowDown => return Some(0x1F),
            KeyCode::Space => return Some(b' '),
            _ => {}
        }
    }
    if let Some(t) = text {
        if let Some(ch) = t.chars().next() {
            let code = ch as u32;
            if (0x20..=0x7E).contains(&code) {
                return Some(code as u8);
            }
        }
    }
    None
}

/// Query live macOS Caps Lock state via AppKit (`NSEvent.modifierFlags`).
pub fn caps_lock_active() -> bool {
    unsafe {
        NSEvent::modifierFlags_class().contains(NSEventModifierFlags::NSEventModifierFlagCapsLock)
    }
}

/// Convert `winit` `ModifiersState` + live Caps Lock into Classic Mac OS `EventModifiers` bits.
pub fn modifiers_to_mac(m: ModifiersState, caps_lock: bool) -> u16 {
    let mut bits: u16 = 0;
    if m.super_key() {
        bits |= 0x0100; // cmdKey
    }
    if m.shift_key() {
        bits |= 0x0200; // shiftKey
    }
    if caps_lock {
        bits |= 0x0400; // alphaLock (Caps Lock)
    }
    if m.alt_key() {
        bits |= 0x0800; // optionKey
    }
    if m.control_key() {
        bits |= 0x1000; // controlKey
    }
    bits
}
