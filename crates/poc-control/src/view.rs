//! Main window adapted from uulan's view.rs and theme.rs (MIT, see LICENSE-uulan).
//! Only the controls backed by this application's runtime are shown.
use super::{Control, PermissionState, milliseconds};
use gpui::{
    Context, Div, FontWeight, Hsla, Stateful, Window, WindowAppearance, div, prelude::*, px, rgb,
    svg,
};
use poc_session::video::{VideoTarget, resolutions};
use std::sync::atomic::Ordering;
use std::time::Instant;

const MAC: bool = cfg!(target_os = "macos");
const VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Page {
    Devices,
    Host,
    Settings,
    About,
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Appearance {
    System,
    Light,
    Dark,
}

struct Theme {
    background: Hsla,
    foreground: Hsla,
    muted: Hsla,
    border: Hsla,
    sidebar: Hsla,
    selected: Hsla,
    surface: Hsla,
    status: Hsla,
    primary: Hsla,
    hover: Hsla,
    danger: Hsla,
    success: Hsla,
}

impl Theme {
    fn new(appearance: Appearance, system: WindowAppearance) -> Self {
        let dark = match appearance {
            Appearance::System => matches!(
                system,
                WindowAppearance::Dark | WindowAppearance::VibrantDark
            ),
            Appearance::Light => false,
            Appearance::Dark => true,
        };
        let color = |day, night| rgb(if dark { night } else { day }).into();
        Self {
            background: color(0xfafafa, 0x282c33),
            foreground: color(0x242529, 0xdce0e5),
            muted: color(0x58585a, 0xa9afbc),
            border: color(0xdfdfe0, 0x363c46),
            sidebar: color(0xebebec, 0x2f343e),
            selected: color(0xd6d6d8, 0x454a56),
            surface: color(0xffffff, 0x2f343e),
            status: color(0xdcdcdd, 0x3b414d),
            primary: color(0x4a6ad8, 0x3b7dd8),
            hover: color(0x5c78e2, 0x4789e2),
            danger: color(0xd36151, 0xb85459),
            success: color(0x669f59, 0xa1c181),
        }
    }

    fn group(&self) -> Div {
        column()
            .border_1()
            .border_color(self.border)
            .rounded(px(8.))
            .bg(self.surface)
    }

    fn section(&self, label: &'static str, content: Div) -> Div {
        column()
            .gap_2()
            .child(
                div()
                    .px_1()
                    .text_color(self.muted)
                    .font_weight(FontWeight::MEDIUM)
                    .child(label),
            )
            .child(content)
    }

    fn heading(&self, title: &'static str, description: impl Into<String>) -> Div {
        column()
            .gap_1()
            .child(
                div()
                    .text_size(px(19.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(title),
            )
            .child(div().text_color(self.muted).child(description.into()))
    }

    fn row(&self, label: &'static str, value: impl IntoElement, first: bool) -> Div {
        row()
            .px_4()
            .py_2p5()
            .gap_4()
            .when(!first, |d| d.border_t_1().border_color(self.border))
            .child(
                div()
                    .w(px(90.))
                    .flex_none()
                    .text_color(self.muted)
                    .child(label),
            )
            .child(div().flex_1().min_w_0().child(value))
    }

    fn option(&self, id: &'static str, selected: bool) -> Stateful<Div> {
        row()
            .id(id)
            .h(px(28.))
            .px_3()
            .rounded(px(5.))
            .cursor_pointer()
            .when(selected, |d| d.bg(self.surface).shadow_sm())
            .when(!selected, |d| {
                d.text_color(self.muted).hover(|d| d.bg(self.border))
            })
            .child(id)
    }
}

fn row() -> Div {
    div().flex().items_center()
}

fn column() -> Div {
    div().flex().flex_col().flex_none()
}

fn dot(color: Hsla) -> Div {
    div().size(px(7.)).flex_none().rounded_full().bg(color)
}

fn icon(data: &[u8], color: Hsla) -> impl IntoElement {
    svg().data(data).size(px(16.)).flex_none().text_color(color)
}

impl Control {
    fn sidebar(&self, t: &Theme, cx: &mut Context<Self>) -> Div {
        let nav = |label: &'static str, page, data: &[u8]| {
            let selected = self.page == page;
            row()
                .id(label)
                .gap_2()
                .px_2()
                .h(px(30.))
                .rounded(px(5.))
                .cursor_pointer()
                .when(selected, |d| d.bg(t.selected))
                .when(!selected, |d| {
                    d.text_color(t.muted)
                        .hover(|d| d.bg(t.border).text_color(t.foreground))
                })
                .child(icon(data, if selected { t.foreground } else { t.muted }))
                .child(label)
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.page = page;
                    window.set_window_title(&format!("uuElite  /  {label}"));
                    cx.notify();
                }))
        };
        let (theme_icon, name, next): (&[u8], _, _) = match self.appearance {
            Appearance::System => (
                include_bytes!("../icons/sun-moon.svg"),
                "跟随系统",
                Appearance::Light,
            ),
            Appearance::Light => (include_bytes!("../icons/sun.svg"), "浅色", Appearance::Dark),
            Appearance::Dark => (
                include_bytes!("../icons/moon.svg"),
                "深色",
                Appearance::System,
            ),
        };
        column()
            .w(px(184.))
            .h_full()
            .p_2()
            .gap_0p5()
            .bg(t.sidebar)
            .border_r_1()
            .border_color(t.border)
            .child(nav(
                "设备",
                Page::Devices,
                include_bytes!("../icons/monitor.svg"),
            ))
            .child(nav(
                "本机",
                Page::Host,
                include_bytes!("../icons/screen-share.svg"),
            ))
            .child(nav(
                "设置",
                Page::Settings,
                include_bytes!("../icons/settings.svg"),
            ))
            .child(nav(
                "关于",
                Page::About,
                include_bytes!("../icons/info.svg"),
            ))
            .child(div().flex_1())
            .child(
                row()
                    .id("appearance")
                    .h(px(30.))
                    .px_2()
                    .gap_2()
                    .rounded(px(5.))
                    .text_color(t.muted)
                    .cursor_pointer()
                    .hover(|d| d.bg(t.border))
                    .child(icon(theme_icon, t.muted))
                    .child(name)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.appearance = next;
                        cx.notify();
                    })),
            )
    }

    fn enabled(&self) -> bool {
        self.runtime
            .as_ref()
            .map_or(self.running, |rt| rt.enabled.load(Ordering::Acquire))
    }

    fn usb(&self) -> bool {
        self.runtime.as_ref().is_some_and(|rt| rt.is_usb())
    }

    fn stopping(&self) -> bool {
        !self.enabled() && self.runtime.as_ref().is_some_and(|rt| rt.transport_open())
    }

    fn transport_options(&self, t: &Theme, cx: &mut Context<Self>) -> Div {
        use poc_session::Transport;
        let locked = self.enabled() || self.stopping();
        let mut options = row().gap_0p5().p_0p5().rounded(px(6.)).bg(t.sidebar);
        for (name, mode) in [
            ("Thunderbolt / USB4", Transport::Bridge),
            ("USB NCM", Transport::UsbNcm),
        ] {
            let selected = self.usb() == (mode == Transport::UsbNcm);
            let option = t
                .option(name, selected)
                .when(locked, |d| {
                    d.cursor_default().when(!selected, |d| d.opacity(0.55))
                })
                .when(!locked && !selected, |d| {
                    d.on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(rt) = &this.runtime
                            && rt.select_transport(mode)
                        {
                            this.video_draft = None;
                            this.cached_metrics = None;
                            cx.notify();
                        }
                    }))
                });
            options = options.child(option);
        }
        row().gap_3().child(options).when(locked, |d| {
            d.child(
                div()
                    .text_size(px(12.))
                    .text_color(t.muted)
                    .child("停止后可切换"),
            )
        })
    }

    fn connected(&self) -> bool {
        self.enabled()
            && self
                .runtime
                .as_ref()
                .is_some_and(|rt| rt.connected.load(Ordering::Acquire))
    }

    fn status(&self, t: &Theme) -> (Hsla, &'static str) {
        if self.runtime.is_none() {
            return if self.running {
                (t.success, "诊断中")
            } else {
                (t.muted, "本地诊断")
            };
        }
        if self.stopping() {
            (t.muted, "正在停止")
        } else if !self.enabled() {
            (t.muted, "已停止")
        } else if self.connected() {
            (t.success, if MAC { "正在发送" } else { "正在接收" })
        } else if MAC {
            (t.hover, "正在连接")
        } else {
            (t.hover, "等待发送端")
        }
    }

    fn input_status(&self) -> &'static str {
        let Some(rt) = &self.runtime else { return "" };
        if !rt.input_permitted.load(Ordering::Acquire) {
            "请在系统设置中允许 uuElite 使用辅助功能"
        } else if !self.connected() {
            "未连接"
        } else if rt.input_connected.load(Ordering::Acquire) {
            "已连接"
        } else {
            "等待连接"
        }
    }

    fn actions(&self, t: &Theme, cx: &mut Context<Self>) -> Div {
        if self.stopping() {
            return row().h(px(32.)).text_color(t.muted).child("正在释放连接…");
        }
        let active = self.enabled();
        let stream = self.runtime.is_some();
        let label = match (active, stream, MAC) {
            (true, _, _) => "停止",
            (false, false, _) => "开始诊断",
            (false, true, true) => "开始发送",
            (false, true, false) if self.usb() => "授权并接收",
            (false, true, false) => "开始接收",
        };
        let image: &[u8] = if active {
            include_bytes!("../icons/square.svg")
        } else {
            include_bytes!("../icons/play.svg")
        };
        row()
            .gap_2()
            .when(stream && active, |d| {
                d.child(
                    row()
                        .id("reconnect")
                        .cursor_pointer()
                        .px_3()
                        .gap_2()
                        .h(px(32.))
                        .rounded(px(6.))
                        .border_1()
                        .border_color(t.border)
                        .hover(|d| d.bg(t.sidebar))
                        .child(icon(
                            include_bytes!("../icons/refresh-cw.svg"),
                            t.foreground,
                        ))
                        .child("重新连接")
                        .on_click(cx.listener(|this, _, _, cx| {
                            if let Some(rt) = &this.runtime {
                                rt.reconnect.fetch_add(1, Ordering::Relaxed);
                                rt.notify_waiters();
                            }
                            this.cached_metrics = None;
                            cx.notify();
                        })),
                )
            })
            .child(
                row()
                    .id("toggle-stream")
                    .cursor_pointer()
                    .px_3()
                    .gap_2()
                    .h(px(32.))
                    .rounded(px(6.))
                    .text_color(rgb(0xffffff))
                    .bg(if active { t.danger } else { t.primary })
                    .hover(|d| {
                        d.bg(if active {
                            t.danger.opacity(0.88)
                        } else {
                            t.hover
                        })
                    })
                    .child(icon(image, rgb(0xffffff).into()))
                    .child(label)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(rt) = &this.runtime {
                            if active {
                                rt.set_enabled(false);
                            } else {
                                rt.start_from_ui();
                            }
                        } else {
                            this.running = !active;
                        }
                        if !active {
                            this.started = Instant::now();
                            println!("diagnostics_started");
                        } else {
                            println!("diagnostics_stopped");
                        }
                        this.cached_metrics = None;
                        cx.notify();
                    })),
            )
    }

    fn request_audio_access(&mut self, cx: &mut Context<Self>) {
        let Some(request) = self.audio_permission else {
            return;
        };
        if matches!(self.permission_state, PermissionState::Waiting) {
            return;
        }
        let local = self.bind.clone();
        let peer = self.peer.clone();
        // A dedicated thread owns its COM apartment, including the UAC wait.
        let worker = std::thread::Builder::new()
            .name("audio-permission".into())
            .spawn(move || request(&local, &peer));
        self.permission_state = PermissionState::Waiting;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = match worker {
                Ok(handle) => {
                    while !handle.is_finished() {
                        cx.background_executor()
                            .timer(std::time::Duration::from_millis(150))
                            .await;
                    }
                    handle
                        .join()
                        .unwrap_or_else(|_| Err("授权线程已退出".into()))
                }
                Err(e) => Err(e.to_string()),
            };
            let _ = this.update(cx, |this, cx| {
                this.permission_state = PermissionState::Done(result);
                this.cached_metrics = None;
                cx.notify();
            });
        })
        .detach();
    }

    fn firewall_row(&self, t: &Theme, cx: &mut Context<Self>) -> Div {
        let waiting = matches!(self.permission_state, PermissionState::Waiting);
        let (message, color) = match &self.permission_state {
            PermissionState::Idle => (format!("仅允许 {} 向本程序发送音频", self.peer), t.muted),
            PermissionState::Waiting => ("请在 Windows 授权窗口中确认".to_string(), t.muted),
            PermissionState::Done(Ok(())) => ("已核对 UDP 47003 入站规则".to_string(), t.success),
            PermissionState::Done(Err(e)) => (e.clone(), t.danger),
        };
        let action = if matches!(self.permission_state, PermissionState::Done(Ok(()))) {
            "重新检查"
        } else {
            "允许接收音频"
        };
        t.row(
            "防火墙",
            row()
                .gap_2()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(13.))
                        .text_color(color)
                        .child(message),
                )
                .when(!waiting, |d| {
                    d.child(
                        row()
                            .id("allow-audio")
                            .flex_none()
                            .h(px(30.))
                            .px_3()
                            .cursor_pointer()
                            .rounded(px(6.))
                            .text_color(rgb(0xffffff))
                            .bg(t.primary)
                            .hover(|d| d.bg(t.hover))
                            .child(action)
                            .on_click(cx.listener(|this, _, _, cx| this.request_audio_access(cx))),
                    )
                }),
            false,
        )
    }

    fn devices(&self, t: &Theme, cx: &mut Context<Self>) -> Div {
        let Some(m) = &self.cached_metrics else {
            return t.heading("直连设备", "本地诊断模式");
        };
        let (color, status) = self.status(t);
        let profile = if MAC || self.connected() {
            let rt = self.runtime.as_ref().unwrap();
            let (target, pending) = rt.video_selection().map_or_else(
                || (rt.active_profile().target(), false),
                |(_, target, pending)| (target, pending),
            );
            format!(
                "{} × {}  ·  目标 {} fps{}",
                target.size.width,
                target.size.height,
                target.fps,
                if pending { "  ·  切换中" } else { "" }
            )
        } else {
            "自动协商".to_owned()
        };
        let peer = if MAC {
            "Windows 接收端"
        } else {
            "macOS 发送端"
        };
        let usb = self.usb();
        let detail = self.runtime.as_ref().unwrap().link_detail();
        let description = if usb {
            "USB 直连仅传输视频。请在两端选择 USB NCM，先启动 Windows 接收端。"
        } else if MAC {
            "通过 Thunderbolt / USB4 网桥发送 Mac 桌面"
        } else {
            "通过 Thunderbolt / USB4 网桥接收 Mac 桌面"
        };
        let device = t.group().p_1().child(
            row()
                .gap_3()
                .px_3()
                .py_2()
                .rounded(px(6.))
                .bg(t.hover.opacity(0.10))
                .child(dot(color))
                .child(
                    column()
                        .gap_0p5()
                        .child(div().font_weight(FontWeight::MEDIUM).child(peer))
                        .child(div().text_color(t.muted).child(if usb {
                            if detail.is_empty() {
                                "USB NCM  ·  仅视频".to_string()
                            } else {
                                detail
                            }
                        } else {
                            self.peer.clone()
                        })),
                )
                .child(div().flex_1())
                .child(div().text_color(t.muted).child(status)),
        );
        let connection = t
            .group()
            .child(t.row("传输方式", self.transport_options(t, cx), true))
            .child(t.row("视频档位", profile, false))
            .child(t.row("视频与控制", if usb { "USB Bulk  /  CDC-NCM" } else { "UDP 47000  /  47001" }, false))
            .when(!usb, |d| d.child(t.row(
                "键盘与鼠标",
                format!("TCP 47002  ·  {}", self.input_status()),
                false,
            )))
            .when(usb, |d| d.child(t.row(
                if MAC { "接口" } else { "设备授权" },
                if MAC { "自动检测已启用的 USB 接口，需要屏幕录制与 BPF 读写权限。" }
                else { "接收期间临时使用 WinUSB，占用 Mac 的 USB 复合设备。停止后恢复，请保持连接。" },
                false,
            )))
            .child(
                row()
                    .border_t_1()
                    .border_color(t.border)
                    .px_4()
                    .py_3()
                    .justify_end()
                    .child(self.actions(t, cx)),
            );
        let audio = &m["audio"];
        let requested = audio["requested"].as_u64().unwrap_or(0);
        let hz = audio["rate"].as_u64().unwrap_or(0);
        let source = audio["source_rate"].as_u64().unwrap_or(0);
        let audio_status = if requested == 0 {
            "已关闭".to_string()
        } else if let Some(error) = audio["error"].as_str().filter(|s| !s.is_empty()) {
            error.to_string()
        } else if self.connected() && hz > 0 {
            let source_info = if source != 0 && source != hz {
                format!("  ·  设备 {source} Hz")
            } else {
                String::new()
            };
            format!(
                "{} kHz  ·  16 bit  ·  立体声  ·  5 ms{source_info}",
                hz / 1000
            )
        } else if MAC {
            format!(
                "{} kHz  ·  16 bit  ·  立体声  ·  5 ms  ·  待发送",
                requested / 1000
            )
        } else {
            "等待音频".into()
        };
        let audio_group = t
            .group()
            .child(t.row("UDP 47003", audio_status, true))
            .when(
                self.audio_permission.is_some() && requested != 0 && hz == 0,
                |d| d.child(self.firewall_row(t, cx)),
            );
        column()
            .gap_5()
            .child(
                column()
                    .gap_3()
                    .child(t.heading("直连设备", description))
                    .child(device),
            )
            .child(t.section("连接", connection))
            .when(!usb, |d| d.child(t.section("系统音频", audio_group)))
            .when(usb, |d| {
                d.child(div().text_size(px(12.)).text_color(t.muted).child(
                "USB NCM 暂不支持音频和键鼠回传。需要这些功能时，请切换至 Thunderbolt / USB4 网桥。"
            ))
            })
            .when(!MAC && !usb, |d| {
                d.child(
                    div()
                        .text_size(px(12.))
                        .text_color(t.muted)
                        .child("点击视频窗口后可操作远端键盘和鼠标，按 F11 切换全屏。"),
                )
            })
    }

    fn host(&self, t: &Theme, cx: &mut Context<Self>) -> Div {
        let title = if MAC {
            "本机 · macOS"
        } else {
            "本机 · Windows"
        };
        let mut page = column()
            .gap_5()
            .child(t.heading(title, self.platform_status.clone()));
        let Some(m) = &self.cached_metrics else {
            let elapsed = if self.running {
                self.started.elapsed().as_secs_f64()
            } else {
                0.
            };
            return page.child(
                t.section(
                    "本地诊断",
                    t.group()
                        .child(t.row("运行时间", format!("{elapsed:.0} 秒"), true))
                        .child(t.row("控制", self.actions(t, cx), false)),
                ),
            );
        };
        let gap = 100. * m["requested"].as_f64().unwrap_or(0.)
            / m["packets"].as_f64().unwrap_or(1.).max(1.);
        let mut metrics = t
            .group()
            .child(t.row(
                if self.usb() {
                    "传输方式"
                } else {
                    "本机地址"
                },
                if self.usb() {
                    "USB NCM".to_string()
                } else {
                    self.bind.clone()
                },
                true,
            ))
            .child(t.row(
                "运行时间",
                format!("{:.0} 秒", m["elapsed_s"].as_f64().unwrap_or(0.)),
                false,
            ))
            .child(t.row(
                "会话",
                format!("{}  ·  累计 {} 次", m["session"], m["sessions"]),
                false,
            ))
            .child(t.row(
                "缺包 / 恢复",
                format!(
                    "{}  /  {}  ·  缺口估算 {gap:.4}%",
                    m["requested"], m["recovered"]
                ),
                false,
            ))
            .child(t.row(
                "重传 / 注入",
                format!("{}  /  {}", m["retransmitted"], m["injected"]),
                false,
            ))
            .child(t.row("错误次数", m["errors"].to_string(), false));
        metrics = metrics
            .child(t.row(
                "视频帧",
                format!(
                    "{}  ·  替换 {}  ·  过期 {}",
                    m["frames"], m["replaced"], m["expired"]
                ),
                false,
            ))
            .when(!self.usb(), |d| {
                d.child(t.row(
                    "音频包",
                    format!(
                        "{}  ·  丢弃或缺失 {}",
                        m["audio"]["packets"], m["audio"]["dropped"]
                    ),
                    false,
                ))
            });
        if let Some(path) = m["log_path"].as_str().filter(|s| !s.is_empty()) {
            metrics = metrics.child(t.row("会话日志", path.to_string(), false));
        }
        page = page.child(t.section("会话统计", metrics));
        let timings: &[(&str, &str)] = if MAC {
            &[
                ("采集到发送", "callback_to_send_ms"),
                ("GPU 编码", "gpu_encode_ms"),
            ]
        } else {
            &[
                ("接收到上传", "receive_to_upload_ms"),
                ("GPU 解码", "gpu_decode_ms"),
                ("呈现调用", "present_call_ms"),
            ]
        };
        let mut latency = t.group();
        for (i, &(label, key)) in timings.iter().enumerate() {
            latency = latency.child(t.row(
                label,
                format!("{} ms", milliseconds(&m[key]["p99"])),
                i == 0,
            ));
        }
        page.child(t.section("本机分段耗时 · P99", latency))
    }

    fn video_options(&self, t: &Theme, cx: &mut Context<Self>, rt: &poc_session::Runtime) -> Div {
        let Some((display, selected, pending)) = rt.video_selection() else {
            let hint = if MAC {
                "无法读取主显示器尺寸，保留启动档位"
            } else if self.connected() {
                "等待 Mac 提供档位，请确认两端均已更新"
            } else {
                "连接 Mac 后可选择串流分辨率和目标帧率"
            };
            return t.group().child(t.row("串流分辨率", hint, true));
        };
        let sid = rt.active_session().unwrap_or_default();
        let sizes = resolutions(display);
        let draft = self
            .video_draft
            .filter(|(id, target)| *id == sid && sizes.contains(&target.size))
            .map_or(selected, |(_, target)| target);
        let mut grid = row().flex_wrap().gap_1p5();
        for (index, size) in sizes.iter().copied().enumerate() {
            let active = size == draft.size;
            let tag = if display.native == Some(size) {
                "原生"
            } else if display.desktop == size {
                "桌面"
            } else {
                ""
            };
            grid = grid.child(
                row()
                    .id(("resolution", index))
                    .w(px(158.))
                    .h(px(32.))
                    .px_2()
                    .gap_1()
                    .justify_between()
                    .rounded(px(5.))
                    .cursor_pointer()
                    .text_size(px(13.))
                    .bg(if active { t.primary } else { t.sidebar })
                    .text_color(if active {
                        rgb(0xffffff).into()
                    } else {
                        t.foreground
                    })
                    .hover(move |d| d.bg(if active { t.hover } else { t.border }))
                    .child(format!("{} × {}", size.width, size.height))
                    .child(div().text_size(px(11.)).child(tag))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.video_draft = Some((sid, VideoTarget { size, ..draft }));
                        cx.notify();
                    })),
            );
        }
        let mut rates = row().gap_0p5().p_0p5().rounded(px(6.)).bg(t.sidebar);
        for (label, fps) in ["60", "90", "120", "144"]
            .into_iter()
            .zip(VideoTarget::RATES)
        {
            rates = rates.child(t.option(label, fps == draft.fps).on_click(cx.listener(
                move |this, _, _, cx| {
                    this.video_draft = Some((sid, VideoTarget { fps, ..draft }));
                    cx.notify();
                },
            )));
        }
        let mut group = t
            .group()
            .child(t.row("串流分辨率", grid, true))
            .child(t.row("目标帧率", row().gap_2().child(rates).child("fps"), false));
        let mut hints = Vec::new();
        if draft.size.pixels() > display.desktop.pixels() {
            hints.push("输出大于当前桌面，将放大画面");
        }
        if poc_session::StreamProfile::for_target(draft).is_some_and(|profile| {
            profile.frame_bytes as u64 * u64::from(draft.fps)
                > (if self.usb() {
                    poc_session::ncm::PACING_MBPS
                } else {
                    profile.default_pacing_mbps
                }) * 1_000_000
        }) {
            hints.push("全帧流量超过默认发送预算，可降低帧率");
        }
        if sizes.is_empty() || display.native.is_some_and(|size| !sizes.contains(&size)) {
            hints.push("原生尺寸超出编码限制，仅显示可用档位");
        }
        if !hints.is_empty() {
            group = group.child(
                div()
                    .px_4()
                    .pb_2()
                    .text_size(px(12.))
                    .text_color(t.muted)
                    .child(hints.join("。")),
            );
        }
        let changed = draft != selected && !pending;
        let status = if pending {
            "正在重新协商视频档位…".into()
        } else if changed && self.enabled() {
            "应用后将短暂重连，Mac 显示设置保持不变".into()
        } else {
            format!(
                "{} × {}  ·  {} fps",
                selected.size.width, selected.size.height, selected.fps
            )
        };
        group.child(
            row()
                .px_4()
                .py_2()
                .border_t_1()
                .border_color(t.border)
                .justify_between()
                .child(div().text_color(t.muted).text_size(px(13.)).child(status))
                .child(
                    row()
                        .id("apply-video")
                        .h(px(30.))
                        .px_3()
                        .rounded(px(6.))
                        .bg(t.sidebar)
                        .text_color(t.muted)
                        .child("应用")
                        .when(changed, |d| {
                            d.cursor_pointer()
                                .bg(t.primary)
                                .text_color(rgb(0xffffff))
                                .hover(|d| d.bg(t.hover))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if let Some(rt) = &this.runtime
                                        && rt.active_session().unwrap_or_default() == sid
                                    {
                                        rt.request_video(draft);
                                    }
                                    this.video_draft = None;
                                    this.cached_metrics = None;
                                    cx.notify();
                                }))
                        }),
                ),
        )
    }

    fn settings(&self, t: &Theme, cx: &mut Context<Self>) -> Div {
        let mut options = row().gap_0p5().p_0p5().rounded(px(6.)).bg(t.sidebar);
        for (name, appearance) in [
            ("跟随系统", Appearance::System),
            ("浅色", Appearance::Light),
            ("深色", Appearance::Dark),
        ] {
            options = options.child(t.option(name, self.appearance == appearance).on_click(
                cx.listener(move |this, _, _, cx| {
                    this.appearance = appearance;
                    cx.notify();
                }),
            ));
        }
        let mut page = column()
            .gap_5()
            .child(t.heading("设置", "更改仅在本次运行期间生效"))
            .child(t.section(
                "外观",
                t.group().child(t.row("主题", row().child(options), true)),
            ));
        if let Some(rt) = &self.runtime {
            page = page.child(t.section("视频", self.video_options(t, cx, rt)));
            let requested = rt.audio.requested.load(Ordering::Acquire);
            let mut audio = row().gap_0p5().p_0p5().rounded(px(6.)).bg(t.sidebar);
            let modes: &[(&str, u32)] = if MAC {
                &[("关闭音频", 0), ("48 kHz", 48000), ("96 kHz", 96000)]
            } else {
                &[("关闭音频", 0), ("跟随发送端", 48000)]
            };
            for &(label, hz) in modes {
                audio = audio.child(t.option(label, requested == hz).on_click(cx.listener(
                    move |this, _, _, cx| {
                        if let Some(rt) = &this.runtime {
                            rt.audio.requested.store(hz, Ordering::Release);
                        }
                        this.cached_metrics = None;
                        cx.notify();
                    },
                )));
            }
            let show = rt.show_stats.load(Ordering::Relaxed);
            let mut stats = row().gap_0p5().p_0p5().rounded(px(6.)).bg(t.sidebar);
            for (label, enabled) in [("显示", true), ("隐藏", false)] {
                stats = stats.child(t.option(label, show == enabled).on_click(cx.listener(
                    move |this, _, _, cx| {
                        if let Some(rt) = &this.runtime {
                            rt.show_stats.store(enabled, Ordering::Release);
                        }
                        cx.notify();
                    },
                )));
            }
            page = page.child(
                t.section(
                    "串流",
                    t.group()
                        .when(!self.usb(), |d| {
                            d.child(t.row("系统音频", row().child(audio), true))
                                .child(t.row(
                                    "音频格式",
                                    "PCM 16 bit  ·  立体声  ·  5 ms / 包",
                                    false,
                                ))
                        })
                        .child(t.row("性能统计", row().child(stats), self.usb())),
                ),
            );
        }
        if !MAC
            && !self.usb()
            && let Some(rt) = &self.runtime
        {
            let swap = rt.swap_ctrl_cmd.load(Ordering::Relaxed);
            let mut keys = row().gap_0p5().p_0p5().rounded(px(6.)).bg(t.sidebar);
            for (label, enabled) in [("Ctrl → Command", true), ("Ctrl → Control", false)] {
                keys = keys.child(t.option(label, enabled == swap).on_click(cx.listener(
                    move |this, _, _, cx| {
                        if let Some(rt) = &this.runtime {
                            rt.swap_ctrl_cmd.store(enabled, Ordering::Release);
                        }
                        cx.notify();
                    },
                )));
            }
            page = page.child(
                t.section(
                    "键盘",
                    t.group()
                        .child(t.row("修饰键", row().child(keys), true))
                        .child(t.row(
                            "其他按键",
                            if swap {
                                "Win → Control    ·    Alt → Option"
                            } else {
                                "Win → Command    ·    Alt → Option"
                            },
                            false,
                        ))
                        .child(t.row("全屏", "F11", false)),
                ),
            );
        }
        page
    }

    pub(super) fn view(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        let t = Theme::new(self.appearance, window.appearance());
        let content = match self.page {
            Page::Devices => self.devices(&t, cx),
            Page::Host => self.host(&t, cx),
            Page::Settings => self.settings(&t, cx),
            Page::About => column()
                .gap_5()
                .child(t.heading(
                    "uuElite",
                    "通过 Thunderbolt / USB4 网桥或 USB NCM 连接 Mac 和 Windows",
                ))
                .child(
                    t.group()
                        .child(t.row("版本", format!("v{VERSION}"), true))
                        .child(t.row("界面", "Rust · GPUI 0.3.0", false))
                        .child(t.row("视频", "macOS → Windows", false))
                        .child(t.row("网桥功能", "系统音频与 Windows → macOS 键鼠回传", false))
                        .child(t.row("致谢", "uulan · jizizr  /  Lucide Icons", false)),
                ),
        };
        let (color, status) = self.status(&t);
        let error = self
            .cached_metrics
            .as_ref()
            .and_then(|m| m["last_error"].as_str())
            .filter(|s| !s.is_empty());
        let performance = self
            .runtime
            .as_ref()
            .filter(|rt| self.connected() && rt.show_stats.load(Ordering::Relaxed))
            .map(|rt| rt.performance.lock().unwrap().clone())
            .unwrap_or_default();
        let status_bar = row()
            .flex_none()
            .h(px(26.))
            .px_3()
            .gap_2()
            .text_size(px(12.))
            .bg(t.status)
            .text_color(t.muted)
            .border_t_1()
            .border_color(t.border)
            .child(dot(color))
            .child(status)
            .when(self.usb(), |d| d.child("  ·  USB NCM  ·  仅视频"))
            .when(self.runtime.is_some() && !self.usb(), |d| {
                d.child(format!("  ·  键鼠 {}", self.input_status()))
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_color(t.foreground)
                    .child(performance),
            )
            .child(format!("v{VERSION}"));
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(t.background)
            .text_color(t.foreground)
            .text_size(px(14.))
            .when(cfg!(windows), |d| d.font_family("Microsoft YaHei UI"))
            .child(
                row()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(self.sidebar(&t, cx))
                    .child(
                        div()
                            .id(("content", self.page as usize))
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .overflow_y_scroll()
                            .child(
                                column()
                                    .w_full()
                                    .max_w(px(720.))
                                    .mx_auto()
                                    .px_6()
                                    .pt_5()
                                    .pb_8()
                                    .gap_4()
                                    .when_some(error, |d, error| {
                                        d.child(
                                            div()
                                                .p_3()
                                                .rounded(px(6.))
                                                .bg(t.danger.opacity(0.13))
                                                .child(error.to_string()),
                                        )
                                    })
                                    .child(content)
                                    .when(self.animate, |d| {
                                        d.child(
                                            div().h_4().w_16().bg(t.success).ml(px((self
                                                .started
                                                .elapsed()
                                                .as_secs_f32()
                                                * 240.)
                                                % 480.)),
                                        )
                                    }),
                            ),
                    ),
            )
            .child(status_bar)
    }
}
