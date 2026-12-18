//! Keep the swap chain at the negotiated size. Only its child HWND is resized.
use windows::{
    core::{w, Result, HRESULT},
    Win32::{
        Foundation::*,
        Graphics::Gdi::{InvalidateRect, ScreenToClient},
        UI::WindowsAndMessaging::*,
    },
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Viewport {
    left: i32,
    top: i32,
    width: i32,
    height: i32,
}

impl Viewport {
    fn fit(width: i32, height: i32, source: (u16, u16)) -> Self {
        if width <= 0 || height <= 0 || source.0 == 0 || source.1 == 0 {
            return Self::default();
        }
        let (w, h) = (i64::from(width), i64::from(height));
        let (sw, sh) = (i64::from(source.0), i64::from(source.1));
        let (vw, vh) = if w * sh <= h * sw {
            (width, ((w * sh + sw / 2) / sw).max(1) as i32)
        } else {
            (((h * sw + sh / 2) / sh).max(1) as i32, height)
        };
        Self {
            left: (width - vw) / 2,
            top: (height - vh) / 2,
            width: vw,
            height: vh,
        }
    }

    /// Only an existing drag is allowed to extend beyond the image.
    pub fn normalized(self, x: i32, y: i32, drag: bool) -> Option<(u16, u16)> {
        if self.width == 0 || self.height == 0 {
            return None;
        }
        let x = x.saturating_sub(self.left);
        let y = y.saturating_sub(self.top);
        if !drag && (!(0..self.width).contains(&x) || !(0..self.height).contains(&y)) {
            return None;
        }
        let axis = |v: i32, extent: i32| {
            let end = extent - 1;
            (i64::from(v.clamp(0, end)) * 65535 / i64::from(end.max(1))) as u16
        };
        Some((axis(x, self.width), axis(y, self.height)))
    }

    pub fn contains_cursor(self, parent: HWND) -> bool {
        let mut pt = POINT::default();
        unsafe {
            GetCursorPos(&mut pt).is_ok()
                && ScreenToClient(parent, &mut pt).as_bool()
                && self.normalized(pt.x, pt.y, false).is_some()
        }
    }
}

pub struct VideoSurface {
    pub hwnd: HWND,
    pub area: Viewport,
    source: (u16, u16),
}

unsafe extern "system" fn surface_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
        WM_ERASEBKGND => LRESULT(1),
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

impl VideoSurface {
    pub fn create(parent: HWND, instance: HINSTANCE, source: (u16, u16)) -> Result<Self> {
        let class = WNDCLASSW {
            lpfnWndProc: Some(surface_proc),
            hInstance: instance,
            lpszClassName: w!("uuEliteVideoSurface"),
            ..Default::default()
        };
        unsafe {
            if RegisterClassW(&class) == 0 {
                let e = windows::core::Error::from_thread();
                if e.code() != HRESULT::from_win32(ERROR_CLASS_ALREADY_EXISTS.0) {
                    return Err(e);
                }
            }
            let hwnd = CreateWindowExW(
                WS_EX_NOPARENTNOTIFY,
                class.lpszClassName,
                w!(""),
                WS_CHILD | WS_DISABLED | WS_VISIBLE,
                0,
                0,
                1,
                1,
                Some(parent),
                None,
                Some(instance),
                None,
            )?;
            let mut surface = Self {
                hwnd,
                area: Viewport::default(),
                source,
            };
            surface.layout(parent)?;
            Ok(surface)
        }
    }

    pub fn layout(&mut self, parent: HWND) -> Result<()> {
        let mut rect = RECT::default();
        unsafe {
            GetClientRect(parent, &mut rect)?;
        }
        let next = Viewport::fit(rect.right - rect.left, rect.bottom - rect.top, self.source);
        if next == self.area {
            return Ok(());
        }
        unsafe {
            SetWindowPos(
                self.hwnd,
                None,
                next.left,
                next.top,
                next.width,
                next.height,
                SWP_NOACTIVATE | SWP_NOZORDER,
            )?;
            self.area = next;
            // The parent clips out the GPU child. Clear exposed margins even
            // when the source desktop is idle and no new frame is presented.
            let _ = InvalidateRect(Some(parent), None, true);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aspect_fit_centers_and_preserves_the_complete_frame() {
        let wide = Viewport::fit(2560, 1080, (5120, 2880));
        assert_eq!(
            wide,
            Viewport {
                left: 320,
                top: 0,
                width: 1920,
                height: 1080
            }
        );
        let tall = Viewport::fit(1280, 1024, (3840, 2160));
        assert_eq!(
            tall,
            Viewport {
                left: 0,
                top: 152,
                width: 1280,
                height: 720
            }
        );
        assert_eq!(
            Viewport::fit(1920, 1080, (1080, 1920)),
            Viewport {
                left: 656,
                top: 0,
                width: 608,
                height: 1080
            }
        );
        for src in [(1280, 720), (2560, 1664), (5120, 2880), (1080, 1920)] {
            for w in [1, 2, 31, 233, 1280, 1920, 32767] {
                for h in [1, 2, 31, 701, 1080, 2160, 32767] {
                    let v = Viewport::fit(w, h, src);
                    assert!(v.width == w || v.height == h);
                    assert!(
                        v.left >= 0 && v.top >= 0 && v.left + v.width <= w && v.top + v.height <= h
                    );
                    assert!(
                        (w - v.width - 2 * v.left).abs() <= 1
                            && (h - v.height - 2 * v.top).abs() <= 1
                    );
                    if v.width > 1 && v.height > 1 {
                        let diff = (v.width * i32::from(src.1) - v.height * i32::from(src.0)).abs();
                        assert!(2 * diff <= i32::from(src.0.max(src.1)));
                    }
                }
            }
        }
    }

    #[test]
    fn borders_are_inert_but_drags_clamp_to_the_image() {
        let v = Viewport::fit(1280, 1024, (1920, 1080));
        assert_eq!(v.normalized(0, 151, false), None);
        assert_eq!(v.normalized(0, 152, false), Some((0, 0)));
        assert_eq!(v.normalized(1279, 871, false), Some((65535, 65535)));
        assert_eq!(v.normalized(1279, 872, false), None);
        assert_eq!(v.normalized(-13, 910, true), Some((0, 65535)));
        let wide = Viewport::fit(2560, 1080, (1920, 1080));
        assert_eq!(wide.normalized(319, 0, false), None);
        assert_eq!(wide.normalized(2240, 0, false), None);
        assert_eq!(wide.normalized(2500, -9, true), Some((65535, 0)));
        assert_eq!(
            Viewport::fit(0, 0, (5120, 2880)).normalized(0, 0, true),
            None
        );
        assert_eq!(
            Viewport::fit(1, 1, (5120, 2880)).normalized(0, 0, false),
            Some((0, 0))
        );
    }

    #[test]
    fn hidden_hwnd_tracks_resize_without_taking_focus() -> Result<()> {
        unsafe {
            let instance = windows::Win32::System::LibraryLoader::GetModuleHandleW(None)?.into();
            let parent = CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("STATIC"),
                w!(""),
                WS_POPUP | WS_CLIPCHILDREN,
                0,
                0,
                1280,
                720,
                None,
                None,
                Some(instance),
                None,
            )?;
            let mut surface = VideoSurface::create(parent, instance, (5120, 2880))?;
            for (w, h) in [(1280, 720), (2400, 900), (801, 1300), (1920, 1080)] {
                SetWindowPos(parent, None, 0, 0, w, h, SWP_NOZORDER | SWP_NOACTIVATE)?;
                surface.layout(parent)?;
                let mut rect = RECT::default();
                GetWindowRect(surface.hwnd, &mut rect)?;
                let mut pt = POINT {
                    x: rect.left,
                    y: rect.top,
                };
                assert!(ScreenToClient(parent, &mut pt).as_bool());
                assert_eq!(surface.area, Viewport::fit(w, h, (5120, 2880)));
                assert_eq!((pt.x, pt.y), (surface.area.left, surface.area.top));
                assert_eq!(
                    (rect.right - rect.left, rect.bottom - rect.top),
                    (surface.area.width, surface.area.height)
                );
                assert!(!IsWindowVisible(parent).as_bool());
            }
            DestroyWindow(parent)
        }
    }
}
