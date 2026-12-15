use poc_session::Runtime;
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
use windows::{
    core::{w, Interface, Result, BOOL, HRESULT},
    Win32::{
        Foundation::*,
        Graphics::{
            Direct3D::*,
            Direct3D12::*,
            Dxgi::{Common::*, *},
        },
        System::{LibraryLoader::GetModuleHandleW, Threading::*},
        UI::WindowsAndMessaging::*,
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
                    Width: (pitch * height as usize) as u64,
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
}

/// Pipelined D3D12/DXGI presenter for P2 live streaming.
/// `swap` is declared before GPU resources so after `Drop::drop` drains the queue via
/// `wait_idle()`, fields drop in order: SwapChain -> upload/allocators -> command list -> device.
struct StreamGpu {
    swap: IDXGISwapChain3,
    slots: [FrameSlot; 2],
    list: ID3D12GraphicsCommandList,
    fence: ID3D12Fence,
    queue: ID3D12CommandQueue,
    _device: ID3D12Device,
    event: HANDLE,
    value: u64,
    tearing_supported: bool,
    adapter_name: String,
}

impl StreamGpu {
    unsafe fn new(hwnd: HWND, width: u32, height: u32) -> Result<Self> {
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
            let slot0 = FrameSlot {
                allocator: alloc0,
                upload: Upload::new(&device, width, height)?,
                fence_value: 0,
            };
            let slot1 = FrameSlot {
                allocator: alloc1,
                upload: Upload::new(&device, width, height)?,
                fence_value: 0,
            };
            Ok(Self {
                swap,
                slots: [slot0, slot1],
                list,
                fence,
                queue,
                _device: device,
                event,
                value: 0,
                tearing_supported,
                adapter_name,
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

    unsafe fn wait_slot(&self, idx: usize) -> Result<()> {
        let target = self.slots[idx].fence_value;
        unsafe { self.wait_value(target) }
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
        width: u32,
        height: u32,
    ) -> Result<(Instant, Instant)> {
        unsafe {
            let back: ID3D12Resource = self.swap.GetBuffer(idx as u32)?;
            let slot = &self.slots[idx];
            slot.allocator.Reset()?;
            self.list.Reset(&slot.allocator, None)?;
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
                            Width: width,
                            Height: height,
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

/// Decoupled Win32 message thread + 2-slot pipelined D3D12 presentation thread for P2 live streaming.
pub fn stream(runtime: Arc<Runtime>) -> Result<()> {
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
            w!("uuElite D3D12 live stream"),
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
        let width = poc_session::WIDTH as u32;
        let height = poc_session::HEIGHT as u32;
        let row_bytes = width as usize * 4;
        let mut gpu = StreamGpu::new(hwnd, width, height)?;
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
                if blank && displayed_session == sid {
                    rt.wait_wakeup(Duration::from_millis(5));
                    continue;
                }
                let idx = gpu.swap.GetCurrentBackBufferIndex() as usize;
                gpu.wait_slot(idx)?;
                {
                    let slot = &gpu.slots[idx];
                    std::slice::from_raw_parts_mut(
                        slot.upload.mapped,
                        slot.upload.pitch * height as usize,
                    )
                    .fill(0);
                }
                gpu.submit_and_present(idx, width, height)?;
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
            if !connected_now
                || f.session != sid_now
                || sid_now != displayed_session
                || f.bytes.len() != poc_session::FRAME_BYTES
            {
                rt.recycle(f.bytes);
                continue;
            }
            let idx = gpu.swap.GetCurrentBackBufferIndex() as usize;
            gpu.wait_slot(idx)?;
            {
                let slot = &gpu.slots[idx];
                let dest = std::slice::from_raw_parts_mut(
                    slot.upload.mapped,
                    slot.upload.pitch * height as usize,
                );
                if slot.upload.pitch == row_bytes {
                    dest[..poc_session::FRAME_BYTES].copy_from_slice(&f.bytes);
                } else {
                    for y in 0..height as usize {
                        dest[y * slot.upload.pitch..y * slot.upload.pitch + row_bytes]
                            .copy_from_slice(&f.bytes[y * row_bytes..(y + 1) * row_bytes]);
                    }
                }
            }
            let receive_at = f.at;
            rt.recycle(f.bytes);
            let (submitted, presented) = gpu.submit_and_present(idx, width, height)?;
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
