// @author kongweiguang

//! P20k 剪贴板历史事件源适配。
//!
//! 本模块把平台隔离层捕获的受控快照转换为 P20h `ClipboardHistoryEventSource`
//! 端口所需事件，并负责会话状态、睡眠忽略与停用后的迟到事件隔离。构造阶段不会
//! 调用平台驱动；只有 P20h 在用户单独授权启用后才调用 `start`。平台驱动若是
//! Windows 正式实现则注册系统监听，其他平台或隔离实现明确返回 unsupported。

use std::io::Cursor;
use std::sync::{Arc, Mutex, MutexGuard};

use image::{ImageFormat, ImageReader};
use runba_clipboard_native::{
    CapturedContent, ClipboardMonitor, MonitorConfig, MonitorEvent, NativeError, NativeErrorKind,
    NativePowerEvent,
};
use runba_contracts::ErrorCode;
use runba_nsh_runtime::{HostServiceError, HostServiceResult};
use runba_plugin_host::{
    ClipboardFile, ClipboardHistoryContent, ClipboardHistoryEvent, ClipboardHistoryEventSink,
    ClipboardHistoryEventSource, ClipboardHistoryImage, ClipboardSystemEvent,
};

use super::{
    MAX_FILES, MAX_FILES_TOTAL_BYTES, MAX_IMAGE_BYTES, MAX_IMAGE_DIMENSION, MAX_IMAGE_RGBA_BYTES,
    MAX_PATH_UTF16, MAX_TEXT_CHARS,
};

/// 平台监听驱动端口；抽成 trait 使测试只注入内存替身，不触碰真实剪贴板或窗口。
pub trait ClipboardMonitorDriver: Send + Sync {
    /// 启动平台监听；只在 P20h 已确认用户授权后调用。
    fn start(&self, callback: Arc<dyn Fn(MonitorEvent) + Send + Sync>) -> Result<(), NativeError>;

    /// 同步停止平台监听；必须幂等并保证返回后不再投递新事件。
    fn stop(&self) -> Result<(), NativeError>;
}

/// 生产驱动：包装独立平台 crate 的 `ClipboardMonitor`，构造不启动线程。
struct SystemClipboardMonitorDriver {
    monitor: ClipboardMonitor,
}

impl SystemClipboardMonitorDriver {
    /// 使用与 P20h 服务一致的采集上限构造平台监听器；构造阶段无系统 I/O。
    fn new() -> Self {
        let config = MonitorConfig {
            max_text_chars: MAX_TEXT_CHARS,
            max_image_bytes: MAX_IMAGE_BYTES,
            max_image_dimension: MAX_IMAGE_DIMENSION,
            max_image_rgba_bytes: MAX_IMAGE_RGBA_BYTES,
            max_files: MAX_FILES,
            max_path_utf16: MAX_PATH_UTF16,
            max_files_total_bytes: MAX_FILES_TOTAL_BYTES,
        };
        Self {
            monitor: ClipboardMonitor::new(config),
        }
    }
}

impl ClipboardMonitorDriver for SystemClipboardMonitorDriver {
    /// 仅把启动请求转交平台隔离层；是否允许启动由 P20h 授权层先决定。
    fn start(&self, callback: Arc<dyn Fn(MonitorEvent) + Send + Sync>) -> Result<(), NativeError> {
        self.monitor.start(callback)
    }

    /// 同步停止平台监听并等待监听线程退出。
    fn stop(&self) -> Result<(), NativeError> {
        self.monitor.stop()
    }
}

/// 事件源内部可变状态；代次用于让停止后的迟到回调立即失效。
struct SourceState {
    running: bool,
    suspended: bool,
    generation: u64,
    sink: Option<Arc<dyn ClipboardHistoryEventSink>>,
}

/// 事件源共享上下文；回调只持有 Weak，避免平台驱动与事件源形成引用环。
struct SourceInner {
    lifecycle: Mutex<()>,
    state: Mutex<SourceState>,
    driver: Arc<dyn ClipboardMonitorDriver>,
}

impl Drop for SourceInner {
    /// 上游忘记停止时兜底停止平台驱动，避免进程退出前残留监听线程。
    fn drop(&mut self) {
        let _ = self.driver.stop();
    }
}

/// 受控事件源：Windows 注册系统剪贴板监听，Linux X11 使用 XFixes 选择事件，
/// macOS 使用受权后的 changeCount 观察；不支持的平台由隔离层明确回退为 unsupported。
pub struct NativeClipboardHistoryEventSource {
    inner: Arc<SourceInner>,
}

impl NativeClipboardHistoryEventSource {
    /// 构造使用生产平台驱动的适配器；不注册监听、不创建线程、不读取剪贴板。
    pub fn new() -> Self {
        Self::with_driver(Arc::new(SystemClipboardMonitorDriver::new()))
    }

    /// 使用显式驱动构造适配器，供隔离测试注入内存替身而不接触真实系统。
    pub fn with_driver(driver: Arc<dyn ClipboardMonitorDriver>) -> Self {
        Self {
            inner: Arc::new(SourceInner {
                lifecycle: Mutex::new(()),
                state: Mutex::new(SourceState {
                    running: false,
                    suspended: false,
                    generation: 0,
                    sink: None,
                }),
                driver,
            }),
        }
    }

    /// 当前是否处于已启动状态；只反映内存标志，不探查系统剪贴板。
    #[cfg(test)]
    pub fn is_running(&self) -> bool {
        lock_state(&self.inner.state).running
    }
}

impl Default for NativeClipboardHistoryEventSource {
    /// 与 `new` 一致，方便组合根和测试构造默认生产适配器。
    fn default() -> Self {
        Self::new()
    }
}

impl ClipboardHistoryEventSource for NativeClipboardHistoryEventSource {
    /// 启动平台监听并登记唯一接收端；重复启动幂等，失败时回滚运行标志。
    fn start(&self, sink: Arc<dyn ClipboardHistoryEventSink>) -> HostServiceResult<()> {
        let _lifecycle = lock_state(&self.inner.lifecycle);
        let generation = {
            let mut state = lock_state(&self.inner.state);
            if state.running {
                return Ok(());
            }
            state.generation = state.generation.wrapping_add(1);
            state.running = true;
            state.suspended = false;
            state.sink = Some(sink);
            state.generation
        };
        let weak = Arc::downgrade(&self.inner);
        let callback = Arc::new(move |event: MonitorEvent| {
            dispatch_platform_event(&weak, generation, event);
        });
        if let Err(error) = self.inner.driver.start(callback) {
            let mut state = lock_state(&self.inner.state);
            if state.generation == generation {
                state.running = false;
                state.suspended = false;
                state.sink = None;
            }
            return Err(map_native_error(error));
        }
        Ok(())
    }

    /// 同步停止平台监听并递增代次；先使回调失效，再调用驱动停止，避免迟到事件。
    fn stop(&self) -> HostServiceResult<()> {
        let _lifecycle = lock_state(&self.inner.lifecycle);
        {
            let mut state = lock_state(&self.inner.state);
            state.generation = state.generation.wrapping_add(1);
            state.running = false;
            state.suspended = false;
            state.sink = None;
        }
        self.inner.driver.stop().map_err(map_native_error)
    }
}

/// 把平台事件按当前代次与睡眠状态过滤后投递给 P20h 接收端。
///
/// 状态锁只用于读取/更新开关和克隆 sink，调用 sink 前释放，防止接收端在回调中
/// 触发停止流程造成死锁；停止后旧回调因代次或 running 不匹配被直接丢弃。
fn dispatch_platform_event(
    weak: &std::sync::Weak<SourceInner>,
    generation: u64,
    event: MonitorEvent,
) {
    let Some(inner) = weak.upgrade() else {
        return;
    };
    match event {
        MonitorEvent::Power(NativePowerEvent::Suspend) => {
            let sink = {
                let mut state = lock_state(&inner.state);
                if !state.running || state.generation != generation {
                    return;
                }
                state.suspended = true;
                state.sink.clone()
            };
            if let Some(sink) = sink {
                sink.on_system_event(ClipboardSystemEvent::Suspend);
            }
        }
        MonitorEvent::Power(NativePowerEvent::Resume) => {
            let sink = {
                let mut state = lock_state(&inner.state);
                if !state.running || state.generation != generation {
                    return;
                }
                state.suspended = false;
                state.sink.clone()
            };
            if let Some(sink) = sink {
                sink.on_system_event(ClipboardSystemEvent::Resume);
            }
        }
        MonitorEvent::Clipboard(native) => {
            let sink = {
                let state = lock_state(&inner.state);
                if !state.running || state.generation != generation || state.suspended {
                    return;
                }
                state.sink.clone()
            };
            let Some(sink) = sink else {
                return;
            };
            if let Some(event) = convert_clipboard_event(native) {
                sink.on_clipboard_event(event);
            }
        }
    }
}

/// 校验并转换平台快照；超限、空内容或无法解码的图片整体跳过，不产生截断条目。
fn convert_clipboard_event(
    native: runba_clipboard_native::NativeClipboardEvent,
) -> Option<ClipboardHistoryEvent> {
    if native.sensitive || native.content.is_none() {
        // 平台已识别敏感排除格式或未提供正文时，不读取/传递原始内容；
        // 使用空文本占位并保留 sensitive=true，由 P20h 服务直接丢弃。
        return Some(ClipboardHistoryEvent {
            content: ClipboardHistoryContent::Text(String::new()),
            source_app: native.source_app,
            sensitive: true,
            timestamp_ms: None,
        });
    }
    let content = native.content?;
    let converted = match content {
        CapturedContent::Text(text) => {
            if text.is_empty() || text.chars().count() > MAX_TEXT_CHARS {
                return None;
            }
            ClipboardHistoryContent::Text(text)
        }
        CapturedContent::Files(files) => {
            if files.is_empty() || files.len() > MAX_FILES {
                return None;
            }
            let converted = files
                .into_iter()
                .map(|file| ClipboardFile {
                    name: file.name,
                    path: Some(file.path),
                    size_bytes: file.size_bytes,
                })
                .collect::<Vec<_>>();
            ClipboardHistoryContent::Files(converted)
        }
        CapturedContent::Png { bytes } => {
            let image = validate_png_image(bytes)?;
            ClipboardHistoryContent::Image(image)
        }
        CapturedContent::Rgba {
            width,
            height,
            pixels,
        } => {
            let image = encode_rgba_image(width, height, pixels)?;
            ClipboardHistoryContent::Image(image)
        }
    };
    Some(ClipboardHistoryEvent {
        content: converted,
        source_app: native.source_app,
        sensitive: false,
        timestamp_ms: None,
    })
}

/// 完整解码 PNG 以验证格式与尺寸后保留原压缩字节；避免把伪装数据写入历史。
fn validate_png_image(bytes: Vec<u8>) -> Option<ClipboardHistoryImage> {
    if bytes.is_empty() || bytes.len() > MAX_IMAGE_BYTES {
        return None;
    }
    let reader = ImageReader::new(Cursor::new(bytes.as_slice()))
        .with_guessed_format()
        .ok()?;
    if reader.format() != Some(ImageFormat::Png) {
        return None;
    }
    let mut reader = reader;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_IMAGE_DIMENSION);
    limits.max_image_height = Some(MAX_IMAGE_DIMENSION);
    limits.max_alloc = Some(MAX_IMAGE_RGBA_BYTES as u64);
    reader.limits(limits);
    let decoded = reader.decode().ok()?;
    let (width, height) = (decoded.width(), decoded.height());
    if width == 0 || height == 0 || width > MAX_IMAGE_DIMENSION || height > MAX_IMAGE_DIMENSION {
        return None;
    }
    Some(ClipboardHistoryImage {
        name: "clipboard.png".to_owned(),
        mime: "image/png".to_owned(),
        bytes,
        width: Some(width),
        height: Some(height),
    })
}

/// 把平台解码的 RGBA 像素编码为 PNG 并执行大小上限；失败时跳过本次图片。
fn encode_rgba_image(width: u32, height: u32, pixels: Vec<u8>) -> Option<ClipboardHistoryImage> {
    if width == 0
        || height == 0
        || width > MAX_IMAGE_DIMENSION
        || height > MAX_IMAGE_DIMENSION
        || pixels.len() > MAX_IMAGE_RGBA_BYTES
    {
        return None;
    }
    let expected = usize::try_from(width)
        .ok()?
        .checked_mul(usize::try_from(height).ok()?)?
        .checked_mul(4)?;
    if pixels.len() != expected {
        return None;
    }
    let image = image::RgbaImage::from_raw(width, height, pixels)?;
    let mut bytes = Vec::new();
    image::DynamicImage::ImageRgba8(image)
        .write_to(&mut Cursor::new(&mut bytes), ImageFormat::Png)
        .ok()?;
    if bytes.is_empty() || bytes.len() > MAX_IMAGE_BYTES {
        return None;
    }
    Some(ClipboardHistoryImage {
        name: "clipboard.png".to_owned(),
        mime: "image/png".to_owned(),
        bytes,
        width: Some(width),
        height: Some(height),
    })
}

/// 把平台错误分类映射到 v1 错误码；消息来自隔离层固定文案，不含用户内容。
fn map_native_error(error: NativeError) -> HostServiceError {
    let code = match error.kind {
        NativeErrorKind::Unsupported => ErrorCode::Unsupported,
        NativeErrorKind::Unavailable => ErrorCode::Unavailable,
        NativeErrorKind::ResourceLimit => ErrorCode::ResourceLimit,
    };
    HostServiceError::new(code, error.message)
}

/// 获取内部锁；锁中毒时仍恢复内部状态，避免一次 panic 永久禁用事件源。
fn lock_state<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    /// 记录启动/停止与回调的内存驱动，绝不访问真实剪贴板、窗口或线程。
    #[derive(Default)]
    struct FakeDriverState {
        start_error: Option<NativeError>,
        stop_error: Option<NativeError>,
        starts: usize,
        stops: usize,
        callback: Option<Arc<dyn Fn(MonitorEvent) + Send + Sync>>,
    }

    #[derive(Default)]
    struct FakeDriver {
        state: Mutex<FakeDriverState>,
    }

    impl ClipboardMonitorDriver for FakeDriver {
        /// 记录启动次数并保存回调供测试手动投递事件。
        fn start(
            &self,
            callback: Arc<dyn Fn(MonitorEvent) + Send + Sync>,
        ) -> Result<(), NativeError> {
            let mut state = lock_state(&self.state);
            state.starts += 1;
            if let Some(error) = state.start_error.clone() {
                return Err(error);
            }
            state.callback = Some(callback);
            Ok(())
        }

        /// 记录停止次数，模拟幂等停止或注入错误。
        fn stop(&self) -> Result<(), NativeError> {
            let mut state = lock_state(&self.state);
            state.stops += 1;
            if let Some(error) = state.stop_error.clone() {
                return Err(error);
            }
            Ok(())
        }
    }

    /// 接收端记录 P20h 事件，供断言转换、睡眠丢弃与停用后迟到回调。
    #[derive(Default)]
    struct RecordingSink {
        events: Mutex<Vec<ClipboardHistoryEvent>>,
        systems: Mutex<Vec<ClipboardSystemEvent>>,
    }

    impl ClipboardHistoryEventSink for RecordingSink {
        /// 记录剪贴板事件。
        fn on_clipboard_event(&self, event: ClipboardHistoryEvent) {
            lock_state(&self.events).push(event);
        }

        /// 记录睡眠/唤醒事件。
        fn on_system_event(&self, event: ClipboardSystemEvent) {
            lock_state(&self.systems).push(event);
        }
    }

    /// 构造测试事件源、假驱动和接收端；构造阶段不得触发驱动 start。
    fn fake_source() -> (
        NativeClipboardHistoryEventSource,
        Arc<FakeDriver>,
        Arc<RecordingSink>,
    ) {
        let driver = Arc::new(FakeDriver::default());
        let source = NativeClipboardHistoryEventSource::with_driver(driver.clone());
        let sink = Arc::new(RecordingSink::default());
        (source, driver, sink)
    }

    /// 取出假驱动保存的回调并投递给定事件。
    fn emit(driver: &FakeDriver, event: MonitorEvent) {
        let callback = lock_state(&driver.state).callback.clone();
        if let Some(callback) = callback {
            callback(event);
        }
    }

    /// 构造普通文本事件。
    fn text_event(text: &str) -> MonitorEvent {
        MonitorEvent::Clipboard(runba_clipboard_native::NativeClipboardEvent {
            content: Some(CapturedContent::Text(text.to_owned())),
            source_app: Some("notepad.exe".to_owned()),
            sensitive: false,
        })
    }

    /// 构造阶段不启动驱动、不触碰剪贴板；启动后转发文本与来源，停止后丢弃迟到事件。
    #[test]
    fn source_lifecycle_and_late_event_isolation() {
        let (source, driver, sink) = fake_source();
        assert_eq!(lock_state(&driver.state).starts, 0);
        assert_eq!(lock_state(&driver.state).stops, 0);
        assert!(!source.is_running());

        source.start(sink.clone()).expect("启动假驱动");
        assert!(source.is_running());
        assert_eq!(lock_state(&driver.state).starts, 1);
        emit(&driver, text_event("hello"));
        let events = lock_state(&sink.events);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].source_app.as_deref(), Some("notepad.exe"));
        assert_eq!(
            events[0].content,
            ClipboardHistoryContent::Text("hello".to_owned())
        );
        assert!(!events[0].sensitive);
        assert!(events[0].timestamp_ms.is_none());
        drop(events);

        source.stop().expect("停止假驱动");
        assert_eq!(lock_state(&driver.state).stops, 1);
        assert!(!source.is_running());
        emit(&driver, text_event("late"));
        assert_eq!(
            lock_state(&sink.events).len(),
            1,
            "停止后的迟到回调必须丢弃"
        );

        // 重启后使用新代次，旧回调对象仍不应污染新会话。
        source.start(sink.clone()).expect("重启假驱动");
        emit(&driver, text_event("after-restart"));
        assert_eq!(lock_state(&sink.events).len(), 2);
        assert_eq!(
            lock_state(&sink.events)[1].content,
            ClipboardHistoryContent::Text("after-restart".to_owned())
        );
    }

    /// 睡眠期间丢弃剪贴板变化但保留系统事件，唤醒后先通知 P20h 再恢复采集。
    #[test]
    fn suspend_resume_events_keep_authorization_flow_in_service() {
        let (source, driver, sink) = fake_source();
        source.start(sink.clone()).expect("启动假驱动");
        emit(&driver, MonitorEvent::Power(NativePowerEvent::Suspend));
        assert_eq!(
            *lock_state(&sink.systems),
            vec![ClipboardSystemEvent::Suspend]
        );
        emit(&driver, text_event("while-sleeping"));
        assert!(
            lock_state(&sink.events).is_empty(),
            "睡眠期间事件源也不应把变化送入历史服务"
        );
        emit(&driver, MonitorEvent::Power(NativePowerEvent::Resume));
        assert_eq!(
            *lock_state(&sink.systems),
            vec![ClipboardSystemEvent::Suspend, ClipboardSystemEvent::Resume]
        );
        emit(&driver, text_event("after-wake"));
        assert_eq!(lock_state(&sink.events).len(), 1);
    }

    /// 启动失败要返回映射后的错误并允许重试；重复启动不叠加驱动实例。
    #[test]
    fn start_failure_rolls_back_and_duplicate_start_is_idempotent() {
        let driver = Arc::new(FakeDriver::default());
        lock_state(&driver.state).start_error = Some(NativeError::unsupported("测试拒绝"));
        let source = NativeClipboardHistoryEventSource::with_driver(driver.clone());
        let sink = Arc::new(RecordingSink::default());
        let error = source
            .start(sink.clone())
            .expect_err("启动失败必须返回错误");
        assert_eq!(error.code, ErrorCode::Unsupported);
        assert!(!source.is_running());
        assert!(lock_state(&driver.state).callback.is_none());

        lock_state(&driver.state).start_error = None;
        source.start(sink.clone()).expect("清除错误后可重试");
        source.start(sink.clone()).expect("重复启动幂等");
        assert_eq!(
            lock_state(&driver.state).starts,
            2,
            "重试调用驱动一次，已运行时重复 start 不再叠加驱动"
        );
    }

    /// 来源事件中的敏感标记、空文本和超限内容必须跳过或保持敏感占位。
    #[test]
    fn sensitive_and_oversized_events_are_filtered() {
        let (source, driver, sink) = fake_source();
        source.start(sink.clone()).expect("启动假驱动");
        emit(
            &driver,
            MonitorEvent::Clipboard(runba_clipboard_native::NativeClipboardEvent {
                content: None,
                source_app: Some("keepass.exe".to_owned()),
                sensitive: true,
            }),
        );
        emit(&driver, text_event(""));
        emit(&driver, text_event(&"x".repeat(MAX_TEXT_CHARS + 1)));
        let events = lock_state(&sink.events);
        assert_eq!(events.len(), 1);
        assert!(events[0].sensitive);
        assert_eq!(
            events[0].source_app.as_deref(),
            Some("keepass.exe"),
            "敏感事件只保留来源供服务丢弃，不携带正文"
        );
    }

    /// 文件与 RGBA 图片转换保持上限与内部路径，PNG 字节必须真实可解码。
    #[test]
    fn files_and_images_are_converted_with_limits() {
        let (source, driver, sink) = fake_source();
        source.start(sink.clone()).expect("启动假驱动");
        emit(
            &driver,
            MonitorEvent::Clipboard(runba_clipboard_native::NativeClipboardEvent {
                content: Some(CapturedContent::Files(vec![
                    runba_clipboard_native::CapturedFile {
                        name: "notes.txt".to_owned(),
                        path: PathBuf::from("C:/isolated/notes.txt"),
                        size_bytes: 12,
                    },
                ])),
                source_app: Some("explorer.exe".to_owned()),
                sensitive: false,
            }),
        );
        emit(
            &driver,
            MonitorEvent::Clipboard(runba_clipboard_native::NativeClipboardEvent {
                content: Some(CapturedContent::Rgba {
                    width: 2,
                    height: 1,
                    pixels: vec![255, 0, 0, 255, 0, 255, 0, 128],
                }),
                source_app: None,
                sensitive: false,
            }),
        );
        emit(
            &driver,
            MonitorEvent::Clipboard(runba_clipboard_native::NativeClipboardEvent {
                content: Some(CapturedContent::Png {
                    bytes: b"not-a-png".to_vec(),
                }),
                source_app: None,
                sensitive: false,
            }),
        );
        let events = lock_state(&sink.events);
        assert_eq!(events.len(), 2);
        match &events[0].content {
            ClipboardHistoryContent::Files(files) => {
                assert_eq!(files[0].name, "notes.txt");
                assert_eq!(files[0].path, Some(PathBuf::from("C:/isolated/notes.txt")));
                assert_eq!(files[0].size_bytes, 12);
            }
            other => panic!("应转换为文件条目: {other:?}"),
        }
        match &events[1].content {
            ClipboardHistoryContent::Image(image) => {
                assert_eq!(image.width, Some(2));
                assert_eq!(image.height, Some(1));
                assert_eq!(image.mime, "image/png");
                let decoded = ImageReader::new(Cursor::new(image.bytes.as_slice()))
                    .with_guessed_format()
                    .expect("读取内置 PNG")
                    .decode()
                    .expect("解码内置 PNG");
                assert_eq!((decoded.width(), decoded.height()), (2, 1));
            }
            other => panic!("应转换为图片条目: {other:?}"),
        }
    }

    /// 文件数量或图片尺寸超过上限时整条跳过，不向历史服务传递截断内容。
    #[test]
    fn file_and_image_limits_skip_whole_event() {
        let (source, driver, sink) = fake_source();
        source.start(sink.clone()).expect("启动假驱动");
        let too_many_files = (0..=MAX_FILES)
            .map(|index| runba_clipboard_native::CapturedFile {
                name: format!("f{index}.txt"),
                path: PathBuf::from(format!("C:/isolated/f{index}.txt")),
                size_bytes: 1,
            })
            .collect();
        emit(
            &driver,
            MonitorEvent::Clipboard(runba_clipboard_native::NativeClipboardEvent {
                content: Some(CapturedContent::Files(too_many_files)),
                source_app: None,
                sensitive: false,
            }),
        );
        emit(
            &driver,
            MonitorEvent::Clipboard(runba_clipboard_native::NativeClipboardEvent {
                content: Some(CapturedContent::Rgba {
                    width: MAX_IMAGE_DIMENSION + 1,
                    height: 1,
                    pixels: vec![0; 4],
                }),
                source_app: None,
                sensitive: false,
            }),
        );
        assert!(lock_state(&sink.events).is_empty());
    }

    /// 销毁事件源时应兜底停止平台驱动，避免未显式 stop 时泄漏监听线程。
    #[test]
    fn drop_best_effort_stops_driver() {
        let driver = Arc::new(FakeDriver::default());
        {
            let source = NativeClipboardHistoryEventSource::with_driver(driver.clone());
            let sink = Arc::new(RecordingSink::default());
            source.start(sink).expect("启动假驱动");
        }
        assert_eq!(lock_state(&driver.state).stops, 1);
        assert!(Arc::strong_count(&driver) >= 1);
    }
}
