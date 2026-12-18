use gpui::{App, Bounds, Context, Window, WindowBounds, WindowOptions, prelude::*, px, size};
use poc_session::Runtime;
use std::sync::{Arc, atomic::Ordering};
use std::time::{Duration, Instant};

mod view;
use view::{Appearance, Page};

pub type AudioPermission = fn(&str, &str) -> Result<(), String>;

enum PermissionState {
    Idle,
    Waiting,
    Done(Result<(), String>),
}

struct Control {
    video_draft: Option<(u32, poc_session::video::VideoTarget)>,
    page: Page,
    appearance: Appearance,
    bind: String,
    running: bool,
    started: Instant,
    peer: String,
    first_render: bool,
    animate: bool,
    platform_status: String,
    runtime: Option<Arc<Runtime>>,
    audio_permission: Option<AudioPermission>,
    permission_state: PermissionState,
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
        self.view(window, cx)
    }
}
pub fn run() {
    run_with_status("本地诊断就绪".into());
}

pub fn run_with_status(platform_status: String) {
    run_app(platform_status, None, None);
}
pub fn run_stream(runtime: Arc<Runtime>, status: String) {
    run_app(status, Some(runtime), None);
}
pub fn run_stream_with_audio_permission(
    runtime: Arc<Runtime>,
    status: String,
    request: AudioPermission,
) {
    run_app(status, Some(runtime), Some(request));
}
fn run_app(
    platform_status: String,
    runtime: Option<Arc<Runtime>>,
    audio_permission: Option<AudioPermission>,
) {
    let bind = std::env::var("UUELITE_BIND").unwrap_or_else(|_| {
        if cfg!(target_os = "macos") {
            "169.254.161.184"
        } else {
            "169.254.40.73"
        }
        .into()
    });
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
        let bounds = Bounds::centered(None, size(px(980.), px(700.)), cx);
        let quit_runtime = runtime.clone();
        let poll_runtime = runtime.clone();
        let opening = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_min_size: Some(size(px(820.), px(560.))),
                titlebar: Some(gpui::TitlebarOptions {
                    title: Some(
                        if runtime.is_some() {
                            "uuElite  /  设备"
                        } else {
                            "uuElite  /  本机"
                        }
                        .into(),
                    ),
                    ..Default::default()
                }),
                ..Default::default()
            },
            move |_, cx| {
                let now = Instant::now();
                cx.new(|_| Control {
                    video_draft: None,
                    page: if runtime.is_some() {
                        Page::Devices
                    } else {
                        Page::Host
                    },
                    appearance: Appearance::System,
                    bind,
                    running: false,
                    started: now,
                    peer,
                    first_render: true,
                    animate: std::env::var_os("UUELITE_ANIMATE").is_some(),
                    platform_status,
                    runtime,
                    audio_permission,
                    permission_state: PermissionState::Idle,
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
                input_connected: bool,
                input_permitted: bool,
                audio_revision: u64,
                video_revision: u64,
                performance: String,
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
                // when counters/state have not changed. A visible control window is
                // part of the desktop captured by CGDisplayStream.
                let should_notify = if animate {
                    true
                } else if let Some(rt) = &poll_runtime {
                    let digest = UiDigest {
                        enabled: rt.enabled.load(Ordering::Relaxed),
                        connected: rt.connected.load(Ordering::Relaxed),
                        input_connected: rt.input_connected.load(Ordering::Relaxed),
                        input_permitted: rt.input_permitted.load(Ordering::Relaxed),
                        audio_revision: rt.audio.revision.load(Ordering::Acquire),
                        video_revision: rt.video_revision.load(Ordering::Acquire),
                        performance: rt.performance.lock().unwrap().clone(),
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
                    view.read_with(cx, |this, _| this.running).unwrap_or(false)
                };
                if should_notify {
                    let _ = view.update(cx, |_, _, cx| cx.notify());
                }
            }
        })
        .detach();
    });
}
