//! Private system-output tap, independent of the display stream. The HAL callback
//! only copies into a bounded queue. All conversion and UDP sends run on audio-tx.
use objc2::{rc::autoreleasepool, runtime::AnyObject, AnyThread};
use objc2_core_audio::*;
use objc2_core_audio_types::*;
use objc2_foundation::{NSArray, NSDictionary, NSNumber, NSString, NSUUID};
use poc_session::{
    audio::{Packetizer, AUDIO_PORT},
    Runtime,
};
use std::{
    ffi::c_void,
    mem::{size_of, MaybeUninit},
    net::{IpAddr, UdpSocket},
    ptr::{self, NonNull},
    sync::{
        atomic::Ordering,
        mpsc::{self, SyncSender},
        Arc,
    },
    thread,
    time::{Duration, Instant},
};
use stream_protocol::audio::{Rate, MAX_DATAGRAM};

const CHUNK: usize = 512;
struct Chunk {
    count: usize,
    frames: [[f32; 2]; CHUNK],
}

struct Callback {
    tx: SyncSender<Chunk>,
    rt: Arc<Runtime>,
}

// Core Audio owns the input buffers for this call. Copy both planar and interleaved
// Float32 without keeping pointers or allocating based on a hardware frame count.
unsafe extern "C-unwind" fn input(
    _: u32,
    _: NonNull<AudioTimeStamp>,
    input: NonNull<AudioBufferList>,
    _: NonNull<AudioTimeStamp>,
    _: NonNull<AudioBufferList>,
    _: NonNull<AudioTimeStamp>,
    context: *mut c_void,
) -> i32 {
    let state = unsafe { &*context.cast::<Callback>() };
    let list = unsafe { input.as_ref() };
    let planes = list.mNumberBuffers as usize;
    if !(1..=2).contains(&planes) {
        return 0;
    }
    // mBuffers is a variable-length tail array with mNumberBuffers elements.
    let buffers = unsafe {
        std::slice::from_raw_parts(
            ptr::addr_of!((*input.as_ptr()).mBuffers).cast::<AudioBuffer>(),
            planes,
        )
    };
    let stride = 2 / planes;
    let bytes = buffers[0].mDataByteSize as usize;
    if bytes == 0
        || !bytes.is_multiple_of(stride * 4)
        || buffers.iter().any(|b| {
            b.mNumberChannels as usize != stride
                || b.mDataByteSize as usize != bytes
                || b.mData.is_null()
                || !b.mData.cast::<f32>().is_aligned()
        })
    {
        return 0;
    }
    let left = buffers[0].mData.cast::<f32>();
    let right = if planes == 1 {
        unsafe { left.add(1) }
    } else {
        buffers[1].mData.cast::<f32>()
    };
    let frames = bytes / (stride * 4);
    for first in (0..frames).step_by(CHUNK) {
        let count = (frames - first).min(CHUNK);
        let mut chunk = Chunk {
            count,
            frames: [[0.; 2]; CHUNK],
        };
        for (i, frame) in chunk.frames[..count].iter_mut().enumerate() {
            let index = (first + i) * stride;
            *frame = unsafe { [*left.add(index), *right.add(index)] };
        }
        if state.tx.try_send(chunk).is_err() {
            state.rt.audio.dropped.fetch_add(1, Ordering::Relaxed);
            break;
        }
    }
    0
}

fn check(status: i32, name: &str) -> Result<(), String> {
    if status == 0 {
        Ok(())
    } else {
        Err(format!("{name} · OSStatus {status}"))
    }
}

fn address(selector: u32, scope: u32) -> AudioObjectPropertyAddress {
    AudioObjectPropertyAddress {
        mSelector: selector,
        mScope: scope,
        mElement: 0,
    }
}

// T must be the plain native value specified for this CoreAudio selector.
unsafe fn read_property<T>(id: u32, mut property: AudioObjectPropertyAddress) -> Result<T, String> {
    let mut out = MaybeUninit::<T>::uninit();
    let mut size = size_of::<T>() as u32;
    unsafe {
        check(
            AudioObjectGetPropertyData(
                id,
                NonNull::from(&mut property),
                0,
                ptr::null(),
                NonNull::from(&mut size),
                NonNull::from(&mut out).cast(),
            ),
            "AudioObjectGetPropertyData",
        )?;
        if size != size_of::<T>() as u32 {
            return Err("无效的 Core Audio 属性长度".into());
        }
        Ok(out.assume_init())
    }
}

struct Tap {
    tap: u32,
    device: u32,
    proc_id: AudioDeviceIOProcID,
    callback: Arc<Callback>,
}

impl Drop for Tap {
    fn drop(&mut self) {
        unsafe {
            if self.proc_id.is_some() {
                AudioDeviceStop(self.device, self.proc_id);
                AudioDeviceDestroyIOProcID(self.device, self.proc_id);
            }
            if self.device != 0 {
                AudioHardwareDestroyAggregateDevice(self.device);
            }
            if self.tap != 0 {
                AudioHardwareDestroyProcessTap(self.tap);
            }
        }
    }
}

impl Tap {
    fn source_rate(&self) -> Result<u32, String> {
        let format: AudioStreamBasicDescription = unsafe {
            let stream: u32 = read_property(
                self.device,
                address(kAudioDevicePropertyStreams, kAudioObjectPropertyScopeInput),
            )?;
            read_property(
                stream,
                address(
                    kAudioStreamPropertyVirtualFormat,
                    kAudioObjectPropertyScopeGlobal,
                ),
            )?
        };
        if format.mFormatID != kAudioFormatLinearPCM
            || format.mBitsPerChannel != 32
            || format.mChannelsPerFrame != 2
            || format.mFormatFlags & kAudioFormatFlagIsFloat == 0
            || format.mFormatFlags & kAudioFormatFlagIsBigEndian != 0
            || !(8000.0..=384000.0).contains(&format.mSampleRate)
        {
            return Err("系统音频设备未提供 Float32 立体声".into());
        }
        Ok(format.mSampleRate.round() as u32)
    }

    fn start(callback: Callback, rate: Rate) -> Result<(Self, u32), String> {
        let mut tap = Self {
            tap: 0,
            device: 0,
            proc_id: None,
            callback: Arc::new(callback),
        };
        unsafe {
            let description = CATapDescription::initStereoGlobalTapButExcludeProcesses(
                CATapDescription::alloc(),
                &NSArray::new(),
            );
            description.setPrivate(true);
            description.setName(&NSString::from_str("uuElite"));
            check(
                AudioHardwareCreateProcessTap(Some(&description), &mut tap.tap),
                "系统音频录制",
            )?;
            let yes = NSNumber::numberWithBool(true);
            let sub = NSDictionary::<NSString, AnyObject>::from_slices::<NSString>(
                &[&NSString::from_str("uid"), &NSString::from_str("drift")],
                &[&description.UUID().UUIDString(), &yes],
            );
            let taps = NSArray::from_slice(&[&*sub]);
            let properties = NSDictionary::<NSString, AnyObject>::from_slices::<NSString>(
                &[
                    &NSString::from_str("uid"),
                    &NSString::from_str("name"),
                    &NSString::from_str("private"),
                    &NSString::from_str("tapautostart"),
                    &NSString::from_str("taps"),
                ],
                &[
                    &NSUUID::UUID().UUIDString(),
                    &NSString::from_str("uuElite Audio"),
                    &yes,
                    &yes,
                    &taps,
                ],
            );
            // NSDictionary and CFDictionary are toll-free bridged.
            check(
                AudioHardwareCreateAggregateDevice(
                    &*ptr::from_ref(&*properties).cast(),
                    NonNull::from(&mut tap.device),
                ),
                "创建音频设备",
            )?;
            let mut desired = rate as u32 as f64;
            let mut property = address(
                kAudioDevicePropertyNominalSampleRate,
                kAudioObjectPropertyScopeGlobal,
            );
            // The request targets only our private aggregate, never the hardware output.
            // Some devices retain their own rate. Always read the real stream format below.
            let _ = AudioObjectSetPropertyData(
                tap.device,
                NonNull::from(&mut property),
                0,
                ptr::null(),
                8,
                NonNull::from(&mut desired).cast(),
            );
            let mut size = ((rate as u32) / 200).next_power_of_two() / 2;
            let mut buffer = address(
                kAudioDevicePropertyBufferFrameSize,
                kAudioObjectPropertyScopeGlobal,
            );
            let _ = AudioObjectSetPropertyData(
                tap.device,
                NonNull::from(&mut buffer),
                0,
                ptr::null(),
                4,
                NonNull::from(&mut size).cast(),
            );
            check(
                AudioDeviceCreateIOProcID(
                    tap.device,
                    Some(input),
                    Arc::as_ptr(&tap.callback).cast_mut().cast(),
                    NonNull::from(&mut tap.proc_id),
                ),
                "注册音频回调",
            )?;
            check(AudioDeviceStart(tap.device, tap.proc_id), "启动音频设备")?;
            let source = tap.source_rate()?;
            Ok((tap, source))
        }
    }
}

fn transmit(
    rt: &Arc<Runtime>,
    session: (u32, Rate),
    local: IpAddr,
    peer: IpAddr,
    sequence: &mut u32,
) -> Result<(), String> {
    let (sid, rate) = session;
    let socket = UdpSocket::bind((local, AUDIO_PORT)).map_err(|e| e.to_string())?;
    socket
        .connect((peer, AUDIO_PORT))
        .map_err(|e| e.to_string())?;
    socket.set_nonblocking(true).map_err(|e| e.to_string())?;
    let (tx, rx) = mpsc::sync_channel(8);
    let (tap, mut source) = autoreleasepool(|_| Tap::start(Callback { tx, rt: rt.clone() }, rate))?;
    let mut packetizer = Packetizer::new(source, rate);
    let mut data = [0; MAX_DATAGRAM];
    let mut last = Instant::now();
    let mut check_format = last + Duration::from_secs(1);
    let mut ready = false;
    while rt.audio_session() == Some(session) {
        let chunk = match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(c) => c,
            Err(mpsc::RecvTimeoutError::Timeout) if last.elapsed() < Duration::from_secs(3) => {
                continue
            }
            Err(_) => return Err("未收到系统音频，请检查录制权限".into()),
        };
        last = Instant::now();
        // HAL can settle on a different clock asynchronously after device start.
        if last >= check_format {
            check_format = last + Duration::from_secs(1);
            let hz = tap.source_rate()?;
            if hz != source {
                source = hz;
                packetizer = Packetizer::new(source, rate);
                ready = false;
            }
        }
        // HAL is already a clock. An additional 5 ms timer can oversleep
        // in the background and stall the bounded capture queue.
        packetizer.push(&chunk.frames[..chunk.count], |pcm| {
            if rt.audio_session() != Some(session) {
                return;
            }
            let len = rate.encode(sid, *sequence, pcm, &mut data).unwrap();
            *sequence = sequence.wrapping_add(1);
            if socket.send(&data[..len]).is_ok() {
                if !ready {
                    rt.audio.status(rate as u32, source, "");
                    ready = true;
                }
                rt.audio.packets.fetch_add(1, Ordering::Relaxed);
            } else {
                rt.audio.dropped.fetch_add(1, Ordering::Relaxed);
            }
        });
    }
    Ok(())
}

pub fn run(rt: Arc<Runtime>, local: IpAddr, peer: IpAddr) {
    // Best effort, scoped to the dedicated worker. Keep the HAL thread untouched.
    unsafe {
        let _ = libc::pthread_set_qos_class_self_np(libc::qos_class_t::QOS_CLASS_USER_INITIATED, 0);
    }
    let mut sequence = 0;
    while !rt.quit.load(Ordering::Acquire) {
        if let Some(session) = rt.audio_session() {
            if let Err(e) = transmit(&rt, session, local, peer, &mut sequence) {
                rt.audio.status(0, 0, &e);
                for _ in 0..30 {
                    if rt.audio_session() != Some(session) {
                        break;
                    }
                    thread::sleep(Duration::from_millis(100));
                }
                continue;
            }
        } else {
            thread::sleep(Duration::from_millis(100));
        }
        rt.audio.status(0, 0, "");
    }
}
