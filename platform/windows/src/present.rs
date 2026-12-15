use poc_session::Runtime;
use std::sync::{atomic::Ordering, Arc};
use std::{
    ffi::c_void,
    mem::{size_of, ManuallyDrop},
    ptr,
    time::{Duration, Instant},
};
use windows::{
    core::{w, Interface, Result, BOOL},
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

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_DESTROY => {
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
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
        probe(secs, None)?;
    }
    Ok(())
}

pub fn stream(runtime: Arc<Runtime>) -> Result<()> {
    unsafe { probe(u64::MAX, Some(runtime)) }
}
unsafe fn probe(secs: u64, runtime: Option<Arc<Runtime>>) -> Result<()> {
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
        // A console-free launcher may pass SW_HIDE in STARTUPINFO. Explicitly show
        // the independent video window after creation.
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
        if runtime.is_some() {
            width = poc_session::WIDTH as u32;
            height = poc_session::HEIGHT as u32;
        }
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
        let mut displayed_session = 0u32;
        let mut blank = false;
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
            if quit
                || runtime
                    .as_ref()
                    .is_some_and(|rt| rt.quit.load(Ordering::Relaxed))
            {
                break;
            }
            let elapsed = start.elapsed().as_secs_f64();
            let resize_seconds = if runtime.is_some()
                && std::env::var("UUELITE_TEST_RESIZE").is_ok_and(|v| v == "1")
            {
                15.0
            } else {
                secs as f64
            };
            if resize_stage == 0 && elapsed > resize_seconds / 3.0 {
                SetWindowPos(hwnd, None, 0, 0, 960, 600, SWP_NOMOVE | SWP_NOZORDER)?;
                resize_stage = 1;
            } else if resize_stage == 1 && elapsed > resize_seconds * 2.0 / 3.0 {
                SetWindowPos(hwnd, None, 0, 0, 1280, 720, SWP_NOMOVE | SWP_NOZORDER)?;
                resize_stage = 2;
            }
            GetClientRect(hwnd, &mut rect)?;
            if rect.right == 0 || rect.bottom == 0 {
                std::thread::sleep(Duration::from_millis(10));
                continue;
            }
            if runtime.is_none() && (width, height) != (rect.right as u32, rect.bottom as u32) {
                gpu.wait()?;
                width = rect.right as u32;
                height = rect.bottom as u32;
                swap.ResizeBuffers(2, width, height, DXGI_FORMAT_B8G8R8A8_UNORM, flags)?;
                upload = Upload::new(&gpu.device, width, height)?;
                resizes += 1;
            }
            let begin = Instant::now();
            let mut receive_at = None;
            let mut frame_to_recycle = None;
            if let Some(rt) = &runtime {
                let connected =
                    rt.connected.load(Ordering::Acquire) && rt.enabled.load(Ordering::Relaxed);
                let sid = rt.session.load(Ordering::Acquire);
                if !connected || sid != displayed_session {
                    if blank && displayed_session == sid {
                        std::thread::sleep(Duration::from_millis(1));
                        continue;
                    }
                    std::slice::from_raw_parts_mut(upload.mapped, upload.pitch * height as usize)
                        .fill(0);
                    blank = true;
                    displayed_session = sid;
                    rt.cleared.fetch_add(1, Ordering::Relaxed);
                } else if let Some(f) = rt.take() {
                    if f.session != sid || f.bytes.len() != poc_session::FRAME_BYTES {
                        rt.recycle(f.bytes);
                        continue;
                    }
                    let dest = std::slice::from_raw_parts_mut(
                        upload.mapped,
                        upload.pitch * height as usize,
                    );
                    for y in 0..height as usize {
                        dest[y * upload.pitch..y * upload.pitch + width as usize * 4]
                            .copy_from_slice(
                                &f.bytes[y * width as usize * 4..(y + 1) * width as usize * 4],
                            );
                    }
                    receive_at = Some(f.at);
                    frame_to_recycle = Some(f.bytes);
                    blank = false;
                } else {
                    std::thread::sleep(Duration::from_micros(100));
                    continue;
                }
            } else {
                upload.fill(frame);
            }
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
            if let Some(rt) = &runtime {
                if let Some(at) = receive_at {
                    rt.record_present(at, fenced, presented);
                }
                if let Some(bytes) = frame_to_recycle {
                    rt.recycle(bytes);
                }
            }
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
            while runtime.is_none() && Instant::now() < next {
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
        if let Some(rt) = &runtime {
            println!(
                "{}",
                serde_json::json!({"render_exit":true,"tearing":tearing_supported,"adapter":adapter_name,"resizes":resize_stage,"frames":frame})
            );
            rt.quit.store(true, Ordering::Relaxed);
        } else {
            println!(
                "{}",
                serde_json::json!({"schema":1,"adapter":adapter_name,"tearing_supported":tearing_supported,"target_fps":144,"frames":frame,"seconds":elapsed,"submit_fps":frame as f64/elapsed,"resize_count":resizes,"closed_early":quit,"occluded_presents":occluded,"cpu_fill_us":stats(&mut fill),"submit_to_fence_us":stats(&mut fence),"present_call_us":stats(&mut present),"frame_interval_us":stats(&mut intervals),"samples_columns":["elapsed_s","cpu_fill_us","submit_to_fence_us","present_us"],"samples":rows})
            );
        }
        Ok(())
    }
}
