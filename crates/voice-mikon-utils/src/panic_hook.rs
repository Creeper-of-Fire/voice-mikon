//! Panic 记录：把每一条 panic 的完整信息追加进运行日志（[`Paths::log_path()`]）。
//!
//! ## 为什么需要它
//!
//! `voice-mikon` 是 GUI 子系统程序（`#![windows_subsystem = "windows"]`）：双击运行时
//! 没有控制台，标准错误句柄为空，默认 panic hook 打到 stderr 的那一行**直接丢弃**。
//! 于是"程序跑一阵子自己停了"在日志里什么痕迹都没有 —— 分不清是崩溃、是进程被杀、
//! 还是被别的东西顶掉。这份记录就是为了让崩溃在日志里留下可读证据。
//!
//! ## 为什么不走 [`crate::log`]
//!
//! logger 的写路径要抢一把进程级互斥锁，而 panic 可能发生在**任何线程的任何位置** ——
//! 包括某条线程正持有这把锁的临界区里，或者发生在 logger 初始化之前。hook 里再去抢
//! 同一把锁会死锁（panic hook 里死锁 = 进程卡死，连退出都做不到），所以这里每次独立以
//! 追加方式打开文件，不依赖任何进程内状态。
//!
//! ## 边界
//!
//! * hook 只**记录**，不改变 panic 的默认走向：记完照旧调用接管下来的默认 hook，
//!   unwind、进程退出码、`panic = "abort"` 的行为一个字都不改。
//! * 写文件失败一律静默：hook 里再 panic 会直接 abort，还可能递归 —— 诊断手段不该把
//!   被诊断的程序搞死。
//! * hook 是进程级的，**所有线程**的 panic 都会走到这里，包括被 `catch_unwind` 吞掉的
//!   那些（hook 在 unwind 之前执行）。

use std::any::Any;
use std::backtrace::Backtrace;
use std::fs::OpenOptions;
use std::io::Write;
use std::panic::{self, PanicHookInfo};
use std::sync::Once;

use crate::paths::Paths;

/// 保证 hook 只装一次。
///
/// 包装式 hook 重复安装会层层套娃（每装一次就把上一个包进去），同一条 panic 会被写
/// 多遍，日志里看起来像"连续多次 panic"。
static INSTALL_PANIC_HOOK: Once = Once::new();

/// 安装 panic 记录 hook（重复调用只生效一次）。
///
/// 装机时机由调用方保证**越早越好**：启动期（参数解析、配置加载、窗口创建）的 panic
/// 同样需要留痕。
pub fn install_panic_hook() {
    INSTALL_PANIC_HOOK.call_once(|| {
        let default_hook = panic::take_hook();
        panic::set_hook(Box::new(move |panic_info: &PanicHookInfo<'_>| {
            // 先写文件、再交给默认 hook：默认 hook 之后进程可能立刻终止
            //（`panic = "abort"`、栈展开到 main 退出），记录必须先落盘。
            write_panic_record(panic_info);
            default_hook(panic_info);
        }));
    });
}

/// 把一条 panic 追加进运行日志；任何一步失败都静默放弃。
fn write_panic_record(panic_info: &PanicHookInfo<'_>) {
    let path = Paths::log_path();
    if let Some(directory) = path.parent() {
        let _ = std::fs::create_dir_all(directory);
    }

    let Ok(mut file) = OpenOptions::new().create(true).append(true).open(&path) else {
        return;
    };

    let _ = write!(file, "{}", format_panic_record(panic_info));
    // 进程可能马上就没了，不能指望析构 / 退出流程替我们刷盘。
    let _ = file.flush();
}

/// 拼一条 panic 记录：时间戳 + 线程名 + 位置 + 消息 + 调用栈。
fn format_panic_record(panic_info: &PanicHookInfo<'_>) -> String {
    let now = chrono::Local::now();
    let timestamp = now.format("%Y-%m-%d %H:%M:%S%.3f");
    let thread_name = std::thread::current()
        .name()
        .unwrap_or("<未命名线程>")
        .to_string();
    let location = match panic_info.location() {
        Some(location) => format!(
            "{}:{}:{}",
            location.file(),
            location.line(),
            location.column()
        ),
        None => "<位置未知>".to_string(),
    };
    let message = panic_payload_text(panic_info.payload());

    // 默认 hook 只在 `RUST_BACKTRACE` 置位时才抓栈，而双击运行时用户没地方设这个环境
    // 变量；所以这里无条件抓一份写进日志。`force_capture` 是尽力而为，拿不到符号只会
    // 输出地址，不会 panic。
    let backtrace = Backtrace::force_capture();

    format!(
        "[{timestamp}] PANIC thread={thread_name} location={location}\nmessage: {message}\nbacktrace:\n{backtrace}\n"
    )
}

/// 取出 panic payload 里的文字。
///
/// `panic!` 传字面量时 payload 是 `&'static str`，传 `format!` 的结果时是 `String`；
/// 其它类型（`panic_any` 塞进去的自定义值）拿不到内容，只能如实标注 —— 不去调它的
/// `Debug`，那等于把一段不可信的用户代码放进 hook 里执行。
fn panic_payload_text(payload: &(dyn Any + Send)) -> String {
    if let Some(text) = payload.downcast_ref::<&str>() {
        (*text).to_string()
    } else if let Some(text) = payload.downcast_ref::<String>() {
        text.clone()
    } else {
        "<payload 不是字符串>".to_string()
    }
}
