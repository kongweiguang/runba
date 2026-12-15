// @author kongweiguang
//!  standalone GPUI 原生启动器演示窗口（P09 验收用，不属于正式桌面宿主）。
//!
//! 用法示例：
//! `cargo run -p runba-launcher-view --bin runba-launcher-demo -- --theme dark --scenario home --width 800`
//!
//! 演示使用 `sample` 模块的原型样例与 P03 契约 `k` 搜索样本，并打印视图发出的每个事件；
//! 不启动真实应用、不读取或写入系统剪贴板、不访问网络。真实索引与执行由 P10 通过
//! `LauncherView` 的公开方法和 `LauncherEvent` 接入（见 `adapter` 与 `docs/P09.md`）。

use std::cell::RefCell;
use std::rc::Rc;

use gpui_kit::{App, AppContext as _, AsyncApp, Bounds, Entity, Subscription, px, size};
use runba_launcher_view::controller::{GroupKind, LauncherOptions};
use runba_launcher_view::model::{LauncherContext, LauncherEvent};
use runba_launcher_view::sample::{
    BROKEN_ITEM_ID, BROKEN_REASON, sample_context_matches, sample_data, sample_first_run_data,
    sample_search,
};
use runba_launcher_view::theme::ThemeKind;
use runba_launcher_view::view::LauncherView;

/// 演示支持的初始场景。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Scenario {
    Home,
    First,
    Search,
    Expanded,
    Empty,
    Context,
    Error,
    Menu,
    ActionMenu,
    Instant,
}

impl Scenario {
    /// 解析场景名；未知值返回可用列表，避免静默落到错误场景。
    fn parse(value: &str) -> Result<Self, String> {
        match value {
            "home" => Ok(Self::Home),
            "first" => Ok(Self::First),
            "search" => Ok(Self::Search),
            "expanded" => Ok(Self::Expanded),
            "empty" => Ok(Self::Empty),
            "context" => Ok(Self::Context),
            "error" => Ok(Self::Error),
            "menu" => Ok(Self::Menu),
            "action-menu" => Ok(Self::ActionMenu),
            "instant" => Ok(Self::Instant),
            other => Err(format!(
                "未知场景 `{other}`；可用：home、first、search、expanded、empty、context、error、menu、action-menu、instant"
            )),
        }
    }
}

/// 演示启动参数。
#[derive(Clone, Copy, Debug)]
struct DemoArgs {
    theme: ThemeKind,
    scenario: Scenario,
    width: f32,
}

/// 解析命令行参数；`--help` 打印用法后退出。
fn parse_args() -> Result<DemoArgs, String> {
    let mut args = DemoArgs {
        theme: ThemeKind::Dark,
        scenario: Scenario::Home,
        width: 800.0,
    };
    let mut iter = std::env::args().skip(1);
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--theme" => {
                let value = iter.next().ok_or("--theme 需要 dark 或 light")?;
                args.theme = match value.as_str() {
                    "dark" => ThemeKind::Dark,
                    "light" => ThemeKind::Light,
                    other => return Err(format!("未知主题 `{other}`；可用：dark、light")),
                };
            }
            "--scenario" => {
                let value = iter.next().ok_or("--scenario 需要场景名")?;
                args.scenario = Scenario::parse(&value)?;
            }
            "--width" => {
                let value = iter.next().ok_or("--width 需要 800 或 680")?;
                args.width = match value.as_str() {
                    "800" => 800.0,
                    "680" => 680.0,
                    other => return Err(format!("未知宽度 `{other}`；可用：800、680")),
                };
            }
            "--help" | "-h" => {
                println!(
                    "用法: runba-launcher-demo [--theme dark|light] [--scenario home|first|search|expanded|empty|context|error|menu|action-menu|instant] [--width 800|680]"
                );
                std::process::exit(0);
            }
            other => return Err(format!("未知参数：{other}")),
        }
    }
    Ok(args)
}

/// 演示宿主：订阅视图事件并以样例数据应答，真实宿主应替换为 P10 的启动器服务。
fn install_demo_host(cx: &mut App, view: &Entity<LauncherView>) -> Subscription {
    cx.subscribe(view, move |view, event: &LauncherEvent, cx| {
        match event {
            LauncherEvent::QueryChanged { query } => {
                let trimmed = query.trim();
                if !trimmed.is_empty() {
                    let outcome = sample_search(trimmed);
                    view.update(cx, |view, cx| {
                        view.set_search_outcome(outcome, cx);
                    });
                }
            }
            LauncherEvent::ContextChanged {
                context: Some(context),
            } => {
                let matches = sample_context_matches(context);
                view.update(cx, |view, cx| {
                    view.set_context_matches(matches, cx);
                });
                println!(
                    "[demo] 上下文：{}（{}）",
                    context.kind.label(),
                    context.label
                );
            }
            LauncherEvent::ContextChanged { context: None } => {
                println!("[demo] 已移除上下文");
            }
            LauncherEvent::Execute { item } => {
                if item.id == BROKEN_ITEM_ID {
                    let id = item.id.clone();
                    view.update(cx, |view, cx| {
                        view.show_launch_error(id, BROKEN_REASON, cx);
                    });
                    println!("[demo] 启动失败（样例）：{}", item.title);
                } else {
                    let executed_id = item.id.clone();
                    let mut data = view.read(cx).controller().data().clone();
                    if let Some(position) =
                        data.recent.iter().position(|entry| entry.id == executed_id)
                    {
                        let entry = data.recent.remove(position);
                        data.recent.insert(0, entry);
                    }
                    view.update(cx, |view, cx| {
                        view.clear_launch_error(cx);
                        view.set_data(data, cx);
                    });
                    println!(
                        "[demo] 执行：{}（{}），已移到最近使用首位",
                        item.title, item.id
                    );
                }
            }
            LauncherEvent::ExecuteInstant {
                expression,
                result,
                open,
            } => {
                println!(
                    "[demo] 即时结果：{expression} = {result} → 打开 {}（{}）",
                    open.title, open.id
                );
            }
            LauncherEvent::CopyText { text, label } => {
                println!("[demo] {label}（未写系统剪贴板，仅打印事件内容）：{text}");
            }
            LauncherEvent::PinChanged { item, pinned } => {
                println!(
                    "[demo] {}：{}",
                    if *pinned {
                        "已固定"
                    } else {
                        "已取消固定"
                    },
                    item.title
                );
            }
            LauncherEvent::SetAlias { item_id, alias } => {
                println!("[demo] 设置别名：{item_id} -> {alias:?}");
            }
            LauncherEvent::ReorderPinned { ordered_ids } => {
                println!("[demo] 固定项重排：{ordered_ids:?}");
            }
            LauncherEvent::RemoveRecent { item_id } => {
                println!("[demo] 已从最近使用移除：{item_id}");
            }
            LauncherEvent::Reveal { item_id } => println!("[demo] 定位请求：{item_id}"),
            LauncherEvent::ShortcutRequested { item_id } => {
                println!("[demo] 独立快捷键设置入口（设置面板待 P21）：{item_id}")
            }
            LauncherEvent::RetryLaunch { item_id } => {
                if item_id == BROKEN_ITEM_ID {
                    let id = item_id.clone();
                    view.update(cx, |view, cx| {
                        view.show_launch_error(id, BROKEN_REASON, cx);
                    });
                }
                println!("[demo] 重试启动：{item_id}（样例仍失败）");
            }
            LauncherEvent::RescanRequested { failed_item_id } => {
                let mut data = view.read(cx).controller().data().clone();
                if let Some(failed) = failed_item_id {
                    data.recent.retain(|entry| &entry.id != failed);
                    data.pinned.retain(|entry| &entry.id != failed);
                }
                view.update(cx, |view, cx| {
                    view.clear_launch_error(cx);
                    view.set_data(data, cx);
                });
                println!("[demo] 已重新扫描并移除失效入口：{failed_item_id:?}");
            }
            LauncherEvent::Diagnose { item_id } => {
                println!("[demo] 诊断快照（演示）：item={item_id:?}，未读取系统日志或剪贴板");
            }
            LauncherEvent::OpenPluginCenter { query } => {
                println!("[demo] 打开插件中心请求：query={query:?}（插件中心由 P16 提供）");
            }
            LauncherEvent::OpenSettings => {
                println!("[demo] 打开设置请求（设置窗口由 P21 提供）");
            }
            LauncherEvent::CheckUpdates => {
                println!("[demo] 检查更新请求（更新流程由 P24 提供）");
            }
            LauncherEvent::PasteRequested { .. } => {
                // 不读系统剪贴板：演示改用固定样例文本经公开 API 进入可移除上下文标签。
                println!("[demo] 收到粘贴请求；演示不读系统剪贴板，改用样例文本上下文");
                view.update(cx, |view, cx| {
                    view.set_context(
                        LauncherContext::from_text("本次迭代先冻结命令契约，再接入搜索索引。"),
                        cx,
                    );
                });
            }
            LauncherEvent::PanelBackRequested => {}
            LauncherEvent::WindowFocusLost => {
                println!("[demo] 窗口失焦（演示不自动隐藏，由真实宿主决定）");
            }
            LauncherEvent::WindowPinChanged { pinned } => {
                println!("[demo] 主窗口固定态：{pinned}");
            }
            LauncherEvent::PanelDetachRequested => {
                println!("[demo] 请求独立打开面板（演示无真实面板宿主）");
            }
            LauncherEvent::PanelPinChanged { pinned } => {
                println!("[demo] 面板固定态：{pinned}");
            }
            LauncherEvent::PanelDetachChoice { proceed } => {
                println!("[demo] 分离提示选择：proceed={proceed}");
            }
            LauncherEvent::HideRequested => {
                println!("[demo] 隐藏窗口请求（演示退出）");
                cx.quit();
            }
            LauncherEvent::QuitRequested => {
                println!("[demo] 退出 Runba 请求（演示退出）");
                cx.quit();
            }
        }
    })
}

/// 在窗口打开后应用命令行指定的初始场景（与用户手动操作走同一公开 API 与事件路径）。
async fn apply_scenario(cx: &mut AsyncApp, view: Entity<LauncherView>, scenario: Scenario) {
    cx.background_executor()
        .timer(std::time::Duration::from_millis(60))
        .await;
    match scenario {
        Scenario::Home => {}
        Scenario::First => {
            view.update(cx, |view, cx| view.set_data(sample_first_run_data(), cx));
        }
        Scenario::Search => {
            view.update(cx, |view, cx| {
                view.set_query_text("k", cx);
            });
        }
        Scenario::Expanded => {
            view.update(cx, |view, cx| {
                view.toggle_group(GroupKind::Recent, cx);
            });
        }
        Scenario::Empty => {
            view.update(cx, |view, cx| {
                view.set_query_text("zzzz", cx);
            });
        }
        Scenario::Context => {
            view.update(cx, |view, cx| {
                view.set_context(
                    LauncherContext::from_text("本次迭代先冻结命令契约，再接入搜索索引。"),
                    cx,
                );
            });
        }
        Scenario::Error => {
            view.update(cx, |view, cx| {
                view.show_launch_error(BROKEN_ITEM_ID, BROKEN_REASON, cx);
            });
        }
        Scenario::Menu => {
            view.update(cx, |view, cx| view.open_brand_menu(cx));
        }
        Scenario::ActionMenu => {
            view.update(cx, |view, cx| {
                view.open_selected_item_menu(cx);
            });
        }
        Scenario::Instant => {
            view.update(cx, |view, cx| {
                view.set_query_text("123*456", cx);
            });
        }
    }
}

/// 打开演示窗口并安装宿主事件应答，窗口关闭即退出。
fn run_demo(args: DemoArgs) {
    gpui_kit::application().run(move |cx: &mut App| {
        let options = LauncherOptions {
            theme: args.theme,
            width: args.width,
            ..Default::default()
        };
        let view = cx.new(|cx| LauncherView::new(sample_data(), options, cx));
        let subscription = install_demo_host(cx, &view);
        let bounds = Bounds::centered(None, size(px(args.width), px(440.0)), cx);
        let opening = cx.open_window(
            runba_launcher_view::window::launcher_window_options(bounds, true, true, false),
            {
                let view = view.clone();
                move |window, cx| {
                    view.update(cx, |view, cx| view.attach_window(window, cx));
                    view
                }
            },
        );
        let keep_alive: Rc<RefCell<Option<Subscription>>> = Rc::new(RefCell::new(Some(subscription)));
        cx.spawn(async move |cx: &mut AsyncApp| {
            let _keep = keep_alive;
            match opening.await {
                Ok(window) => {
                    apply_scenario(cx, view.clone(), args.scenario).await;
                    let _ = window;
                }
                Err(error) => {
                    eprintln!("打开演示窗口失败：{error}");
                    cx.update(|app| app.quit());
                }
            }
        })
        .detach();
        cx.on_window_closed(|cx, _| cx.quit()).detach();
        println!(
            "[demo] Runba 启动器演示：theme={:?} scenario={:?} width={}；Esc 逐层返回/隐藏，关闭窗口退出。",
            args.theme, args.scenario, args.width
        );
    });
}

/// 入口：解析参数后在真实 GPUI 窗口中运行演示。
fn main() {
    let args = match parse_args() {
        Ok(args) => args,
        Err(error) => {
            eprintln!("参数错误：{error}");
            std::process::exit(2);
        }
    };
    run_demo(args);
}
