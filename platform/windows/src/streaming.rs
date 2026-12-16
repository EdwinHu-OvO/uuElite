use poc_session::{Runtime, Sockets, INPUT_PORT};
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
    let peer = std::env::var("UUELITE_PEER").unwrap_or("169.254.161.184".into());
    let bind = std::env::var("UUELITE_BIND").unwrap_or("169.254.40.73".into());
    let input_peer = peer.clone();
    let input_bind = bind.clone();
    let input_sock = UdpSocket::bind(format!("{input_bind}:0"))
        .and_then(|s| {
            s.connect(format!("{input_peer}:{INPUT_PORT}"))?;
            s.set_nonblocking(true)?;
            Ok(s)
        })
        .ok();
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
    let sockets = make_sockets()?;
    let rt = Runtime::new(std::env::var_os("UUELITE_AUTOSTART").is_some());
    let drop_rate = std::env::var("UUELITE_DROP_PERMILLE")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let net_rt = rt.clone();
    let network = std::thread::spawn(move || {
        use windows_sys::Win32::System::Threading::*;
        if unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST) } == 0 {
            net_rt.fail(io::Error::last_os_error());
        }
        let mut sockets = Some(sockets);
        while !net_rt.quit.load(Ordering::Relaxed) {
            let result = sockets
                .take()
                .map_or_else(&make_sockets, Ok)
                .and_then(|s| poc_session::receiver(net_rt.clone(), s, drop_rate));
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
                    net_rt.request_quit();
                    break;
                }
            }
        }
        net_rt.workers.fetch_sub(1, Ordering::Relaxed);
    });
    let render_rt = rt.clone();
    let render = std::thread::spawn(move || {
        if let Err(e) = super::present::stream(render_rt.clone(), input_sock) {
            render_rt.fail(e);
        }
        render_rt.request_quit();
        render_rt.workers.fetch_sub(1, Ordering::Relaxed);
    });
    let seconds = std::env::var("UUELITE_SECONDS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let report = poc_session::reporter(rt.clone(), seconds);
    poc_control::run_stream(
        rt.clone(),
        "Windows receiver · separate D3D12 video window".into(),
    );
    rt.request_quit();
    network.join().map_err(|_| "receiver panicked")?;
    render.join().map_err(|_| "renderer panicked")?;
    report.join().map_err(|_| "reporter panicked")?;
    println!("{}", rt.snapshot());
    Ok(())
}
