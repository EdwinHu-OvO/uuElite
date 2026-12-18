// Adapted from uulan crates/core/src/keymap.rs (MIT, see LICENSE-uulan).

/// Scancode -> macOS virtual key code (kVK_*).
#[rustfmt::skip]
const MAC: &[(u16, u16)] = &[
    (0x01, 0x35), // Esc
    (0x02, 0x12), (0x03, 0x13), (0x04, 0x14), (0x05, 0x15), (0x06, 0x17), // 1-5
    (0x07, 0x16), (0x08, 0x1A), (0x09, 0x1C), (0x0A, 0x19), (0x0B, 0x1D), // 6-0
    (0x0C, 0x1B), // -
    (0x0D, 0x18), // =
    (0x0E, 0x33), // Backspace
    (0x0F, 0x30), // Tab
    (0x10, 0x0C), (0x11, 0x0D), (0x12, 0x0E), (0x13, 0x0F), (0x14, 0x11), // Q W E R T
    (0x15, 0x10), (0x16, 0x20), (0x17, 0x22), (0x18, 0x1F), (0x19, 0x23), // Y U I O P
    (0x1A, 0x21), // [
    (0x1B, 0x1E), // ]
    (0x1C, 0x24), // Enter
    (0x1D, 0x3B), // Left Ctrl -> Control
    (0x1E, 0x00), (0x1F, 0x01), (0x20, 0x02), (0x21, 0x03), (0x22, 0x05), // A S D F G
    (0x23, 0x04), (0x24, 0x26), (0x25, 0x28), (0x26, 0x25),               // H J K L
    (0x27, 0x29), // ;
    (0x28, 0x27), // '
    (0x29, 0x32), // `
    (0x2A, 0x38), // Left Shift
    (0x2B, 0x2A), // backslash
    (0x2C, 0x06), (0x2D, 0x07), (0x2E, 0x08), (0x2F, 0x09), (0x30, 0x0B), // Z X C V B
    (0x31, 0x2D), (0x32, 0x2E),                                           // N M
    (0x33, 0x2B), // ,
    (0x34, 0x2F), // .
    (0x35, 0x2C), // /
    (0x36, 0x3C), // Right Shift
    (0x37, 0x43), // Keypad *
    (0x38, 0x3A), // Left Alt -> Option
    (0x39, 0x31), // Space
    (0x3A, 0x39), // Caps Lock
    (0x3B, 0x7A), (0x3C, 0x78), (0x3D, 0x63), (0x3E, 0x76), (0x3F, 0x60), // F1-F5
    (0x40, 0x61), (0x41, 0x62), (0x42, 0x64), (0x43, 0x65), (0x44, 0x6D), // F6-F10
    (0x45, 0x47), // Num Lock -> Keypad Clear
    (0x46, 0x6B), // Scroll Lock -> F14
    (0x47, 0x59), (0x48, 0x5B), (0x49, 0x5C), // KP 7 8 9
    (0x4A, 0x4E), // KP -
    (0x4B, 0x56), (0x4C, 0x57), (0x4D, 0x58), // KP 4 5 6
    (0x4E, 0x45), // KP +
    (0x4F, 0x53), (0x50, 0x54), (0x51, 0x55), // KP 1 2 3
    (0x52, 0x52), // KP 0
    (0x53, 0x41), // KP .
    (0x56, 0x0A), // ISO extra key
    (0x57, 0x67), (0x58, 0x6F), // F11 F12
    (0x64, 0x69), (0x65, 0x6B), (0x66, 0x71), (0x67, 0x6A), // F13-F16
    (0x68, 0x40), (0x69, 0x4F), (0x6A, 0x50), (0x6B, 0x5A), // F17-F20
    (0x70, 0x68), // JIS Kana
    (0x73, 0x5E), // JIS Ro (_)
    (0x7B, 0x66), // JIS Muhenkan -> Eisu
    (0x7D, 0x5D), // JIS Yen
    (0x7E, 0x5F), // KP , (JIS/BR)
    (0xE01C, 0x4C), // KP Enter
    (0xE01D, 0x3E), // Right Ctrl -> Right Control
    (0xE020, 0x4A), // Mute
    (0xE02E, 0x49), // Volume Down
    (0xE030, 0x48), // Volume Up
    (0xE035, 0x4B), // KP /
    (0xE036, 0x3C), // Right Shift: the Windows viewer up to 0.5.0 sends it as extended
    (0xE037, 0x69), // Print Screen -> F13
    (0xE038, 0x3D), // Right Alt -> Right Option
    (0xE047, 0x73), // Home
    (0xE048, 0x7E), // Up
    (0xE049, 0x74), // Page Up
    (0xE04B, 0x7B), // Left
    (0xE04D, 0x7C), // Right
    (0xE04F, 0x77), // End
    (0xE050, 0x7D), // Down
    (0xE051, 0x79), // Page Down
    (0xE052, 0x72), // Insert -> Help
    (0xE053, 0x75), // Delete -> Forward Delete
    (0xE05B, 0x37), // Left Win -> Command
    (0xE05C, 0x36), // Right Win -> Right Command
    (0xE05D, 0x6E), // Menu -> Contextual Menu
    (0xE11D, 0x71), // Pause -> F15
];

/// The macOS key code a scancode is injected as.
pub fn to_mac(sc: u16) -> Option<u16> {
    MAC.iter().find(|&&(s, _)| s == sc).map(|&(_, k)| k)
}

use stream_protocol::{KeyAction, KeyboardInputPayload};

// CoreGraphics modifier masks plus the left/right device bits.
fn modifier(kc: u16) -> u64 {
    match kc {
        0x38 => (1 << 17) | 0x02,
        0x3c => (1 << 17) | 0x04,
        0x3b => (1 << 18) | 0x01,
        0x3e => (1 << 18) | 0x2000,
        0x3a => (1 << 19) | 0x20,
        0x3d => (1 << 19) | 0x40,
        0x37 => (1 << 20) | 0x08,
        0x36 => (1 << 20) | 0x10,
        _ => 0,
    }
}

pub fn key_flags(kc: u16) -> u64 {
    const PAD: u64 = 1 << 21;
    const FUNCTION: u64 = 1 << 23;
    match kc {
        0x7b..=0x7e => FUNCTION | PAD,
        0x40
        | 0x4f
        | 0x50
        | 0x5a
        | 0x60..=0x65
        | 0x67
        | 0x69..=0x6b
        | 0x6d
        | 0x6f
        | 0x71..=0x77
        | 0x78..=0x7a => FUNCTION,
        0x41 | 0x43 | 0x45 | 0x47 | 0x4b | 0x4c | 0x4e | 0x51..=0x59 | 0x5b | 0x5c => PAD,
        _ => 0,
    }
}

#[derive(Default)]
pub struct Keyboard {
    held: Vec<u16>,
    caps_lock: bool,
}

impl Keyboard {
    pub fn flags(&self) -> u64 {
        self.held
            .iter()
            .fold(u64::from(self.caps_lock) << 16, |f, &kc| f | modifier(kc))
    }

    pub fn update(&mut self, event: KeyboardInputPayload) -> Option<u16> {
        let kc = to_mac(event.scan_code)?;
        self.caps_lock = event.caps_lock;
        if kc == 0x39 {
            // Use the viewer's Caps Lock flag without changing the host's global lock.
            return None;
        }
        let index = self.held.iter().position(|&key| key == kc);
        match (event.action, index) {
            (KeyAction::Down, None) => self.held.push(kc),
            (KeyAction::Repeat, Some(_)) if modifier(kc) == 0 => {}
            (KeyAction::Up, Some(i)) => {
                self.held.remove(i);
            }
            _ => return None,
        }
        Some(kc)
    }

    pub fn release_next(&mut self) -> Option<u16> {
        self.caps_lock = false;
        self.held.pop()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modifiers_repeat_and_disconnect() {
        let mut keyboard = Keyboard::default();
        let event = |scan_code, action| KeyboardInputPayload {
            scan_code,
            action,
            caps_lock: false,
        };
        use KeyAction::*;
        assert_eq!(keyboard.update(event(0x2a, Down)), Some(0x38));
        assert_eq!(keyboard.update(event(0x36, Down)), Some(0x3c));
        assert_eq!(keyboard.update(event(0x2a, Up)), Some(0x38));
        assert_eq!(keyboard.flags(), (1 << 17) | 4);
        assert_eq!(keyboard.update(event(0x36, Repeat)), None);
        assert_eq!(keyboard.update(event(0x1e, Down)), Some(0));
        assert_eq!(keyboard.update(event(0x1e, Repeat)), Some(0));
        assert_eq!(keyboard.release_next(), Some(0));
        assert_eq!(keyboard.release_next(), Some(0x3c));
        assert_eq!(keyboard.flags(), 0);
        assert_eq!(keyboard.update(event(0x1e, Repeat)), None);
        assert_eq!(keyboard.update(event(0x1e, Up)), None);
        assert_eq!(to_mac(0xe05b), Some(0x37));
        assert_eq!(to_mac(0xe048), Some(0x7e));
    }
}
