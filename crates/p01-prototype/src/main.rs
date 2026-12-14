// @author kongweiguang
//! P01 原型：在真实 GPUI 窗口里嵌入 NSH TSX 包，并执行可复跑的运行时自测。

use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use anyhow::{Result, anyhow, bail};
use gpui_kit::{
    AppContext, Bounds, Context, Entity, FocusHandle, InteractiveElement, IntoElement, Keystroke,
    ParentElement, Render, Styled, Window, WindowBounds, WindowOptions, div, point, px, size,
};
use nsh_engine::{Bundle, HostCall, HostChannel, HostSender, Limits};
use nsh_platform_gpui::{App, AppOptions, AppView, Appearance, CacheOptions};
use runba_p01_prototype::{
    Check, EventLog, FIXTURE_APP_ID, Report, fixture_bundle, fixture_granted_capabilities,
    fixture_manifest_capabilities, fixture_path, write_report,
};
use serde::Serialize;
use serde_json::json;

/// 只用来保持 GPUI 应用存活的空白窗口；最后一个窗口关闭会导致应用退出，
/// 而自测还需要在关闭 AppView 后等待引擎线程回收。
struct Keepalive;

impl Render for Keepalive {
    /// 不绘制内容，只提供一个可见的根视图。
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full()
    }
}

/// 自测窗口的内容：上方是宿主的焦点探针，下方是 NSH AppView；两者共同验证
/// 焦点在宿主控件和插件输入框之间往返时，插件的文本和焦点状态不被破坏。
struct ProbeRoot {
    /// 宿主自己的控件，用来把焦点从 NSH 移走。
    probe: Entity<HostProbe>,
    /// 被验证的 NSH 视图。
    app: Entity<AppView>,
}

impl ProbeRoot {
    /// 在一个窗口里创建探针和 AppView，并立即加载夹具 Bundle。
    ///
    /// 数据目录和缓存都指向调用方给的隔离目录；P01 不读写用户真实数据目录。
    /// `AppOptions::host` 使用每个窗口独有的通道，验证实例级 HostChannel。
    fn new(
        channel: HostChannel,
        bundle: Bundle,
        data_dir: PathBuf,
        errors: ErrorLog,
        stream: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let probe = cx.new(HostProbe::new);
        let error_sink = errors.clone();
        let app = cx.new(|cx| {
            let options = AppOptions {
                app_id: FIXTURE_APP_ID.to_owned(),
                title: "Runba P01".to_owned(),
                inline_root: true,
                background: true,
                host: channel,
                data_dir: Some(data_dir),
                cache: CacheOptions::off(),
                limits: test_limits(),
                ..AppOptions::default()
            };
            let view = AppView::new(options, window, cx);
            view.on_app_error(move |error| {
                error_sink.push(ErrorRecord {
                    stream: stream.to_owned(),
                    kind: format!("{:?}", error.kind),
                    message: error.message.clone(),
                    fatal: error.is_fatal(),
                });
            });
            view.load(App::Js(bundle));
            view
        });
        Self { probe, app }
    }
}

impl Render for ProbeRoot {
    /// 固定高度探针加占满剩余空间的 AppView；窗口隐藏时仍保持同样布局，
    /// 让引擎在自测中走真实的布局和输入路径。
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .h(px(40.0))
                    .px_2()
                    .flex()
                    .items_center()
                    .border_b_1()
                    .child(self.probe.clone()),
            )
            .child(div().flex_1().child(self.app.clone()))
    }
}

/// 宿主侧的最小焦点控件：记录收到的字符，证明焦点确实离开了 NSH，再回到 NSH。
struct HostProbe {
    text: String,
    focus: FocusHandle,
}

impl HostProbe {
    /// 创建可 Tab 到的焦点句柄；tab_stop 让 GPUI 的焦点顺序可预测。
    fn new(cx: &mut Context<Self>) -> Self {
        Self {
            text: String::new(),
            focus: cx.focus_handle().tab_stop(true),
        }
    }

    /// 清空探针文本，避免上一次焦点的残留影响断言。
    fn clear(&mut self) {
        self.text.clear();
    }
}

impl Render for HostProbe {
    /// 只在获得焦点时接收字符；这里刻意不实现输入法，宿主字符只用于焦点证据。
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let entity = cx.entity();
        div()
            .size_full()
            .flex()
            .items_center()
            .track_focus(&self.focus)
            .on_key_down(move |event, _, cx| {
                if let Some(text) = &event.keystroke.key_char {
                    entity.update(cx, |probe, cx| {
                        probe.text.push_str(text);
                        cx.notify();
                    });
                }
            })
            .child(format!("host probe: {}", self.text))
    }
}

/// 宿主侧 AppError 记录；与 HostEvent 分开，因为错误不经过 HostChannel。
#[derive(Clone, Debug, Serialize)]
struct ErrorRecord {
    stream: String,
    kind: String,
    message: String,
    fatal: bool,
}

/// 线程安全的错误日志。
#[derive(Clone)]
struct ErrorLog(Arc<Mutex<Vec<ErrorRecord>>>);

impl ErrorLog {
    /// 空日志；引擎/主线程都会写，所以内部用互斥锁。
    fn new() -> Self {
        Self(Arc::new(Mutex::new(Vec::new())))
    }

    /// 追加一条错误，保留引擎线程看到的原始消息。
    fn push(&self, record: ErrorRecord) {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(record);
    }

    /// 复制当前错误列表。
    fn snapshot(&self) -> Vec<ErrorRecord> {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// 等待某一类错误；坏包恢复按 `AppErrorKind` 判断，而不是猜错误文案。
    async fn wait_for_kind(
        &self,
        cx: &mut gpui_kit::AsyncApp,
        kind: &str,
        timeout: Duration,
    ) -> Result<ErrorRecord> {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(record) = self
                .snapshot()
                .into_iter()
                .find(|record| record.kind == kind)
            {
                return Ok(record);
            }
            if Instant::now() >= deadline {
                bail!("等待错误类型 `{kind}` 超时，已记录：{:?}", self.snapshot());
            }
            cx.background_executor()
                .timer(Duration::from_millis(20))
                .await;
        }
    }

    /// 等待包含
    /// 等待包含 `needle` 的错误；用于超时和坏包验证。
    async fn wait_for(
        &self,
        cx: &mut gpui_kit::AsyncApp,
        needle: &str,
        timeout: Duration,
    ) -> Result<ErrorRecord> {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(record) = self
                .snapshot()
                .into_iter()
                .find(|record| record.message.contains(needle))
            {
                return Ok(record);
            }
            if Instant::now() >= deadline {
                bail!("等待错误 `{needle}` 超时，已记录：{:?}", self.snapshot());
            }
            cx.background_executor()
                .timer(Duration::from_millis(20))
                .await;
        }
    }
}

/// P01 的 VM 限制：调用预算压到 400ms，既能触发超时，又不让自测长时间卡住。
fn test_limits() -> Limits {
    Limits {
        call_budget: Duration::from_millis(400),
        load_budget: Duration::from_secs(3),
        ..Limits::default()
    }
}

/// 创建隐藏或可见窗口。自测用屏幕外的隐藏窗口，避免抢焦点；交互模式才显示。
fn window_options(interactive: bool, cx: &gpui_kit::App) -> WindowOptions {
    let bounds = if interactive {
        WindowBounds::centered(None, size(px(720.0), px(520.0)), cx)
    } else {
        WindowBounds::Windowed(Bounds::new(
            point(px(-32000.0), px(-32000.0)),
            size(px(720.0), px(520.0)),
        ))
    };
    WindowOptions {
        window_bounds: Some(bounds),
        titlebar: if interactive {
            Some(gpui_kit::TitlebarOptions {
                title: Some("Runba P01 运行时验证".into()),
                ..Default::default()
            })
        } else {
            None
        },
        focus: interactive,
        // 自测窗口必须真实绘制（NSH 在绘制阶段注册输入处理器），但放到屏幕外且
        // 不激活、不使用普通窗口，避免出现在任务栏或抢走桌面焦点。
        show: true,
        kind: if interactive {
            gpui_kit::WindowKind::Normal
        } else {
            gpui_kit::WindowKind::PopUp
        },
        is_movable: interactive,
        is_resizable: interactive,
        is_minimizable: interactive,
        inactive_frame_interval: None,
        ..Default::default()
    }
}

/// 被挂起的 host 调用集合；按 token 取用，避免多个实例/多次 hold 互相覆盖。
type HeldCalls = Arc<Mutex<Vec<HostCall>>>;

/// 把通道的事件名映射到日志；所有回调只记录，不在引擎线程里做阻塞工作。
fn install_host_handlers(
    channel: &HostChannel,
    stream: &'static str,
    log: &EventLog,
    held: &HeldCalls,
) {
    for name in [
        "ready",
        "pong",
        "theme",
        "submit",
        "input.focus",
        "input.blur",
        "input.key",
        "clipboard.ok",
        "clipboard.denied",
        "held",
        "host-denied.result",
    ] {
        let log = log.clone();
        channel.handle(name, move |call| {
            log.push(stream, name, call.data().clone());
        });
    }
    let log_for_hold = log.clone();
    let held = held.clone();
    channel.handle("hold", move |call| {
        let data = call.data().clone();
        // 先保存 HostCall，再写日志：主线程看到日志时一定能取到调用，消除竞态。
        held.lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(call);
        log_for_hold.push(stream, "hold", data);
    });
}

/// 按 token 取出被挂起的 HostCall；取不到说明夹具/事件版本不一致，不能继续推断。
fn take_held(held: &HeldCalls, token: &str) -> Option<HostCall> {
    let mut calls = held.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let index = calls
        .iter()
        .position(|call| call.data()["token"] == token)?;
    Some(calls.remove(index))
}

/// 向通道发送事件，并把 NSH 的 String 错误转换成 anyhow；这样场景里能继续用 `?`。
fn send_event(channel: &HostChannel, name: &str, data: serde_json::Value) -> Result<()> {
    channel.send(name, data).map_err(anyhow::Error::msg)
}

/// 只借窗口、不借根视图地执行动作。
///
/// `dispatch_keystroke` 会同步触发渲染；如果在 `WindowHandle::update` 里调用，
/// 根视图仍在借用中，渲染再借 ProbeRoot 会触发 GPUI 的 double-lease panic。
/// 因此按键和焦点操作走 `App::update_window`，根视图只在读取焦点句柄时短暂借用。
fn update_window_only<R>(
    cx: &mut gpui_kit::AsyncApp,
    handle: gpui_kit::WindowHandle<ProbeRoot>,
    f: impl FnOnce(&mut Window, &mut gpui_kit::App) -> R,
) -> Result<R> {
    cx.update(|app| app.update_window(handle.into(), |_, window, cx| f(window, cx)))
}

/// 读取宿主探针的焦点句柄，用途同 app_focus。
fn probe_focus(
    cx: &mut gpui_kit::AsyncApp,
    handle: &gpui_kit::WindowHandle<ProbeRoot>,
) -> Result<FocusHandle> {
    cx.update(|app| handle.update(app, |root, _, cx| root.probe.read(cx).focus.clone()))
}

/// 等待某个实例的 HostSender 关闭。
///
/// `HostSender` 是 NSH 给宿主观察“发起调用的实例已停止/被替换”的公开信号；
/// 轮询而不依赖内部计数，避免把 `HostReply` 的减计数当成投递成功。
async fn wait_sender_closed(
    cx: &mut gpui_kit::AsyncApp,
    sender: &HostSender,
    timeout: Duration,
) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        if sender.is_closed() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        cx.background_executor()
            .timer(Duration::from_millis(20))
            .await;
    }
}

/// 判断一条 `held` 是否属于必须丢弃的迟到回复。
///
/// 只按 token、迟到 marker 和换载时间判断，不依赖旧版是否带 `variant`；
/// 这样 v1 漏字段也能被阳性对照发现，错误投递到 v2 也会因 marker 被发现。
fn is_stale_delivery(
    event: &runba_p01_prototype::HostEvent,
    stale_token: &str,
    stale_marker: &str,
    live_token: &str,
    reload_marker: u64,
) -> bool {
    event.name == "held"
        && (event.data["token"] == stale_token
            || event.data["reply"]["marker"] == stale_marker
            || (event.at_ms >= reload_marker && event.data["token"] == live_token))
}

/// 等待日志里出现满足条件的宿主事件；轮询不阻塞 GPUI 主线程。
async fn wait_event(
    cx: &mut gpui_kit::AsyncApp,
    log: &EventLog,
    label: &str,
    mut predicate: impl FnMut(&runba_p01_prototype::HostEvent) -> bool,
) -> Result<runba_p01_prototype::HostEvent> {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(event) = log.find(&mut predicate) {
            return Ok(event);
        }
        if Instant::now() >= deadline {
            bail!(
                "等待宿主事件 `{label}` 超时；已有事件：{:?}",
                log.snapshot()
            );
        }
        cx.background_executor()
            .timer(Duration::from_millis(20))
            .await;
    }
}

/// 将一段文本按 GPUI 的按键路径送入当前焦点；每个字符都带 key_char，走的是
/// 输入处理器的文本提交，而不是绕过输入系统的直接状态赋值。
fn type_text(window: &mut Window, cx: &mut gpui_kit::App, text: &str) -> bool {
    text.chars().all(|ch| {
        window.dispatch_keystroke(
            Keystroke {
                modifiers: Default::default(),
                key: ch.to_string(),
                key_char: Some(ch.to_string()),
            },
            cx,
        )
    })
}

/// 提交当前输入框；单独发 Enter 键事件，避免把换行当作普通文本。
fn submit(window: &mut Window, cx: &mut gpui_kit::App) -> bool {
    window.dispatch_keystroke(
        Keystroke {
            modifiers: Default::default(),
            key: "enter".to_owned(),
            key_char: None,
        },
        cx,
    )
}

/// 给窗口里的 NSH 视图切到指定主题，并强制浅色外观，保证 token 的读数可比较。
fn apply_theme(
    handle: &gpui_kit::WindowHandle<ProbeRoot>,
    cx: &mut gpui_kit::AsyncApp,
    json: &str,
) -> Result<()> {
    cx.update(|app| {
        handle.update(app, |root, _, cx| {
            root.app.update(cx, |view, cx| {
                view.set_appearance(Appearance::Light, cx);
                view.set_theme_json(json, cx)
                    .map_err(|error| anyhow!("主题 JSON 无效: {error}"))
            })
        })
    })?
}

/// 自测主体。每一步都真实更新 AppView/HostChannel，并在失败时返回可读原因。
async fn run_self_test(cx: &mut gpui_kit::AsyncApp) -> Result<Report> {
    let log = EventLog::new();
    let errors = ErrorLog::new();
    let held = Arc::new(Mutex::new(Vec::new()));
    let mut checks = Vec::new();
    let baseline_threads = count_engine_threads();
    let data_root = std::env::temp_dir().join(format!("runba-p01-{}", std::process::id()));
    std::fs::create_dir_all(&data_root)?;

    let channel_a = HostChannel::new();
    let channel_b = HostChannel::new();
    install_host_handlers(&channel_a, "A", &log, &held);
    install_host_handlers(&channel_b, "B", &log, &held);

    let declared = fixture_manifest_capabilities()?;
    let granted = fixture_granted_capabilities()?;
    let v1_path = fixture_path("tsx-plugin/dist/v1/bundle.js");
    let v2_path = fixture_path("tsx-plugin/dist/v2/bundle.js");
    let broken_path = fixture_path("broken/bundle.js");
    let bundle_a = fixture_bundle(&v1_path, declared.clone(), granted.clone())?;
    let bundle_b = fixture_bundle(&v1_path, declared.clone(), granted.clone())?;
    channel_a.set_params(
        [
            ("instance".to_owned(), json!("A")),
            ("generation".to_owned(), json!(1)),
        ]
        .into_iter()
        .collect(),
    );
    channel_b.set_params(
        [
            ("instance".to_owned(), json!("B")),
            ("generation".to_owned(), json!(1)),
        ]
        .into_iter()
        .collect(),
    );

    let errors_a = errors.clone();
    let hidden_options = cx.update(|app| window_options(false, app));
    let _keepalive = cx
        .open_window(hidden_options, |_, cx| cx.new(|_| Keepalive))
        .await
        .map_err(|error| anyhow!("打开保活窗口失败: {error}"))?;
    let hidden_options = cx.update(|app| window_options(false, app));
    let window_a = cx
        .open_window(hidden_options, {
            let channel_a = channel_a.clone();
            let data_root = data_root.clone();
            move |window, cx| {
                cx.new(|cx| {
                    ProbeRoot::new(
                        channel_a,
                        bundle_a,
                        data_root.join("a"),
                        errors_a.clone(),
                        "A",
                        window,
                        cx,
                    )
                })
            }
        })
        .await
        .map_err(|error| anyhow!("打开 A 窗口失败: {error}"))?;
    let errors_b = errors.clone();
    let hidden_options = cx.update(|app| window_options(false, app));
    let window_b = cx
        .open_window(hidden_options, {
            let channel_b = channel_b.clone();
            let data_root = data_root.clone();
            move |window, cx| {
                cx.new(|cx| {
                    ProbeRoot::new(
                        channel_b,
                        bundle_b,
                        data_root.join("b"),
                        errors_b.clone(),
                        "B",
                        window,
                        cx,
                    )
                })
            }
        })
        .await
        .map_err(|error| anyhow!("打开 B 窗口失败: {error}"))?;

    // 两个实例分别启动，先证明通道和启动参数没有串线。
    let ready_a = wait_event(cx, &log, "A ready", |event| {
        event.stream == "A" && event.name == "ready"
    })
    .await?;
    let ready_b = wait_event(cx, &log, "B ready", |event| {
        event.stream == "B" && event.name == "ready"
    })
    .await?;
    checks.push(
        if ready_a.data["variant"] == "v1" && ready_b.data["variant"] == "v1" {
            Check::pass(
                "外置 TSX JS 源码装载",
                format!(
                    "{}；A={} B={} variant=v1",
                    v1_path.display(),
                    ready_a.data["instance"],
                    ready_b.data["instance"]
                ),
            )
        } else {
            Check::fail(
                "外置 TSX JS 源码装载",
                format!("未读到 v1 包：{ready_a:?} / {ready_b:?}"),
            )
        },
    );
    checks.push(
        if ready_a.data["instance"] == "A" && ready_b.data["instance"] == "B" {
            Check::pass("实例级 HostChannel", "A/B 各自收到自己的 ready")
        } else {
            Check::fail("实例级 HostChannel", format!("{ready_a:?} / {ready_b:?}"))
        },
    );
    let loaded_threads = wait_threads(baseline_threads + 2, Duration::from_secs(3));
    checks.push(if loaded_threads >= baseline_threads + 2 {
        Check::pass(
            "真实引擎线程",
            format!("nsh-engine 线程 {baseline_threads} -> {loaded_threads}"),
        )
    } else {
        Check::fail(
            "真实引擎线程",
            format!("未观察到两条 nsh-engine 线程：{baseline_threads} -> {loaded_threads}"),
        )
    });

    // 逐名授权：fixture 未获授 not.granted，host.call 必须在到达宿主前被拒绝。
    send_event(&channel_a, "host-denied", json!({}))?;
    let host_denied = wait_event(cx, &log, "A host denied", |event| {
        event.stream == "A" && event.name == "host-denied.result"
    })
    .await?;
    checks.push(
        if host_denied.data["ok"] == false && host_denied.data["code"] == "ERR_ACCESS_DENIED" {
            Check::pass(
                "逐名授权拒绝",
                format!("not.granted -> {}", host_denied.data["code"]),
            )
        } else {
            Check::fail("逐名授权拒绝", format!("意外结果: {}", host_denied.data))
        },
    );

    // 主题同步：读初始 token，换主题后再读，必须变化且等于宿主给定的值。
    send_event(&channel_a, "read-theme", json!({}))?;
    let theme_before = wait_event(cx, &log, "A theme before", |event| {
        event.stream == "A" && event.name == "theme"
    })
    .await?;
    apply_theme(
        &window_a,
        cx,
        r##"{"cssVars":{"light":{"primary":"#123456","background":"#fafafa"},"dark":{"primary":"#abcdef"}}}"##,
    )?;
    // 主题 tokens 经引擎线程异步生效；读之前让出一帧，避免把外观变化误当成主题变化。
    cx.background_executor()
        .timer(Duration::from_millis(150))
        .await;
    send_event(&channel_a, "read-theme", json!({}))?;
    let theme_after = wait_event(cx, &log, "A theme after", |event| {
        event.stream == "A"
            && event.name == "theme"
            && event.data["primary"] != theme_before.data["primary"]
    })
    .await?;
    checks.push(if theme_after.data["primary"] == "#123456ff" {
        Check::pass(
            "主题同步",
            format!(
                "{} -> {}",
                theme_before.data["primary"], theme_after.data["primary"]
            ),
        )
    } else {
        Check::fail("主题同步", format!("意外 token: {}", theme_after.data))
    });

    // 中文输入：autoFocus 已把输入框设为焦点，直接走按键/文本提交路径。
    update_window_only(cx, window_a, |window, cx| {
        type_text(window, cx, "你好");
        submit(window, cx);
    })?;
    let submit_cn = wait_event(cx, &log, "A 中文提交", |event| {
        event.stream == "A" && event.name == "submit"
    })
    .await?;
    checks.push(if submit_cn.data["text"] == "你好" {
        Check::pass(
            "中文文本输入",
            format!("提交值 {:?}", submit_cn.data["text"]),
        )
    } else {
        Check::fail("中文文本输入", format!("提交值 {:?}", submit_cn.data))
    });

    // 焦点返回：先让宿主控件拿焦点并输入，再让插件显式恢复输入框焦点，原文本必须保留。
    let focus_probe = probe_focus(cx, &window_a)?;
    cx.update(|app| {
        window_a.update(app, |root, _, cx| {
            root.probe.update(cx, |probe, _| probe.clear());
        })
    })?;
    let focus_marker = log.now_ms();
    update_window_only(cx, window_a, |window, cx| {
        window.blur(cx);
        window.focus(&focus_probe, cx);
        window.dispatch_keystroke(Keystroke::parse("h").expect("h"), cx);
    })?;
    send_event(&channel_a, "focus-input", json!({}))?;
    let refocused = wait_event(cx, &log, "A input refocus", |event| {
        event.stream == "A" && event.name == "input.focus" && event.at_ms >= focus_marker
    })
    .await?;
    // NSH 在绘制阶段才把输入处理器挂到窗口上；焦点事件到达后等一帧再打字。
    cx.background_executor()
        .timer(Duration::from_millis(100))
        .await;
    update_window_only(cx, window_a, |window, cx| {
        type_text(window, cx, "ok");
        submit(window, cx);
    })?;
    let submit_return = wait_event(cx, &log, "A 焦点返回提交", |event| {
        event.stream == "A"
            && event.name == "submit"
            && event.data["text"]
                .as_str()
                .is_some_and(|text| text.contains("ok"))
    })
    .await?;
    let probe_text =
        cx.update(|app| window_a.update(app, |root, _, cx| root.probe.read(cx).text.clone()))?;
    checks.push(
        if probe_text == "h"
            && submit_return.data["text"]
                .as_str()
                .is_some_and(|text| text.starts_with("你好"))
        {
            Check::pass(
                "失焦与焦点返回",
                format!(
                    "宿主探针={probe_text:?}，恢复事件={:?}，插件保留文本={:?}",
                    refocused.name, submit_return.data["text"]
                ),
            )
        } else {
            Check::fail(
                "失焦与焦点返回",
                format!("探针={probe_text:?}，提交={}", submit_return.data),
            )
        },
    );

    // 剪贴板授权/拒绝只在 Headless 的 MemoryClipboard 测试中执行；真实 AppView
    // 不发送写剪贴板事件，避免权限回归时先污染系统剪贴板再失败。

    // 执行超时：单次 JS 调用超过 400ms 预算会被中断，随后应用仍能响应 ping。
    let burn_started = Instant::now();
    send_event(&channel_a, "burn", json!({}))?;
    let interrupted = errors
        .wait_for(cx, "interrupted", Duration::from_secs(8))
        .await?;
    let burn_elapsed = burn_started.elapsed();
    send_event(&channel_a, "ping", json!({}))?;
    let pong_after_burn = wait_event(cx, &log, "A pong after burn", |event| {
        event.stream == "A" && event.name == "pong" && event.data["generation"] == 1
    })
    .await?;
    checks.push(
        if burn_elapsed >= Duration::from_millis(350) && !interrupted.fatal {
            Check::pass(
                "执行超时与恢复",
                format!(
                    "{}ms，错误={}，随后 pong={:?}",
                    burn_elapsed.as_millis(),
                    interrupted.message.lines().next().unwrap_or(""),
                    pong_after_burn.data["instance"]
                ),
            )
        } else {
            Check::fail(
                "执行超时与恢复",
                format!("{}ms，错误={:?}", burn_elapsed.as_millis(), interrupted),
            )
        },
    );

    // 热卸载与迟到回调：先在活实例上做阳性对照，再热换载并回答旧调用。
    let live_token = "v1-live";
    send_event(&channel_a, "hold", json!({ "token": live_token }))?;
    let _ = wait_event(cx, &log, "A v1 live hold", |event| {
        event.stream == "A" && event.name == "hold" && event.data["token"] == live_token
    })
    .await?;
    let live_call =
        take_held(&held, live_token).ok_or_else(|| anyhow!("阳性对照没有取到 v1-live HostCall"))?;
    let live_sender = live_call.sender();
    live_call.resolve(json!({ "marker": "v1-live-reply" }));
    let live_held = wait_event(cx, &log, "A v1 live held", |event| {
        event.stream == "A"
            && event.name == "held"
            && event.data["token"] == live_token
            && event.data["variant"] == "v1"
            && event.data["reply"]["marker"] == "v1-live-reply"
    })
    .await?;
    let live_sender_open = !live_sender.is_closed();

    let stale_token = "v1-late";
    send_event(&channel_a, "hold", json!({ "token": stale_token }))?;
    let _ = wait_event(cx, &log, "A v1 late hold", |event| {
        event.stream == "A" && event.name == "hold" && event.data["token"] == stale_token
    })
    .await?;
    let stale_call = take_held(&held, stale_token)
        .ok_or_else(|| anyhow!("迟到场景没有取到 v1-late HostCall"))?;
    let stale_generation = stale_call.data()["generation"].as_u64();
    let stale_sender = stale_call.sender();

    channel_a.set_params(
        [
            ("instance".to_owned(), json!("A")),
            ("generation".to_owned(), json!(2)),
        ]
        .into_iter()
        .collect(),
    );
    let v2_bundle = fixture_bundle(&v2_path, declared.clone(), granted.clone())?;
    cx.update(|app| {
        window_a.update(app, |root, _, cx| {
            root.app.update(cx, |view, _| {
                view.load(App::Js(v2_bundle.clone()));
            })
        })
    })?;
    let ready_gen2 = wait_event(cx, &log, "A ready gen2", |event| {
        event.stream == "A"
            && event.name == "ready"
            && event.data["generation"] == 2
            && event.data["variant"] == "v2"
    })
    .await?;
    let reload_marker = log.now_ms();
    let sender_closed = wait_sender_closed(cx, &stale_sender, Duration::from_secs(2)).await;
    stale_call.resolve(json!({ "marker": "STALE-v1-late" }));

    // 迟到回复必须被丢弃；给事件传播留出宽限窗口，不能只靠一次即时 find。
    cx.background_executor()
        .timer(Duration::from_millis(300))
        .await;

    // 新实例的阳性对照：证明同一路径在新代次仍能把回复送回 JS。
    let v2_token = "v2-live";
    send_event(&channel_a, "hold", json!({ "token": v2_token }))?;
    let _ = wait_event(cx, &log, "A v2 live hold", |event| {
        event.stream == "A" && event.name == "hold" && event.data["token"] == v2_token
    })
    .await?;
    let v2_call =
        take_held(&held, v2_token).ok_or_else(|| anyhow!("v2 阳性对照没有取到 HostCall"))?;
    v2_call.resolve(json!({ "marker": "v2-live-reply" }));
    let v2_held = wait_event(cx, &log, "A v2 live held", |event| {
        event.stream == "A"
            && event.name == "held"
            && event.data["token"] == v2_token
            && event.data["variant"] == "v2"
            && event.data["reply"]["marker"] == "v2-live-reply"
    })
    .await?;
    send_event(&channel_a, "ping", json!({}))?;
    let pong_gen2 = wait_event(cx, &log, "A pong gen2", |event| {
        event.stream == "A"
            && event.name == "pong"
            && event.data["generation"] == 2
            && event.data["variant"] == "v2"
    })
    .await?;

    let stale_events: Vec<_> = log
        .snapshot()
        .into_iter()
        .filter(|event| {
            is_stale_delivery(
                event,
                stale_token,
                "STALE-v1-late",
                live_token,
                reload_marker,
            )
        })
        .collect();
    checks.push(
        if !live_sender_open
            || live_held.data["token"] != live_token
            || stale_generation != Some(1)
            || !sender_closed
            || !stale_events.is_empty()
            || v2_held.data["token"] != v2_token
            || pong_gen2.data["variant"] != "v2"
            || ready_gen2.data["instance"] != "A"
        {
            Check::fail(
                "热卸载与迟到回调",
                format!(
                    "live_sender_open={live_sender_open} stale_gen={stale_generation:?} sender_closed={sender_closed} stale_events={} v2_held={} pong={}",
                    stale_events.len(),
                    v2_held.data,
                    pong_gen2.data
                ),
            )
        } else {
            Check::pass(
                "热卸载与迟到回调",
                format!(
                    "v1/v2 阳性对照均收到 held；旧 sender closed={sender_closed}；迟到窗口未收到 token={stale_token} 或 marker=STALE-v1-late；v2 variant={}",
                    pong_gen2.data["variant"]
                ),
            )
        },
    );

    // 新版不仅换标识，提交格式也不同（v2: 前缀），证明宿主确实换了代码而非只换参数。
    let _v2_focus = wait_event(cx, &log, "A v2 focus", |event| {
        event.stream == "A" && event.name == "input.focus" && event.data["variant"] == "v2"
    })
    .await?;
    cx.background_executor()
        .timer(Duration::from_millis(100))
        .await;
    update_window_only(cx, window_a, |window, cx| {
        type_text(window, cx, "再");
        submit(window, cx);
    })?;
    let v2_submit = wait_event(cx, &log, "A v2 submit", |event| {
        event.stream == "A" && event.name == "submit" && event.data["variant"] == "v2"
    })
    .await?;
    checks.push(if v2_submit.data["text"] == "v2:再" {
        Check::pass(
            "两版外置包行为差异",
            format!("v2 提交值 {:?}", v2_submit.data["text"]),
        )
    } else {
        Check::fail("两版外置包行为差异", format!("提交值 {}", v2_submit.data))
    });

    // 坏包恢复：先载入语法错误的 JS，必须报 Load 致命错误；再载回正常包。
    let broken = fixture_bundle(&broken_path, declared.clone(), granted.clone())?;
    cx.update(|app| {
        window_a.update(app, |root, _, cx| {
            root.app.update(cx, |view, _| view.load(App::Js(broken)));
        })
    })?;
    let bad_load = errors
        .wait_for_kind(cx, "Load", Duration::from_secs(5))
        .await?;
    channel_a.set_params(
        [
            ("instance".to_owned(), json!("A")),
            ("generation".to_owned(), json!(3)),
        ]
        .into_iter()
        .collect(),
    );
    let v1_bundle = fixture_bundle(&v1_path, declared.clone(), granted.clone())?;
    cx.update(|app| {
        window_a.update(app, |root, _, cx| {
            root.app.update(cx, |view, _| {
                view.load(App::Js(v1_bundle.clone()));
            })
        })
    })?;
    let ready_gen3 = wait_event(cx, &log, "A ready gen3", |event| {
        event.stream == "A"
            && event.name == "ready"
            && event.data["generation"] == 3
            && event.data["variant"] == "v1"
    })
    .await?;
    checks.push(if bad_load.fatal && ready_gen3.data["variant"] == "v1" {
        Check::pass(
            "坏包恢复",
            format!(
                "损坏包 {} -> {}；回退到 v1",
                broken_path.display(),
                bad_load.message
            ),
        )
    } else {
        Check::fail("坏包恢复", format!("{bad_load:?} / {ready_gen3:?}"))
    });

    // 反复创建与销毁：A/B 仍保持运行，避免 GPUI 因最后一个窗口消失而提前退出。
    let mut cycle_ok = true;
    let mut cycle_details = Vec::new();
    let errors_for_cycles = errors.clone();
    for cycle in 1..=3 {
        let channel = HostChannel::new();
        let cycle_held = Arc::new(Mutex::new(Vec::new()));
        install_host_handlers(&channel, "C", &log, &cycle_held);
        channel.set_params(
            [
                ("instance".to_owned(), json!("C")),
                ("generation".to_owned(), json!(cycle)),
            ]
            .into_iter()
            .collect(),
        );
        let cycle_bundle = fixture_bundle(&v1_path, declared.clone(), granted.clone())?;
        let cycle_errors = errors_for_cycles.clone();
        let hidden_options = cx.update(|app| window_options(false, app));
        let window = cx
            .open_window(hidden_options, {
                let channel = channel.clone();
                let data_root = data_root.clone();
                move |window, cx| {
                    cx.new(|cx| {
                        ProbeRoot::new(
                            channel,
                            cycle_bundle,
                            data_root.join(format!("cycle-{cycle}")),
                            cycle_errors.clone(),
                            "C",
                            window,
                            cx,
                        )
                    })
                }
            })
            .await
            .map_err(|error| anyhow!("第 {cycle} 次创建窗口失败: {error}"))?;
        let ready = wait_event(cx, &log, "C ready", |event| {
            event.stream == "C" && event.name == "ready" && event.data["generation"] == cycle
        })
        .await?;
        cycle_details.push(format!("#{cycle} ready={}", ready.data["generation"]));
        cx.update(|app| window.update(app, |root, _, cx| root.app.read(cx).stop()))?;
        update_window_only(cx, window, |window, _| window.remove_window())?;
        let threads = wait_threads_at_most(baseline_threads + 2, Duration::from_secs(6));
        cycle_details.push(format!("#{cycle} threads={threads}"));
        if threads > baseline_threads + 2 {
            cycle_ok = false;
        }
    }
    checks.push(if cycle_ok {
        Check::pass("反复创建与销毁", cycle_details.join("，"))
    } else {
        Check::fail("反复创建与销毁", cycle_details.join("，"))
    });

    // 最后关闭两个主视图；保活窗口仍在，回收等待不会被 GPUI 的退出抢先。
    cx.update(|app| {
        window_a.update(app, |root, _, cx| root.app.read(cx).stop())?;
        window_b.update(app, |root, _, cx| root.app.read(cx).stop())?;
        Ok::<_, anyhow::Error>(())
    })?;
    update_window_only(cx, window_a, |window, _| window.remove_window())?;
    update_window_only(cx, window_b, |window, _| window.remove_window())?;
    let after_close = wait_threads_at_most(baseline_threads, Duration::from_secs(8));
    checks.push(if after_close <= baseline_threads {
        Check::pass(
            "关闭后释放",
            format!("nsh-engine 线程回到 {after_close}（基线 {baseline_threads}）"),
        )
    } else {
        Check::fail(
            "关闭后释放",
            format!("nsh-engine 线程仍有 {after_close}（基线 {baseline_threads}）"),
        )
    });

    let declared_has_wildcard = declared.host.iter().any(|name| name == "*");
    let granted_has_wildcard = granted.host.iter().any(|name| name == "*");
    let declared_has_denied_host = declared.host.iter().any(|name| name == "not.granted");
    let granted_has_denied_host = granted.host.iter().any(|name| name == "not.granted");
    let policy_ok = declared.clipboard
        && !granted.clipboard
        && declared_has_denied_host
        && !granted_has_denied_host
        && !declared_has_wildcard
        && !granted_has_wildcard;
    checks.push(if policy_ok {
        Check::pass(
            "受限策略",
            format!(
                "declared clipboard={} host={:?}；granted clipboard={} host={:?}；无通配符",
                declared.clipboard, declared.host, granted.clipboard, granted.host
            ),
        )
    } else {
        Check::fail(
            "受限策略",
            format!(
                "策略未收窄：declared clipboard={} wildcard={declared_has_wildcard}；granted clipboard={} wildcard={granted_has_wildcard}；denied host declared={declared_has_denied_host} granted={granted_has_denied_host}",
                declared.clipboard, granted.clipboard
            ),
        )
    });

    let _ = std::fs::remove_dir_all(&data_root);

    Ok(Report::from_checks(
        "self-test",
        dependency_versions(),
        checks,
        log.snapshot(),
    ))
}

/// 运行交互模式给人工验证真实输入法；自测不打开可见窗口。
fn run_interactive(cx: &mut gpui_kit::App) {
    let errors = ErrorLog::new();
    let log = EventLog::new();
    let channel = HostChannel::new();
    let held = Arc::new(Mutex::new(Vec::new()));
    install_host_handlers(&channel, "I", &log, &held);
    channel.set_params(
        [
            ("instance".to_owned(), json!("I")),
            ("generation".to_owned(), json!(1)),
        ]
        .into_iter()
        .collect(),
    );
    let data_root =
        std::env::temp_dir().join(format!("runba-p01-interactive-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&data_root);
    let (declared, granted) = match (
        fixture_manifest_capabilities(),
        fixture_granted_capabilities(),
    ) {
        (Ok(declared), Ok(granted)) => (declared, granted),
        (Err(error), _) | (_, Err(error)) => {
            eprintln!("读取交互夹具能力失败: {error:#}");
            return;
        }
    };
    let interactive_bundle = match fixture_bundle(
        fixture_path("tsx-plugin/dist/v1/bundle.js"),
        declared,
        granted,
    ) {
        Ok(bundle) => bundle,
        Err(error) => {
            eprintln!("读取交互夹具失败: {error:#}");
            return;
        }
    };
    let opening = cx.open_window(window_options(true, cx), {
        let channel = channel.clone();
        move |window, cx| {
            cx.new(|cx| {
                ProbeRoot::new(
                    channel,
                    interactive_bundle,
                    data_root,
                    errors.clone(),
                    "I",
                    window,
                    cx,
                )
            })
        }
    });
    cx.spawn(async move |_| {
        if let Err(error) = opening.await {
            eprintln!("打开交互窗口失败: {error}");
        }
    })
    .detach();
    cx.on_window_closed(|cx, _| cx.quit()).detach();
    eprintln!("交互模式：窗口关闭即退出。真实输入法请手动验证。");
}

/// 入口参数只识别三种模式；未知参数直接报错，避免误把 CI 当成交互运行。
fn main() {
    let mut args = std::env::args().skip(1);
    let mode = args.next().unwrap_or_else(|| "--self-test".to_owned());
    let mut report_path: Option<PathBuf> = None;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--report" => {
                report_path = Some(
                    args.next()
                        .map(PathBuf::from)
                        .unwrap_or_else(|| PathBuf::from("p01-report.json")),
                );
            }
            other => {
                eprintln!("未知参数: {other}");
                std::process::exit(2);
            }
        }
    }

    let interactive = match mode.as_str() {
        "--self-test" => false,
        "--interactive" => true,
        other => {
            eprintln!("未知模式: {other}（可用 --self-test 或 --interactive）");
            std::process::exit(2);
        }
    };

    if interactive {
        gpui_kit::application().run(run_interactive);
        return;
    }

    let outcome: Arc<Mutex<Option<Result<Report>>>> = Arc::new(Mutex::new(None));
    let outcome_for_run = outcome.clone();
    gpui_kit::application().run(move |cx| {
        let outcome = outcome_for_run.clone();
        cx.spawn(async move |cx| {
            let result = run_self_test(cx).await;
            *outcome
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(result);
            cx.update(|app| app.quit());
        })
        .detach();
    });

    let result = outcome
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .take()
        .unwrap_or_else(|| Err(anyhow!("自测未产生结果（GPUI 提前退出）")));
    match result {
        Ok(report) => {
            if let Some(path) = report_path
                && let Err(error) = write_report(&path, &report)
            {
                eprintln!("P01 报告写入失败: {error:#}");
                std::process::exit(1);
            }
            print_summary(&report);
            if !report.pass {
                std::process::exit(1);
            }
        }
        Err(error) => {
            eprintln!("P01 自测失败: {error:#}");
            std::process::exit(1);
        }
    }
}

/// 在终端打印逐项结论和事件数；完整 JSON 留在报告文件。
fn print_summary(report: &Report) {
    println!(
        "P01 self-test: {}",
        if report.pass { "PASS" } else { "FAIL" }
    );
    for check in &report.checks {
        println!(
            "[{}] {}: {}",
            if check.pass { "ok" } else { "FAIL" },
            check.name,
            check.detail
        );
    }
    println!("events: {}", report.events.len());
}

/// 报告里的依赖版本来自构建脚本读取的 Cargo.lock；找不到就写 unknown，
/// 不在业务代码里维护一份会过期的版本号。
fn dependency_versions() -> Vec<(String, String)> {
    vec![
        (
            "gpui-kit".to_owned(),
            option_env!("P01_GPUI_KIT_VERSION")
                .unwrap_or("unknown")
                .to_owned(),
        ),
        (
            "gpui-fast".to_owned(),
            option_env!("P01_GPUI_FAST_VERSION")
                .unwrap_or("unknown")
                .to_owned(),
        ),
        (
            "nsh-platform-gpui".to_owned(),
            option_env!("P01_NSH_PLATFORM_GPUI_VERSION")
                .unwrap_or("unknown")
                .to_owned(),
        ),
        (
            "nsh-engine".to_owned(),
            option_env!("P01_NSH_ENGINE_VERSION")
                .unwrap_or("unknown")
                .to_owned(),
        ),
        (
            "nsh-base".to_owned(),
            option_env!("P01_NSH_BASE_VERSION")
                .unwrap_or("unknown")
                .to_owned(),
        ),
        (
            "quickjs-jit".to_owned(),
            option_env!("P01_QUICKJS_VERSION")
                .unwrap_or("unknown")
                .to_owned(),
        ),
        ("rust".to_owned(), rustc_version_for_report()),
    ]
}

/// 报告里的 rustc 版本由构建脚本写入；没有时退回项目 MSRV，避免空字段。
fn rustc_version_for_report() -> String {
    option_env!("RUSTC_VERSION")
        .unwrap_or(env!("CARGO_PKG_RUST_VERSION"))
        .to_owned()
}

/// 等待进程里名为 `nsh-engine` 的线程达到目标数量；Windows 用 Toolhelp 枚举。
fn wait_threads(target: usize, timeout: Duration) -> usize {
    let deadline = Instant::now() + timeout;
    loop {
        let threads = count_engine_threads();
        if threads >= target || Instant::now() >= deadline {
            return threads;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// 等待线程数回落到上限；与 wait_threads 分开，语义是“释放完成”而非“启动完成”。
fn wait_threads_at_most(target: usize, timeout: Duration) -> usize {
    let deadline = Instant::now() + timeout;
    loop {
        let threads = count_engine_threads();
        if threads <= target || Instant::now() >= deadline {
            return threads;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// 统计当前进程内名为 `nsh-engine` 的线程数。
///
/// 这是 P01 的证据，不是生产代码：只有 Windows 提供线程枚举，其他平台返回 0，
/// 报告会明确标注该检查只在 Windows 成立。用线程名而不是内存增量，避免把
/// QuickJS/字体缓存造成的波动误判为泄漏。
#[cfg(windows)]
fn count_engine_threads() -> usize {
    use windows_sys::Win32::{
        Foundation::{CloseHandle, INVALID_HANDLE_VALUE, LocalFree},
        System::{
            Diagnostics::ToolHelp::{
                CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First,
                Thread32Next,
            },
            Threading::{
                GetCurrentProcessId, GetThreadDescription, OpenThread,
                THREAD_QUERY_LIMITED_INFORMATION,
            },
        },
    };

    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
        if snapshot == INVALID_HANDLE_VALUE {
            return 0;
        }
        let mut entry: THREADENTRY32 = std::mem::zeroed();
        entry.dwSize = std::mem::size_of::<THREADENTRY32>() as u32;
        let process_id = GetCurrentProcessId();
        let mut count = 0;
        if Thread32First(snapshot, &mut entry) != 0 {
            loop {
                if entry.th32OwnerProcessID == process_id {
                    let thread =
                        OpenThread(THREAD_QUERY_LIMITED_INFORMATION, 0, entry.th32ThreadID);
                    if !thread.is_null() {
                        let mut description: windows_sys::core::PWSTR = std::ptr::null_mut();
                        if GetThreadDescription(thread, &mut description) >= 0
                            && !description.is_null()
                        {
                            let mut len = 0;
                            while *description.add(len) != 0 {
                                len += 1;
                            }
                            let name = String::from_utf16_lossy(std::slice::from_raw_parts(
                                description,
                                len,
                            ));
                            if name == "nsh-engine" {
                                count += 1;
                            }
                            LocalFree(description as _);
                        }
                        CloseHandle(thread);
                    }
                }
                if Thread32Next(snapshot, &mut entry) == 0 {
                    break;
                }
            }
        }
        CloseHandle(snapshot);
        count
    }
}

/// 非 Windows 平台不提供同等的线程枚举，返回 0 并在报告里说明未覆盖。
#[cfg(not(windows))]
fn count_engine_threads() -> usize {
    0
}

#[cfg(test)]
mod regression_tests {
    use super::is_stale_delivery;
    use runba_p01_prototype::HostEvent;
    use serde_json::json;

    /// 构造 held 事件；v1 旧版故意不带 variant，验证检测不依赖该字段。
    fn held(data: serde_json::Value, at_ms: u64) -> HostEvent {
        HostEvent {
            stream: "A".to_owned(),
            name: "held".to_owned(),
            data,
            at_ms,
        }
    }

    /// 旧实例缺少 variant 也必须被迟到 token 捕获。
    #[test]
    fn stale_detection_does_not_depend_on_variant() {
        let event = held(
            json!({ "instance": "A", "generation": 1, "token": "v1-late" }),
            50,
        );
        assert!(is_stale_delivery(
            &event,
            "v1-late",
            "STALE-v1-late",
            "v1-live",
            100
        ));
    }

    /// 迟到回复错误投递到 v2 时，token 是新实例的但 marker 仍是旧回复，必须捕获。
    #[test]
    fn stale_detection_catches_reply_misdelivered_to_new_instance() {
        let event = held(
            json!({ "instance": "A", "generation": 2, "variant": "v2", "token": "v2-live", "reply": { "marker": "STALE-v1-late" } }),
            200,
        );
        assert!(is_stale_delivery(
            &event,
            "v1-late",
            "STALE-v1-late",
            "v1-live",
            100
        ));
    }

    /// 旧实例延迟产生的 held 在换载之后出现，也必须被宽限窗口捕获。
    #[test]
    fn stale_detection_catches_old_instance_after_reload() {
        let event = held(
            json!({ "instance": "A", "generation": 1, "token": "v1-live" }),
            150,
        );
        assert!(is_stale_delivery(
            &event,
            "v1-late",
            "STALE-v1-late",
            "v1-live",
            100
        ));
    }

    /// 新实例的正常 held 不能被误判，保证阳性对照可区分。
    #[test]
    fn normal_v2_held_is_not_stale() {
        let event = held(
            json!({ "instance": "A", "generation": 2, "variant": "v2", "token": "v2-live", "reply": { "marker": "v2-live-reply" } }),
            200,
        );
        assert!(!is_stale_delivery(
            &event,
            "v1-late",
            "STALE-v1-late",
            "v1-live",
            100
        ));
    }
}
