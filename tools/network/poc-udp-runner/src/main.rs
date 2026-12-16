use std::env;
use std::hint::spin_loop;
use std::io::{self, Write};
use std::net::UdpSocket;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use socket2::{Domain, Protocol, SockRef, Socket, Type};
use stream_core::{
    packetize_slice_into, Pacer, PackedFrameBuffer, PacketizerConfig, ReceiveEvent, Receiver,
    ReceiverConfig, SendRing, SliceMetadata, StoredFrame,
};
use stream_protocol::{MessageType, NackPayload, PacketHeader, PacketRef, HEADER_LEN, NACK_LEN};

#[cfg(any(target_os = "macos", windows))]
#[allow(unsafe_code)]
mod ip_dont_fragment {
    use socket2::Socket;
    use std::io;

    #[cfg(target_os = "macos")]
    pub fn enable(socket: &Socket) -> io::Result<()> {
        use std::mem::size_of_val;
        use std::os::fd::AsRawFd;

        let enabled: libc::c_int = 1;
        // SAFETY: the descriptor is owned by `socket`; the option pointer and size
        // match the libc setsockopt contract for IPPROTO_IP/IP_DONTFRAG.
        let result = unsafe {
            libc::setsockopt(
                socket.as_raw_fd(),
                libc::IPPROTO_IP,
                libc::IP_DONTFRAG,
                (&enabled as *const libc::c_int).cast(),
                size_of_val(&enabled) as libc::socklen_t,
            )
        };
        if result == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }

    #[cfg(windows)]
    pub fn enable(socket: &Socket) -> io::Result<()> {
        use std::mem::size_of_val;
        use std::os::windows::io::AsRawSocket;
        use windows_sys::Win32::Networking::WinSock::{
            setsockopt, WSAGetLastError, IPPROTO_IP, IP_DONTFRAGMENT, SOCKET_ERROR,
        };

        let handle = usize::try_from(socket.as_raw_socket()).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "socket handle exceeds SOCKET width",
            )
        })?;
        let enabled: i32 = 1;
        // SAFETY: the socket handle is owned by `socket`; the option pointer and
        // length match Winsock's IPPROTO_IP/IP_DONTFRAGMENT contract.
        let result = unsafe {
            setsockopt(
                handle,
                IPPROTO_IP,
                IP_DONTFRAGMENT,
                (&enabled as *const i32).cast(),
                size_of_val(&enabled) as i32,
            )
        };
        if result == SOCKET_ERROR {
            Err(io::Error::from_raw_os_error(unsafe { WSAGetLastError() }))
        } else {
            Ok(())
        }
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
mod ip_dont_fragment {
    use socket2::Socket;
    use std::io;

    pub fn enable(_socket: &Socket) -> io::Result<()> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "IP_DONTFRAG is implemented for macOS and Windows only",
        ))
    }
}

#[cfg(windows)]
#[allow(unsafe_code)]
mod thread_priority {
    pub fn set_highest() {
        use windows_sys::Win32::System::Threading::{
            GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_HIGHEST,
        };
        // SAFETY: GetCurrentThread returns the pseudo-handle for the calling thread
        // and SetThreadPriority takes that handle plus a documented priority constant.
        unsafe {
            let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
        }
    }
}

#[cfg(not(windows))]
mod thread_priority {
    pub fn set_highest() {}
}

const SESSION_ID: u32 = 0xA17E_0001;
const FRAME_BYTES: usize = 3840 * 2160 * 12 / 8;
const SLICE_COUNT: u8 = 32;
const SLICE_BYTES: usize = FRAME_BYTES / SLICE_COUNT as usize;

fn usage() -> ! {
    eprintln!("usage: poc-udp-runner sender|receiver [--bind ADDR] [--peer ADDR] [--control-bind ADDR] [--control-peer ADDR] [--seconds N] [--gbps N] [--max-udp-payload N] [--max-catchup-us N] [--drop-permille N] [--verbose-progress]");
    std::process::exit(2);
}

fn option(args: &[String], name: &str, default: &str) -> String {
    args.windows(2)
        .find(|pair| pair[0] == name)
        .map(|pair| pair[1].clone())
        .unwrap_or_else(|| default.to_string())
}

fn parse<T: std::str::FromStr>(args: &[String], name: &str, default: T) -> T {
    option(args, name, "").parse().unwrap_or(default)
}

fn now_micros() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_micros() as u64
}

fn is_transient_send_error(error: &io::Error) -> bool {
    if matches!(
        error.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
    ) {
        return true;
    }
    #[cfg(target_os = "macos")]
    if error.raw_os_error() == Some(libc::ENOBUFS) {
        return true;
    }
    #[cfg(windows)]
    if error.raw_os_error() == Some(10055) {
        // WSAENOBUFS: preserve real-time pacing and count this datagram as loss;
        // the receiver may recover it through the bounded NACK path.
        return true;
    }
    false
}

fn send_nack(socket: &UdpSocket, nack: NackPayload) -> io::Result<()> {
    let mut bytes = [0u8; HEADER_LEN + NACK_LEN];
    let header = PacketHeader {
        msg_type: MessageType::Nack,
        flags: 0,
        session_id: SESSION_ID,
        config_epoch: 1,
        payload_len: NACK_LEN as u16,
        frame_id: nack.frame_id,
        slice_id: nack.slice_id,
        pkt_idx: 0,
        slice_pkt_count: nack.slice_pkt_count,
        tx_timestamp_us: now_micros(),
    };
    header.encode(&mut bytes).map_err(|error| {
        io::Error::new(io::ErrorKind::InvalidData, format!("header: {error:?}"))
    })?;
    nack.encode(&mut bytes[HEADER_LEN..])
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, format!("nack: {error:?}")))?;
    socket.send(&bytes)?;
    Ok(())
}

fn bind_udp(address: &str, buffer_size: usize, read: bool) -> io::Result<UdpSocket> {
    let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    ip_dont_fragment::enable(&socket)?;
    if read {
        socket.set_recv_buffer_size(buffer_size)?;
    } else {
        socket.set_send_buffer_size(buffer_size)?;
    }
    socket.bind(
        &address
            .parse::<std::net::SocketAddr>()
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?
            .into(),
    )?;
    Ok(socket.into())
}

fn verify_frame(frame_id: u32, payload: &[u8]) -> bool {
    if payload.len() != FRAME_BYTES {
        return false;
    }
    for slice_id in 0..SLICE_COUNT {
        let slice_start = usize::from(slice_id) * SLICE_BYTES;
        if payload[slice_start] != frame_id as u8 || payload[slice_start + 1] != slice_id {
            return false;
        }
    }
    true
}

fn sender(args: &[String]) -> io::Result<()> {
    let bind = option(args, "--bind", "0.0.0.0:47000");
    let peer = option(args, "--peer", "127.0.0.1:47000");
    let control_bind = option(args, "--control-bind", "0.0.0.0:47001");
    let seconds: u64 = parse(args, "--seconds", 60);
    let gbps: f64 = parse(args, "--gbps", 14.76);
    let max_udp_payload: u16 = parse(args, "--max-udp-payload", 15_972);
    let max_catchup_us: u64 = parse(args, "--max-catchup-us", 20);
    let verbose_progress = args.iter().any(|arg| arg == "--verbose-progress");

    let video = bind_udp(&bind, 4 * 1024 * 1024, false)?;
    video.connect(&peer)?;
    eprintln!(
        "sender_config max_udp_payload={} max_catchup_us={} sndbuf_bytes={}",
        max_udp_payload,
        max_catchup_us,
        SockRef::from(&video).send_buffer_size()?
    );
    let control = bind_udp(&control_bind, 4 * 1024 * 1024, true)?;
    control.set_read_timeout(Some(Duration::from_millis(50)))?;

    let ring = Arc::new(Mutex::new(SendRing::new()));
    let stop = Arc::new(AtomicBool::new(false));
    let nacks_received = Arc::new(AtomicU64::new(0));
    let retransmitted_packets = Arc::new(AtomicU64::new(0));
    let retransmit_errors = Arc::new(AtomicU64::new(0));

    let control_ring = Arc::clone(&ring);
    let control_stop = Arc::clone(&stop);
    let control_nacks = Arc::clone(&nacks_received);
    let control_retransmitted = Arc::clone(&retransmitted_packets);
    let control_retransmit_errors = Arc::clone(&retransmit_errors);
    let control_socket = control.try_clone()?;
    let retransmit_socket = video.try_clone()?;
    let nack_thread = thread::spawn(move || {
        let mut bytes = [0u8; 256];
        while !control_stop.load(Ordering::Relaxed) {
            let (length, _) = match control_socket.recv_from(&mut bytes) {
                Ok(received) => received,
                Err(error)
                    if error.kind() == io::ErrorKind::WouldBlock
                        || error.kind() == io::ErrorKind::TimedOut =>
                {
                    continue;
                }
                Err(_) => break,
            };
            let Ok(packet) = PacketRef::decode(&bytes[..length]) else {
                continue;
            };
            if packet.header.msg_type != MessageType::Nack || packet.header.session_id != SESSION_ID
            {
                continue;
            }
            let Ok(nack) = NackPayload::decode(packet.payload, packet.header.slice_pkt_count)
            else {
                continue;
            };
            control_nacks.fetch_add(1, Ordering::Relaxed);
            let retransmits = control_ring
                .lock()
                .map(|ring| ring.retransmit(nack))
                .unwrap_or_default();
            for datagram in retransmits {
                match retransmit_socket.send(&datagram) {
                    Ok(_) => {
                        control_retransmitted.fetch_add(1, Ordering::Relaxed);
                    }
                    Err(error) if is_transient_send_error(&error) => {
                        control_retransmit_errors.fetch_add(1, Ordering::Relaxed);
                    }
                    Err(_) => {
                        control_retransmit_errors.fetch_add(1, Ordering::Relaxed);
                    }
                }
            }
        }
    });

    // Pipeline synthetic frame packetization on a producer thread and recycle evicted
    // frame buffers back from the pacer thread so macOS never hits mach_vm_allocate/deallocate
    // churn or drops 12.5 MB allocations on the 20 us smooth pacing loop.
    let (frame_tx, frame_rx) = mpsc::sync_channel::<Arc<StoredFrame>>(1);
    let (recycle_tx, recycle_rx) = mpsc::channel::<Arc<StoredFrame>>();
    let producer_stop = Arc::clone(&stop);
    let producer_thread = thread::spawn(move || {
        let mut synthetic_frame: Vec<u8> = (0..FRAME_BYTES).map(|i| (i % 251) as u8).collect();
        let packetizer_config = PacketizerConfig { max_udp_payload };
        let expected_packets = usize::from(SLICE_COUNT)
            * SLICE_BYTES.div_ceil(usize::from(max_udp_payload) - HEADER_LEN);
        let expected_buffer_bytes = FRAME_BYTES + expected_packets * HEADER_LEN;
        let mut packed = PackedFrameBuffer::with_capacity(0, expected_packets);
        let mut free_buffers: Vec<Vec<u8>> = Vec::with_capacity(5);
        let mut frame_id = 0u32;
        while !producer_stop.load(Ordering::Relaxed) {
            while let Ok(evicted) = recycle_rx.try_recv() {
                if let Ok(owned) = Arc::try_unwrap(evicted) {
                    if let Some(mut buf) = owned.into_shared_storage() {
                        buf.clear();
                        free_buffers.push(buf);
                    }
                }
            }
            packed.datagrams = free_buffers
                .pop()
                .unwrap_or_else(|| Vec::with_capacity(expected_buffer_bytes));
            packed.clear();
            let ts = now_micros();
            for slice_id in 0..SLICE_COUNT {
                let slice_start = usize::from(slice_id) * SLICE_BYTES;
                synthetic_frame[slice_start] = frame_id as u8;
                synthetic_frame[slice_start + 1] = slice_id;
                if packetize_slice_into(
                    SliceMetadata {
                        frame_id,
                        session_id: SESSION_ID,
                        config_epoch: 1,
                        slice_id,
                        now_us: ts,
                    },
                    &synthetic_frame[slice_start..slice_start + SLICE_BYTES],
                    packetizer_config,
                    &mut packed,
                )
                .is_err()
                {
                    return;
                }
            }
            let datagrams = std::mem::take(&mut packed.datagrams);
            let frame = Arc::new(StoredFrame::from_packed_buffer(
                frame_id,
                datagrams,
                &packed.ranges,
            ));
            if frame_tx.send(frame).is_err() {
                break;
            }
            frame_id = frame_id.wrapping_add(1);
        }
    });

    let bytes_per_second = (gbps * 1_000_000_000.0 / 8.0) as u64;
    let mut pacer = Pacer::new(bytes_per_second, max_catchup_us);
    let start = Instant::now();
    let deadline = start + Duration::from_secs(seconds);
    let mut frames_sent = 0u32;
    let mut sent_packets = 0u64;
    let mut sent_bytes = 0u64;
    let mut pacer_resets = 0u64;
    let mut transient_send_errors = 0u64;

    while Instant::now() < deadline {
        let Ok(frame) = frame_rx.recv() else {
            break;
        };
        let evicted = ring
            .lock()
            .ok()
            .and_then(|mut ring_guard| ring_guard.insert_arc(Arc::clone(&frame)));
        if let Some(evicted) = evicted {
            let _ = recycle_tx.send(evicted);
        }
        for packet in &frame.packets {
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            let decision = pacer.schedule(now, packet.bytes.len());
            if decision.reset {
                pacer_resets += 1;
            }
            if decision.send_at > now {
                let delay = decision.send_at.duration_since(now);
                if delay > Duration::from_millis(2) {
                    thread::sleep(delay - Duration::from_millis(1));
                }
                while Instant::now() < decision.send_at {
                    spin_loop();
                }
            }
            match video.send(packet.bytes.as_ref()) {
                Ok(_) => {
                    sent_packets += 1;
                    sent_bytes += packet.bytes.len() as u64;
                }
                Err(error) if is_transient_send_error(&error) => {
                    transient_send_errors += 1;
                }
                Err(error) => {
                    stop.store(true, Ordering::Relaxed);
                    return Err(error);
                }
            }
        }
        frames_sent = frames_sent.wrapping_add(1);
        if verbose_progress && frames_sent.is_multiple_of(144) {
            let elapsed = start.elapsed().as_secs_f64();
            let udp_gbps = sent_bytes as f64 * 8.0 / elapsed / 1e9;
            let app_gbps = sent_bytes.saturating_sub(sent_packets * HEADER_LEN as u64) as f64 * 8.0
                / elapsed
                / 1e9;
            eprintln!(
                "sender frames={} packets={} retransmitted={} nacks={} resets={} send_errors={} udp_gbps={:.3} payload_gbps={:.3}",
                frames_sent,
                sent_packets,
                retransmitted_packets.load(Ordering::Relaxed),
                nacks_received.load(Ordering::Relaxed),
                pacer_resets,
                transient_send_errors,
                udp_gbps,
                app_gbps
            );
        }
    }

    stop.store(true, Ordering::Relaxed);
    drop(frame_rx);
    drop(recycle_tx);
    let _ = producer_thread.join();
    let _ = nack_thread.join();

    let elapsed = start.elapsed().as_secs_f64();
    let udp_gbps = sent_bytes as f64 * 8.0 / elapsed / 1e9;
    let app_gbps =
        sent_bytes.saturating_sub(sent_packets * HEADER_LEN as u64) as f64 * 8.0 / elapsed / 1e9;
    eprintln!(
        "sender_done frames={} packets={} retransmitted={} nacks_received={} retransmit_errors={} pacer_resets={} send_errors={} bytes={} udp_gbps={:.3} payload_gbps={:.3} elapsed_s={:.3}",
        frames_sent,
        sent_packets,
        retransmitted_packets.load(Ordering::Relaxed),
        nacks_received.load(Ordering::Relaxed),
        retransmit_errors.load(Ordering::Relaxed),
        pacer_resets,
        transient_send_errors,
        sent_bytes,
        udp_gbps,
        app_gbps,
        elapsed
    );
    Ok(())
}

fn receiver(args: &[String]) -> io::Result<()> {
    thread_priority::set_highest();

    let bind = option(args, "--bind", "0.0.0.0:47000");
    let control_bind = option(args, "--control-bind", "0.0.0.0:47001");
    let control_peer = option(args, "--control-peer", "127.0.0.1:47001");
    let seconds: u64 = parse(args, "--seconds", 60);
    let drop_permille: u64 = parse(args, "--drop-permille", 0);
    let max_udp_payload: usize = parse(args, "--max-udp-payload", 15_972);
    let slice_deadline_ms: u64 = parse(args, "--slice-deadline-ms", 8);
    let rtt_us: u64 = parse(args, "--rtt-us", 200);
    let trace_gaps = args.iter().any(|arg| arg == "--trace-gaps");
    let raw_recv_only = args.iter().any(|arg| arg == "--raw-recv-only");
    let verbose_progress = args.iter().any(|arg| arg == "--verbose-progress");

    let packet_payload_capacity = max_udp_payload.saturating_sub(HEADER_LEN).max(1);
    let expected_packets_per_slice = SLICE_BYTES.div_ceil(packet_payload_capacity);

    let video = bind_udp(&bind, 64 * 1024 * 1024, true)?;
    video.set_read_timeout(Some(Duration::from_millis(1)))?;
    let control = bind_udp(&control_bind, 4 * 1024 * 1024, false)?;
    control.connect(&control_peer)?;

    let mut receiver = Receiver::new(ReceiverConfig {
        session_id: SESSION_ID,
        expected_slices: SLICE_COUNT,
        expected_packets_per_slice: expected_packets_per_slice.clamp(1, 64) as u8,
        max_frames: 3,
        slice_deadline: Duration::from_millis(slice_deadline_ms),
        round_trip: Duration::from_micros(rtt_us),
        max_datagram_bytes: max_udp_payload,
        ..ReceiverConfig::default()
    });

    let start = Instant::now();
    let deadline = start + Duration::from_secs(seconds);
    let mut first_datagram_at: Option<Instant> = None;
    let mut last_datagram_at: Option<Instant> = None;
    let mut last_seen_fid: Option<u32> = None;
    let mut max_recv_gap_us = 0u64;
    let mut max_recv_call_us = 0u64;
    let mut max_proc_call_us = 0u64;
    let mut max_completed_frame_id: Option<u32> = None;
    let mut buffer = vec![0u8; max_udp_payload.max(16_384)];
    let mut random = 0x9e37_79b9_u64;
    let mut datagrams = 0u64;
    let mut received_bytes = 0u64;
    let mut dropped = 0u64;
    let mut completed = 0u64;
    let mut verified = 0u64;
    let mut corrupt = 0u64;
    let mut since_nack_poll = 0u32;
    let mut since_expire = 0u32;

    loop {
        let before_recv = Instant::now();
        if before_recv >= deadline {
            break;
        }
        let (timed_out, event_now) = match video.recv(&mut buffer) {
            Ok(length) => {
                let now = Instant::now();
                let recv_call_us = now.saturating_duration_since(before_recv).as_micros() as u64;
                if first_datagram_at.is_some() && recv_call_us > max_recv_call_us {
                    max_recv_call_us = recv_call_us;
                }
                let fid = if length >= 20 {
                    Some(u32::from_be_bytes([
                        buffer[16], buffer[17], buffer[18], buffer[19],
                    ]))
                } else {
                    None
                };
                datagrams += 1;
                received_bytes += length as u64;
                first_datagram_at.get_or_insert(now);
                if let Some(prev) = last_datagram_at {
                    let gap_us = now.saturating_duration_since(prev).as_micros() as u64;
                    if gap_us > max_recv_gap_us {
                        max_recv_gap_us = gap_us;
                    }
                    if trace_gaps && gap_us > 10_000 {
                        eprintln!(
                            "gap t={:.3}s gap_ms={:.2} recv_call_ms={:.2} prev_fid={:?} cur_fid={:?} datagrams={}",
                            now.duration_since(start).as_secs_f64(),
                            gap_us as f64 / 1000.0,
                            recv_call_us as f64 / 1000.0,
                            last_seen_fid,
                            fid,
                            datagrams
                        );
                    }
                }
                last_datagram_at = Some(now);
                last_seen_fid = fid;
                if !raw_recv_only {
                    random ^= random << 7;
                    random ^= random >> 9;
                    random ^= random << 8;
                    if drop_permille > 0 && (random % 1000) < drop_permille {
                        dropped += 1;
                    } else if let ReceiveEvent::FrameComplete {
                        frame_id, payload, ..
                    } = receiver.on_datagram(&buffer[..length], now)
                    {
                        completed += 1;
                        max_completed_frame_id = Some(
                            max_completed_frame_id.map_or(frame_id, |prev| prev.max(frame_id)),
                        );
                        if verify_frame(frame_id, &payload) {
                            verified += 1;
                        } else {
                            corrupt += 1;
                        }
                        receiver.recycle_frame_buffer(payload);
                    }
                    let proc_us = Instant::now().saturating_duration_since(now).as_micros() as u64;
                    if proc_us > max_proc_call_us {
                        max_proc_call_us = proc_us;
                    }
                }
                since_nack_poll += 1;
                since_expire += 1;
                (false, now)
            }
            Err(error)
                if error.kind() == io::ErrorKind::WouldBlock
                    || error.kind() == io::ErrorKind::TimedOut =>
            {
                (true, Instant::now())
            }
            Err(error) => return Err(error),
        };

        if !raw_recv_only {
            if timed_out || since_nack_poll >= 8 {
                since_nack_poll = 0;
                for nack in receiver.poll_nacks(event_now) {
                    if let Err(error) = send_nack(&control, nack) {
                        if !is_transient_send_error(&error) {
                            return Err(error);
                        }
                    }
                }
            }
            if timed_out || since_expire >= 64 {
                since_expire = 0;
                receiver.expire(event_now);
            }
        }
        if verbose_progress && !timed_out && datagrams.is_multiple_of(100_000) {
            let stats = receiver.stats();
            eprintln!(
                "receiver datagrams={} dropped={} completed={} verified={} nacks={} nack_rec_pkts={} stale={} expired={}",
                datagrams,
                dropped,
                completed,
                verified,
                stats.nacks_sent,
                stats.nack_recovered_packets,
                stats.stale_packets,
                stats.expired_frames
            );
        }
    }

    let stats = receiver.stats();
    let elapsed_s = start.elapsed().as_secs_f64();
    let active_s = match (first_datagram_at, last_datagram_at) {
        (Some(first), Some(last)) if last > first => last.duration_since(first).as_secs_f64(),
        _ => elapsed_s,
    };
    let recv_udp_gbps = if active_s > 0.0 {
        received_bytes as f64 * 8.0 / active_s / 1e9
    } else {
        0.0
    };
    let mut stdout = io::BufWriter::new(io::stdout().lock());
    writeln!(
        stdout,
        "{{\"datagrams\":{},\"received_bytes\":{},\"recv_udp_gbps\":{:.3},\"active_s\":{:.3},\"max_recv_gap_us\":{},\"max_recv_call_us\":{},\"max_proc_call_us\":{},\"max_completed_frame_id\":{},\"injected_drop\":{},\"accepted\":{},\"duplicates\":{},\"stale_packets\":{},\"completed_frames\":{},\"verified_frames\":{},\"corrupt_frames\":{},\"nacks_sent\":{},\"nack_requested_packets\":{},\"nack_recovered_packets\":{},\"nack_recovered_slices\":{},\"expired_frames\":{},\"parse_errors\":{},\"recv_buffer_bytes\":{},\"elapsed_s\":{:.3}}}",
        datagrams,
        received_bytes,
        recv_udp_gbps,
        active_s,
        max_recv_gap_us,
        max_recv_call_us,
        max_proc_call_us,
        max_completed_frame_id.map_or(-1i64, i64::from),
        dropped,
        stats.accepted_packets,
        stats.duplicate_packets,
        stats.stale_packets,
        completed,
        verified,
        corrupt,
        stats.nacks_sent,
        stats.nack_requested_packets,
        stats.nack_recovered_packets,
        stats.nack_recovered_slices,
        stats.expired_frames,
        stats.parse_errors,
        SockRef::from(&video).recv_buffer_size()?,
        elapsed_s
    )?;
    Ok(())
}

fn main() -> io::Result<()> {
    let args: Vec<String> = env::args().collect();
    match args.get(1).map(String::as_str) {
        Some("sender") => sender(&args[2..]),
        Some("receiver") => receiver(&args[2..]),
        _ => usage(),
    }
}
