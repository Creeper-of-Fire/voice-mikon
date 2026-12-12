//! 动作回传：把窗口线程上的动作交给应用层提供的 tokio 运行时。
//!
//! say-it 在这里用 `tauri::async_runtime::spawn` / `spawn_blocking`；voice-mikon 没有
//! Tauri，宿主层也不该认识应用层，所以改成由应用层注入一个 `tokio::runtime::Handle`，
//! 动作闭包本身保持「同步、可阻塞」——业务侧要异步就在闭包里自己 `block_on` 或再 spawn。
//!
//! 移植自 henjicc/say-it（GPL-3.0-only）的 `src-tauri/src/desktop/native_common.rs::run_action`，
//! 依 GPL-3.0 第 13 条并入 voice-mikon（AGPL-3.0-or-later）。
//! SPDX-License-Identifier: AGPL-3.0-or-later
//! SPDX-FileCopyrightText: 2024 痕继痕迹 (henjicc/say-it) — GPL-3.0-only

use std::sync::OnceLock;
use tokio::runtime::Handle;

/// 应用层启动时注入的运行时句柄；`OverlaySpec::dispatch` 是无参静态方法，
/// 拿不到句柄，只能从这里取。
static RUNTIME: OnceLock<Handle> = OnceLock::new();

/// 注册动作回传用的运行时；第一次注册成功，重复注册返回 false（保留先到者）。
/// 必须在创建任何悬浮窗之前调用，否则最早一批动作会走同步回退路径。
pub fn set_action_runtime(handle: Handle) -> bool {
    RUNTIME.set(handle).is_ok()
}

/// 已注册的运行时句柄；未注册时为 None。
pub fn action_runtime() -> Option<&'static Handle> {
    RUNTIME.get()
}

/// 在给定运行时上执行动作；动作可阻塞（写盘、起停录音），所以投到 blocking 线程池，
/// 不占异步 worker。调用方必须立即返回——窗口线程不能被动作拖住。
pub fn run_action(handle: &Handle, action: impl FnOnce() + Send + 'static) {
    handle.spawn_blocking(action);
}

/// `OverlaySpec::dispatch` 的入口：已注册运行时则异步回传；未注册则退回
/// say-it 在 Windows 上的行为——在调用线程上同步执行。
///
/// 同步回退不是摆设：离屏快照测试里动作必须当场生效（否则场景断言的悬停/收起态
/// 会晚一拍），嵌入式场景也可能根本没有 tokio 运行时。
pub fn dispatch(action: impl FnOnce() + Send + 'static) {
    match RUNTIME.get() {
        Some(handle) => run_action(handle, action),
        None => action(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dispatch_runs_synchronously_without_a_registered_runtime() {
        let ran = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = ran.clone();
        dispatch(move || flag.store(true, std::sync::atomic::Ordering::SeqCst));
        assert!(ran.load(std::sync::atomic::Ordering::SeqCst));
    }

    #[test]
    fn run_action_executes_on_the_given_runtime() {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .expect("构建测试运行时失败");
        let (tx, rx) = std::sync::mpsc::channel();
        run_action(&runtime.handle().clone(), move || {
            let _ = tx.send(42);
        });
        assert_eq!(rx.recv_timeout(std::time::Duration::from_secs(5)), Ok(42));
    }
}
