use poc_session::{encode_mouse_input, Runtime, StreamProfile};
use std::net::UdpSocket;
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
    CodecMode, MouseButton, MouseEventKind, MouseInputPayload, MOUSE_MASK_BACK, MOUSE_MASK_FORWARD,
    MOUSE_MASK_LEFT, MOUSE_MASK_MIDDLE, MOUSE_MASK_RIGHT,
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
                GetMonitorInfoW, MonitorFromWindow, ScreenToClient, MONITORINFO,
                MONITOR_DEFAULTTONEAREST,
            },
        },
        System::{LibraryLoader::GetModuleHandleW, Threading::*},
        UI::{
            Input::KeyboardAndMouse::{ReleaseCapture, SetCapture},
            WindowsAndMessaging::*,
        },
    },
};

const WM_APP_DESTROY: u32 = WM_APP + 1;
const RESIZE_TIMER_ID: usize = 1;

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
    runtime: Arc<Runtime>,
    minimized: Arc<AtomicBool>,
    resizes: Arc<AtomicU32>,
    resize_stage: u32,
    input_sock: Option<UdpSocket>,
    mouse_seq: u32,
    buttons_mask: u8,
    last_norm: (u16, u16),
    fullscreen: bool,
    saved_style: i32,
    saved_rect: RECT,
}

impl StreamWindowState {
    unsafe fn client_norm(&self, hwnd: HWND, x: i32, y: i32) -> Option<(u16, u16)> {
        let mut rect = RECT::default();
        if unsafe { GetClientRect(hwnd, &mut rect) }.is_err() {
            return None;
        }
        let w = (rect.right - rect.left).max(1);
        let h = (rect.bottom - rect.top).max(1);
        let cx = x.clamp(0, w - 1) as u64;
        let cy = y.clamp(0, h - 1) as u64;
        let nx = if w <= 1 {
            0
        } else {
            (cx * 65535 / (w - 1) as u64) as u16
        };
        let ny = if h <= 1 {
            0
        } else {
            (cy * 65535 / (h - 1) as u64) as u16
        };
        Some((nx, ny))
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
        let Some(ref sock) = self.input_sock else {
            return;
        };
        if !self.runtime.connected.load(Ordering::Relaxed)
            || !self.runtime.enabled.load(Ordering::Relaxed)
        {
            return;
        }
        let sid = self.runtime.session.load(Ordering::Acquire);
        if sid == 0 {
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
        let pkt = encode_mouse_input(sid, payload);
        let _ = sock.send(&pkt);
    }

    unsafe fn toggle_fullscreen(&mut self, hwnd: HWND) {
        unsafe {
            if !self.fullscreen {
                self.saved_style = GetWindowLongW(hwnd, GWL_STYLE);
                let _ = GetWindowRect(hwnd, &mut self.saved_rect);
                let mon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
                let mut info = MONITORINFO {
                    cbSize: size_of::<MONITORINFO>() as u32,
                    ..Default::default()
                };
                if GetMonitorInfoW(mon, &mut info).as_bool() {
                    let r = info.rcMonitor;
                    let style = (self.saved_style as u32) & !(WS_OVERLAPPEDWINDOW.0);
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
                    self.fullscreen = true;
                }
            } else {
                SetWindowLongW(hwnd, GWL_STYLE, self.saved_style);
                let r = self.saved_rect;
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    r.left,
                    r.top,
                    r.right - r.left,
                    r.bottom - r.top,
                    SWP_NOZORDER | SWP_NOOWNERZORDER | SWP_FRAMECHANGED,
                );
                self.fullscreen = false;
            }
        }
    }
}

fn wparam_mouse_mask(wp: WPARAM) -> u8 {
    let f = wp.0 as u32;
    let mut m = 0u8;
    if (f & 0x0001) != 0 {
        m |= MOUSE_MASK_LEFT;
    }
    if (f & 0x0002) != 0 {
        m |= MOUSE_MASK_RIGHT;
    }
    if (f & 0x0010) != 0 {
        m |= MOUSE_MASK_MIDDLE;
    }
    if (f & 0x0020) != 0 {
        m |= MOUSE_MASK_BACK;
    }
    if (f & 0x0040) != 0 {
        m |= MOUSE_MASK_FORWARD;
    }
    m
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
                    (*ptr).runtime.request_quit();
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
                    if st.input_sock.is_some() && st.runtime.connected.load(Ordering::Relaxed) {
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
                    if let Some((nx, ny)) = st.client_norm(hwnd, x, y) {
                        let mask = wparam_mouse_mask(wp);
                        if (nx, ny) != st.last_norm || mask != st.buttons_mask {
                            st.buttons_mask = mask;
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
                        if st.buttons_mask == 0 {
                            SetCapture(hwnd);
                        }
                        st.buttons_mask |= bit;
                        let (x, y) = lparam_xy(lp);
                        let (nx, ny) = st.client_norm(hwnd, x, y).unwrap_or(st.last_norm);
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
                    if btn != MouseButton::None {
                        st.buttons_mask &= !bit;
                        let (x, y) = lparam_xy(lp);
                        let (nx, ny) = st.client_norm(hwnd, x, y).unwrap_or(st.last_norm);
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
                    let (nx, ny) = if ScreenToClient(hwnd, &mut pt).as_bool() {
                        st.client_norm(hwnd, pt.x, pt.y).unwrap_or(st.last_norm)
                    } else {
                        st.last_norm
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
            WM_CAPTURECHANGED | WM_KILLFOCUS => {
                if !ptr.is_null() {
                    (*ptr).buttons_mask = 0;
                }
                DefWindowProcW(hwnd, msg, wp, lp)
            }
            WM_KEYDOWN if wp.0 == 0x7A => {
                // F11 toggles borderless fullscreen for full-screen 4K144 evaluation.
                if !ptr.is_null() {
                    (*ptr).toggle_fullscreen(hwnd);
                }
                LRESULT(0)
            }
            WM_SIZE => {
                if !ptr.is_null() {
                    let w = (lp.0 & 0xffff) as u32;
                    let h = ((lp.0 >> 16) & 0xffff) as u32;
                    (*ptr).minimized.store(
                        wp.0 as u32 == SIZE_MINIMIZED || w == 0 || h == 0,
                        Ordering::Release,
                    );
                }
                DefWindowProcW(hwnd, msg, wp, lp)
            }
            WM_TIMER if wp.0 == RESIZE_TIMER_ID => {
                if !ptr.is_null() {
                    let state = &mut *ptr;
                    if state.resize_stage == 0 {
                        let _ = SetWindowPos(hwnd, None, 0, 0, 960, 600, SWP_NOMOVE | SWP_NOZORDER);
                        state.resize_stage = 1;
                        state.resizes.fetch_add(1, Ordering::Relaxed);
                    } else if state.resize_stage == 1 {
                        let _ =
                            SetWindowPos(hwnd, None, 0, 0, 1280, 720, SWP_NOMOVE | SWP_NOZORDER);
                        state.resize_stage = 2;
                        state.resizes.fetch_add(1, Ordering::Relaxed);
                        let _ = KillTimer(Some(hwnd), RESIZE_TIMER_ID);
                    }
                }
                LRESULT(0)
            }
            WM_DESTROY => {
                PostQuitMessage(0);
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
pub fn stream(runtime: Arc<Runtime>, input_sock: Option<UdpSocket>) -> Result<()> {
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let class = WNDCLASSW {
            lpfnWndProc: Some(stream_wndproc),
            hInstance: instance.into(),
            lpszClassName: w!("uuEliteStreamWindow"),
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            ..Default::default()
        };
        if RegisterClassW(&class) == 0 {
            let err = windows::core::Error::from_thread();
            if err.code() != HRESULT::from_win32(ERROR_CLASS_ALREADY_EXISTS.0) {
                return Err(err);
            }
        }
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            class.lpszClassName,
            w!("uuElite D3D12 live stream (F11 fullscreen)"),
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
        let minimized = Arc::new(AtomicBool::new(false));
        let resizes = Arc::new(AtomicU32::new(0));
        let state = Box::new(StreamWindowState {
            runtime: runtime.clone(),
            minimized: minimized.clone(),
            resizes: resizes.clone(),
            resize_stage: 0,
            input_sock,
            mouse_seq: 0,
            buttons_mask: 0,
            last_norm: (0, 0),
            fullscreen: false,
            saved_style: 0,
            saved_rect: RECT::default(),
        });
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, Box::into_raw(state) as isize);
        // A console-free launcher may pass SW_HIDE in STARTUPINFO. Explicitly show
        // the independent video window after creation.
        let _ = ShowWindow(hwnd, SW_SHOW);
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
            let result = render_stream_frames(hwnd, &render_rt, &render_min, &render_resizes);
            if result.is_err() {
                render_rt.request_quit();
            }
            // All DXGI/D3D12 objects have been drained and dropped; destroy HWND on its owning thread.
            let _ = PostMessageW(Some(hwnd), WM_APP_DESTROY, WPARAM(0), LPARAM(0));
            result
        });

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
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
) -> Result<()> {
    unsafe {
        let mut current_profile = rt.active_profile();
        let mut gpu = StreamGpu::new(hwnd, &current_profile)?;
        let mut frame = 0u64;
        let mut displayed_session = 0u32;
        let mut blank = false;

        while !rt.quit.load(Ordering::Acquire) {
            if minimized.load(Ordering::Acquire) {
                rt.wait_wakeup(Duration::from_millis(10));
                continue;
            }
            let connected =
                rt.connected.load(Ordering::Acquire) && rt.enabled.load(Ordering::Acquire);
            let sid = if connected {
                rt.session.load(Ordering::Acquire)
            } else {
                0
            };
            if !connected || sid != displayed_session {
                if connected {
                    let negotiated = rt.active_profile();
                    if negotiated.codec != current_profile.codec
                        || negotiated.width != current_profile.width
                        || negotiated.height != current_profile.height
                    {
                        gpu.wait_idle()?;
                        drop(gpu);
                        current_profile = negotiated;
                        gpu = StreamGpu::new(hwnd, &current_profile)?;
                        blank = false;
                    }
                }
                if blank && displayed_session == sid {
                    rt.wait_wakeup(Duration::from_millis(5));
                    continue;
                }
                let idx = gpu.swap.GetCurrentBackBufferIndex() as usize;
                if let Some(gpu_ms) = gpu.wait_slot(idx)? {
                    rt.record_gpu_decode_ms(gpu_ms);
                }
                {
                    let slot = &gpu.slots[idx];
                    // Zero-fill is black for both BGRA8 and Block12bppV1 (mode=0, C0=C1=black).
                    std::slice::from_raw_parts_mut(slot.upload.mapped, slot.upload.size_bytes)
                        .fill(0);
                }
                gpu.submit_and_present(idx, false, &[(0, gpu.height, 0)])?;
                blank = true;
                displayed_session = sid;
                rt.cleared.fetch_add(1, Ordering::Relaxed);
                frame += 1;
                continue;
            }
            let Some(f) = rt.take_wait(Duration::from_millis(5)) else {
                continue;
            };
            let connected_now =
                rt.connected.load(Ordering::Acquire) && rt.enabled.load(Ordering::Acquire);
            let sid_now = rt.session.load(Ordering::Acquire);
            let full_mask = current_profile.full_slice_mask();
            let slice_mask = if f.slice_mask == 0 {
                full_mask
            } else {
                f.slice_mask & full_mask
            };
            let expected_bytes = current_profile.bytes_for_slice_mask(slice_mask);
            if !connected_now
                || f.session != sid_now
                || sid_now != displayed_session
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
                build_packed_decode_runs(&current_profile, slice_mask)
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
            blank = false;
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
        rt.request_quit();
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
