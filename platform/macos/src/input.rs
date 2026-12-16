use poc_session::{decode_mouse_input, Runtime, INPUT_PORT};
use std::{
    ffi::c_void,
    net::UdpSocket,
    sync::{atomic::Ordering, Arc},
    time::{Duration, Instant},
};
use stream_protocol::{
    MouseButton, MouseEventKind, MouseInputPayload, MOUSE_MASK_BACK, MOUSE_MASK_FORWARD,
    MOUSE_MASK_LEFT, MOUSE_MASK_MIDDLE, MOUSE_MASK_RIGHT,
};

#[repr(C)]
#[derive(Clone, Copy)]
struct CGPoint {
    x: f64,
    y: f64,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct CGSize {
    width: f64,
    height: f64,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct CGRect {
    origin: CGPoint,
    size: CGSize,
}

const K_CG_HID_EVENT_TAP: u32 = 0;
const K_CG_EVENT_LEFT_MOUSE_DOWN: u32 = 1;
const K_CG_EVENT_LEFT_MOUSE_UP: u32 = 2;
const K_CG_EVENT_RIGHT_MOUSE_DOWN: u32 = 3;
const K_CG_EVENT_RIGHT_MOUSE_UP: u32 = 4;
const K_CG_EVENT_MOUSE_MOVED: u32 = 5;
const K_CG_EVENT_LEFT_MOUSE_DRAGGED: u32 = 6;
const K_CG_EVENT_RIGHT_MOUSE_DRAGGED: u32 = 7;
const K_CG_EVENT_OTHER_MOUSE_DOWN: u32 = 25;
const K_CG_EVENT_OTHER_MOUSE_UP: u32 = 26;
const K_CG_EVENT_OTHER_MOUSE_DRAGGED: u32 = 27;

const K_CG_MOUSE_BUTTON_LEFT: u32 = 0;
const K_CG_MOUSE_BUTTON_RIGHT: u32 = 1;
const K_CG_MOUSE_BUTTON_CENTER: u32 = 2;
const K_CG_MOUSE_EVENT_CLICK_STATE: u32 = 1;
const K_CG_SCROLL_EVENT_UNIT_PIXEL: u32 = 0;

#[link(name = "ApplicationServices", kind = "framework")]
extern "C" {
    fn AXIsProcessTrusted() -> bool;
}

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGDisplayBounds(display: u32) -> CGRect;
    fn CGEventCreateMouseEvent(
        source: *const c_void,
        mouse_type: u32,
        mouse_cursor_position: CGPoint,
        mouse_button: u32,
    ) -> *mut c_void;
    fn CGEventCreateScrollWheelEvent(
        source: *const c_void,
        units: u32,
        wheel_count: u32,
        wheel1: i32,
        ...
    ) -> *mut c_void;
    fn CGEventSetIntegerValueField(event: *mut c_void, field: u32, value: i64);
    fn CGEventPost(tap: u32, event: *mut c_void);
    fn CFRelease(cf: *const c_void);
}

pub fn accessibility_trusted() -> bool {
    unsafe { AXIsProcessTrusted() }
}

struct MouseInjector {
    display_id: u32,
    bounds: CGRect,
    bounds_refreshed: Instant,
    last_seq: Option<u32>,
    last_click_at: Instant,
    last_click_btn: MouseButton,
    last_click_pos: CGPoint,
    click_count: i64,
}

impl MouseInjector {
    fn new(display_id: u32) -> Self {
        let bounds = unsafe { CGDisplayBounds(display_id) };
        Self {
            display_id,
            bounds,
            bounds_refreshed: Instant::now(),
            last_seq: None,
            last_click_at: Instant::now() - Duration::from_secs(10),
            last_click_btn: MouseButton::None,
            last_click_pos: CGPoint { x: 0.0, y: 0.0 },
            click_count: 1,
        }
    }

    fn map_point(&mut self, x_norm: u16, y_norm: u16) -> CGPoint {
        if self.bounds_refreshed.elapsed() >= Duration::from_secs(2) {
            self.bounds = unsafe { CGDisplayBounds(self.display_id) };
            self.bounds_refreshed = Instant::now();
        }
        let max_x = (self.bounds.size.width - 1.0).max(0.0);
        let max_y = (self.bounds.size.height - 1.0).max(0.0);
        CGPoint {
            x: self.bounds.origin.x + (f64::from(x_norm) / 65535.0) * max_x,
            y: self.bounds.origin.y + (f64::from(y_norm) / 65535.0) * max_y,
        }
    }

    fn is_newer_seq(seq: u32, prev: u32) -> bool {
        let diff = seq.wrapping_sub(prev);
        diff != 0 && diff < 0x8000_0000
    }

    fn post_mouse(&self, ev_type: u32, pos: CGPoint, cg_btn: u32, click_state: Option<i64>) {
        unsafe {
            let ev = CGEventCreateMouseEvent(std::ptr::null(), ev_type, pos, cg_btn);
            if ev.is_null() {
                return;
            }
            if let Some(count) = click_state {
                CGEventSetIntegerValueField(ev, K_CG_MOUSE_EVENT_CLICK_STATE, count);
            }
            CGEventPost(K_CG_HID_EVENT_TAP, ev);
            CFRelease(ev);
        }
    }

    fn apply(&mut self, msg: MouseInputPayload) {
        if let Some(prev) = self.last_seq {
            if !Self::is_newer_seq(msg.seq, prev) && msg.kind == MouseEventKind::Move {
                return;
            }
        }
        self.last_seq = Some(msg.seq);

        let pos = self.map_point(msg.x_norm, msg.y_norm);
        match msg.kind {
            MouseEventKind::Move => {
                let (ev_type, cg_btn) = if (msg.buttons_mask & MOUSE_MASK_LEFT) != 0 {
                    (K_CG_EVENT_LEFT_MOUSE_DRAGGED, K_CG_MOUSE_BUTTON_LEFT)
                } else if (msg.buttons_mask & MOUSE_MASK_RIGHT) != 0 {
                    (K_CG_EVENT_RIGHT_MOUSE_DRAGGED, K_CG_MOUSE_BUTTON_RIGHT)
                } else if (msg.buttons_mask & MOUSE_MASK_MIDDLE) != 0 {
                    (K_CG_EVENT_OTHER_MOUSE_DRAGGED, K_CG_MOUSE_BUTTON_CENTER)
                } else if (msg.buttons_mask & MOUSE_MASK_BACK) != 0 {
                    (K_CG_EVENT_OTHER_MOUSE_DRAGGED, 3)
                } else if (msg.buttons_mask & MOUSE_MASK_FORWARD) != 0 {
                    (K_CG_EVENT_OTHER_MOUSE_DRAGGED, 4)
                } else {
                    (K_CG_EVENT_MOUSE_MOVED, K_CG_MOUSE_BUTTON_LEFT)
                };
                self.post_mouse(ev_type, pos, cg_btn, None);
            }
            MouseEventKind::ButtonDown => {
                let now = Instant::now();
                let near = (pos.x - self.last_click_pos.x).abs() <= 5.0
                    && (pos.y - self.last_click_pos.y).abs() <= 5.0;
                if msg.button == self.last_click_btn
                    && near
                    && now.duration_since(self.last_click_at) <= Duration::from_millis(500)
                {
                    self.click_count = (self.click_count + 1).min(3);
                } else {
                    self.click_count = 1;
                }
                self.last_click_at = now;
                self.last_click_btn = msg.button;
                self.last_click_pos = pos;
                if let Some((ev_type, cg_btn)) = button_down_event(msg.button) {
                    self.post_mouse(ev_type, pos, cg_btn, Some(self.click_count));
                }
            }
            MouseEventKind::ButtonUp => {
                if let Some((ev_type, cg_btn)) = button_up_event(msg.button) {
                    self.post_mouse(ev_type, pos, cg_btn, Some(self.click_count));
                }
            }
            MouseEventKind::Wheel => {
                // Convert Win32 WHEEL_DELTA (120/notch) into smooth pixel scroll deltas.
                let dy = (i32::from(msg.wheel_y) * 3) / 10;
                let dx = -(i32::from(msg.wheel_x) * 3) / 10;
                if dy != 0 || dx != 0 {
                    unsafe {
                        let ev = CGEventCreateScrollWheelEvent(
                            std::ptr::null(),
                            K_CG_SCROLL_EVENT_UNIT_PIXEL,
                            2,
                            dy,
                            dx,
                        );
                        if !ev.is_null() {
                            CGEventPost(K_CG_HID_EVENT_TAP, ev);
                            CFRelease(ev);
                        }
                    }
                }
            }
        }
    }
}

fn button_down_event(btn: MouseButton) -> Option<(u32, u32)> {
    match btn {
        MouseButton::Left => Some((K_CG_EVENT_LEFT_MOUSE_DOWN, K_CG_MOUSE_BUTTON_LEFT)),
        MouseButton::Right => Some((K_CG_EVENT_RIGHT_MOUSE_DOWN, K_CG_MOUSE_BUTTON_RIGHT)),
        MouseButton::Middle => Some((K_CG_EVENT_OTHER_MOUSE_DOWN, K_CG_MOUSE_BUTTON_CENTER)),
        MouseButton::Back => Some((K_CG_EVENT_OTHER_MOUSE_DOWN, 3)),
        MouseButton::Forward => Some((K_CG_EVENT_OTHER_MOUSE_DOWN, 4)),
        MouseButton::None => None,
    }
}

fn button_up_event(btn: MouseButton) -> Option<(u32, u32)> {
    match btn {
        MouseButton::Left => Some((K_CG_EVENT_LEFT_MOUSE_UP, K_CG_MOUSE_BUTTON_LEFT)),
        MouseButton::Right => Some((K_CG_EVENT_RIGHT_MOUSE_UP, K_CG_MOUSE_BUTTON_RIGHT)),
        MouseButton::Middle => Some((K_CG_EVENT_OTHER_MOUSE_UP, K_CG_MOUSE_BUTTON_CENTER)),
        MouseButton::Back => Some((K_CG_EVENT_OTHER_MOUSE_UP, 3)),
        MouseButton::Forward => Some((K_CG_EVENT_OTHER_MOUSE_UP, 4)),
        MouseButton::None => None,
    }
}

/// Spawn a dedicated blocking UDP listener on `bind:47002` that injects verified
/// Windows -> macOS mouse events via CoreGraphics with sub-millisecond wakeup latency
/// and 0% idle CPU.
pub fn spawn_mouse_receiver(
    rt: Arc<Runtime>,
    bind: String,
    display_id: u32,
) -> std::io::Result<std::thread::JoinHandle<()>> {
    let sock = UdpSocket::bind(format!("{bind}:{INPUT_PORT}"))?;
    sock.set_read_timeout(Some(Duration::from_millis(200)))?;
    std::thread::Builder::new()
        .name("mouse-input-rx".into())
        .spawn(move || {
            let mut injector = MouseInjector::new(display_id);
            let mut buf = [0u8; 128];
            let mut last_sid = 0u32;
            while !rt.quit.load(Ordering::Acquire) {
                let n = match sock.recv(&mut buf) {
                    Ok(n) => n,
                    Err(e)
                        if matches!(
                            e.kind(),
                            std::io::ErrorKind::WouldBlock
                                | std::io::ErrorKind::TimedOut
                                | std::io::ErrorKind::Interrupted
                        ) =>
                    {
                        continue;
                    }
                    Err(_) => break,
                };
                if !rt.connected.load(Ordering::Acquire) {
                    continue;
                }
                let sid = rt.session.load(Ordering::Acquire);
                if sid == 0 {
                    continue;
                }
                if sid != last_sid {
                    injector.last_seq = None;
                    last_sid = sid;
                }
                if let Some(msg) = decode_mouse_input(&buf[..n], sid) {
                    injector.apply(msg);
                }
            }
        })
}
