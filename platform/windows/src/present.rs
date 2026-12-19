use crate::{
    keyboard::{self, Keyboard},
    viewport::VideoSurface,
};
use poc_session::{input::InputSender, Runtime, StreamProfile};
use std::sync::{
    atomic::{AtomicBool, AtomicU32, Ordering},
    Arc,
};
use std::{
    ffi::c_void,
    mem::{size_of, ManuallyDrop},
    ptr,
    time::{Duration, Instant},
};
use stream_codec::BLOCK_PIXELS;
use stream_protocol::{
    CodecMode, InputEvent, KeyAction, KeyboardInputPayload, MouseButton, MouseEventKind,
    MouseInputPayload, MOUSE_MASK_BACK, MOUSE_MASK_FORWARD, MOUSE_MASK_LEFT, MOUSE_MASK_MIDDLE,
    MOUSE_MASK_RIGHT,
};
use windows::{
    core::{w, Interface, Result, BOOL, HRESULT},
    Win32::{
        Foundation::*,
        Graphics::{
            Direct3D::*,
            Direct3D12::*,
            Dxgi::{Common::*, *},
            Gdi::{
                GetMonitorInfoW, GetStockObject, MonitorFromWindow, ScreenToClient, BLACK_BRUSH,
                HBRUSH, MONITORINFO, MONITOR_DEFAULTTONEAREST,
            },
        },
        System::{LibraryLoader::GetModuleHandleW, Threading::*},
        UI::{
            Input::KeyboardAndMouse::{
                GetFocus, GetKeyState, ReleaseCapture, SetCapture, VK_CAPITAL, VK_F11, VK_F4,
                VK_PAUSE,
            },
            WindowsAndMessaging::*,
        },
    },
};

const WM_APP_DESTROY: u32 = WM_APP + 1;
const RESIZE_TIMER_ID: usize = 1;
const STATS_TIMER_ID: usize = 2;

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_DESTROY => {
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

struct StreamWindowState {
    sid: u32,
    surface: VideoSurface,
    keyboard: Keyboard,
    runtime: Arc<Runtime>,
    minimized: Arc<AtomicBool>,
    resizes: Arc<AtomicU32>,
    resize_stage: u32,
    input: Arc<InputSender>,
    mouse_seq: u32,
    buttons_mask: u8,
    last_norm: (u16, u16),
    fullscreen: bool,
    stats_bar: HWND,
    saved_style: i32,
    saved_rect: RECT,
}

impl StreamWindowState {
    unsafe fn update_stats(&self, hwnd: HWND) {
        let stats = if self.runtime.show_stats.load(Ordering::Relaxed) {
            self.runtime.performance.lock().unwrap().clone()
        } else {
            String::new()
        };
        unsafe {
            let title = if stats.is_empty() {
                "uuElite  ·  macOS  ·  F11 全屏".into()
            } else {
                format!("uuElite  ·  macOS  ·  {stats}")
            };
            let _ = SetWindowTextW(hwnd, &windows::core::HSTRING::from(title));
            if self.stats_bar.0.is_null() {
                return;
            }
            if self.fullscreen && !stats.is_empty() && !self.minimized.load(Ordering::Acquire) {
                let mut r = RECT::default();
                let _ = GetWindowRect(hwnd, &mut r);
                let width = (r.right - r.left).min(880);
                let _ = SetWindowTextW(self.stats_bar, &windows::core::HSTRING::from(stats));
                let _ = SetWindowPos(
                    self.stats_bar,
                    Some(HWND_TOP),
                    (r.left + r.right - width) / 2,
                    r.top + 6,
                    width,
                    26,
                    SWP_NOACTIVATE | SWP_SHOWWINDOW,
                );
            } else {
                let _ = ShowWindow(self.stats_bar, SW_HIDE);
            }
        }
    }

    fn active(&self) -> bool {
        self.runtime.input_session() == Some(self.sid)
    }

    fn release_input(&mut self) {
        self.keyboard.blur();
        if self.active() {
            self.input.send(InputEvent::ReleaseAll);
        }
        if self.buttons_mask != 0 {
            self.buttons_mask = 0;
            unsafe {
                let _ = ReleaseCapture();
            }
        }
    }
    fn send_mouse(
        &mut self,
        kind: MouseEventKind,
        button: MouseButton,
        x_norm: u16,
        y_norm: u16,
        wheel_x: i16,
        wheel_y: i16,
    ) {
        if !self.active() {
            return;
        }
        self.mouse_seq = self.mouse_seq.wrapping_add(1);
        let payload = MouseInputPayload {
            seq: self.mouse_seq,
            kind,
            button,
            buttons_mask: self.buttons_mask,
            x_norm,
            y_norm,
            wheel_x,
            wheel_y,
        };
        self.input.send(InputEvent::Mouse(payload));
    }

    fn release_buttons(&mut self) {
        let (x, y) = self.last_norm;
        for (bit, button) in [
            (MOUSE_MASK_LEFT, MouseButton::Left),
            (MOUSE_MASK_RIGHT, MouseButton::Right),
            (MOUSE_MASK_MIDDLE, MouseButton::Middle),
            (MOUSE_MASK_BACK, MouseButton::Back),
            (MOUSE_MASK_FORWARD, MouseButton::Forward),
        ] {
            if self.buttons_mask & bit != 0 {
                self.buttons_mask &= !bit;
                self.send_mouse(MouseEventKind::ButtonUp, button, x, y, 0, 0);
            }
        }
    }

    // Changing the frame synchronously dispatches WM_SIZE to the same state.
    // Do not keep a mutable reference alive through SetWindowPos.
    unsafe fn toggle_fullscreen(ptr: *mut Self, hwnd: HWND) {
        unsafe {
            if !(*ptr).fullscreen {
                (*ptr).saved_style = GetWindowLongW(hwnd, GWL_STYLE);
                let _ = GetWindowRect(hwnd, &mut (*ptr).saved_rect);
                let mon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
                let mut info = MONITORINFO {
                    cbSize: size_of::<MONITORINFO>() as u32,
                    ..Default::default()
                };
                if GetMonitorInfoW(mon, &mut info).as_bool() {
                    let r = info.rcMonitor;
                    let style = ((*ptr).saved_style as u32) & !(WS_OVERLAPPEDWINDOW.0);
                    (*ptr).fullscreen = true;
                    SetWindowLongW(hwnd, GWL_STYLE, (style | WS_POPUP.0) as i32);
                    let _ = SetWindowPos(
                        hwnd,
                        Some(HWND_TOP),
                        r.left,
                        r.top,
                        r.right - r.left,
                        r.bottom - r.top,
                        SWP_NOOWNERZORDER | SWP_FRAMECHANGED,
                    );
                }
            } else {
                (*ptr).fullscreen = false;
                SetWindowLongW(hwnd, GWL_STYLE, (*ptr).saved_style);
                let r = (*ptr).saved_rect;
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    r.left,
                    r.top,
                    r.right - r.left,
                    r.bottom - r.top,
                    SWP_NOZORDER | SWP_NOOWNERZORDER | SWP_FRAMECHANGED,
                );
            }
            (*ptr).update_stats(hwnd);
        }
    }
}

fn keyboard_event(vk: u16, bits: u32, swap: bool, caps_lock: bool) -> Option<InputEvent> {
    let mut scan_code = ((bits >> 16) & 0xff) as u16;
    if vk == VK_PAUSE.0 {
        scan_code = 0xe11d;
    } else if !(1..=0x7f).contains(&scan_code) {
        return None;
    } else if bits & (1 << 24) != 0 && scan_code != 0x36 {
        scan_code |= 0xe000;
    }
    scan_code = keyboard::mapped_scan(scan_code, swap);
    let action = if bits & (1 << 31) != 0 {
        KeyAction::Up
    } else if bits & (1 << 30) != 0 {
        KeyAction::Repeat
    } else {
        KeyAction::Down
    };
    Some(InputEvent::Keyboard(KeyboardInputPayload {
        scan_code,
        action,
        caps_lock,
    }))
}

fn lparam_xy(lp: LPARAM) -> (i32, i32) {
    let x = (lp.0 & 0xffff) as i16 as i32;
    let y = ((lp.0 >> 16) & 0xffff) as i16 as i32;
    (x, y)
}

unsafe extern "system" fn stream_wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut StreamWindowState;
        match msg {
            WM_CLOSE => {
                if !ptr.is_null() {
                    (*ptr).runtime.set_enabled(false);
                }
                // Defer DestroyWindow until the D3D12 render thread drains the GPU and drops DXGI.
                LRESULT(0)
            }
            WM_APP_DESTROY => {
                let _ = DestroyWindow(hwnd);
                LRESULT(0)
            }
            WM_SETCURSOR => {
                if !ptr.is_null() && (lp.0 & 0xffff) as u32 == HTCLIENT {
                    let st = &*ptr;
                    if st.runtime.input_connected.load(Ordering::Acquire)
                        && st.active()
                        && st.surface.area.contains_cursor(hwnd)
                    {
                        // macOS renders its native cursor into the stream; hide the duplicate local cursor.
                        SetCursor(None);
                        return LRESULT(1);
                    }
                }
                DefWindowProcW(hwnd, msg, wp, lp)
            }
            WM_MOUSEMOVE => {
                if !ptr.is_null() {
                    let st = &mut *ptr;
                    let (x, y) = lparam_xy(lp);
                    if let Some((nx, ny)) = st.surface.area.normalized(x, y, st.buttons_mask != 0) {
                        if (nx, ny) != st.last_norm {
                            st.last_norm = (nx, ny);
                            st.send_mouse(MouseEventKind::Move, MouseButton::None, nx, ny, 0, 0);
                        }
                    }
                }
                LRESULT(0)
            }
            WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN => {
                if !ptr.is_null() {
                    let st = &mut *ptr;
                    let (btn, bit) = match msg {
                        WM_LBUTTONDOWN => (MouseButton::Left, MOUSE_MASK_LEFT),
                        WM_RBUTTONDOWN => (MouseButton::Right, MOUSE_MASK_RIGHT),
                        WM_MBUTTONDOWN => (MouseButton::Middle, MOUSE_MASK_MIDDLE),
                        _ => match ((wp.0 >> 16) & 0xffff) as u16 {
                            1 => (MouseButton::Back, MOUSE_MASK_BACK),
                            2 => (MouseButton::Forward, MOUSE_MASK_FORWARD),
                            _ => (MouseButton::None, 0),
                        },
                    };
                    if btn != MouseButton::None {
                        let (x, y) = lparam_xy(lp);
                        let Some((nx, ny)) = st.surface.area.normalized(x, y, false) else {
                            return LRESULT(if msg == WM_XBUTTONDOWN { 1 } else { 0 });
                        };
                        if st.buttons_mask == 0 {
                            SetCapture(hwnd);
                        }
                        st.buttons_mask |= bit;
                        st.last_norm = (nx, ny);
                        st.send_mouse(MouseEventKind::ButtonDown, btn, nx, ny, 0, 0);
                    }
                }
                LRESULT(if msg == WM_XBUTTONDOWN { 1 } else { 0 })
            }
            WM_LBUTTONUP | WM_RBUTTONUP | WM_MBUTTONUP | WM_XBUTTONUP => {
                if !ptr.is_null() {
                    let st = &mut *ptr;
                    let (btn, bit) = match msg {
                        WM_LBUTTONUP => (MouseButton::Left, MOUSE_MASK_LEFT),
                        WM_RBUTTONUP => (MouseButton::Right, MOUSE_MASK_RIGHT),
                        WM_MBUTTONUP => (MouseButton::Middle, MOUSE_MASK_MIDDLE),
                        _ => match ((wp.0 >> 16) & 0xffff) as u16 {
                            1 => (MouseButton::Back, MOUSE_MASK_BACK),
                            2 => (MouseButton::Forward, MOUSE_MASK_FORWARD),
                            _ => (MouseButton::None, 0),
                        },
                    };
                    if st.buttons_mask & bit != 0 {
                        st.buttons_mask &= !bit;
                        let (x, y) = lparam_xy(lp);
                        let (nx, ny) = st
                            .surface
                            .area
                            .normalized(x, y, true)
                            .unwrap_or(st.last_norm);
                        st.last_norm = (nx, ny);
                        st.send_mouse(MouseEventKind::ButtonUp, btn, nx, ny, 0, 0);
                        if st.buttons_mask == 0 {
                            let _ = ReleaseCapture();
                        }
                    }
                }
                LRESULT(if msg == WM_XBUTTONUP { 1 } else { 0 })
            }
            WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
                if !ptr.is_null() {
                    let st = &mut *ptr;
                    let delta = ((wp.0 >> 16) & 0xffff) as i16;
                    let (sx, sy) = lparam_xy(lp);
                    let mut pt = POINT { x: sx, y: sy };
                    if !ScreenToClient(hwnd, &mut pt).as_bool() {
                        return LRESULT(0);
                    }
                    let Some((nx, ny)) = st.surface.area.normalized(pt.x, pt.y, false) else {
                        return LRESULT(0);
                    };
                    st.last_norm = (nx, ny);
                    let (wx, wy) = if msg == WM_MOUSEWHEEL {
                        (0, delta)
                    } else {
                        (delta, 0)
                    };
                    st.send_mouse(MouseEventKind::Wheel, MouseButton::None, nx, ny, wx, wy);
                }
                LRESULT(0)
            }
            WM_CAPTURECHANGED => {
                if !ptr.is_null() && (*ptr).buttons_mask != 0 {
                    (*ptr).release_buttons();
                }
                DefWindowProcW(hwnd, msg, wp, lp)
            }
            WM_SETFOCUS => {
                if !ptr.is_null() && !(*ptr).keyboard.focus(hwnd) {
                    (*ptr)
                        .runtime
                        .warn("Raw Input 不可用，已使用普通窗口键盘消息");
                }
                DefWindowProcW(hwnd, msg, wp, lp)
            }
            WM_KILLFOCUS => {
                if !ptr.is_null() {
                    (*ptr).release_input();
                }
                DefWindowProcW(hwnd, msg, wp, lp)
            }
            WM_INPUT => {
                if !ptr.is_null()
                    && wp.0 == RIM_INPUT as usize
                    && GetFocus() == hwnd
                    && GetForegroundWindow() == hwnd
                    && (*ptr).runtime.active_session() == Some((*ptr).sid)
                {
                    let st = &mut *ptr;
                    let swap = st.runtime.swap_ctrl_cmd.load(Ordering::Relaxed);
                    match st.keyboard.read(lp, swap) {
                        Some(keyboard::Command::Key(key)) if st.active() => {
                            st.input.send(InputEvent::Keyboard(key));
                        }
                        Some(keyboard::Command::Fullscreen) => {
                            StreamWindowState::toggle_fullscreen(ptr, hwnd)
                        }
                        Some(keyboard::Command::Close) => {
                            let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                        }
                        _ => {}
                    }
                }
                // User32 owns the foreground raw input buffer.
                DefWindowProcW(hwnd, msg, wp, lp)
            }
            WM_KEYDOWN | WM_KEYUP | WM_SYSKEYDOWN | WM_SYSKEYUP if !ptr.is_null() => {
                if (*ptr).keyboard.enabled() || GetFocus() != hwnd || GetForegroundWindow() != hwnd
                {
                    return LRESULT(0);
                }
                let vk = wp.0 as u16;
                let bits = lp.0 as u32;
                if vk == VK_F11.0 {
                    if bits & (3 << 30) == 0 {
                        StreamWindowState::toggle_fullscreen(ptr, hwnd);
                    }
                    return LRESULT(0);
                }
                if vk == VK_F4.0 && bits & (1 << 29) != 0 {
                    return DefWindowProcW(hwnd, msg, wp, lp);
                }
                let st = &*ptr;
                if !st.active() {
                    return LRESULT(0);
                }
                let swap = st.runtime.swap_ctrl_cmd.load(Ordering::Relaxed);
                let caps = GetKeyState(i32::from(VK_CAPITAL.0)) & 1 != 0;
                if let Some(event) = keyboard_event(vk, bits, swap, caps) {
                    st.input.send(event);
                }
                LRESULT(0)
            }
            WM_SIZE => {
                if !ptr.is_null() {
                    let w = (lp.0 & 0xffff) as u32;
                    let h = ((lp.0 >> 16) & 0xffff) as u32;
                    let minimized = wp.0 as u32 == SIZE_MINIMIZED || w == 0 || h == 0;
                    let st = &mut *ptr;
                    st.minimized.store(minimized, Ordering::Release);
                    if !minimized {
                        if let Err(e) = st.surface.layout(hwnd) {
                            st.runtime.warn(format!("调整视频显示区域失败 {e}"));
                        }
                    }
                }
                DefWindowProcW(hwnd, msg, wp, lp)
            }
            WM_DPICHANGED if !ptr.is_null() && !(*ptr).fullscreen && lp.0 != 0 => {
                let r = *(lp.0 as *const RECT);
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    r.left,
                    r.top,
                    r.right - r.left,
                    r.bottom - r.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
                LRESULT(0)
            }
            WM_TIMER if wp.0 == STATS_TIMER_ID => {
                if !ptr.is_null() {
                    (*ptr).update_stats(hwnd);
                }
                LRESULT(0)
            }
            WM_TIMER if wp.0 == RESIZE_TIMER_ID => {
                if !ptr.is_null() {
                    if (*ptr).resize_stage == 0 {
                        let _ = SetWindowPos(hwnd, None, 0, 0, 960, 600, SWP_NOMOVE | SWP_NOZORDER);
                        (*ptr).resize_stage = 1;
                        (*ptr).resizes.fetch_add(1, Ordering::Relaxed);
                    } else if (*ptr).resize_stage == 1 {
                        let _ =
                            SetWindowPos(hwnd, None, 0, 0, 1280, 720, SWP_NOMOVE | SWP_NOZORDER);
                        (*ptr).resize_stage = 2;
                        (*ptr).resizes.fetch_add(1, Ordering::Relaxed);
                        let _ = KillTimer(Some(hwnd), RESIZE_TIMER_ID);
                    }
                }
                LRESULT(0)
            }
            WM_DESTROY => {
                if !ptr.is_null() {
                    (*ptr).release_input();
                    PostQuitMessage(0);
                }
                LRESULT(0)
            }
            WM_NCDESTROY => {
                if !ptr.is_null() {
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                    drop(Box::from_raw(ptr));
                }
                DefWindowProcW(hwnd, msg, wp, lp)
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}

struct Gpu {
    device: ID3D12Device,
    queue: ID3D12CommandQueue,
    allocator: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList,
    fence: ID3D12Fence,
    event: HANDLE,
    value: u64,
}

impl Gpu {
    unsafe fn wait(&mut self) -> Result<()> {
        self.value += 1;
        unsafe {
            self.queue.Signal(&self.fence, self.value)?;
            if self.fence.GetCompletedValue() < self.value {
                self.fence.SetEventOnCompletion(self.value, self.event)?;
                if WaitForSingleObject(self.event, 5000) != WAIT_OBJECT_0 {
                    return Err(windows::core::Error::new(E_FAIL, "GPU fence timed out"));
                }
            }
        }
        Ok(())
    }
}

impl Drop for Gpu {
    fn drop(&mut self) {
        unsafe {
            let _ = self.wait();
            let _ = CloseHandle(self.event);
        }
    }
}

struct Upload {
    resource: ID3D12Resource,
    mapped: *mut u8,
    size_bytes: usize,
    pitch: usize,
    width: u32,
    height: u32,
}

impl Upload {
    unsafe fn new(device: &ID3D12Device, width: u32, height: u32) -> Result<Self> {
        if width == 0 || height == 0 || width > 8192 || height > 8192 {
            return Err(windows::core::Error::new(
                E_INVALIDARG,
                "Invalid upload dimensions",
            ));
        }
        let pitch = (width as usize * 4).div_ceil(256) * 256;
        let size_bytes = pitch * height as usize;
        unsafe { Self::new_sized(device, size_bytes, pitch, width, height) }
    }

    unsafe fn new_sized(
        device: &ID3D12Device,
        size_bytes: usize,
        pitch: usize,
        width: u32,
        height: u32,
    ) -> Result<Self> {
        let mut resource: Option<ID3D12Resource> = None;
        unsafe {
            device.CreateCommittedResource(
                &D3D12_HEAP_PROPERTIES {
                    Type: D3D12_HEAP_TYPE_UPLOAD,
                    ..Default::default()
                },
                D3D12_HEAP_FLAG_NONE,
                &D3D12_RESOURCE_DESC {
                    Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                    Width: (size_bytes as u64).max(256),
                    Height: 1,
                    DepthOrArraySize: 1,
                    MipLevels: 1,
                    SampleDesc: DXGI_SAMPLE_DESC {
                        Count: 1,
                        Quality: 0,
                    },
                    Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                    ..Default::default()
                },
                D3D12_RESOURCE_STATE_GENERIC_READ,
                None,
                &mut resource,
            )?;
            let resource = resource.unwrap();
            let mut mapped: *mut c_void = ptr::null_mut();
            resource.Map(
                0,
                Some(&D3D12_RANGE { Begin: 0, End: 0 }),
                Some(&mut mapped),
            )?;
            Ok(Self {
                resource,
                mapped: mapped.cast(),
                size_bytes,
                pitch,
                width,
                height,
            })
        }
    }

    unsafe fn fill(&self, frame: u64) {
        // The previous fence has completed before this upload allocation is reused.
        let bytes = unsafe {
            std::slice::from_raw_parts_mut(self.mapped, self.pitch * self.height as usize)
        };
        let block = ((frame * 8) % u64::from(self.width)) as usize;
        for y in 0..self.height as usize {
            for x in 0..self.width as usize {
                let i = y * self.pitch + x * 4;
                bytes[i..i + 4].copy_from_slice(if x.abs_diff(block) < 70 && y > 80 && y < 300 {
                    &[48, 220, 100, 255]
                } else {
                    &[48, 28, 16, 255]
                });
            }
        }
    }
}

impl Drop for Upload {
    fn drop(&mut self) {
        unsafe { self.resource.Unmap(0, None) };
    }
}

struct FrameSlot {
    allocator: ID3D12CommandAllocator,
    upload: Upload,
    fence_value: u64,
    has_decode_ts: bool,
}

struct DecodePipeline {
    root_sig: ID3D12RootSignature,
    pso: ID3D12PipelineState,
    uav_heap: ID3D12DescriptorHeap,
    decode_tex: ID3D12Resource,
    query_heap: ID3D12QueryHeap,
    query_readback: ID3D12Resource,
    query_mapped: *const u64,
    timestamp_freq_ms: f64,
}

impl Drop for DecodePipeline {
    fn drop(&mut self) {
        unsafe {
            self.query_readback
                .Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }));
        }
    }
}

/// Pipelined D3D12/DXGI presenter supporting both P2 RawPassthrough (BGRA8) and
/// P4 Block12bppV1 (HLSL compute decode -> R10G10B10A2_UNORM + GPU timestamp queries).
/// `swap` is declared before GPU resources so after `Drop::drop` drains the queue via
/// `wait_idle()`, fields drop in order: SwapChain -> decode -> slots -> list -> device.
struct StreamGpu {
    swap: IDXGISwapChain3,
    decode: Option<DecodePipeline>,
    slots: [FrameSlot; 2],
    list: ID3D12GraphicsCommandList,
    fence: ID3D12Fence,
    queue: ID3D12CommandQueue,
    _device: ID3D12Device,
    event: HANDLE,
    value: u64,
    tearing_supported: bool,
    adapter_name: String,
    codec: CodecMode,
    width: u32,
    height: u32,
}

impl StreamGpu {
    unsafe fn new(hwnd: HWND, profile: &StreamProfile) -> Result<Self> {
        let width = u32::from(profile.width);
        let height = u32::from(profile.height);
        let is_12bpp = profile.codec == CodecMode::Block12bppV1;
        let swap_format = if is_12bpp {
            DXGI_FORMAT_R10G10B10A2_UNORM
        } else {
            DXGI_FORMAT_B8G8R8A8_UNORM
        };
        unsafe {
            let factory: IDXGIFactory5 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0))?;
            let mut tearing = BOOL(0);
            let tearing_supported = factory
                .CheckFeatureSupport(
                    DXGI_FEATURE_PRESENT_ALLOW_TEARING,
                    (&mut tearing as *mut BOOL).cast(),
                    size_of::<BOOL>() as u32,
                )
                .is_ok()
                && tearing.as_bool();
            let adapter: IDXGIAdapter1 = factory
                .cast::<IDXGIFactory6>()?
                .EnumAdapterByGpuPreference(0, DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE)?;
            let desc = adapter.GetDesc1()?;
            let adapter_name = String::from_utf16_lossy(&desc.Description)
                .trim_end_matches('\0')
                .to_string();
            let mut device = None;
            D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_11_0, &mut device)?;
            let device: ID3D12Device = device.unwrap();
            let queue: ID3D12CommandQueue =
                device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                    Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                    ..Default::default()
                })?;
            let alloc0 = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)?;
            let alloc1 = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)?;
            let list: ID3D12GraphicsCommandList =
                device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc0, None)?;
            list.Close()?;
            let fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?;
            let event = CreateEventW(None, false, false, None)?;
            let flags = if tearing_supported {
                DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING
            } else {
                DXGI_SWAP_CHAIN_FLAG(0)
            };
            let swap: IDXGISwapChain3 = factory
                .CreateSwapChainForHwnd(
                    &queue,
                    hwnd,
                    &DXGI_SWAP_CHAIN_DESC1 {
                        Width: width,
                        Height: height,
                        Format: swap_format,
                        SampleDesc: DXGI_SAMPLE_DESC {
                            Count: 1,
                            Quality: 0,
                        },
                        BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                        BufferCount: 2,
                        SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
                        Flags: flags.0 as u32,
                        ..Default::default()
                    },
                    None,
                    None,
                )?
                .cast()?;
            factory.MakeWindowAssociation(hwnd, DXGI_MWA_NO_ALT_ENTER)?;

            let (upload0, upload1, decode) = if is_12bpp {
                let u0 = Upload::new_sized(&device, profile.frame_bytes, 0, width, height)?;
                let u1 = Upload::new_sized(&device, profile.frame_bytes, 0, width, height)?;
                let (root_sig, pso) = super::codec::create_decode_pipeline(&device)?;
                let uav_heap: ID3D12DescriptorHeap =
                    device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                        Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                        NumDescriptors: 1,
                        Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                        NodeMask: 0,
                    })?;
                let mut decode_tex: Option<ID3D12Resource> = None;
                device.CreateCommittedResource(
                    &D3D12_HEAP_PROPERTIES {
                        Type: D3D12_HEAP_TYPE_DEFAULT,
                        ..Default::default()
                    },
                    D3D12_HEAP_FLAG_NONE,
                    &D3D12_RESOURCE_DESC {
                        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                        Width: u64::from(width),
                        Height: height,
                        DepthOrArraySize: 1,
                        MipLevels: 1,
                        Format: DXGI_FORMAT_R10G10B10A2_UNORM,
                        SampleDesc: DXGI_SAMPLE_DESC {
                            Count: 1,
                            Quality: 0,
                        },
                        Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
                        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                        ..Default::default()
                    },
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                    None,
                    &mut decode_tex,
                )?;
                let decode_tex = decode_tex.unwrap();
                let uav_desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                    Format: DXGI_FORMAT_R10G10B10A2_UNORM,
                    ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
                    Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                        Texture2D: D3D12_TEX2D_UAV {
                            MipSlice: 0,
                            PlaneSlice: 0,
                        },
                    },
                };
                device.CreateUnorderedAccessView(
                    &decode_tex,
                    None,
                    Some(&uav_desc),
                    uav_heap.GetCPUDescriptorHandleForHeapStart(),
                );
                let mut query_heap: Option<ID3D12QueryHeap> = None;
                device.CreateQueryHeap(
                    &D3D12_QUERY_HEAP_DESC {
                        Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP,
                        Count: 4,
                        NodeMask: 0,
                    },
                    &mut query_heap,
                )?;
                let query_heap = query_heap.unwrap();
                let mut query_readback: Option<ID3D12Resource> = None;
                device.CreateCommittedResource(
                    &D3D12_HEAP_PROPERTIES {
                        Type: D3D12_HEAP_TYPE_READBACK,
                        ..Default::default()
                    },
                    D3D12_HEAP_FLAG_NONE,
                    &D3D12_RESOURCE_DESC {
                        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                        Width: 256,
                        Height: 1,
                        DepthOrArraySize: 1,
                        MipLevels: 1,
                        SampleDesc: DXGI_SAMPLE_DESC {
                            Count: 1,
                            Quality: 0,
                        },
                        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                        ..Default::default()
                    },
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    None,
                    &mut query_readback,
                )?;
                let query_readback = query_readback.unwrap();
                let mut qptr: *mut c_void = ptr::null_mut();
                query_readback.Map(0, None, Some(&mut qptr))?;
                let freq = queue.GetTimestampFrequency()?;
                (
                    u0,
                    u1,
                    Some(DecodePipeline {
                        root_sig,
                        pso,
                        uav_heap,
                        decode_tex,
                        query_heap,
                        query_readback,
                        query_mapped: qptr.cast::<u64>(),
                        timestamp_freq_ms: freq as f64 / 1000.0,
                    }),
                )
            } else {
                (
                    Upload::new(&device, width, height)?,
                    Upload::new(&device, width, height)?,
                    None,
                )
            };

            let slot0 = FrameSlot {
                allocator: alloc0,
                upload: upload0,
                fence_value: 0,
                has_decode_ts: false,
            };
            let slot1 = FrameSlot {
                allocator: alloc1,
                upload: upload1,
                fence_value: 0,
                has_decode_ts: false,
            };
            Ok(Self {
                swap,
                decode,
                slots: [slot0, slot1],
                list,
                fence,
                queue,
                _device: device,
                event,
                value: 0,
                tearing_supported,
                adapter_name,
                codec: profile.codec,
                width,
                height,
            })
        }
    }

    unsafe fn wait_value(&self, target: u64) -> Result<()> {
        if target == 0 {
            return Ok(());
        }
        unsafe {
            if self.fence.GetCompletedValue() < target {
                self.fence.SetEventOnCompletion(target, self.event)?;
                if WaitForSingleObject(self.event, 5000) != WAIT_OBJECT_0 {
                    return Err(windows::core::Error::new(E_FAIL, "GPU fence timed out"));
                }
            }
        }
        Ok(())
    }

    /// Wait for slot `idx` to retire; if it carried a 12 bpp GPU decode timestamp, return ms.
    unsafe fn wait_slot(&mut self, idx: usize) -> Result<Option<f64>> {
        let target = self.slots[idx].fence_value;
        unsafe { self.wait_value(target)? };
        let gpu_ms = if self.slots[idx].has_decode_ts {
            self.slots[idx].has_decode_ts = false;
            self.decode.as_ref().map(|dp| {
                let ts = unsafe { std::slice::from_raw_parts(dp.query_mapped, 4) };
                let t0 = ts[idx * 2];
                let t1 = ts[idx * 2 + 1];
                t1.saturating_sub(t0) as f64 / dp.timestamp_freq_ms
            })
        } else {
            None
        };
        Ok(gpu_ms)
    }

    unsafe fn signal(&mut self) -> Result<u64> {
        self.value += 1;
        unsafe { self.queue.Signal(&self.fence, self.value)? };
        Ok(self.value)
    }

    unsafe fn wait_idle(&mut self) -> Result<()> {
        unsafe {
            let target = self.signal()?;
            self.wait_value(target)
        }
    }

    unsafe fn submit_and_present(
        &mut self,
        idx: usize,
        record_decode_ts: bool,
        decode_runs: &[(u32, u32, u32)],
    ) -> Result<(Instant, Instant)> {
        unsafe {
            let back: ID3D12Resource = self.swap.GetBuffer(idx as u32)?;
            let slot = &self.slots[idx];
            slot.allocator.Reset()?;
            self.list.Reset(&slot.allocator, None)?;

            if let Some(ref dp) = self.decode {
                let blocks_per_row = self.width / BLOCK_PIXELS as u32;
                let q0 = (idx * 2) as u32;
                let q1 = q0 + 1;
                if record_decode_ts {
                    self.list
                        .EndQuery(&dp.query_heap, D3D12_QUERY_TYPE_TIMESTAMP, q0);
                }
                self.list.SetComputeRootSignature(&dp.root_sig);
                self.list.SetPipelineState(&dp.pso);
                self.list.SetDescriptorHeaps(&[Some(dp.uav_heap.clone())]);
                self.list.SetComputeRootShaderResourceView(
                    1,
                    slot.upload.resource.GetGPUVirtualAddress(),
                );
                self.list.SetComputeRootDescriptorTable(
                    2,
                    dp.uav_heap.GetGPUDescriptorHandleForHeapStart(),
                );
                for &(row_start, row_count, block_base) in decode_runs {
                    if row_count == 0 {
                        continue;
                    }
                    let constants = [self.width, blocks_per_row, row_start, row_count, block_base];
                    self.list
                        .SetComputeRoot32BitConstants(0, 5, constants.as_ptr().cast(), 0);
                    self.list
                        .Dispatch(blocks_per_row.div_ceil(32), row_count.div_ceil(4), 1);
                }
                if record_decode_ts {
                    self.list
                        .EndQuery(&dp.query_heap, D3D12_QUERY_TYPE_TIMESTAMP, q1);
                    self.list.ResolveQueryData(
                        &dp.query_heap,
                        D3D12_QUERY_TYPE_TIMESTAMP,
                        q0,
                        2,
                        &dp.query_readback,
                        (idx * 16) as u64,
                    );
                }
                transition(
                    &self.list,
                    &dp.decode_tex,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                );
                transition(
                    &self.list,
                    &back,
                    D3D12_RESOURCE_STATE_PRESENT,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                );
                self.list.CopyResource(&back, &dp.decode_tex);
                transition(
                    &self.list,
                    &back,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    D3D12_RESOURCE_STATE_PRESENT,
                );
                transition(
                    &self.list,
                    &dp.decode_tex,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                );
            } else {
                transition(
                    &self.list,
                    &back,
                    D3D12_RESOURCE_STATE_PRESENT,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                );
                let mut dst = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: ManuallyDrop::new(Some(back.clone())),
                    Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                    ..Default::default()
                };
                let mut src = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: ManuallyDrop::new(Some(slot.upload.resource.clone())),
                    Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                        PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                            Offset: 0,
                            Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                                Width: self.width,
                                Height: self.height,
                                Depth: 1,
                                RowPitch: slot.upload.pitch as u32,
                            },
                        },
                    },
                };
                self.list.CopyTextureRegion(&dst, 0, 0, 0, &src, None);
                ManuallyDrop::drop(&mut dst.pResource);
                ManuallyDrop::drop(&mut src.pResource);
                transition(
                    &self.list,
                    &back,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    D3D12_RESOURCE_STATE_PRESENT,
                );
            }

            self.list.Close()?;
            self.queue.ExecuteCommandLists(&[Some(self.list.cast()?)]);
            let submitted = Instant::now();
            let result = self.swap.Present(
                if self.tearing_supported { 0 } else { 1 },
                if self.tearing_supported {
                    DXGI_PRESENT_ALLOW_TEARING
                } else {
                    DXGI_PRESENT(0)
                },
            );
            result.ok()?;
            let presented = Instant::now();
            let fence_value = self.signal()?;
            self.slots[idx].fence_value = fence_value;
            self.slots[idx].has_decode_ts = record_decode_ts && self.decode.is_some();
            Ok((submitted, presented))
        }
    }
}

impl Drop for StreamGpu {
    fn drop(&mut self) {
        unsafe {
            let _ = self.wait_idle();
            let _ = CloseHandle(self.event);
        }
    }
}

unsafe fn transition(
    list: &ID3D12GraphicsCommandList,
    resource: &ID3D12Resource,
    before: D3D12_RESOURCE_STATES,
    after: D3D12_RESOURCE_STATES,
) {
    let mut barrier = D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            Transition: ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                pResource: ManuallyDrop::new(Some(resource.clone())),
                Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                StateBefore: before,
                StateAfter: after,
            }),
        },
        ..Default::default()
    };
    unsafe {
        list.ResourceBarrier(std::slice::from_ref(&barrier));
        ManuallyDrop::drop(&mut (*barrier.Anonymous.Transition).pResource);
    }
}

fn stats(values: &mut [f64]) -> serde_json::Value {
    values.sort_by(f64::total_cmp);
    if values.is_empty() {
        return serde_json::Value::Null;
    }
    let p = |q: f64| values[((values.len() - 1) as f64 * q).round() as usize];
    serde_json::json!({"p50":p(0.5),"p95":p(0.95),"p99":p(0.99),"max":p(1.0)})
}

pub fn run() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let secs: u64 = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "15".into())
        .parse()?;
    if !(3..=120).contains(&secs) {
        return Err("Duration must be 3..120 seconds".into());
    }
    unsafe {
        probe(secs)?;
    }
    Ok(())
}

/// Coalesce active slices in `slice_mask` (tightly packed at offset 0 of upload buffer)
/// into contiguous `(row_start, row_count, packed_block_base)` HLSL decode dispatches.
fn build_packed_decode_runs(
    profile: &StreamProfile,
    slice_mask: u32,
) -> ([(u32, u32, u32); 32], usize) {
    let mut runs = [(0u32, 0u32, 0u32); 32];
    let mut count = 0usize;
    let mut packed_blocks = 0u32;
    let mut cur: Option<(u32, u32, u32)> = None;
    for g in &profile.slice_geoms {
        if (slice_mask & (1u32 << g.slice_id)) != 0 {
            match cur {
                Some((rs, rc, bb)) if rs + rc == g.row_start => {
                    cur = Some((rs, rc + g.row_count, bb));
                }
                Some(prev) => {
                    runs[count] = prev;
                    count += 1;
                    cur = Some((g.row_start, g.row_count, packed_blocks));
                }
                None => {
                    cur = Some((g.row_start, g.row_count, packed_blocks));
                }
            }
            packed_blocks += g.block_count as u32;
        } else if let Some(prev) = cur.take() {
            runs[count] = prev;
            count += 1;
        }
    }
    if let Some(prev) = cur {
        runs[count] = prev;
        count += 1;
    }
    (runs, count)
}

/// Decoupled Win32 message thread + 2-slot pipelined D3D12 presentation thread for P2/P4 live streaming.
pub fn stream(runtime: Arc<Runtime>, input: Arc<InputSender>, sid: u32) -> Result<()> {
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let class = WNDCLASSW {
            lpfnWndProc: Some(stream_wndproc),
            hInstance: instance.into(),
            lpszClassName: w!("uuEliteStreamWindow"),
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            hbrBackground: HBRUSH(GetStockObject(BLACK_BRUSH).0),
            ..Default::default()
        };
        if RegisterClassW(&class) == 0 {
            let err = windows::core::Error::from_thread();
            if err.code() != HRESULT::from_win32(ERROR_CLASS_ALREADY_EXISTS.0) {
                return Err(err);
            }
        }
        let profile = runtime.active_profile();
        if runtime.active_session() != Some(sid) {
            return Ok(());
        }
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            class.lpszClassName,
            w!("uuElite  ·  macOS  ·  F11 全屏"),
            WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            1280,
            720,
            None,
            None,
            Some(instance.into()),
            None,
        )?;
        if !keyboard::detach_ime(hwnd) {
            runtime.warn("未能解除视频窗口与本地输入法的关联");
        }
        let surface =
            match VideoSurface::create(hwnd, instance.into(), (profile.width, profile.height)) {
                Ok(surface) => surface,
                Err(e) => {
                    let _ = DestroyWindow(hwnd);
                    return Err(e);
                }
            };
        let surface_raw = surface.hwnd.0 as isize;
        let minimized = Arc::new(AtomicBool::new(false));
        let resizes = Arc::new(AtomicU32::new(0));
        // Native, click-through owned popup. Keep the overlay out of the swap chain.
        let stats_bar = CreateWindowExW(
            WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_LAYERED | WS_EX_TRANSPARENT,
            w!("STATIC"),
            w!(""),
            WS_POPUP | WINDOW_STYLE(0x201), // SS_CENTER | SS_CENTERIMAGE
            0,
            0,
            0,
            0,
            Some(hwnd),
            None,
            Some(instance.into()),
            None,
        )
        .unwrap_or_default();
        if !stats_bar.0.is_null() {
            let _ = SetLayeredWindowAttributes(stats_bar, COLORREF(0), 218, LWA_ALPHA);
        }
        let state = Box::new(StreamWindowState {
            sid,
            surface,
            keyboard: Keyboard::default(),
            runtime: runtime.clone(),
            minimized: minimized.clone(),
            resizes: resizes.clone(),
            resize_stage: 0,
            input,
            mouse_seq: 0,
            buttons_mask: 0,
            last_norm: (0, 0),
            fullscreen: false,
            stats_bar,
            saved_style: 0,
            saved_rect: RECT::default(),
        });
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, Box::into_raw(state) as isize);
        // A console-free launcher may pass SW_HIDE in STARTUPINFO. Explicitly show
        // the independent video window after creation.
        let _ = ShowWindow(hwnd, SW_SHOW);
        if !IsWindowVisible(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_SHOW);
        }
        let _ = SetTimer(Some(hwnd), STATS_TIMER_ID, 1000, None);
        if std::env::var("UUELITE_TEST_RESIZE").is_ok_and(|v| v == "1") {
            let _ = SetTimer(Some(hwnd), RESIZE_TIMER_ID, 5000, None);
        }

        let hwnd_raw = hwnd.0 as isize;
        let render_rt = runtime.clone();
        let render_min = minimized.clone();
        let render_resizes = resizes.clone();
        let render_thread = std::thread::spawn(move || -> Result<()> {
            use windows_sys::Win32::System::Threading::{
                GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL,
            };
            let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL);
            let hwnd = HWND(hwnd_raw as *mut c_void);
            let surface = HWND(surface_raw as *mut c_void);
            let result = render_stream_frames(
                surface,
                &render_rt,
                &render_min,
                &render_resizes,
                sid,
                &profile,
            );
            // All DXGI/D3D12 objects have been drained and dropped; destroy HWND on its owning thread.
            let _ = PostMessageW(Some(hwnd), WM_APP_DESTROY, WPARAM(0), LPARAM(0));
            result
        });

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            if !matches!(
                msg.message,
                WM_KEYDOWN | WM_KEYUP | WM_SYSKEYDOWN | WM_SYSKEYUP
            ) {
                let _ = TranslateMessage(&msg);
            }
            DispatchMessageW(&msg);
        }

        match render_thread.join() {
            Ok(result) => result,
            Err(_) => Err(windows::core::Error::new(
                E_FAIL,
                "D3D12 stream render thread panicked",
            )),
        }
    }
}

unsafe fn render_stream_frames(
    hwnd: HWND,
    rt: &Arc<Runtime>,
    minimized: &Arc<AtomicBool>,
    resizes: &Arc<AtomicU32>,
    sid: u32,
    current_profile: &StreamProfile,
) -> Result<()> {
    unsafe {
        let mut gpu = StreamGpu::new(hwnd, current_profile)?;
        let mut frame = 0u64;

        while rt.active_session() == Some(sid) {
            if minimized.load(Ordering::Acquire) {
                rt.wait_wakeup(Duration::from_millis(10));
                continue;
            }

            let Some(f) = rt.take_for_session(sid, Duration::from_millis(5)) else {
                continue;
            };
            let full_mask = current_profile.full_slice_mask();
            let slice_mask = if f.slice_mask == 0 {
                full_mask
            } else {
                f.slice_mask & full_mask
            };
            let expected_bytes = current_profile.bytes_for_slice_mask(slice_mask);
            if rt.active_session() != Some(sid)
                || f.session != sid
                || slice_mask == 0
                || f.bytes.len() != expected_bytes
            {
                rt.recycle(f.bytes);
                continue;
            }
            let idx = gpu.swap.GetCurrentBackBufferIndex() as usize;
            if let Some(gpu_ms) = gpu.wait_slot(idx)? {
                rt.record_gpu_decode_ms(gpu_ms);
            }
            let (runs, run_count) = if gpu.codec == CodecMode::Block12bppV1 {
                let slot = &gpu.slots[idx];
                let dest =
                    std::slice::from_raw_parts_mut(slot.upload.mapped, slot.upload.size_bytes);
                dest[..expected_bytes].copy_from_slice(&f.bytes);
                build_packed_decode_runs(current_profile, slice_mask)
            } else {
                let slot = &gpu.slots[idx];
                let dest =
                    std::slice::from_raw_parts_mut(slot.upload.mapped, slot.upload.size_bytes);
                let row_bytes = gpu.width as usize * 4;
                if slot.upload.pitch == row_bytes {
                    dest[..current_profile.frame_bytes].copy_from_slice(&f.bytes);
                } else {
                    for y in 0..gpu.height as usize {
                        dest[y * slot.upload.pitch..y * slot.upload.pitch + row_bytes]
                            .copy_from_slice(&f.bytes[y * row_bytes..(y + 1) * row_bytes]);
                    }
                }
                ([(0u32, gpu.height, 0u32); 32], 1)
            };
            let receive_at = f.at;
            rt.recycle(f.bytes);
            let (submitted, presented) = gpu.submit_and_present(idx, true, &runs[..run_count])?;
            rt.record_present(receive_at, submitted, presented);
            rt.trace("present", f.id.into(), presented);
            frame += 1;
        }
        gpu.wait_idle()?;
        println!(
            "{}",
            serde_json::json!({
                "render_exit": true,
                "tearing": gpu.tearing_supported,
                "adapter": gpu.adapter_name,
                "profile": current_profile.name,
                "resizes": resizes.load(Ordering::Relaxed),
                "frames": frame,
            })
        );
        Ok(())
    }
}

unsafe fn probe(secs: u64) -> Result<()> {
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let class = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: instance.into(),
            lpszClassName: w!("uuElitePresentProbe"),
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            ..Default::default()
        };
        if RegisterClassW(&class) == 0 {
            return Err(windows::core::Error::from_thread());
        }
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            class.lpszClassName,
            w!("uuElite D3D12 presentation probe"),
            WS_OVERLAPPEDWINDOW | WS_VISIBLE,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            1280,
            720,
            None,
            None,
            Some(instance.into()),
            None,
        )?;
        let _ = ShowWindow(hwnd, SW_SHOW);
        let factory: IDXGIFactory5 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0))?;
        let mut tearing = BOOL(0);
        let tearing_supported = factory
            .CheckFeatureSupport(
                DXGI_FEATURE_PRESENT_ALLOW_TEARING,
                (&mut tearing as *mut BOOL).cast(),
                size_of::<BOOL>() as u32,
            )
            .is_ok()
            && tearing.as_bool();
        let adapter: IDXGIAdapter1 = factory
            .cast::<IDXGIFactory6>()?
            .EnumAdapterByGpuPreference(0, DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE)?;
        let desc = adapter.GetDesc1()?;
        let adapter_name = String::from_utf16_lossy(&desc.Description)
            .trim_end_matches('\0')
            .to_string();
        let mut device = None;
        D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_11_0, &mut device)?;
        let device: ID3D12Device = device.unwrap();
        let queue: ID3D12CommandQueue = device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
            Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
            ..Default::default()
        })?;
        let allocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)?;
        let list: ID3D12GraphicsCommandList =
            device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None)?;
        list.Close()?;
        let fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?;
        let event = CreateEventW(None, false, false, None)?;
        let mut gpu = Gpu {
            device,
            queue,
            allocator,
            list,
            fence,
            event,
            value: 0,
        };
        let flags = if tearing_supported {
            DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING
        } else {
            DXGI_SWAP_CHAIN_FLAG(0)
        };
        let mut rect = RECT::default();
        GetClientRect(hwnd, &mut rect)?;
        let mut width = rect.right as u32;
        let mut height = rect.bottom as u32;
        let swap: IDXGISwapChain3 = factory
            .CreateSwapChainForHwnd(
                &gpu.queue,
                hwnd,
                &DXGI_SWAP_CHAIN_DESC1 {
                    Width: width,
                    Height: height,
                    Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    SampleDesc: DXGI_SAMPLE_DESC {
                        Count: 1,
                        Quality: 0,
                    },
                    BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                    BufferCount: 2,
                    SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
                    Flags: flags.0 as u32,
                    ..Default::default()
                },
                None,
                None,
            )?
            .cast()?;
        factory.MakeWindowAssociation(hwnd, DXGI_MWA_NO_ALT_ENTER)?;
        let mut upload = Upload::new(&gpu.device, width, height)?;
        let start = Instant::now();
        let mut next = start;
        let interval = Duration::from_secs_f64(1.0 / 144.0);
        let mut frame = 0u64;
        let mut resize_stage = 0;
        let mut resizes = 0;
        let mut rows = Vec::with_capacity(18000);
        let mut occluded = 0u64;
        let mut quit = false;
        while start.elapsed().as_secs() < secs {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                if msg.message == WM_QUIT {
                    quit = true;
                    break;
                }
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            if quit {
                break;
            }
            let elapsed = start.elapsed().as_secs_f64();
            if resize_stage == 0 && elapsed > secs as f64 / 3.0 {
                SetWindowPos(hwnd, None, 0, 0, 960, 600, SWP_NOMOVE | SWP_NOZORDER)?;
                resize_stage = 1;
            } else if resize_stage == 1 && elapsed > secs as f64 * 2.0 / 3.0 {
                SetWindowPos(hwnd, None, 0, 0, 1280, 720, SWP_NOMOVE | SWP_NOZORDER)?;
                resize_stage = 2;
            }
            GetClientRect(hwnd, &mut rect)?;
            if rect.right == 0 || rect.bottom == 0 {
                std::thread::sleep(Duration::from_millis(10));
                continue;
            }
            if (width, height) != (rect.right as u32, rect.bottom as u32) {
                gpu.wait()?;
                width = rect.right as u32;
                height = rect.bottom as u32;
                swap.ResizeBuffers(2, width, height, DXGI_FORMAT_B8G8R8A8_UNORM, flags)?;
                upload = Upload::new(&gpu.device, width, height)?;
                resizes += 1;
            }
            let begin = Instant::now();
            upload.fill(frame);
            let filled = Instant::now();
            let back: ID3D12Resource = swap.GetBuffer(swap.GetCurrentBackBufferIndex())?;
            gpu.allocator.Reset()?;
            gpu.list.Reset(&gpu.allocator, None)?;
            transition(
                &gpu.list,
                &back,
                D3D12_RESOURCE_STATE_PRESENT,
                D3D12_RESOURCE_STATE_COPY_DEST,
            );
            let mut dst = D3D12_TEXTURE_COPY_LOCATION {
                pResource: ManuallyDrop::new(Some(back.clone())),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                ..Default::default()
            };
            let mut src = D3D12_TEXTURE_COPY_LOCATION {
                pResource: ManuallyDrop::new(Some(upload.resource.clone())),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                        Offset: 0,
                        Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                            Width: width,
                            Height: height,
                            Depth: 1,
                            RowPitch: upload.pitch as u32,
                        },
                    },
                },
            };
            gpu.list.CopyTextureRegion(&dst, 0, 0, 0, &src, None);
            ManuallyDrop::drop(&mut dst.pResource);
            ManuallyDrop::drop(&mut src.pResource);
            transition(
                &gpu.list,
                &back,
                D3D12_RESOURCE_STATE_COPY_DEST,
                D3D12_RESOURCE_STATE_PRESENT,
            );
            gpu.list.Close()?;
            gpu.queue.ExecuteCommandLists(&[Some(gpu.list.cast()?)]);
            gpu.wait()?;
            let fenced = Instant::now();
            let result = swap.Present(
                if tearing_supported { 0 } else { 1 },
                if tearing_supported {
                    DXGI_PRESENT_ALLOW_TEARING
                } else {
                    DXGI_PRESENT(0)
                },
            );
            result.ok()?;
            if result == DXGI_STATUS_OCCLUDED {
                occluded += 1;
            }
            let presented = Instant::now();
            if rows.len() < rows.capacity() {
                rows.push([
                    begin.duration_since(start).as_secs_f64(),
                    filled.duration_since(begin).as_secs_f64() * 1e6,
                    fenced.duration_since(filled).as_secs_f64() * 1e6,
                    presented.duration_since(fenced).as_secs_f64() * 1e6,
                ]);
            }
            frame += 1;
            next += interval;
            let now = Instant::now();
            if now > next + interval {
                next = now;
            }
            while Instant::now() < next {
                if next.duration_since(Instant::now()) > Duration::from_millis(2) {
                    std::thread::sleep(Duration::from_millis(1));
                } else {
                    std::hint::spin_loop();
                }
            }
        }
        gpu.wait()?;
        if !quit {
            DestroyWindow(hwnd)?;
        }
        let elapsed = start.elapsed().as_secs_f64();
        let mut fill: Vec<_> = rows.iter().map(|r| r[1]).collect();
        let mut fence: Vec<_> = rows.iter().map(|r| r[2]).collect();
        let mut present: Vec<_> = rows.iter().map(|r| r[3]).collect();
        let mut intervals: Vec<_> = rows.windows(2).map(|w| (w[1][0] - w[0][0]) * 1e6).collect();
        println!(
            "{}",
            serde_json::json!({
                "schema": 1,
                "adapter": adapter_name,
                "tearing_supported": tearing_supported,
                "target_fps": 144,
                "frames": frame,
                "seconds": elapsed,
                "submit_fps": frame as f64 / elapsed,
                "resize_count": resizes,
                "closed_early": quit,
                "occluded_presents": occluded,
                "cpu_fill_us": stats(&mut fill),
                "submit_to_fence_us": stats(&mut fence),
                "present_call_us": stats(&mut present),
                "frame_interval_us": stats(&mut intervals),
                "samples_columns": ["elapsed_s", "cpu_fill_us", "submit_to_fence_us", "present_us"],
                "samples": rows,
            })
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires D3D12 hardware and a Windows desktop"]
    fn hidden_swap_chain_keeps_the_stream_size() -> Result<()> {
        unsafe {
            let instance = GetModuleHandleW(None)?.into();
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
            for profile in [
                StreamProfile::p2_1080p60_raw(),
                StreamProfile::p4_1080p60_12bpp(),
            ] {
                let mut surface =
                    VideoSurface::create(parent, instance, (profile.width, profile.height))?;
                let mut gpu = StreamGpu::new(surface.hwnd, &profile)?;
                let (runs, count) = build_packed_decode_runs(&profile, profile.full_slice_mask());
                for (w, h) in [(1280, 720), (1840, 640), (621, 940)] {
                    SetWindowPos(parent, None, 0, 0, w, h, SWP_NOZORDER | SWP_NOACTIVATE)?;
                    surface.layout(parent)?;
                    let idx = gpu.swap.GetCurrentBackBufferIndex() as usize;
                    gpu.wait_slot(idx)?;
                    let upload = &gpu.slots[idx].upload;
                    ptr::write_bytes(upload.mapped, 0, upload.size_bytes);
                    gpu.submit_and_present(idx, true, &runs[..count])?;
                    let desc = gpu.swap.GetDesc1()?;
                    assert_eq!((desc.Width, desc.Height), (1920, 1080));
                    assert!(!IsWindowVisible(parent).as_bool());
                }
                drop(gpu);
                DestroyWindow(surface.hwnd)?;
            }
            DestroyWindow(parent)
        }
    }

    #[test]
    fn windows_scancodes_preserve_side_repeat_and_release() {
        let key = |scan_code, action| {
            Some(InputEvent::Keyboard(KeyboardInputPayload {
                scan_code,
                action,
                caps_lock: true,
            }))
        };
        assert_eq!(
            keyboard_event(0, 0x001d0001, true, true),
            key(0xe05b, KeyAction::Down)
        );
        assert_eq!(
            keyboard_event(0, 0x011d0001, false, true),
            key(0xe01d, KeyAction::Down)
        );
        assert_eq!(
            keyboard_event(0, 0xc11d0001, true, true),
            key(0xe05c, KeyAction::Up)
        );
        assert_eq!(
            keyboard_event(0, 0x01360001, true, true),
            key(0x36, KeyAction::Down)
        );
        assert_eq!(
            keyboard_event(0, 0x401e0001, true, true),
            key(0x1e, KeyAction::Repeat)
        );
        assert_eq!(keyboard_event(0, 0, true, true), None);
    }
}
