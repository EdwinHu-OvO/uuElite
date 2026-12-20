use poc_session::{input::InputSender, Runtime, Sockets, INPUT_PORT};
use socket2::{Domain, Protocol, Socket, Type};
use std::os::windows::io::AsRawSocket;
use std::{
    io,
    net::{SocketAddr, UdpSocket},
    sync::atomic::Ordering,
    time::Duration,
};
fn socket(bind: SocketAddr, peer: SocketAddr, video: bool) -> io::Result<UdpSocket> {
    let s = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    s.set_recv_buffer_size(if video {
        64 * 1024 * 1024
    } else {
        4 * 1024 * 1024
    })?;
    s.set_send_buffer_size(4 * 1024 * 1024)?;
    let yes = 1i32;
    use windows_sys::Win32::Networking::WinSock::{
        setsockopt, WSAGetLastError, IPPROTO_IP, IP_DONTFRAGMENT, SOCKET_ERROR,
    };
    // Owned SOCKET and correctly sized native int option value.
    if unsafe {
        setsockopt(
            s.as_raw_socket() as usize,
            IPPROTO_IP,
            IP_DONTFRAGMENT,
            (&yes as *const i32).cast(),
            4,
        )
    } == SOCKET_ERROR
    {
        return Err(io::Error::from_raw_os_error(unsafe { WSAGetLastError() }));
    }
    s.bind(&bind.into())?;
    s.connect(&peer.into())?;
    s.set_write_timeout(Some(Duration::from_millis(100)))?;
    Ok(s.into())
}
pub fn run() -> Result<(), Box<dyn std::error::Error>> {
    let usb = std::env::var("UUELITE_NCM").is_ok_and(|v| v == "1");
    let peer = std::env::var("UUELITE_PEER").unwrap_or("169.254.161.184".into());
    let bind = std::env::var("UUELITE_BIND").unwrap_or("169.254.40.73".into());
    let input_peer: SocketAddr = format!("{peer}:{INPUT_PORT}").parse()?;
    let input_bind: SocketAddr = format!("{bind}:0").parse()?;
    let make_sockets = move || -> io::Result<Sockets> {
        Ok(Sockets {
            video: socket(
                format!("{bind}:47000").parse().map_err(io::Error::other)?,
                format!("{peer}:47000").parse().map_err(io::Error::other)?,
                true,
            )?,
            control: socket(
                format!("{bind}:47001").parse().map_err(io::Error::other)?,
                format!("{peer}:47001").parse().map_err(io::Error::other)?,
                false,
            )?,
        })
    };
    let rt = Runtime::new(std::env::var_os("UUELITE_AUTOSTART").is_some());
    if usb {
        rt.input_permitted.store(false, Ordering::Release);
    }
    let (input, input_thread) = InputSender::spawn(rt.clone(), move || {
        if usb {
            return Err(io::ErrorKind::Unsupported.into());
        }
        let socket = Socket::new(Domain::IPV4, Type::STREAM, Some(Protocol::TCP))?;
        socket.bind(&input_bind.into())?;
        socket.connect_timeout(&input_peer.into(), Duration::from_millis(300))?;
        Ok(socket.into())
    })?;
    let drop_rate = std::env::var("UUELITE_DROP_PERMILLE")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let audio_rt = rt.clone();
    let audio = std::thread::Builder::new()
        .name("wasapi-rx".into())
        .spawn(move || {
            if !usb {
                super::audio::run(audio_rt, input_bind.ip(), input_peer.ip())
            }
        });
    if let Err(e) = &audio {
        rt.audio.status(0, 0, &e.to_string());
    }
    let net_rt = rt.clone();
    let network = std::thread::spawn(move || {
        use windows_sys::Win32::System::Threading::*;
        if unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST) } == 0 {
            net_rt.fail(io::Error::last_os_error());
        }
        while !net_rt.quit.load(Ordering::Relaxed) {
            if !net_rt.enabled.load(Ordering::Acquire) {
                net_rt.wait_wakeup(Duration::from_millis(200));
                continue;
            }
            let result = if usb {
                super::ncm::run(net_rt.clone(), drop_rate)
            } else {
                let sockets = match make_sockets() {
                    Ok(s) => s,
                    Err(e) => {
                        net_rt.fail(format!("无法打开网桥，请检查本机地址和端口 · {e}"));
                        net_rt.set_enabled(false);
                        continue;
                    }
                };
                poc_session::receiver(net_rt.clone(), sockets, drop_rate)
            };
            use windows_sys::Win32::Networking::WinSock::{
                WSAEADDRNOTAVAIL, WSAEHOSTUNREACH, WSAEINVAL, WSAENETDOWN, WSAENETRESET,
                WSAENETUNREACH, WSAENOBUFS,
            };
            match result {
                Ok(()) => break,
                Err(e)
                    if matches!(
                        e.raw_os_error(),
                        Some(
                            WSAEINVAL
                                | WSAENOBUFS
                                | WSAENETRESET
                                | WSAEADDRNOTAVAIL
                                | WSAENETDOWN
                                | WSAENETUNREACH
                                | WSAEHOSTUNREACH
                        )
                    ) =>
                {
                    net_rt.clear();
                    net_rt.state("Reconnecting");
                    println!("network_retry={e}");
                    std::thread::sleep(Duration::from_millis(200));
                }
                Err(e) => {
                    net_rt.clear();
                    net_rt.fail(e);
                    net_rt.set_enabled(false);
                }
            }
        }
        net_rt.workers.fetch_sub(1, Ordering::Relaxed);
    });
    let render_rt = rt.clone();
    let render = std::thread::spawn(move || {
        if !super::keyboard::disable_local_ime() {
            render_rt.warn("视频窗口未能禁用本地输入法");
        }
        while !render_rt.quit.load(Ordering::Acquire) {
            let Some(sid) = render_rt.active_session() else {
                render_rt.wait_wakeup(Duration::from_millis(100));
                continue;
            };
            if let Err(e) = super::present::stream(render_rt.clone(), input.clone(), sid) {
                render_rt.fail(e);
                render_rt.set_enabled(false);
            }
        }
        render_rt.workers.fetch_sub(1, Ordering::Relaxed);
    });
    let seconds = std::env::var("UUELITE_SECONDS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let report = poc_session::reporter(rt.clone(), seconds);
    if usb {
        poc_control::run_stream(rt.clone(), "Windows · USB NCM / D3D12 · 仅视频".into());
    } else {
        poc_control::run_stream_with_audio_permission(
            rt.clone(),
            "Windows · D3D12 / DXGI 独立视频窗口".into(),
            super::firewall::request,
        );
    }
    rt.request_quit();
    if let Ok(worker) = audio {
        let _ = worker.join();
    }
    input_thread.join().map_err(|_| "input sender panicked")?;
    network.join().map_err(|_| "receiver panicked")?;
    render.join().map_err(|_| "renderer panicked")?;
    report.join().map_err(|_| "reporter panicked")?;
    println!("{}", rt.snapshot());
    Ok(())
}
