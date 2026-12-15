// @author kongweiguang

//! macOS 受控剪贴板历史适配。
//!
//! macOS 没有公开的剪贴板变化通知，本模块只在用户单独授权启用后，在独立线程中
//! 以受控的 `changeCount` 定时器观察变更计数；计数不变时不读取粘贴板正文，停止
//! 时同步退出线程。读取前先检查 `org.nspasteboard` 敏感/临时类型，正文文本、图片
//! 与文件列表经 arboard 与统一上限校验；系统粘贴板授权拒绝时读取结果为空，不绕过
//! 系统提示或重试提权，历史服务继续以会话/降级方式工作。自动粘贴仍明确不可用。

use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use arboard::Clipboard as ArboardClipboard;
use objc2::rc::autoreleasepool;
use objc2_app_kit::NSPasteboard;

use crate::common::{
    captured_files_from_paths, captured_rgba_from_pixels, is_sensitive_pasteboard_type,
};
use crate::types::{
    CapturedContent, InteractiveTarget, MonitorConfig, MonitorEvent, NativeClipboardEvent,
    NativeError,
};

/// 变更计数检查间隔；只在已授权监听期间运行，未变化时不读取剪贴板内容。
const CHANGE_COUNT_INTERVAL: Duration = Duration::from_millis(500);

/// 组装敏感事件占位；正文不进入宿主内存，由 P20h 服务直接丢弃。
fn sensitive_event() -> NativeClipboardEvent {
    NativeClipboardEvent {
        content: None,
        source_app: None,
        sensitive: true,
    }
}

/// 读取 macOS 粘贴板类型列表并判断敏感/临时格式；访问被系统拒绝时返回空列表，
/// 调用方不会尝试绕过或重试读取正文。
fn pasteboard_types(pasteboard: &NSPasteboard) -> Vec<String> {
    autoreleasepool(|_| {
        pasteboard
            .types()
            .map(|types| {
                types
                    .to_vec()
                    .iter()
                    .map(|name| name.to_string())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default()
    })
}

/// 在变更计数变化后读取一次受控快照；敏感类型、空内容或超限内容整体跳过。
fn capture_clipboard_macos(
    pasteboard: &NSPasteboard,
    config: &MonitorConfig,
) -> Option<NativeClipboardEvent> {
    if pasteboard_types(pasteboard)
        .iter()
        .any(|name| is_sensitive_pasteboard_type(name))
    {
        return Some(sensitive_event());
    }
    let mut clipboard = ArboardClipboard::new().ok()?;
    match clipboard.get().file_list() {
        Ok(paths) if !paths.is_empty() => {
            let files = captured_files_from_paths(paths, config)?;
            return Some(NativeClipboardEvent {
                content: Some(CapturedContent::Files(files)),
                source_app: None,
                sensitive: false,
            });
        }
        Ok(_) | Err(arboard::Error::ContentNotAvailable) => {}
        Err(_) => return None,
    }
    match clipboard.get_text() {
        Ok(text) if !text.is_empty() => {
            if text.chars().count() > config.max_text_chars {
                return None;
            }
            return Some(NativeClipboardEvent {
                content: Some(CapturedContent::Text(text)),
                source_app: None,
                sensitive: false,
            });
        }
        Ok(_) | Err(arboard::Error::ContentNotAvailable) => {}
        Err(_) => return None,
    }
    match clipboard.get_image() {
        Ok(image) => {
            let content = captured_rgba_from_pixels(
                image.width,
                image.height,
                image.bytes.into_owned(),
                config,
            )?;
            Some(NativeClipboardEvent {
                content: Some(content),
                source_app: None,
                sensitive: false,
            })
        }
        Err(_) => None,
    }
}

/// 正在运行的 macOS 监听线程；停止条件变量通知线程立即结束，不留下轮询任务。
struct RunningMonitor {
    stop: Arc<(Mutex<bool>, Condvar)>,
    join: JoinHandle<()>,
}

/// macOS 受控剪贴板监听器；构造只保存配置，不访问粘贴板或创建线程。
pub struct ClipboardMonitor {
    config: MonitorConfig,
    state: Mutex<Option<RunningMonitor>>,
}

impl ClipboardMonitor {
    /// 保存采集上限但不访问 pasteboard、不创建线程，也不读取剪贴板内容。
    pub fn new(config: MonitorConfig) -> Self {
        Self {
            config,
            state: Mutex::new(None),
        }
    }

    /// 仅在显式授权后启动变更计数线程并等待就绪；重复启动返回明确错误。
    pub fn start(
        &self,
        callback: Arc<dyn Fn(MonitorEvent) + Send + Sync>,
    ) -> Result<(), NativeError> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if state.is_some() {
            return Err(NativeError::unavailable("剪贴板历史监听已在运行"));
        }
        let (ready_tx, ready_rx) = mpsc::channel::<Result<(), NativeError>>();
        let stop = Arc::new((Mutex::new(false), Condvar::new()));
        let config = self.config;
        let stop_for_thread = stop.clone();
        let join = thread::Builder::new()
            .name("runba-clipboard-history".to_owned())
            .spawn(move || monitor_thread(callback, config, stop_for_thread, ready_tx))
            .map_err(|_| NativeError::unavailable("无法创建剪贴板历史监听线程"))?;
        match ready_rx.recv() {
            Ok(Ok(())) => {
                *state = Some(RunningMonitor { stop, join });
                Ok(())
            }
            Ok(Err(error)) => {
                let _ = join.join();
                Err(error)
            }
            Err(_) => {
                let _ = join.join();
                Err(NativeError::unavailable("剪贴板历史监听线程提前退出"))
            }
        }
    }

    /// 通知线程停止并同步等待退出；未启动时幂等成功。
    pub fn stop(&self) -> Result<(), NativeError> {
        let running = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        let Some(running) = running else {
            return Ok(());
        };
        {
            let mut stopped = running
                .stop
                .0
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            *stopped = true;
            running.stop.1.notify_all();
        }
        running
            .join
            .join()
            .map_err(|_| NativeError::unavailable("剪贴板历史监听线程异常退出"))
    }
}

impl Drop for ClipboardMonitor {
    /// 宿主忘记停止时兜底回收监听线程，避免退出前继续观察粘贴板变更。
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

/// 监听线程主函数：初始化 changeCount 后循环等待变化，停止时立即退出。
fn monitor_thread(
    callback: Arc<dyn Fn(MonitorEvent) + Send + Sync>,
    config: MonitorConfig,
    stop: Arc<(Mutex<bool>, Condvar)>,
    ready: mpsc::Sender<Result<(), NativeError>>,
) {
    let pasteboard = NSPasteboard::generalPasteboard();
    let mut last_change_count = pasteboard.changeCount();
    let _ = ready.send(Ok(()));
    loop {
        let stopped = {
            let guard = stop
                .0
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let (guard, _) = stop
                .1
                .wait_timeout(guard, CHANGE_COUNT_INTERVAL)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            *guard
        };
        if stopped {
            break;
        }
        let current = pasteboard.changeCount();
        if current == last_change_count {
            continue;
        }
        last_change_count = current;
        if let Some(event) = capture_clipboard_macos(&pasteboard, &config) {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                callback(MonitorEvent::Clipboard(event));
            }));
        }
    }
}

/// macOS 自动粘贴目标不可用：历史服务按契约退回复制，不发送不确定输入。
pub fn foreground_interactive_target() -> Option<InteractiveTarget> {
    None
}

/// macOS 自动粘贴明确不支持，由历史服务返回 copied 回退。
pub fn send_paste_to(_target: InteractiveTarget) -> Result<(), NativeError> {
    Err(NativeError::unsupported("当前平台尚未接入受控自动粘贴"))
}

/// macOS 目标校验始终为 false，防止误把当前应用当作已确认粘贴目标。
pub fn validate_interactive_target(_target: InteractiveTarget) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 剪贴板监听器构造只保存配置，不访问粘贴板或创建线程；未启动时停止幂等。
    #[test]
    fn constructor_is_inert_and_stop_is_idempotent() {
        let monitor = ClipboardMonitor::new(MonitorConfig::default());
        monitor.stop().expect("未启动停止应成功");
    }

    /// macOS 自动粘贴保持关闭，历史服务仍可正常记录与检索。
    #[test]
    fn auto_paste_stays_unavailable() {
        assert!(foreground_interactive_target().is_none());
        let target = InteractiveTarget {
            window: 1,
            process_id: 2,
            thread_id: 3,
        };
        assert!(!validate_interactive_target(target));
        assert!(send_paste_to(target).is_err());
    }
}
