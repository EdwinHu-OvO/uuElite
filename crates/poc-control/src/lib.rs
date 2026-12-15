use gpui::{
    App, Bounds, Context, Window, WindowBounds, WindowOptions, div, prelude::*, px, rgb, size,
};
use std::time::{Duration, Instant};

struct Control {
    running: bool,
    started: Instant,
    peer: String,
    first_render: bool,
    animate: bool,
    platform_status: String,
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
        div()
            .size_full()
            .p_6()
            .flex()
            .flex_col()
            .gap_4()
            .bg(rgb(0x10202b))
            .text_color(rgb(0xe4edf4))
            .child(div().text_2xl().child("uuElite · P1 platform diagnostics"))
            .child(format!("Platform: {}  |  GPUI 0.3.0", std::env::consts::OS))
            .child(self.platform_status.clone())
            .child(format!(
                "Peer: {}  |  video 47000 / control 47001",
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
                            .child("Start diagnostics")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.running = true;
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
                                cx.notify();
                                println!("diagnostics_stopped");
                            })),
                    ),
            )
            .child(format!(
                "Status: {}",
                if self.running {
                    "Local diagnostics running"
                } else {
                    "Stopped"
                }
            ))
            .child(format!(
                "Diagnostic uptime: {:.1} s",
                if self.running {
                    self.started.elapsed().as_secs_f64()
                } else {
                    0.0
                }
            ))
            .child("Video FPS / bitrate / loss / NACK / latency: unavailable until P2")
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
        let bounds = Bounds::centered(None, size(px(760.), px(520.)), cx);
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
                cx.new(|_| Control {
                    running: false,
                    started: Instant::now(),
                    peer,
                    first_render: true,
                    animate: std::env::var_os("UUELITE_ANIMATE").is_some(),
                    platform_status,
                })
            },
        );
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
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
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(100))
                    .await;
                if smoke_secs.is_some_and(|s| start.elapsed().as_secs() >= s) {
                    cx.update(|cx| {
                        println!("gpui_smoke_complete");
                        cx.quit();
                    });
                    break;
                }
                if view.update(cx, |_, _, cx| cx.notify()).is_err() {
                    break;
                }
            }
        })
        .detach();
    });
}
