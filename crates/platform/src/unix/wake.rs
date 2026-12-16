// @author kongweiguang

//! Unix 平台事件唤醒原语：主线程通过回调等待，后台阻塞监视线程负责在
//! IPC 监听套接字、已接受客户端连接或 X11 连接就绪时唤醒，且不依赖忙等轮询。

#[cfg(not(target_os = "linux"))]
use std::ffi::c_uint;
#[cfg(target_os = "linux")]
use std::ffi::c_ulong;
use std::ffi::{c_int, c_short};
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

/// 唤醒回调类型：只做 Notify，不得阻塞或持锁，避免后台监视线程与主线程互相等待。
type WakeCallback = Arc<dyn Fn() + Send + Sync>;

/// 可在启动阶段替换的唤醒槽；独立别名避免复杂泛型类型散落到各方法签名。
type WakeSlot = Arc<Mutex<Option<WakeCallback>>>;

/// 可在线程创建后安装/替换的唤醒句柄；回调只做 Notify，不得阻塞或持锁。
#[derive(Clone, Default)]
pub(crate) struct WakeHandle {
    slot: WakeSlot,
}

impl WakeHandle {
    /// 创建尚未安装回调的唤醒槽；启动阶段的事件在回调安装前安全丢弃（主线程稍后仍会轮询）。
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// 安装新的唤醒回调并立即唤醒一次，处理安装前已经就绪的 IPC/热键/托盘事件。
    ///
    /// 锁内只替换回调并复制 Arc，实际调用在释放锁后执行，避免回调重入时死锁。
    pub(crate) fn install(&self, wake: Arc<dyn Fn() + Send + Sync>) {
        let previous = {
            let mut slot = self
                .slot
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            slot.replace(wake)
        };
        drop(previous);
        self.notify();
    }

    /// 通知会话主循环；未安装回调或回调已被替换时安全忽略。
    pub(crate) fn notify(&self) {
        let callback = self
            .slot
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        if let Some(callback) = callback {
            callback();
        }
    }
}

#[cfg(target_os = "linux")]
type PollNfds = c_ulong;
#[cfg(not(target_os = "linux"))]
type PollNfds = c_uint;

/// `poll(2)` 的跨平台最小结构；events/revents 使用 POSIX 固定位掩码。
#[repr(C)]
struct PollFd {
    fd: c_int,
    events: c_short,
    revents: c_short,
}

const POLLIN: c_short = 0x0001;
const POLLOUT: c_short = 0x0004;

const WATCH_READ: u8 = 0x01;
const WATCH_WRITE: u8 = 0x02;
const MAX_WATCH_TARGETS: usize = 128;
const MAX_CONTROL_LINE_BYTES: usize = 8192;

/// 单个被监视 fd 及其关注事件；IPC 读请求阶段关注可读，写回执阶段关注可写。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct WatchTarget {
    fd: RawFd,
    interest: u8,
}

impl WatchTarget {
    /// 监视 fd 可读；监听套接字与等待客户端请求的连接使用该模式。
    pub(crate) fn readable(fd: RawFd) -> Self {
        Self {
            fd,
            interest: WATCH_READ,
        }
    }

    /// 监视 fd 可写；非阻塞写回执遇到 `WouldBlock` 时使用该模式。
    pub(crate) fn writable(fd: RawFd) -> Self {
        Self {
            fd,
            interest: WATCH_WRITE,
        }
    }

    /// 转换为 `poll(2)` 事件掩码；未包含的方向保持为 0。
    fn poll_events(self) -> c_short {
        let mut events = 0;
        if self.interest & WATCH_READ != 0 {
            events |= POLLIN;
        }
        if self.interest & WATCH_WRITE != 0 {
            events |= POLLOUT;
        }
        events
    }
}

unsafe extern "C" {
    fn poll(fds: *mut PollFd, nfds: PollNfds, timeout: c_int) -> c_int;
}

/// 阻塞等待一组文件描述符；超时传 -1 表示不忙等，由控制套接字或 fd 事件唤醒。
fn poll_fds(fds: &mut [PollFd], timeout_ms: c_int) -> io::Result<usize> {
    // SAFETY: fds 是本栈上有效可变切片，poll 只在其返回前访问这些元素。
    let result = unsafe { poll(fds.as_mut_ptr(), fds.len() as PollNfds, timeout_ms) };
    if result < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(result as usize)
    }
}

/// 控制通道解析出的最新指令：停止、替换监视集合或没有完整指令。
enum ControlEvent {
    Stop,
    Update(Vec<WatchTarget>),
    None,
}

/// 控制套接字行协议读取器；累积分片字节直到换行，支持主线程多次更新合并。
struct ControlReader {
    reader: UnixStream,
    buffer: Vec<u8>,
}

impl ControlReader {
    /// 读取当前可用的所有完整指令；含 `q`/EOF 时优先停止，否则返回最后一条更新。
    fn read_available(&mut self) -> ControlEvent {
        let mut latest = None;
        let mut chunk = [0u8; 256];
        loop {
            match self.reader.read(&mut chunk) {
                Ok(0) => return ControlEvent::Stop,
                Ok(read) => {
                    self.buffer.extend_from_slice(&chunk[..read]);
                    if self.buffer.len() > MAX_CONTROL_LINE_BYTES {
                        return ControlEvent::Stop;
                    }
                    while let Some(position) = self.buffer.iter().position(|byte| *byte == b'\n') {
                        let line_bytes: Vec<u8> = self.buffer.drain(..=position).collect();
                        let line = match std::str::from_utf8(&line_bytes[..line_bytes.len() - 1]) {
                            Ok(line) => line.trim_end_matches('\r'),
                            Err(_) => return ControlEvent::Stop,
                        };
                        if line == "q" {
                            return ControlEvent::Stop;
                        }
                        match parse_update(line) {
                            Ok(targets) => latest = Some(targets),
                            Err(()) => return ControlEvent::Stop,
                        }
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                Err(_) => return ControlEvent::Stop,
            }
        }
        match latest {
            Some(targets) => ControlEvent::Update(targets),
            None => ControlEvent::None,
        }
    }
}

/// 解析 `u <count> <fd>:<mask>...` 更新行；格式异常视为控制通道损坏并停止线程。
fn parse_update(line: &str) -> Result<Vec<WatchTarget>, ()> {
    let mut parts = line.split_ascii_whitespace();
    if parts.next() != Some("u") {
        return Err(());
    }
    let count: usize = parts.next().ok_or(())?.parse().map_err(|_| ())?;
    if count > MAX_WATCH_TARGETS {
        return Err(());
    }
    let mut targets = Vec::with_capacity(count);
    for _ in 0..count {
        let token = parts.next().ok_or(())?;
        let (fd_text, mask_text) = token.split_once(':').ok_or(())?;
        let fd: RawFd = fd_text.parse().map_err(|_| ())?;
        if fd < 0 {
            return Err(());
        }
        let mask: u8 = mask_text.parse().map_err(|_| ())?;
        if mask == 0 || mask & !(WATCH_READ | WATCH_WRITE) != 0 {
            return Err(());
        }
        targets.push(WatchTarget { fd, interest: mask });
    }
    if parts.next().is_some() {
        return Err(());
    }
    Ok(targets)
}

/// 编码监视集合更新行；单行协议配合控制套接字保证主线程与监视线程顺序一致。
fn encode_update(targets: &[WatchTarget]) -> Vec<u8> {
    let mut line = format!("u {}", targets.len());
    for target in targets {
        line.push_str(&format!(" {}:{}", target.fd, target.interest));
    }
    line.push('\n');
    line.into_bytes()
}

/// 阻塞监视一组 fd 并触发唤醒回调的后台线程句柄。
///
/// 采用控制套接字实现动态目标更新、rearm 与 stop：任意目标 fd 就绪后线程先回调
/// 唤醒并等待主线程处理后排空并 `update`/`rearm`，避免 fd 持续可读时线程忙等；
/// 主线程可在 `poll` 后替换监听集合（例如加入已接受但尚未发送请求的 IPC 连接），
/// 停止时写入 `q` 并 `join`，保证会话退出和立即重启时生命周期线程已回收。
pub(crate) struct FdWatcher {
    control_writer: UnixStream,
    waiting_rearm: Arc<AtomicBool>,
    last_targets: Vec<WatchTarget>,
    join: Option<JoinHandle<()>>,
}

impl FdWatcher {
    /// 启动阻塞监视线程；初始只监视单个 fd 可读，兼容 X11 等固定 fd 调用方。
    pub(crate) fn spawn(name: &str, fd: RawFd, wake: WakeHandle) -> Result<Self, String> {
        Self::spawn_targets(name, vec![WatchTarget::readable(fd)], wake)
    }

    /// 启动带初始监视集合的阻塞线程；线程创建失败时返回可读错误，由调用方决定降级策略。
    fn spawn_targets(
        name: &str,
        initial_targets: Vec<WatchTarget>,
        wake: WakeHandle,
    ) -> Result<Self, String> {
        let (control_reader, control_writer) =
            UnixStream::pair().map_err(|error| format!("无法创建唤醒控制套接字：{error}"))?;
        control_reader
            .set_nonblocking(true)
            .map_err(|error| format!("无法设置唤醒控制套接字非阻塞：{error}"))?;
        let control_fd = control_reader.as_raw_fd();
        let waiting_rearm = Arc::new(AtomicBool::new(false));
        let thread_waiting = Arc::clone(&waiting_rearm);
        let last_targets = initial_targets.clone();
        let join = thread::Builder::new()
            .name(name.to_owned())
            .spawn(move || {
                let mut targets = initial_targets;
                let mut control = ControlReader {
                    reader: control_reader,
                    buffer: Vec::new(),
                };
                loop {
                    let mut fds = Vec::with_capacity(targets.len() + 1);
                    fds.push(PollFd {
                        fd: control_fd,
                        events: POLLIN,
                        revents: 0,
                    });
                    for target in &targets {
                        fds.push(PollFd {
                            fd: target.fd,
                            events: target.poll_events(),
                            revents: 0,
                        });
                    }
                    match poll_fds(&mut fds, -1) {
                        Ok(_) => {}
                        Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                        Err(_) => return,
                    }
                    if fds[0].revents != 0 {
                        match control.read_available() {
                            ControlEvent::Stop => return,
                            ControlEvent::Update(new_targets) => {
                                targets = new_targets;
                                continue;
                            }
                            ControlEvent::None => {}
                        }
                    }
                    if !fds[1..].iter().any(|fd| fd.revents != 0) {
                        continue;
                    }
                    thread_waiting.store(true, Ordering::Release);
                    wake.notify();
                    // 等待主线程排空事件并发送新的监视集合/显式 rearm，避免忙等。
                    loop {
                        let mut control_fds = [PollFd {
                            fd: control_fd,
                            events: POLLIN,
                            revents: 0,
                        }];
                        match poll_fds(&mut control_fds, -1) {
                            Ok(_) => {}
                            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                            Err(_) => return,
                        }
                        match control.read_available() {
                            ControlEvent::Stop => return,
                            ControlEvent::Update(new_targets) => {
                                targets = new_targets;
                                break;
                            }
                            ControlEvent::None => {}
                        }
                    }
                }
            })
            .map_err(|error| format!("无法启动 {name} 线程：{error}"))?;

        Ok(Self {
            control_writer,
            waiting_rearm,
            last_targets,
            join: Some(join),
        })
    }

    /// 替换监视线程正在等待的 fd 集合；集合变更或线程等待 rearm 时发送新命令。
    pub(crate) fn update(&mut self, targets: &[WatchTarget]) {
        if self.join.is_none() {
            return;
        }
        let changed = targets != self.last_targets.as_slice();
        let waiting = self.waiting_rearm.swap(false, Ordering::AcqRel);
        if !changed && !waiting {
            return;
        }
        let command = encode_update(targets);
        if self.control_writer.write_all(&command).is_ok() {
            let _ = self.control_writer.flush();
            self.last_targets = targets.to_vec();
        }
    }

    /// 主线程排空 X11 等固定 fd 事件后重新布防；只有监视线程确实在等待时才发送命令。
    ///
    /// 仅 Linux X11 固定单 fd 路径使用；macOS 无此调用，保留该兼容入口避免平台实现分裂。
    #[allow(dead_code)]
    pub(crate) fn rearm(&mut self) {
        if self.join.is_none() {
            return;
        }
        let targets = self.last_targets.clone();
        self.update(&targets);
    }

    /// 发送停止信号并等待监视线程退出；重复调用与 Drop 兜底均安全。
    pub(crate) fn stop(&mut self) {
        let Some(join) = self.join.take() else {
            return;
        };
        self.waiting_rearm.store(false, Ordering::Release);
        // 控制套接字对端阻塞在 poll/read，q 行足以唤醒并退出。
        let _ = self.control_writer.write_all(b"q\n");
        let _ = self.control_writer.flush();
        let _ = join.join();
    }

    /// 测试辅助：线程是否已经由 stop 回收。
    #[cfg(test)]
    pub(crate) fn is_stopped(&self) -> bool {
        self.join.is_none()
    }
}

impl Drop for FdWatcher {
    /// 会话异常退出时停止并回收后台线程，避免遗留 fd 监视或阻塞重启。
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;
    use std::time::{Duration, Instant};

    /// 轮询等待测试条件成立，给后台线程有限时间但避免固定长 sleep。
    fn wait_until(mut predicate: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(2);
        while !predicate() {
            assert!(Instant::now() < deadline, "等待后台唤醒超时");
            thread::sleep(Duration::from_millis(5));
        }
    }

    /// fd 就绪只触发一次并等待 rearm；停止后线程回收且不再通知。
    #[test]
    fn fd_watcher_wakes_waits_for_rearm_and_stops() {
        let (reader, mut writer) = UnixStream::pair().expect("创建测试 fd 对");
        let wake = WakeHandle::new();
        let fired = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&fired);
        wake.install(Arc::new(move || {
            counter.fetch_add(1, Ordering::SeqCst);
        }));
        let mut watcher = FdWatcher::spawn("runba-test-fd-watch", reader.as_raw_fd(), wake)
            .expect("启动 fd 唤醒线程");
        // install 本身会立刻回调一次以处理安装前事件；清零后只统计 fd 就绪导致的唤醒。
        fired.store(0, Ordering::SeqCst);
        writer.write_all(&[1]).expect("写测试字节");
        wait_until(|| fired.load(Ordering::SeqCst) >= 1);
        assert_eq!(fired.load(Ordering::SeqCst), 1);

        // 未 rearm 时保持等待，不会因 fd 持续可读而忙等重复回调。
        writer.write_all(&[2]).expect("写第二字节");
        thread::sleep(Duration::from_millis(40));
        assert_eq!(fired.load(Ordering::SeqCst), 1);

        watcher.rearm();
        wait_until(|| fired.load(Ordering::SeqCst) >= 2);
        watcher.stop();
        assert!(watcher.is_stopped(), "stop 必须完成 join");
        let after_stop = fired.load(Ordering::SeqCst);
        writer.write_all(&[3]).expect("写停止后的字节");
        thread::sleep(Duration::from_millis(30));
        assert_eq!(
            fired.load(Ordering::SeqCst),
            after_stop,
            "回收后的线程不得继续回调"
        );
    }

    /// 阻塞在 poll 的空闲监视线程必须能被 stop 立即唤醒并 join，不依赖超时轮询。
    #[test]
    fn fd_watcher_stops_idle_poll_blocking_thread() {
        let (reader, _keep_alive) = UnixStream::pair().expect("创建测试 fd 对");
        let wake = WakeHandle::new();
        let mut watcher = FdWatcher::spawn("runba-test-idle-watch", reader.as_raw_fd(), wake)
            .expect("启动空闲监视线程");
        let started = Instant::now();
        watcher.stop();
        assert!(watcher.is_stopped());
        assert!(
            started.elapsed() < Duration::from_millis(500),
            "空闲监视线程停止过慢：{:?}",
            started.elapsed()
        );
    }

    /// 动态更新监视集合后只对当前集合中的 fd 唤醒；移除旧 fd 不遗留监听。
    #[test]
    fn fd_watcher_tracks_updated_targets() {
        let (first_reader, mut first_writer) = UnixStream::pair().expect("创建首个 fd 对");
        let (mut second_reader, mut second_writer) = UnixStream::pair().expect("创建第二个 fd 对");
        let wake = WakeHandle::new();
        let fired = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&fired);
        wake.install(Arc::new(move || {
            counter.fetch_add(1, Ordering::SeqCst);
        }));
        let mut watcher =
            FdWatcher::spawn("runba-test-update-watch", first_reader.as_raw_fd(), wake)
                .expect("启动可更新监视线程");
        fired.store(0, Ordering::SeqCst);

        watcher.update(&[WatchTarget::readable(second_reader.as_raw_fd())]);
        second_writer.write_all(&[1]).expect("写第二目标字节");
        wait_until(|| fired.load(Ordering::SeqCst) >= 1);
        let mut drain = [0u8; 1];
        second_reader.read_exact(&mut drain).expect("排空第二目标");
        watcher.rearm();

        // 旧目标已不在监视集合内，写入不得再触发回调；当前目标仍能正常唤醒。
        first_writer.write_all(&[9]).expect("写旧目标字节");
        thread::sleep(Duration::from_millis(40));
        assert_eq!(fired.load(Ordering::SeqCst), 1);
        second_writer.write_all(&[2]).expect("再写当前目标字节");
        wait_until(|| fired.load(Ordering::SeqCst) >= 2);
        watcher.stop();
        assert!(watcher.is_stopped());
    }
}
