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
    SnapshotSource, capture_guarded_snapshot, captured_files_from_paths, captured_rgba_from_pixels,
    is_sensitive_pasteboard_type,
};
use crate::types::{
    CapturedContent, InteractiveTarget, MonitorConfig, MonitorEvent, NativeClipboardEvent,
    NativeError,
};

/// 变更计数检查间隔；只在已授权监听期间运行，未变化时不读取剪贴板内容。
const CHANGE_COUNT_INTERVAL: Duration = Duration::from_millis(500);

/// 读取 macOS 粘贴板类型列表；访问被系统拒绝时返回空列表，调用方不会绕过或重试提权。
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

/// macOS 粘贴板快照源：以 `changeCount` 作为版本守卫，敏感类型检查与正文读取
/// 前后都要求计数保持不变；同一应用更新或换应用都会递增计数，任何变化丢弃本次
/// 快照并留给监听循环下一次计数变化捕获。
struct MacSnapshotSource<'a> {
    pasteboard: &'a NSPasteboard,
    expected_change_count: i64,
    start: Option<i64>,
}

impl<'a> MacSnapshotSource<'a> {
    /// 绑定本次变更计数；构造不读取类型或正文。
    fn new(pasteboard: &'a NSPasteboard, expected_change_count: i64) -> Self {
        Self {
            pasteboard,
            expected_change_count,
            start: None,
        }
    }

    /// 读取当前变更计数并转换为稳定有符号整数用于比较。
    fn change_count(pasteboard: &NSPasteboard) -> i64 {
        pasteboard.changeCount() as i64
    }

    /// 复核当前计数仍等于本次捕获起点；变化或未开始均返回 false。
    fn still_current(&self) -> bool {
        self.start
            .is_some_and(|start| Self::change_count(self.pasteboard) == start)
    }
}

impl SnapshotSource for MacSnapshotSource<'_> {
    type Version = i64;

    /// 只接受监听线程记录的变更计数；读取前若系统计数已推进则保守丢弃。
    fn version(&mut self) -> Option<i64> {
        let current = Self::change_count(self.pasteboard);
        if current != self.expected_change_count {
            return None;
        }
        if self.start.is_none() {
            self.start = Some(current);
        }
        Some(current)
    }

    /// 先核对计数再读取类型，读取后再次核对；变化或异常返回 Err 丢弃。
    fn read_sensitive(&mut self) -> Result<bool, ()> {
        if !self.still_current() {
            return Err(());
        }
        let types = pasteboard_types(self.pasteboard);
        if !self.still_current() {
            return Err(());
        }
        Ok(types.iter().any(|name| is_sensitive_pasteboard_type(name)))
    }

    /// 按文件、文本、图片顺序读取正文，每个候选前后核对 changeCount，
    /// 内容不一致或超限时整条跳过。
    fn read_content(&mut self, config: &MonitorConfig) -> Option<CapturedContent> {
        if !self.still_current() {
            return None;
        }
        let mut clipboard = ArboardClipboard::new().ok()?;
        match clipboard.get().file_list() {
            Ok(paths) if !paths.is_empty() => {
                if !self.still_current() {
                    return None;
                }
                let files = captured_files_from_paths(paths, config)?;
                if !self.still_current() {
                    return None;
                }
                return Some(CapturedContent::Files(files));
            }
            Ok(_) | Err(arboard::Error::ContentNotAvailable) => {}
            Err(_) => return None,
        }
        if !self.still_current() {
            return None;
        }
        match clipboard.get_text() {
            Ok(text) if !text.is_empty() => {
                if !self.still_current() {
                    return None;
                }
                if text.chars().count() > config.max_text_chars {
                    return None;
                }
                return Some(CapturedContent::Text(text));
            }
            Ok(_) | Err(arboard::Error::ContentNotAvailable) => {}
            Err(_) => return None,
        }
        if !self.still_current() {
            return None;
        }
        match clipboard.get_image() {
            Ok(image) => {
                if !self.still_current() {
                    return None;
                }
                let content = captured_rgba_from_pixels(
                    image.width,
                    image.height,
                    image.bytes.into_owned(),
                    config,
                )?;
                if !self.still_current() {
                    return None;
                }
                Some(content)
            }
            Err(_) => None,
        }
    }
}

/// 在指定 changeCount 下读取一次受控快照；计数变化、敏感类型、空内容或超限内容
/// 由通用版本守卫整体丢弃或返回无正文敏感占位。
fn capture_clipboard_macos(
    pasteboard: &NSPasteboard,
    config: &MonitorConfig,
    expected_change_count: i64,
) -> Option<NativeClipboardEvent> {
    let mut source = MacSnapshotSource::new(pasteboard, expected_change_count);
    capture_guarded_snapshot(&mut source, config)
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
    let mut last_change_count = MacSnapshotSource::change_count(&pasteboard);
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
        let current = MacSnapshotSource::change_count(&pasteboard);
        if current == last_change_count {
            continue;
        }
        // 先记录本次触发计数：若捕获期间计数再次推进，下一次循环会看到新计数并
        // 触发新捕获，不会丢失事件；稳定但空的内容则不会反复重试。
        last_change_count = current;
        if let Some(event) = capture_clipboard_macos(&pasteboard, &config, current) {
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

    /// 确定性验证 changeCount 守卫：版本变化时通用快照器丢弃旧内容，
    /// 相同计数稳定时才接受敏感占位或正文（不访问真实粘贴板）。
    #[test]
    fn change_count_guard_rejects_version_race() {
        struct CountSource {
            count: i64,
            sensitive: bool,
            content: Option<CapturedContent>,
            change_on_sensitive: bool,
            started: bool,
        }
        impl SnapshotSource for CountSource {
            type Version = i64;
            /// 返回当前计数，模拟 changeCount 查询。
            fn version(&mut self) -> Option<i64> {
                Some(self.count)
            }
            /// 可选在元数据读取期间推进 changeCount。
            fn read_sensitive(&mut self) -> Result<bool, ()> {
                let value = self.sensitive;
                if self.change_on_sensitive && !self.started {
                    self.started = true;
                    self.count += 1;
                    self.sensitive = true;
                }
                Ok(value)
            }
            /// 返回测试正文。
            fn read_content(&mut self, _config: &MonitorConfig) -> Option<CapturedContent> {
                self.content.clone()
            }
        }
        let config = MonitorConfig::default();
        let mut source = CountSource {
            count: 5,
            sensitive: false,
            content: Some(CapturedContent::Text("normal".to_owned())),
            change_on_sensitive: true,
            started: false,
        };
        assert!(capture_guarded_snapshot(&mut source, &config).is_none());
        let mut source = CountSource {
            count: 5,
            sensitive: true,
            content: Some(CapturedContent::Text("secret".to_owned())),
            change_on_sensitive: false,
            started: false,
        };
        let event = capture_guarded_snapshot(&mut source, &config).expect("稳定敏感快照");
        assert!(event.sensitive);
        assert!(event.content.is_none());
    }
}
