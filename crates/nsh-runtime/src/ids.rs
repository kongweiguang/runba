// @author kongweiguang

//! 运行时内部标识与时间工具。
//!
//! 合同要求 request/call/subscription ID 为合法的小写 UUID（版本 1–8、变体 8–b）。
//! 宿主侧 ID 只用于单进程关联，不需要密码学不可预测；这里用时间、进程号与原子计数
//! 混合生成 v4 格式，避免为一个关联 ID 引入额外随机数依赖。真正敏感的随机数仍由
//! `HostServices::random_bytes` 交给受控宿主服务，不能复用这个关联生成器。

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

/// 进程内单调 UUID 生成器；克隆共享同一计数，避免多实例拿到相同 callId。
#[derive(Debug, Clone)]
pub struct UuidFactory {
    salt: u64,
    counter: std::sync::Arc<AtomicU64>,
}

impl UuidFactory {
    /// 以进程号和时间初始化盐值；仅用于进程内唯一关联，不宣称安全随机。
    pub fn new() -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos() as u64)
            .unwrap_or(0);
        Self {
            salt: nanos ^ ((std::process::id() as u64) << 32),
            counter: std::sync::Arc::new(AtomicU64::new(1)),
        }
    }

    /// 生成下一个合法的小写 RFC 4122 v4 形状 UUID。
    pub fn next(&self) -> String {
        let seq = self.counter.fetch_add(1, Ordering::Relaxed);
        let mut state = self
            .salt
            .wrapping_add(seq.wrapping_mul(0x9E37_79B9_7F4A_7C15));
        let mut bytes = [0u8; 16];
        for chunk in bytes.chunks_mut(8) {
            state = splitmix64(state);
            chunk.copy_from_slice(&state.to_le_bytes());
        }
        bytes[6] = (bytes[6] & 0x0f) | 0x40;
        bytes[8] = (bytes[8] & 0x3f) | 0x80;
        format!(
            "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
            bytes[0],
            bytes[1],
            bytes[2],
            bytes[3],
            bytes[4],
            bytes[5],
            bytes[6],
            bytes[7],
            bytes[8],
            bytes[9],
            bytes[10],
            bytes[11],
            bytes[12],
            bytes[13],
            bytes[14],
            bytes[15]
        )
    }
}

impl Default for UuidFactory {
    /// 与 `new` 一致，便于测试与组合根使用默认构造。
    fn default() -> Self {
        Self::new()
    }
}

/// SplitMix64 混合函数，保证相邻计数生成差异明显的字节。
fn splitmix64(mut value: u64) -> u64 {
    value = value.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut mixed = value;
    mixed = (mixed ^ (mixed >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    mixed ^ (mixed >> 31)
}

/// 当前 Unix 毫秒时间；报告与日志使用真实时间，测试不依赖其精度。
pub fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}
