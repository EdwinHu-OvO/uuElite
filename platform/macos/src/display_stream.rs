//! macOS 15+ SDKs obsolete CGDisplayStream. Resolve the runtime ABI only when a
//! session starts, so absent symbols can't keep the control window from opening.
use apple_cf::cv::CVPixelBuffer;
use block2::RcBlock;
use dispatch2::{DispatchQueue, DispatchRetained};
use objc2::{rc::Retained, runtime::AnyObject};
use objc2_core_graphics::{CGDisplayCopyAllDisplayModes, CGDisplayCopyDisplayMode, CGDisplayMode};
use objc2_foundation::{NSDictionary, NSNumber, NSString};
use poc_session::video::{DisplayInfo, Size};
use poc_session::{Runtime, StreamProfile};
use std::{
    ffi::{c_void, CStr},
    ptr,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc,
    },
    time::{Duration, Instant},
};
use stream_protocol::CodecMode;

type Ref = *mut c_void;
type Create = unsafe extern "C" fn(u32, usize, usize, i32, Ref, Ref, Ref) -> Ref;
type StartStop = unsafe extern "C" fn(Ref) -> i32;
type GetRects = unsafe extern "C" fn(Ref, i32, *mut usize) -> *const Rect;

pub fn display_info(id: u32) -> Option<DisplayInfo> {
    // IOGraphicsTypes.h kDisplayModeNativeFlag. The largest HiDPI backing
    // surface may be larger than the physical panel, so don't use max mode.
    const NATIVE: u32 = 0x0200_0000;
    let pixels = |mode: &CGDisplayMode| {
        let size = Size {
            width: CGDisplayMode::pixel_width(Some(mode)).try_into().ok()?,
            height: CGDisplayMode::pixel_height(Some(mode)).try_into().ok()?,
        };
        size.valid().then_some(size)
    };
    let current = CGDisplayCopyDisplayMode(id)?;
    let desktop = pixels(&current)?;
    // SAFETY: no options dictionary, and the returned CG array contains
    // CGDisplayMode objects. Keep the array alive for the entire iteration.
    let native = unsafe { CGDisplayCopyAllDisplayModes(id, None) }.and_then(|modes| {
        unsafe { modes.cast_unchecked::<CGDisplayMode>() }
            .iter()
            .filter(|m| CGDisplayMode::io_flags(Some(m)) & NATIVE != 0)
            .filter_map(|m| pixels(&m))
            .max_by_key(|s| s.pixels())
    });
    Some(DisplayInfo { desktop, native })
}

#[repr(C)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFRetain(obj: Ref) -> Ref;
    fn CFRelease(obj: *const c_void);
}

#[link(name = "IOSurface", kind = "framework")]
extern "C" {
    fn IOSurfaceIncrementUseCount(surface: Ref);
    fn IOSurfaceDecrementUseCount(surface: Ref);
}

#[link(name = "CoreVideo", kind = "framework")]
extern "C" {
    fn CVPixelBufferCreateWithIOSurface(
        allocator: Ref,
        surface: Ref,
        attrs: Ref,
        out: *mut Ref,
    ) -> i32;
}

/// The retain keeps the object alive. The use count prevents its *contents*
/// being reused while Metal is reading it on another thread.
pub struct SurfaceLease(Ref);
// The only cross-thread operation on this retained IOSurface is release.
unsafe impl Send for SurfaceLease {}

impl Drop for SurfaceLease {
    fn drop(&mut self) {
        unsafe {
            IOSurfaceDecrementUseCount(self.0);
            CFRelease(self.0);
        }
    }
}

unsafe fn wrap(surface: Ref) -> Result<(CVPixelBuffer, SurfaceLease), String> {
    unsafe {
        let lease = SurfaceLease(CFRetain(surface));
        IOSurfaceIncrementUseCount(surface);
        let mut raw = ptr::null_mut();
        let status =
            CVPixelBufferCreateWithIOSurface(ptr::null_mut(), surface, ptr::null_mut(), &mut raw);
        if status != 0 {
            return Err(format!("CVPixelBufferCreateWithIOSurface {status}"));
        }
        let pixel = CVPixelBuffer::from_raw(raw).ok_or("IOSurface 像素缓冲为空")?;
        Ok((pixel, lease))
    }
}

fn symbol(name: &CStr) -> Result<Ref, String> {
    let address = unsafe { libc::dlsym(libc::RTLD_DEFAULT, name.as_ptr()) };
    if address.is_null() {
        return Err(format!("CoreGraphics 缺少 {name:?}"));
    }
    Ok(address)
}

unsafe fn key(name: &CStr) -> Result<&'static NSString, String> {
    // Each of these exports is a CFStringRef constant, toll-free bridged to NSString.
    unsafe {
        (*symbol(name)?.cast::<*const NSString>())
            .as_ref()
            .ok_or_else(|| format!("缺少属性 {name:?}"))
    }
}

pub fn run(
    rt: &Runtime,
    profile: &StreamProfile,
    sid: u32,
    process: impl Fn(CVPixelBuffer, SurfaceLease, &[Rect]) + Send + Sync + 'static,
) -> Result<(), String> {
    // The only dynamic functions used here are the exact CGDisplayStream.h signatures.
    let (create, start, stop, rects): (Create, StartStop, StartStop, GetRects) = unsafe {
        (
            std::mem::transmute::<Ref, Create>(symbol(c"CGDisplayStreamCreateWithDispatchQueue")?),
            std::mem::transmute::<Ref, StartStop>(symbol(c"CGDisplayStreamStart")?),
            std::mem::transmute::<Ref, StartStop>(symbol(c"CGDisplayStreamStop")?),
            std::mem::transmute::<Ref, GetRects>(symbol(c"CGDisplayStreamUpdateGetRects")?),
        )
    };
    let compressed = profile.codec == CodecMode::Block12bppV1;
    let format = if compressed { *b"l10r" } else { *b"BGRA" };
    let depth = std::env::var("UUELITE_QUEUE_DEPTH")
        .ok()
        .and_then(|v| v.parse::<u32>().ok())
        .unwrap_or(if compressed { 6 } else { 3 })
        .clamp(3, 8);
    let oversample = std::env::var_os("UUELITE_NCM").is_some()
        && std::env::var("UUELITE_FULL_FRAME").is_ok_and(|v| v == "1");
    let fps = std::env::var("UUELITE_MIN_FRAME_FPS")
        .ok()
        .and_then(|v| v.parse::<u32>().ok())
        .unwrap_or(if oversample {
            144
        } else {
            u32::from(profile.fps_num)
        })
        .clamp(30, 1000);
    let keys = unsafe {
        [
            key(c"kCGDisplayStreamShowCursor")?,
            key(c"kCGDisplayStreamPreserveAspectRatio")?,
            key(c"kCGDisplayStreamQueueDepth")?,
            key(c"kCGDisplayStreamMinimumFrameTime")?,
        ]
    };
    let properties = NSDictionary::<NSString, AnyObject>::from_slices(
        &keys,
        &[
            &NSNumber::numberWithBool(true),
            &NSNumber::numberWithBool(false),
            &NSNumber::numberWithUnsignedInt(depth),
            &NSNumber::numberWithDouble(f64::from(profile.fps_den) / f64::from(fps)),
        ],
    );
    let queue = DispatchQueue::new("dev.uuelite.display", None);
    let (stopped_tx, stopped) = mpsc::sync_channel(1);
    let (error_tx, errors) = mpsc::sync_channel(1);
    let received = Arc::new(AtomicBool::new(false));
    let seen = received.clone();
    let block = RcBlock::new(move |status: i32, _time: u64, surface: Ref, update: Ref| {
        if status == 3 {
            let _ = stopped_tx.try_send(());
            return;
        }
        if status != 0 || surface.is_null() {
            return;
        }
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let (pixel, lease) = unsafe { wrap(surface)? };
            let mut n = 0;
            let p = if update.is_null() {
                ptr::null()
            } else {
                unsafe { rects(update, 2, &mut n) } // kCGDisplayStreamUpdateDirtyRects
            };
            let dirty = if p.is_null() || n > 16384 {
                &[][..]
            } else {
                unsafe { std::slice::from_raw_parts(p, n) }
            };
            process(pixel, lease, dirty);
            seen.store(true, Ordering::Release);
            Ok::<_, String>(())
        }));
        if let Err(e) = result.unwrap_or_else(|_| Err("CGDisplayStream 回调异常".into())) {
            let _ = error_tx.try_send(e);
        }
    });
    let stream = unsafe {
        create(
            crate::capture::main_display(),
            profile.width.into(),
            profile.height.into(),
            i32::from_be_bytes(format),
            Retained::as_ptr(&properties).cast_mut().cast(),
            DispatchRetained::as_ptr(&queue).as_ptr().cast(),
            RcBlock::as_ptr(&block).cast(),
        )
    };
    if stream.is_null() {
        return Err("CGDisplayStream 创建失败，请检查屏幕录制权限及系统兼容性".into());
    }
    let status = unsafe { start(stream) };
    if status != 0 {
        unsafe {
            CFRelease(stream);
        }
        return Err(format!("CGDisplayStreamStart {status}"));
    }
    let begin = Instant::now();
    let result = loop {
        // Do not wait on the video mailbox here. Its notify_one belongs to
        // the UDP sender, including the first update after an idle desktop.
        if stopped.recv_timeout(Duration::from_millis(50)).is_ok() {
            unsafe {
                CFRelease(stream);
            }
            return Err("CGDisplayStream 意外停止".into());
        }
        if let Ok(e) = errors.try_recv() {
            break Err(e);
        }
        if rt.active_session() != Some(sid) {
            break Ok(());
        }
        if !received.load(Ordering::Acquire) && begin.elapsed() > Duration::from_secs(3) {
            break Err("CGDisplayStream 等待首帧超时".into());
        }
    };
    let status = unsafe { stop(stream) };
    if status != 0 || stopped.recv_timeout(Duration::from_secs(2)).is_err() {
        // CGDisplayStream.h forbids releasing a stream before its stopped callback.
        // The callback retains only a weak capture owner and won't submit more frames.
        return Err(format!("CGDisplayStream 未确认停止 ({status})"));
    }
    unsafe {
        CFRelease(stream);
    }
    result
}

#[cfg(test)]
mod tests {
    #[test]
    fn display_mode_catalog_without_capture() {
        let Some(info) = super::display_info(crate::capture::main_display()) else {
            return;
        };
        let sizes = poc_session::video::resolutions(info);
        println!("main_display={info:?} stream_sizes={sizes:?}");
        let limit = info.native.unwrap_or(info.desktop);
        assert!(sizes
            .iter()
            .all(|s| s.width <= limit.width && s.height <= limit.height));
    }
}
