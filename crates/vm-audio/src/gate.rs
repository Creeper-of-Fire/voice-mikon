//! 设备访问锁：探测与录音互斥（进程级）。
//!
//! 翻译自 `VoiceMikonCSharp.Audio/Recorder.cs` 里的 `DeviceGate`。
//!
//! 为什么需要：探测流和录音流不能同时占用同一个音频端点，否则其中一方只拿到
//! 部分数据。用一把进程级锁串行化，并让后台探测在用户录音时主动让路。
//!
//! 为什么不用 `parking_lot::Mutex` 直接 `lock()`：录音器要 `Send`，而
//! `MutexGuard` 默认不是 `Send`。这里把"持锁"做成一个只含单元类型的令牌，
//! 真正的锁由静态量持有 —— 令牌在哪个线程 drop 都能正确放锁。

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use parking_lot::{Condvar, Mutex};

struct Gate {
    locked: Mutex<bool>,
    cv: Condvar,
}

static GATE: Gate = Gate {
    locked: parking_lot::const_mutex(false),
    cv: Condvar::new(),
};

/// 进程级"正在录音"标志：后台探测看到它就主动让路。
static IS_RECORDING: AtomicBool = AtomicBool::new(false);

/// 持锁令牌：drop 即放锁。
pub(crate) struct GateToken;

impl Drop for GateToken {
    fn drop(&mut self) {
        *GATE.locked.lock() = false;
        GATE.cv.notify_all();
    }
}

/// 尝试拿锁（超时返回 `None`）。
pub(crate) fn try_acquire(timeout: Duration) -> Option<GateToken> {
    let deadline = Instant::now() + timeout;
    let mut locked = GATE.locked.lock();

    while *locked {
        let now = Instant::now();
        if now >= deadline {
            return None;
        }
        // 虚假唤醒 / 超时都由 while 循环重新判定，条件只有一个：locked
        GATE.cv.wait_for(&mut locked, deadline - now);
    }

    *locked = true;
    Some(GateToken)
}

/// 此刻是否有录音在进行（探测据此让路）。
pub(crate) fn is_recording() -> bool {
    IS_RECORDING.load(Ordering::SeqCst)
}

/// 标记"正在录音"开始 / 结束。
pub(crate) fn set_recording(value: bool) {
    IS_RECORDING.store(value, Ordering::SeqCst);
}
