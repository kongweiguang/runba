// @author kongweiguang

use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use crate::error::IndexError;
use crate::index::{AppIndex, RefreshReport};

/// 监听配置：轮询间隔必须大于零；默认 15 秒在及时感知入口变化和低常驻
/// 开销之间折中，测试可注入更短周期。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WatchConfig {
    pub interval: Duration,
}

impl Default for WatchConfig {
    fn default() -> Self {
        Self {
            interval: Duration::from_secs(15),
        }
    }
}

impl WatchConfig {
    /// 构造自定义轮询周期；零周期在启动监听时被拒绝，避免空转占满 CPU。
    pub fn new(interval: Duration) -> Self {
        Self { interval }
    }
}

/// 监听线程回传的事件：只发生真实差异时发送 `Updated`（ID 不透明、无路径），
/// 刷新失败发送类型化错误，由桌面决定是否提示或稍后重试。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WatchEvent {
    Updated(RefreshReport),
    Failed(IndexError),
}

/// 显式来源目录的轮询监听器。线程只周期调用 `refresh_if_changed`，不监听
/// 全系统、不安装钩子；`stop`/Drop 通过条件变量立即唤醒并等待线程真正退出。
pub struct IndexWatcher {
    stop: Arc<(Mutex<bool>, Condvar)>,
    join: Option<JoinHandle<()>>,
}

impl IndexWatcher {
    /// 启动监听线程并返回事件接收端；线程先做一次增量刷新，随后按周期
    /// 等待。向已关闭事件通道发送失败时线程自行退出，避免无宿主的后台空转。
    pub(crate) fn start(
        index: Arc<Mutex<AppIndex>>,
        config: WatchConfig,
    ) -> Result<(Self, Receiver<WatchEvent>), IndexError> {
        if config.interval.is_zero() {
            return Err(IndexError::invalid_input(
                "start-index-watcher",
                "监听轮询间隔必须大于零",
            ));
        }
        let (sender, receiver) = channel();
        let stop = Arc::new((Mutex::new(false), Condvar::new()));
        let thread_stop = Arc::clone(&stop);
        let join = std::thread::Builder::new()
            .name("runba-app-index-watch".to_owned())
            .spawn(move || watch_loop(index, config.interval, sender, thread_stop))
            .map_err(|error| IndexError::from_io("start-index-watcher", &error))?;
        Ok((
            Self {
                stop,
                join: Some(join),
            },
            receiver,
        ))
    }

    /// 请求停止并等待后台线程结束；重复调用安全，停止后不再有回调或事件。
    pub fn stop(&mut self) {
        {
            let (lock, condition) = &*self.stop;
            let mut stopped = lock.lock().unwrap_or_else(|error| error.into_inner());
            *stopped = true;
            condition.notify_all();
        }
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

impl Drop for IndexWatcher {
    /// Drop 时兜底停止线程，避免调用方提前离开作用域后遗留后台轮询。
    fn drop(&mut self) {
        self.stop();
    }
}

fn watch_loop(
    index: Arc<Mutex<AppIndex>>,
    interval: Duration,
    sender: Sender<WatchEvent>,
    stop: Arc<(Mutex<bool>, Condvar)>,
) {
    loop {
        if is_stopped(&stop) {
            break;
        }
        let result = {
            let mut guard = index.lock().unwrap_or_else(|error| error.into_inner());
            guard.refresh_if_changed()
        };
        let event = match result {
            Ok(Some(report)) => Some(WatchEvent::Updated(report)),
            Ok(None) => None,
            Err(error) => Some(WatchEvent::Failed(error)),
        };
        if let Some(event) = event
            && sender.send(event).is_err()
        {
            break;
        }
        let (lock, condition) = &*stop;
        let guard = lock.lock().unwrap_or_else(|error| error.into_inner());
        if *guard {
            break;
        }
        let (guard, _) = condition
            .wait_timeout_while(guard, interval, |stopped| !*stopped)
            .unwrap_or_else(|error| error.into_inner());
        if *guard {
            break;
        }
    }
}

fn is_stopped(stop: &Arc<(Mutex<bool>, Condvar)>) -> bool {
    let (lock, _) = &**stop;
    let stopped = lock.lock().unwrap_or_else(|error| error.into_inner());
    *stopped
}
