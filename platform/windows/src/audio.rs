//! Dedicated UDP / WASAPI worker. Device restarts never touch the video session.
//! Shared-mode setup adapted from uulan client/src/win/audio.rs (see LICENSE-uulan).
use poc_session::{
    audio::{Playout, AUDIO_PORT},
    Runtime,
};
use std::{
    io,
    net::{IpAddr, UdpSocket},
    sync::{atomic::Ordering, Arc},
    thread,
    time::{Duration, Instant},
};
use stream_protocol::audio::{AudioPacket, Rate, MAX_DATAGRAM};
use windows::Win32::{
    Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT},
    Media::Audio::*,
    System::{
        Com::{CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_ALL, COINIT_MULTITHREADED},
        Threading::{CreateEventW, WaitForSingleObject},
    },
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

struct Event(HANDLE);
impl Drop for Event {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

struct Player {
    render: IAudioRenderClient,
    client: IAudioClient,
    event: Event,
    frames: u32,
}

impl Player {
    fn new(rate: Rate) -> Result<Self> {
        let hz = rate as u32;
        let format = WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_PCM as u16,
            nChannels: 2,
            nSamplesPerSec: hz,
            nAvgBytesPerSec: hz * 4,
            nBlockAlign: 4,
            wBitsPerSample: 16,
            cbSize: 0,
        };
        unsafe {
            let devices: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let device = devices.GetDefaultAudioEndpoint(eRender, eConsole)?;
            let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
            let flags = AUDCLNT_STREAMFLAGS_EVENTCALLBACK
                | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
                | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
            client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 200_000, 0, &format, None)?;
            let event = Event(CreateEventW(None, false, false, None)?);
            client.SetEventHandle(event.0)?;
            let frames = client.GetBufferSize()?;
            let render = client.GetService()?;
            client.Start()?;
            Ok(Self {
                render,
                client,
                event,
                frames,
            })
        }
    }

    fn fill(&self, queue: &mut Playout) -> Result<u64> {
        unsafe {
            let n = self.frames.saturating_sub(self.client.GetCurrentPadding()?);
            if n == 0 {
                return Ok(0);
            }
            let ptr = self.render.GetBuffer(n)?;
            // The client was initialized with exactly two i16 samples per frame.
            let out = std::slice::from_raw_parts_mut(ptr.cast::<i16>(), n as usize * 2);
            let lost = queue.read(out);
            self.render.ReleaseBuffer(n, 0)?;
            Ok(lost)
        }
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        unsafe {
            let _ = self.client.Stop();
        }
    }
}

fn play(rt: &Runtime, sid: u32, local: IpAddr, peer: IpAddr) -> Result<()> {
    let socket = UdpSocket::bind((local, AUDIO_PORT))?;
    socket.connect((peer, AUDIO_PORT))?;
    socket.set_read_timeout(Some(Duration::from_millis(100)))?;
    let active = || rt.audio_session().is_some_and(|(s, _)| s == sid);
    let mut data = [0; MAX_DATAGRAM + 1];
    let mut playback: Option<(Player, Playout)> = None;
    let mut last = Instant::now();
    let mut waiting_reported = false;
    while active() {
        if playback.is_none() && !waiting_reported && last.elapsed() >= Duration::from_secs(3) {
            rt.audio
                .status(0, 0, "未收到音频包，请检查 Mac 音频发送与本机防火墙");
            waiting_reported = true;
        }
        if let Some((player, _)) = &playback {
            match unsafe { WaitForSingleObject(player.event.0, 100) } {
                WAIT_OBJECT_0 => {}
                WAIT_TIMEOUT if last.elapsed() < Duration::from_secs(1) => continue,
                _ => return Err("WASAPI 播放事件中断".into()),
            }
        }
        // Drain only a bounded batch per render event, even under malformed traffic.
        for _ in 0..64 {
            let n = match socket.recv(&mut data) {
                Ok(n) => n,
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    ) =>
                {
                    break
                }
                Err(e) if e.raw_os_error() == Some(10040) => continue, // WSAEMSGSIZE
                Err(e) => return Err(e.into()),
            };
            let Ok(packet) = AudioPacket::decode(&data[..n], sid) else {
                continue;
            };
            if !active() {
                return Ok(());
            }
            if let Some((_, queue)) = &playback {
                if packet.rate != queue.rate {
                    return Ok(());
                }
            } else {
                socket.set_nonblocking(true)?;
                playback = Some((Player::new(packet.rate)?, Playout::new(packet.rate)));
                rt.audio.status(packet.rate as u32, 0, "");
            }
            let (_, queue) = playback.as_mut().unwrap();
            if queue.push(&packet) {
                rt.audio.packets.fetch_add(1, Ordering::Relaxed);
                last = Instant::now();
            } else {
                rt.audio.dropped.fetch_add(1, Ordering::Relaxed);
            }
        }
        if let Some((player, queue)) = &mut playback {
            if !active() || last.elapsed() >= Duration::from_millis(500) {
                break;
            }
            let lost = player.fill(queue)?;
            rt.audio.dropped.fetch_add(lost, Ordering::Relaxed);
        }
    }
    Ok(())
}

pub fn run(rt: Arc<Runtime>, local: IpAddr, peer: IpAddr) {
    if let Err(e) = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok() } {
        rt.audio.status(0, 0, &format!("音频初始化失败 · {e}"));
        return;
    }
    while !rt.quit.load(Ordering::Acquire) {
        if let Some((sid, _)) = rt.audio_session() {
            if let Err(e) = play(&rt, sid, local, peer) {
                rt.audio.status(0, 0, &format!("播放失败 · {e}"));
                thread::sleep(Duration::from_millis(750));
                continue;
            }
        } else {
            thread::sleep(Duration::from_millis(100));
        }
        rt.audio.status(0, 0, "");
    }
    unsafe {
        CoUninitialize();
    }
}
