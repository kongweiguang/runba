// @author kongweiguang
//! 隔离宿主测试通道中的剪贴板授权与拒绝。
//!
//! 这里不经过 GPUI 窗口，也不触碰系统剪贴板：`Headless` 用 NSH 自己的测试文本引擎，
//! `EngineConfig::clipboard` 注入 `MemoryClipboard`，事件只经过本次测试创建的
//! `HostChannel`。因此允许路径会真实写入内存后端，拒绝路径会在到达后端前失败。
//!
//! 运行：`cargo test -p runba-p01-prototype --test clipboard_isolated -- --nocapture`

use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use anyhow::{Result, anyhow, bail};
use nsh_core::clipboard::{ClipboardBackend, MemoryClipboard};
use nsh_engine::{EngineConfig, HostChannel};
use nsh_testing::Headless;
use runba_p01_prototype::{
    fixture_bundle, fixture_granted_capabilities, fixture_manifest_capabilities, fixture_path,
};
use serde_json::{Value, json};

/// 一次剪贴板场景的结果：应用回报的事件名、负载和内存后端的最终文本。
struct ClipboardOutcome {
    event: String,
    data: Value,
    clipboard_text: Option<String>,
}

/// 在隔离的 Headless 引擎里加载 v1 包，发送一次写剪贴板事件并等待回报。
///
/// `declared_clipboard` 和 `granted_clipboard` 分开传入：声明来自夹具清单的副本，
/// 授予来自宿主的显式策略。这样既能验证交集拒绝，也能分别验证“声明多、授予少”
/// 和“声明少、授予多”；超时用真实时间轮询，不依赖内部调度细节。
fn run_case(
    declared_clipboard: bool,
    granted_clipboard: bool,
    label: &str,
) -> Result<ClipboardOutcome> {
    let mut declared = fixture_manifest_capabilities()?;
    declared.clipboard = declared_clipboard;
    let mut granted = fixture_granted_capabilities()?;
    granted.clipboard = granted_clipboard;

    let bundle = fixture_bundle(
        fixture_path("tsx-plugin/dist/v1/bundle.js"),
        declared,
        granted,
    )?;
    let clipboard = Arc::new(MemoryClipboard::new(Some("seed".to_owned())));
    let channel = HostChannel::new();
    let events = Arc::new(Mutex::new(Vec::<(String, Value)>::new()));

    for name in ["ready", "clipboard.ok", "clipboard.denied"] {
        let events = events.clone();
        channel.handle(name, move |call| {
            events
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push((name.to_owned(), call.data().clone()));
        });
    }
    channel.set_params(
        [
            ("instance".to_owned(), json!("headless")),
            ("generation".to_owned(), json!(1)),
        ]
        .into_iter()
        .collect(),
    );

    let data_dir =
        std::env::temp_dir().join(format!("runba-p01-headless-{}-{label}", std::process::id()));
    let _ = std::fs::create_dir_all(&data_dir);
    let config = EngineConfig {
        ui_sets: vec![nsh_base::registry()],
        clipboard: Some(clipboard.clone()),
        host: channel.clone(),
        data_dir: Some(data_dir.clone()),
        cache: nsh_engine::CacheOptions::off(),
        ..EngineConfig::new(bundle)
    };
    let mut app =
        Headless::start(config).map_err(|error| anyhow!("Headless 引擎未能启动: {error}"))?;

    app.send_host_event("clipboard.write", json!({}))
        .map_err(|error| anyhow!("发送剪贴板事件失败: {error}"))?;

    let deadline = Instant::now() + Duration::from_secs(5);
    let result = loop {
        let found = events
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .iter()
            .find(|(name, _)| name.starts_with("clipboard."))
            .cloned();
        if let Some(found) = found {
            break found;
        }
        if Instant::now() >= deadline {
            let snapshot = events
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone();
            bail!("等待剪贴板回报超时，已收到：{snapshot:?}");
        }
        app.wait(Duration::from_millis(20))
            .map_err(|error| anyhow!("Headless 等待失败: {error}"))?;
    };

    let clipboard_text = clipboard.text();
    let _ = std::fs::remove_dir_all(&data_dir);
    Ok(ClipboardOutcome {
        event: result.0,
        data: result.1,
        clipboard_text,
    })
}

/// 允许、声明收窄、授予收窄三个样本都必须在隔离通道里得到可断言结果。
#[test]
fn clipboard_grant_and_deny_use_isolated_channel() -> Result<()> {
    let declared = fixture_manifest_capabilities()?;
    let granted = fixture_granted_capabilities()?;
    assert!(declared.clipboard, "夹具清单应声明 clipboard: true");
    assert!(!granted.clipboard, "宿主授予应显式拒绝 clipboard");
    assert!(
        declared.host.iter().any(|name| name == "not.granted")
            && !granted.host.iter().any(|name| name == "not.granted"),
        "声明应含 not.granted，授予应收窄掉它"
    );
    assert!(
        !declared.host.iter().any(|name| name == "*")
            && !granted.host.iter().any(|name| name == "*"),
        "夹具和宿主都不应使用 host 通配符"
    );

    let allowed = run_case(true, true, "grant")?;
    assert_eq!(
        allowed.event, "clipboard.ok",
        "允许路径应成功: {:?}",
        allowed.data
    );
    assert_eq!(
        allowed.clipboard_text.as_deref(),
        Some("runba-p01-clipboard"),
        "允许路径必须写入隔离的 MemoryClipboard"
    );

    let declared_but_not_granted = run_case(true, false, "narrowed")?;
    assert_eq!(
        declared_but_not_granted.event, "clipboard.denied",
        "声明有、授予无时必须拒绝"
    );
    assert_eq!(declared_but_not_granted.data["code"], "ERR_ACCESS_DENIED");
    assert_eq!(
        declared_but_not_granted.clipboard_text.as_deref(),
        Some("seed"),
        "授予收窄的拒绝不能写内存后端"
    );

    let granted_but_not_declared = run_case(false, true, "undeclared")?;
    assert_eq!(
        granted_but_not_declared.event, "clipboard.denied",
        "声明无、授予有仍必须拒绝"
    );
    assert_eq!(granted_but_not_declared.data["code"], "ERR_ACCESS_DENIED");
    assert_eq!(
        granted_but_not_declared.clipboard_text.as_deref(),
        Some("seed"),
        "未声明的拒绝不能写内存后端"
    );

    eprintln!(
        "clipboard cases: grant=ok narrowed=denied undeclared=denied; declared.host={} granted.host={}",
        declared.host.len(),
        granted.host.len()
    );
    Ok(())
}
