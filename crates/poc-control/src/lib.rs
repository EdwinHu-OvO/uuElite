use gpui::{
    App, Bounds, Context, Window, WindowBounds, WindowOptions, div, prelude::*, px, rgb, size,
};
use poc_session::Runtime;
use std::sync::{Arc, atomic::Ordering};
use std::time::{Duration, Instant};

struct Control {
    running: bool,
    started: Instant,
    peer: String,
    first_render: bool,
    animate: bool,
    platform_status: String,
    runtime: Option<Arc<Runtime>>,
    previous: (Instant, u64, u64, u64),
    rates: (f64, f64, f64),
    cached_metrics: Option<serde_json::Value>,
    last_snapshot: Instant,
}
fn milliseconds(value: &serde_json::Value) -> String {
    value
        .as_f64()
        .map_or_else(|| "—".into(), |v| format!("{v:.3}"))
}

impl Render for Control {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.first_render {
            println!("gpui_first_render");
            self.first_render = false;
        }
        if self.animate {
            window.request_animation_frame();
        }
        if let Some(ref rt) = self.runtime
            && (self.cached_metrics.is_none()
                || self.last_snapshot.elapsed() >= Duration::from_millis(200))
        {
            self.cached_metrics = Some(rt.snapshot());
            self.last_snapshot = Instant::now();
        }
        let metrics = self.cached_metrics.clone();
        if let Some(ref m) = metrics {
            let elapsed = self.previous.0.elapsed().as_secs_f64();
            if elapsed >= 1.0 {
                let frames = m["frames"].as_u64().unwrap_or(0);
                let bytes = m["bytes"].as_u64().unwrap_or(0);
                let presented = m["presented"].as_u64().unwrap_or(0);
                self.rates = (
                    (frames - self.previous.1) as f64 / elapsed,
                    (bytes - self.previous.2) as f64 * 8.0 / elapsed / 1e9,
                    (presented - self.previous.3) as f64 / elapsed,
                );
                self.previous = (Instant::now(), frames, bytes, presented);
            }
        }
        div()
            .size_full()
            .p_6()
            .flex()
            .flex_col()
            .gap_4()
            .bg(rgb(0x10202b))
            .text_color(rgb(0xe4edf4))
            .child(div().text_2xl().child(if let Some(ref m) = metrics {
                format!(
                    "uuElite · {} desktop stream",
                    m["profile"].as_str().unwrap_or("live")
                )
            } else {
                "uuElite · P1 platform diagnostics".into()
            }))
            .child(format!("Platform: {}  |  GPUI 0.3.0", std::env::consts::OS))
            .child(self.platform_status.clone())
            .child(format!(
                "Peer: {}  |  video 47000 / control 47001 / input 47002",
                self.peer
            ))
            .child("MTU 16000 · UDP 15972 B · pacing catch-up 20 us")
            .child(
                div()
                    .flex()
                    .gap_4()
                    .child(
                        div()
                            .id("start")
                            .px_4()
                            .py_2()
                            .bg(rgb(0x176b58))
                            .rounded_md()
                            .cursor_pointer()
                            .child(if self.runtime.is_some() {
                                "Start stream"
                            } else {
                                "Start diagnostics"
                            })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.running = true;
                                if let Some(rt) = &this.runtime {
                                    rt.set_enabled(true);
                                    this.cached_metrics = Some(rt.snapshot());
                                    this.last_snapshot = Instant::now();
                                }
                                this.started = Instant::now();
                                cx.notify();
                                println!("diagnostics_started");
                            })),
                    )
                    .child(
                        div()
                            .id("stop")
                            .px_4()
                            .py_2()
                            .bg(rgb(0x493b50))
                            .rounded_md()
                            .cursor_pointer()
                            .child("Stop")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.running = false;
                                if let Some(rt) = &this.runtime {
                                    rt.set_enabled(false);
                                    this.cached_metrics = Some(rt.snapshot());
                                    this.last_snapshot = Instant::now();
                                }
                                cx.notify();
                                println!("diagnostics_stopped");
                            })),
                    )
                    .child(
                        div()
                            .id("reconnect")
                            .px_4()
                            .py_2()
                            .bg(rgb(0x304c70))
                            .rounded_md()
                            .cursor_pointer()
                            .child("Reconnect")
                            .on_click(cx.listener(|this, _, _, cx| {
                                if let Some(rt) = &this.runtime {
                                    rt.reconnect.fetch_add(1, Ordering::Relaxed);
                                    rt.set_enabled(true);
                                    this.cached_metrics = Some(rt.snapshot());
                                    this.last_snapshot = Instant::now();
                                }
                                cx.notify();
                            })),
                    ),
            )
            .child(format!(
                "Status: {}",
                if let Some(ref m) = metrics {
                    m["state"].as_str().unwrap_or("Starting")
                } else if self.running {
                    "Local diagnostics running"
                } else {
                    "Stopped"
                }
            ))
            .child(format!(
                "Uptime: {:.1} s",
                if let Some(ref m) = metrics {
                    m["elapsed_s"].as_f64().unwrap_or(0.0)
                } else if self.running {
                    self.started.elapsed().as_secs_f64()
                } else {
                    0.0
                }
            ))
            .child(if let Some(ref m) = metrics {
                format!(
                    "Frames {:.1}/s · Present {:.1}/s · {:.3} Gbps · expired {}",
                    self.rates.0, self.rates.2, self.rates.1, m["expired"]
                )
            } else {
                "Video metrics unavailable in standalone diagnostics".into()
            })
            .when_some(metrics, |el, m| {
                el.child(format!(
                    "NACK {} · missing {} · recovered {} · resent {} · injected {}",
                    m["nacks"], m["requested"], m["recovered"], m["retransmitted"], m["injected"]
                ))
                .child(format!(
                    "NACK gap estimate {:.4}% (requested / received)",
                    100.0 * m["requested"].as_f64().unwrap_or(0.0)
                        / m["packets"].as_f64().unwrap_or(1.0).max(1.0)
                ))
                .child(format!(
                    "Callback → send P99 {} ms · GPU encode P99 {} ms",
                    milliseconds(&m["callback_to_send_ms"]["p99"]),
                    milliseconds(&m["gpu_encode_ms"]["p99"])
                ))
                .child(format!(
                    "Receive → upload P99 {} ms · GPU decode P99 {} ms · Present P99 {} ms",
                    milliseconds(&m["receive_to_upload_ms"]["p99"]),
                    milliseconds(&m["gpu_decode_ms"]["p99"]),
                    milliseconds(&m["present_call_ms"]["p99"])
                ))
                .child(format!(
                    "Errors {} · {}",
                    m["errors"],
                    m["last_error"].as_str().unwrap_or("")
                ))
                .child(format!(
                    "Log: {}",
                    match m["log_path"].as_str() {
                        Some(p) if !p.is_empty() => p,
                        _ => "disabled (UUELITE_LOG_DIR=off)",
                    }
                ))
            })
            .child("Video presentation uses a separate native window.")
            .when(self.animate, |el| {
                el.child(
                    div().h_4().w_16().bg(rgb(0x25cf91)).ml(px((self
                        .started
                        .elapsed()
                        .as_secs_f32()
                        * 240.0)
                        % 560.0)),
                )
            })
    }
}

pub fn run() {
    run_with_status("Platform diagnostics ready".into());
}

pub fn run_with_status(platform_status: String) {
    run_app(platform_status, None);
}
pub fn run_stream(runtime: Arc<Runtime>, status: String) {
    run_app(status, Some(runtime));
}
fn run_app(platform_status: String, runtime: Option<Arc<Runtime>>) {
    let peer = std::env::var("UUELITE_PEER").unwrap_or_else(|_| {
        if cfg!(target_os = "macos") {
            "169.254.40.73"
        } else {
            "169.254.161.184"
        }
        .into()
    });
    let smoke_secs = std::env::var("UUELITE_SMOKE_SECONDS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok());
    gpui_platform::application().run(move |cx: &mut App| {
        let bounds = Bounds::centered(None, size(px(850.), px(680.)), cx);
        let quit_runtime = runtime.clone();
        let poll_runtime = runtime.clone();
        let opening = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(gpui::TitlebarOptions {
                    title: Some("uuElite PoC Control".into()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            |_, cx| {
                let now = Instant::now();
                cx.new(|_| Control {
                    running: false,
                    started: now,
                    peer,
                    first_render: true,
                    animate: std::env::var_os("UUELITE_ANIMATE").is_some(),
                    platform_status,
                    runtime,
                    previous: (now, 0, 0, 0),
                    rates: (0.0, 0.0, 0.0),
                    cached_metrics: None,
                    last_snapshot: now,
                })
            },
        );
        cx.on_window_closed(move |cx, _| {
            if cx.windows().is_empty() {
                if let Some(ref rt) = quit_runtime {
                    rt.request_quit();
                } else {
                    cx.quit();
                }
            }
        })
        .detach();
        cx.spawn(async move |cx| {
            let view = opening.await.expect("open GPUI control window");
            cx.update(|cx| cx.activate(true));
            println!(
                "gpui_window_opened platform={} version=0.3.0",
                std::env::consts::OS
            );
            let start = Instant::now();
            let animate = std::env::var_os("UUELITE_ANIMATE").is_some();
            let poll_interval = if animate || smoke_secs.is_some() {
                Duration::from_millis(200)
            } else {
                Duration::from_millis(1000)
            };
            #[derive(PartialEq, Eq)]
            struct UiDigest {
                enabled: bool,
                connected: bool,
                session: u32,
                frames: u64,
                presented: u64,
                nacks: u64,
                errors: u64,
                replaced: u64,
            }
            let mut last_digest: Option<UiDigest> = None;
            loop {
                cx.background_executor().timer(poll_interval).await;
                if smoke_secs.is_some_and(|s| start.elapsed().as_secs() >= s)
                    && let Some(rt) = &poll_runtime
                {
                    rt.request_quit();
                }
                let quitting = poll_runtime.as_ref().map_or_else(
                    || smoke_secs.is_some_and(|s| start.elapsed().as_secs() >= s),
                    |rt| rt.quit.load(Ordering::Relaxed) && rt.workers.load(Ordering::Acquire) == 0,
                );
                if quitting {
                    cx.update(|cx| {
                        println!("gpui_smoke_complete");
                        cx.quit();
                    });
                    break;
                }
                // On an idle desktop (no UUELITE_ANIMATE), avoid repainting the control window
                // when counters/state have not changed; otherwise GPUI repaints re-trigger
                // ScreenCaptureKit and keep the 4K pipeline awake at the timer rate.
                let should_notify = if animate {
                    true
                } else if let Some(rt) = &poll_runtime {
                    let digest = UiDigest {
                        enabled: rt.enabled.load(Ordering::Relaxed),
                        connected: rt.connected.load(Ordering::Relaxed),
                        session: rt.session.load(Ordering::Relaxed),
                        frames: rt.frames.load(Ordering::Relaxed),
                        presented: rt.presented.load(Ordering::Relaxed),
                        nacks: rt.nacks.load(Ordering::Relaxed),
                        errors: rt.errors.load(Ordering::Relaxed),
                        replaced: rt.replaced.load(Ordering::Relaxed),
                    };
                    let changed = last_digest.as_ref() != Some(&digest);
                    last_digest = Some(digest);
                    changed
                } else {
                    false
                };
                if should_notify {
                    let _ = view.update(cx, |_, _, cx| cx.notify());
                }
            }
        })
        .detach();
    });
}
