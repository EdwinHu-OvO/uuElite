//! Foreground keyboard for the dedicated video window. Never register an input sink.
use std::mem::size_of;
use stream_protocol::{KeyAction, KeyboardInputPayload};
use windows::Win32::{
    Foundation::{HWND, LPARAM},
    System::Threading::GetCurrentThreadId,
    UI::{
        Input::{
            GetRawInputData, GetRegisteredRawInputDevices,
            Ime::{ImmAssociateContextEx, ImmDisableIME, HIMC},
            KeyboardAndMouse::{
                GetKeyState, MapVirtualKeyW, MAPVK_VK_TO_VSC_EX, VK_CAPITAL, VK_NUMLOCK, VK_PAUSE,
            },
            RegisterRawInputDevices, HRAWINPUT, RAWINPUT, RAWINPUTDEVICE, RAWINPUTHEADER,
            RAWKEYBOARD, RIDEV_NOHOTKEYS, RIDEV_NOLEGACY, RIDEV_REMOVE, RID_INPUT,
            RIM_TYPEKEYBOARD,
        },
        WindowsAndMessaging::{RIM_INPUT, RI_KEY_BREAK, RI_KEY_E0, RI_KEY_E1},
    },
};

const DEVICE_SIZE: u32 = size_of::<RAWINPUTDEVICE>() as u32;

/// Called once, before this thread creates its first top-level window.
pub fn disable_local_ime() -> bool {
    unsafe { ImmDisableIME(GetCurrentThreadId()).as_bool() }
}

/// Windows may still assign a default input context after ImmDisableIME.
/// Detach it before the video window can receive its first focus message.
pub fn detach_ime(hwnd: HWND) -> bool {
    unsafe { ImmAssociateContextEx(hwnd, HIMC::default(), 0).as_bool() }
}

pub fn mapped_scan(scan: u16, swap: bool) -> u16 {
    if !swap {
        return scan;
    }
    match scan {
        0x1d => 0xe05b,
        0xe01d => 0xe05c,
        0xe05b => 0x1d,
        0xe05c => 0xe01d,
        other => other,
    }
}

fn scan_code(key: RAWKEYBOARD) -> Option<u16> {
    if key.MakeCode == 0xff || key.VKey >= 0xff {
        return None;
    }
    if key.VKey == VK_PAUSE.0 {
        return Some(0xe11d);
    }
    let flags = u32::from(key.Flags);
    if flags & RI_KEY_E1 != 0 {
        return None;
    }
    let scan = if key.MakeCode == 0 {
        // Some keyboards omit MakeCode for media keys.
        unsafe { MapVirtualKeyW(u32::from(key.VKey), MAPVK_VK_TO_VSC_EX) as u16 }
    } else if key.MakeCode > 0x7f {
        return None;
    } else if flags & RI_KEY_E0 != 0 && key.MakeCode != 0x36 && key.VKey != VK_NUMLOCK.0 {
        0xe000 | key.MakeCode
    } else {
        key.MakeCode
    };
    matches!(scan, 1..=0x7f | 0xe001..=0xe07f).then_some(scan)
}

#[derive(Debug, PartialEq, Eq)]
pub enum Command {
    Key(KeyboardInputPayload),
    Fullscreen,
    Close,
}

#[derive(Default)]
struct Pressed {
    // Store the mapping chosen on make, even if a setting changes before break.
    keys: Vec<(u16, u16)>,
    caps: bool,
    local_f4: bool,
}

impl Pressed {
    fn update(&mut self, key: RAWKEYBOARD, swap: bool) -> Option<Command> {
        let scan = scan_code(key)?;
        let found = self.keys.iter().position(|&(code, _)| code == scan);
        let (action, mapped) = if u32::from(key.Flags) & RI_KEY_BREAK != 0 {
            (KeyAction::Up, self.keys.swap_remove(found?).1)
        } else if let Some(i) = found {
            (KeyAction::Repeat, self.keys[i].1)
        } else {
            let mapped = mapped_scan(scan, swap);
            self.keys.push((scan, mapped));
            (KeyAction::Down, mapped)
        };
        if scan == 0x57 {
            return (action == KeyAction::Down).then_some(Command::Fullscreen);
        }
        if scan == 0x3e {
            if action == KeyAction::Down {
                self.local_f4 = self.keys.iter().any(|&(k, _)| matches!(k, 0x38 | 0xe038));
            }
            if self.local_f4 {
                return (action == KeyAction::Down).then_some(Command::Close);
            }
        }
        if scan == 0x3a && action == KeyAction::Down {
            self.caps = !self.caps;
        }
        Some(Command::Key(KeyboardInputPayload {
            scan_code: mapped,
            action,
            caps_lock: self.caps,
        }))
    }
}

#[derive(Default)]
pub struct Keyboard {
    registered: bool,
    pressed: Pressed,
}

impl Keyboard {
    pub fn enabled(&self) -> bool {
        self.registered
    }

    pub fn focus(&mut self, hwnd: HWND) -> bool {
        if self.registered {
            return true;
        }
        // Registration is process-wide per usage. If another component owns
        // this keyboard or enumeration fails, keep the legacy message path.
        let mut devices = [RAWINPUTDEVICE::default(); 16];
        let mut count = devices.len() as u32;
        unsafe {
            let n =
                GetRegisteredRawInputDevices(Some(devices.as_mut_ptr()), &mut count, DEVICE_SIZE)
                    as usize;
            if n > devices.len()
                || devices[..n]
                    .iter()
                    .any(|d| d.usUsagePage == 1 && matches!(d.usUsage, 0 | 6))
            {
                return false;
            }
            self.pressed.caps = GetKeyState(i32::from(VK_CAPITAL.0)) & 1 != 0;
            let device = RAWINPUTDEVICE {
                usUsagePage: 1,
                usUsage: 6,
                dwFlags: RIDEV_NOLEGACY | RIDEV_NOHOTKEYS,
                hwndTarget: hwnd,
            };
            self.registered = RegisterRawInputDevices(&[device], DEVICE_SIZE).is_ok();
        }
        self.registered
    }

    pub fn blur(&mut self) {
        self.pressed.keys.clear();
        self.pressed.local_f4 = false;
        if self.registered {
            let device = RAWINPUTDEVICE {
                usUsagePage: 1,
                usUsage: 6,
                dwFlags: RIDEV_REMOVE,
                hwndTarget: HWND::default(),
            };
            self.registered = unsafe { RegisterRawInputDevices(&[device], DEVICE_SIZE) }.is_err();
        }
    }

    /// The caller must still give WM_INPUT to DefWindowProcW after this call.
    pub fn read(&mut self, lp: LPARAM, swap: bool) -> Option<Command> {
        if !self.registered {
            return None;
        }
        let mut input = RAWINPUT::default();
        let mut size = size_of::<RAWINPUT>() as u32;
        let n = unsafe {
            GetRawInputData(
                HRAWINPUT(lp.0 as *mut _),
                RID_INPUT,
                Some(std::ptr::from_mut(&mut input).cast()),
                &mut size,
                size_of::<RAWINPUTHEADER>() as u32,
            )
        };
        if n < (size_of::<RAWINPUTHEADER>() + size_of::<RAWKEYBOARD>()) as u32
            || n > size_of::<RAWINPUT>() as u32
            || n != input.header.dwSize
            || input.header.dwType != RIM_TYPEKEYBOARD.0
            || input.header.wParam.0 != RIM_INPUT as usize
        {
            return None;
        }
        // The byte count and dwType above establish the RAWKEYBOARD union member.
        self.pressed.update(unsafe { input.data.keyboard }, swap)
    }
}

impl Drop for Keyboard {
    fn drop(&mut self) {
        self.blur();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use KeyAction::*;

    fn raw(scan: u16, flags: u32) -> RAWKEYBOARD {
        RAWKEYBOARD {
            MakeCode: scan,
            Flags: flags as u16,
            ..Default::default()
        }
    }

    #[test]
    #[ignore = "requires a Windows desktop with IME support"]
    fn video_thread_has_no_local_ime_context() -> windows::core::Result<()> {
        use windows::{
            core::w,
            Win32::UI::{
                Input::Ime::{ImmGetContext, ImmReleaseContext},
                WindowsAndMessaging::*,
            },
        };
        assert!(disable_local_ime());
        unsafe {
            let hwnd = CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("STATIC"),
                w!(""),
                WS_OVERLAPPEDWINDOW,
                0,
                0,
                320,
                180,
                None,
                None,
                None,
                None,
            )?;
            assert!(detach_ime(hwnd));
            let context = ImmGetContext(hwnd);
            if !context.is_invalid() {
                let _ = ImmReleaseContext(hwnd, context);
            }
            DestroyWindow(hwnd)?;
            assert!(context.is_invalid());
        }
        Ok(())
    }

    #[test]
    fn raw_registration_is_exclusive_and_released_on_blur() -> windows::core::Result<()> {
        use windows::{core::w, Win32::UI::WindowsAndMessaging::*};

        // A message-only window cannot become foreground or get actual keystrokes.
        unsafe {
            let hwnd = CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("STATIC"),
                w!(""),
                WINDOW_STYLE::default(),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                None,
                None,
            )?;
            let mut first = Keyboard::default();
            let mut second = Keyboard::default();
            assert!(first.focus(hwnd));
            assert!(!second.focus(hwnd));
            first.blur();
            assert!(!first.enabled());
            assert!(second.focus(hwnd));
            drop(second);
            assert!(first.focus(hwnd));
            first.blur();
            DestroyWindow(hwnd)
        }
    }

    fn key(scan_code: u16, action: KeyAction, caps_lock: bool) -> Option<Command> {
        Some(Command::Key(KeyboardInputPayload {
            scan_code,
            action,
            caps_lock,
        }))
    }

    #[test]
    fn raw_physical_keys_and_repeat_survive_mapping_changes() {
        let mut state = Pressed::default();
        assert_eq!(
            state.update(raw(0x1d, RI_KEY_E0), true),
            key(0xe05c, Down, false)
        );
        assert_eq!(state.update(raw(0x1e, 0), true), key(0x1e, Down, false));
        assert_eq!(state.update(raw(0x1e, 0), true), key(0x1e, Repeat, false));
        assert_eq!(
            state.update(raw(0x1e, RI_KEY_BREAK), true),
            key(0x1e, Up, false)
        );
        assert_eq!(
            state.update(raw(0x1d, RI_KEY_E0 | RI_KEY_BREAK), false),
            key(0xe05c, Up, false)
        );
        assert_eq!(
            state.update(raw(0x1c, RI_KEY_E0), false),
            key(0xe01c, Down, false)
        );
        assert_eq!(
            state.update(raw(0x36, RI_KEY_E0), false),
            key(0x36, Down, false)
        );
    }

    #[test]
    fn focus_loss_and_local_shortcuts() {
        let mut kb = Keyboard::default();
        assert_eq!(
            kb.pressed.update(raw(0x57, 0), false),
            Some(Command::Fullscreen)
        );
        assert_eq!(kb.pressed.update(raw(0x57, 0), false), None);
        assert_eq!(kb.pressed.update(raw(0x57, RI_KEY_BREAK), false), None);
        assert_eq!(
            kb.pressed.update(raw(0x38, 0), false),
            key(0x38, Down, false)
        );
        assert_eq!(kb.pressed.update(raw(0x3e, 0), false), Some(Command::Close));
        assert_eq!(kb.pressed.update(raw(0x3e, 0), false), None);
        assert_eq!(kb.pressed.update(raw(0x3e, RI_KEY_BREAK), false), None);
        kb.blur();
        assert_eq!(kb.pressed.update(raw(0x38, RI_KEY_BREAK), false), None);
        assert_eq!(
            kb.pressed.update(raw(0x3e, 0), false),
            key(0x3e, Down, false)
        );
    }

    #[test]
    fn caps_pause_and_invalid_raw_input() {
        let mut state = Pressed::default();
        assert_eq!(state.update(raw(0x3a, 0), true), key(0x3a, Down, true));
        assert_eq!(state.update(raw(0x3a, 0), true), key(0x3a, Repeat, true));
        assert_eq!(state.update(raw(0xff, 0), true), None);
        assert_eq!(state.update(raw(0x1d, RI_KEY_E1), true), None);
        let pause = RAWKEYBOARD {
            VKey: VK_PAUSE.0,
            ..raw(0x1d, RI_KEY_E1)
        };
        assert_eq!(state.update(pause, true), key(0xe11d, Down, true));
    }
}
