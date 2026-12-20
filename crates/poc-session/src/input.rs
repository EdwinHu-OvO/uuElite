//! Ordered reverse input. Each TCP connection owns its queue and one video session.
use super::Runtime;
use std::{
    io::{self, ErrorKind, Read, Write},
    net::TcpStream,
    sync::{
        atomic::Ordering,
        mpsc::{self, RecvTimeoutError, SyncSender},
        Arc, Mutex,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use stream_protocol::{InputEvent, INPUT_FRAME_LEN};

const POLL: Duration = Duration::from_millis(100);
const RETRY: Duration = Duration::from_millis(300);
const IDLE_LIMIT: Duration = Duration::from_millis(1500);

impl Runtime {
    pub fn input_session(&self) -> Option<u32> {
        self.active_session()
            .filter(|_| !self.is_usb() && self.input_permitted.load(Ordering::Acquire))
    }
}

pub struct InputSender {
    rt: Arc<Runtime>,
    // Held only during queue handoff, never during network I/O.
    route: Mutex<Option<(u32, SyncSender<InputEvent>)>>,
}

impl InputSender {
    pub fn spawn(
        rt: Arc<Runtime>,
        connect: impl Fn() -> io::Result<TcpStream> + Send + 'static,
    ) -> io::Result<(Arc<Self>, JoinHandle<()>)> {
        let sender = Arc::new(Self {
            rt,
            route: Mutex::new(None),
        });
        let worker = sender.clone();
        let handle = thread::Builder::new()
            .name("input-tx".into())
            .spawn(move || {
                while !worker.rt.quit.load(Ordering::Acquire) {
                    let Some(sid) = worker.rt.input_session() else {
                        thread::sleep(POLL);
                        continue;
                    };
                    let result = connect().and_then(|stream| worker.transmit(stream, sid));
                    worker.rt.input_connected.store(false, Ordering::Release);
                    worker.route.lock().unwrap().take();
                    if result.is_err() && worker.rt.input_session() == Some(sid) {
                        thread::sleep(RETRY);
                    }
                }
            })?;
        Ok((sender, handle))
    }

    pub fn send(&self, event: InputEvent) {
        let route = self.route.lock().unwrap();
        if let Some((sid, tx)) = route.as_ref() {
            if self.rt.input_session() == Some(*sid) && tx.try_send(event).is_err() {
                // Losing just a key-up could leave a modifier stuck. Reset the whole channel.
                self.rt.input_connected.store(false, Ordering::Release);
            }
        }
    }

    fn transmit(&self, mut stream: TcpStream, sid: u32) -> io::Result<()> {
        stream.set_nodelay(true)?;
        stream.set_write_timeout(Some(RETRY))?;
        stream.set_read_timeout(Some(RETRY))?;
        let hello = InputEvent::Heartbeat.encode(sid);
        stream.write_all(&hello)?;
        let mut ack = [0; INPUT_FRAME_LEN];
        stream.read_exact(&mut ack)?;
        if ack != hello || self.rt.input_session() != Some(sid) {
            return Err(ErrorKind::InvalidData.into());
        }

        let (tx, rx) = mpsc::sync_channel(256);
        *self.route.lock().unwrap() = Some((sid, tx));
        self.rt.input_connected.store(true, Ordering::Release);
        let mut last = Instant::now();
        while self.rt.input_connected.load(Ordering::Acquire)
            && self.rt.input_session() == Some(sid)
        {
            let event = match rx.recv_timeout(POLL) {
                Ok(event) => event,
                Err(RecvTimeoutError::Timeout) if last.elapsed() >= RETRY => InputEvent::Heartbeat,
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => break,
            };
            if self.rt.input_session() != Some(sid)
                || !self.rt.input_connected.load(Ordering::Acquire)
            {
                break;
            }
            stream.write_all(&event.encode(sid))?;
            last = Instant::now();
        }
        Ok(())
    }
}

/// Run one accepted peer until EOF, malformed input, timeout, or a session/permission change.
/// A read timeout must not discard a partial frame and shift all subsequent boundaries.
pub fn receive(
    rt: &Runtime,
    mut stream: TcpStream,
    mut permitted: impl FnMut() -> bool,
    mut apply: impl FnMut(InputEvent),
) -> io::Result<()> {
    let Some(sid) = rt.input_session() else {
        return Ok(());
    };
    stream.set_nodelay(true)?;
    stream.set_read_timeout(Some(POLL))?;
    stream.set_write_timeout(Some(RETRY))?;
    let mut frame = [0; INPUT_FRAME_LEN];
    let mut filled = 0;
    let mut last = Instant::now();
    let mut ready = false;
    let result = loop {
        if rt.input_session() != Some(sid) || !permitted() {
            break Ok(());
        }
        if last.elapsed() >= IDLE_LIMIT {
            break Err(ErrorKind::TimedOut.into());
        }
        match stream.read(&mut frame[filled..]) {
            Ok(0) if filled == 0 => break Ok(()),
            Ok(0) => break Err(ErrorKind::UnexpectedEof.into()),
            Ok(n) => filled += n,
            Err(e)
                if matches!(
                    e.kind(),
                    ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted
                ) =>
            {
                continue
            }
            Err(e) => break Err(e),
        }
        if filled < frame.len() {
            continue;
        }
        filled = 0;
        if rt.input_session() != Some(sid) || last.elapsed() >= IDLE_LIMIT {
            break Ok(());
        }
        last = Instant::now();
        let Ok(event) = InputEvent::decode(&frame, sid) else {
            break Err(ErrorKind::InvalidData.into());
        };
        if !ready {
            if event != InputEvent::Heartbeat {
                break Err(ErrorKind::InvalidData.into());
            }
            stream.write_all(&frame)?;
            ready = true;
            rt.input_connected.store(true, Ordering::Release);
        } else if event != InputEvent::Heartbeat {
            apply(event);
        }
    };
    if ready {
        rt.input_connected.store(false, Ordering::Release);
        apply(InputEvent::ReleaseAll);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{Shutdown, TcpListener};
    use stream_protocol::{KeyAction, KeyboardInputPayload};

    fn session() -> Arc<Runtime> {
        let rt = Runtime::new(true);
        rt.session.store(42, Ordering::Release);
        rt.connected.store(true, Ordering::Release);
        rt
    }

    fn key(action: KeyAction) -> InputEvent {
        InputEvent::Keyboard(KeyboardInputPayload {
            scan_code: 0xe01d,
            action,
            caps_lock: false,
        })
    }

    #[test]
    fn fragmented_and_coalesced_frames_and_partial_eof() {
        let rt = session();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (server, _) = listener.accept().unwrap();
        let writer = thread::spawn(move || {
            let start = InputEvent::Heartbeat.encode(42);
            client.write_all(&start).unwrap();
            let mut ack = [0; INPUT_FRAME_LEN];
            client.read_exact(&mut ack).unwrap();
            assert_eq!(ack, start);
            let down = key(KeyAction::Down).encode(42);
            client.write_all(&down[..7]).unwrap();
            thread::sleep(POLL * 2);
            client
                .write_all(&[&down[7..], &key(KeyAction::Repeat).encode(42), &start[..11]].concat())
                .unwrap();
            client.shutdown(Shutdown::Write).unwrap();
        });
        let mut seen = Vec::new();
        let result = receive(&rt, server, || true, |e| seen.push(e));
        writer.join().unwrap();
        assert_eq!(result.unwrap_err().kind(), ErrorKind::UnexpectedEof);
        assert_eq!(
            seen,
            [
                key(KeyAction::Down),
                key(KeyAction::Repeat),
                InputEvent::ReleaseAll
            ]
        );
        assert!(!rt.input_connected.load(Ordering::Acquire));
    }

    #[test]
    fn connection_is_bound_to_one_live_session() {
        let rt = session();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (server, _) = listener.accept().unwrap();
        for event in [
            InputEvent::Heartbeat,
            key(KeyAction::Down),
            key(KeyAction::Up),
        ] {
            client.write_all(&event.encode(42)).unwrap();
        }
        let mut seen = Vec::new();
        receive(
            &rt,
            server,
            || true,
            |event| {
                seen.push(event);
                rt.session.store(43, Ordering::Release);
            },
        )
        .unwrap();
        assert_eq!(seen, [key(KeyAction::Down), InputEvent::ReleaseAll]);
    }
}
