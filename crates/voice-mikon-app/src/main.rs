//! 应用入口。
//!
//! 翻译自 `VoiceMikonCSharp.App/Program.cs`。
//!
//! ## 三种运行形态
//!
//! * **默认（GUI）**：装配整条链，主线程跑消息循环。覆盖层 / 面板窗口的接入点见
//!   [`host::AppHost::install_windows`]。
//! * **无头自检**（命令行 `--headless`）：装配整条链，等引擎就绪后**干净退出** ——
//!   退出码 `0` = 就绪，`2` = 引擎加载失败 / 超时。它不是常驻服务，
//!   也**不注册全局热键**（装配完就退，占着全局资源会污染用户环境）。
//! * **无界面常驻服务**（配置 `ui_mode = "headless"`，且命令行没给 `--headless`）：
//!   装配整条链，**注册全局热键**，不建窗口也不建托盘，等 Ctrl+C / 退出信号后
//!   按顺序收尾。
//!
//! ⚠ 两条"无界面"来路必须分开：C# 那边本来就是两条路（`RunHeadless` 自检 /
//! `RunConsoleService` 常驻）。合成一个标志就等于把常驻档砍了 —— 没有热键，
//! 用户根本没法触发录音。
//!
//! ## 控制台
//!
//! 本 bin 是 **GUI 子系统**（`#![windows_subsystem = "windows"]`）：双击运行时没有
//! 控制台窗口，程序安静地在后台跑；从 cmd / PowerShell 启动时子进程**继承**父控制台
//!（GUI 子系统只是"不自己开窗口"），输出照常可见。
//!
//! 兜底再调一次 [`try_attach_parent_console`]：父进程没把控制台传下来（标准句柄不可用）
//! 时，附加一次就能拿到。
//!
//! ⚠ **已经有可用的标准输出时绝不能附加**：输出被重定向成管道 / 文件时（测试、脚本），
//! 附加会把输出改道到父控制台，**管道里的内容就丢了** —— 自动化读不到「引擎就绪」
//! 这类关键字。不附加，继承下来的句柄本来就指向该去的地方。输出统一 UTF-8
//!（Rust 默认），重定向时字节是确定的。
//!
//! ## 命令行
//!
//! * `--headless` 无头自检
//! * `--timeout <秒>` 等待引擎就绪的上限（默认 300）
//! * `--backend minimax|local` 覆盖配置里的后端（**不写回配置文件**）
//! * `--config <路径>` 覆盖配置文件路径
//! * `--mock` 本地后端走 mock（**不加载真模型**）
//! * `--replay <wav>` **测试用**：拿 WAV 文件代替麦克风，按真实时序回放
//! * `--disable-gpu` / `--enable-gpu` 面板 WebView2 的硬件加速（默认关）

// 双击运行不该弹控制台窗口：GUI 子系统只是"不自己开窗口"，父控制台照常继承。
// ⚠ 加了这一行之后，双击启动时标准句柄是空的 —— 写法细节见 `try_attach_parent_console`。
#![windows_subsystem = "windows"]

mod host;
mod options;

use std::ffi::c_void;
use std::io::Write;
use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::{Duration, Instant};

use voice_mikon_core::Config;
use voice_mikon_shell::clipboard::ClipboardService;
use voice_mikon_shell::native::{self, LoopExit};
use voice_mikon_shell::dpi;
use voice_mikon_utils::{get_logger, install_panic_hook, setup_log, Paths};

use crate::host::{AppHost, RunMode};
use crate::options::AppOptions;

// ---------------------------------------------------------------- 控制台

/// `AttachConsole` 的"附加到父进程"参数（`(DWORD)-1`）。
const ATTACH_PARENT_PROCESS: u32 = 0xFFFF_FFFF;

/// `GetStdHandle` 的标准输出句柄 id。
const STD_OUTPUT_HANDLE: i32 = -11;

// SAFETY: 只声明我们真正用到的那两个 Win32 入口。kernel32 已经由依赖链链接进进程
//（`host.rs` 用的是同一套写法），这里不引入新库。
#[link(name = "kernel32")]
extern "system" {
    fn AttachConsole(dw_process_id: u32) -> i32;
    fn GetStdHandle(n_std_handle: i32) -> *mut c_void;
}

/// 标准输出句柄是不是可用的（管道 / 文件 / 继承下来的控制台都算）。
fn has_usable_std_handle() -> bool {
    // SAFETY: 纯句柄查询，无参数、无副作用；返回 NULL 或 INVALID_HANDLE_VALUE 就是"不可用"。
    let handle = unsafe { GetStdHandle(STD_OUTPUT_HANDLE) };
    !handle.is_null() && handle as isize != -1
}

/// 附加到父进程的控制台（GUI 子系统用）。
///
/// ⚠ **必须在任何输出之前调用**：Rust 的 stdout / stderr 是**懒初始化并缓存句柄**的
///（第一次写时才 `GetStdHandle`），附加晚了 std 还攥着那个空句柄，输出就写不到父控制台了。
/// C# 那边没有这个约束 —— `Console` 每次写都现查句柄，所以它可以在打过日志之后再
/// `SetOut` 重设；Rust 侧只能抢在第一次输出之前。
///
/// 第一段判断是**硬规矩**：已经有可用标准输出时**绝不附加** —— 输出被重定向成管道时
///（测试、脚本），附加会把输出改道到父控制台，管道里的内容就丢了。
///
/// 双击启动时没有父控制台，附加也会失败 → 保持静默：实测（rustc 1.99.1）标准句柄为空时
/// `println!` / `eprintln!` 写入失败会被 std 静默吞掉、不会 panic，所以不需要再把句柄
/// 指向 NUL 之类的兜底。
fn try_attach_parent_console() {
    if has_usable_std_handle() {
        return;
    }

    // SAFETY: 参数是固定常量；失败（没有父控制台）直接返回，不做任何补偿 —— 那正是双击。
    if unsafe { AttachConsole(ATTACH_PARENT_PROCESS) } == 0 {
        return;
    }

    // 附加成功后标准句柄要重新拿一遍（对应 C# 的 `Console.SetOut`）：std 接下来第一次
    // 写时取到的就是父控制台的句柄。
    // SAFETY: 同上，纯句柄查询，无副作用。
    let _ = unsafe { GetStdHandle(STD_OUTPUT_HANDLE) };
}

/// 无头自检的轮询间隔（对齐 C# 版）。
const HEADLESS_POLL_MS: u64 = 200;

/// 无头自检等待引擎就绪的默认上限（秒）—— 命令行给了非法值时兜底。
const DEFAULT_TIMEOUT_SECONDS: f64 = 300.0;

fn main() -> ExitCode {
    // 抢在**任何输出之前**（理由见 `try_attach_parent_console`）：std 的 stdout 是
    // 懒初始化并缓存句柄的，附加晚了就白附。管道 / 继承下来的控制台在这里直接返回。
    try_attach_parent_console();

    // 紧随其后、**早于任何业务装配**：启动期（参数解析、配置加载、窗口创建）的 panic
    // 同样要留痕。排在 `try_attach_parent_console` 之后，是为了让接管下来的默认 hook 还能
    // 把 panic 打到父控制台；双击运行时没有控制台，写进日志的那份是唯一线索。
    install_panic_hook();

    let args: Vec<String> = std::env::args().skip(1).collect();
    let options = AppOptions::parse(&args);

    match run(&options) {
        Ok(code) => ExitCode::from(code),
        Err(err) => {
            eprintln!("voice-mikon: 启动失败: {err}");
            ExitCode::from(1)
        }
    }
}

fn run(options: &AppOptions) -> Result<u8, String> {
    // ---- 1) DPI 感知 —— 必须在**任何窗口创建之前** ----
    // 声明晚了，已经建出来的窗口不会被追溯改感知模式：高 DPI 屏上尺寸和字体全错。
    // 第 2 步就要建剪贴板 owner 窗口（第一个窗口），所以这一步只能更早。
    let dpi_mode = dpi::set_dpi_awareness();

    // ---- 2) 剪贴板 owner 窗口：**必须在主线程**，且排在配置 + 日志之前 ----
    // （`docs/core-api.md` §1：装配顺序每一步都不能换位置。）
    // owner 窗口归创建它的线程；线程退出窗口就没了，而 Windows 在 owner 窗口销毁时
    // **连带清空剪贴板** —— 写在录音线程上会把"识别结果留在剪贴板"这个兜底直接废掉。
    let clipboard = Arc::new(ClipboardService::new());

    // ---- 3) 配置 + 日志（之后才有地方写日志）----
    Paths::ensure_dirs();
    let config_path = options
        .config_path
        .as_deref()
        .map(str::trim)
        .filter(|path| !path.is_empty())
        .map(Path::new);
    let mut config = Config::load(config_path);

    // 命令行覆盖后端（**不写回配置文件** —— 那是一次性覆盖，不是用户改的设置）。
    if let Some(backend) = options.backend.as_deref() {
        config.backend = backend.trim().to_ascii_lowercase();
    }

    setup_log(Paths::log_path(), &config.log_level);
    let log = get_logger("main");
    log.info("=".repeat(60));
    log.info(format!(
        "Voice Mikon 启动  热键={}  模型={}  后端={}  DPI={dpi_mode:?}",
        config.hotkey, config.model, config.backend
    ));

    // ---- 形态分流 ----
    // 命令行 `--headless` 是**自检**（装配完就退出），优先于配置；
    // 配置 `ui_mode = "headless"` 是**无界面常驻服务**（有热键、没窗口、没托盘）。
    // （面板里的"无界面"档 —— 那个值到不了 GUI，只能改 config 手动开启。）
    let mode = if options.headless {
        RunMode::SelfCheck
    } else if config.ui_mode.trim().eq_ignore_ascii_case("headless") {
        RunMode::Service
    } else {
        RunMode::Gui
    };

    // ---- 4 / 5 / 6) 通知出口 → controller → presenter ----
    let mut host = AppHost::new(options.clone(), config, mode, clipboard)?;

    // ---- 7) 覆盖层 / 面板窗口（接入点；两档无界面形态都不建窗）----
    // 必须在热键与引擎启动**之前**：动作回传的运行时要先于任何窗口注册，
    // 接线层订阅 presenter 的那一刻初始状态就会投出去（窗口按需创建）。
    host.install_windows();

    // ---- 8) 热键 + 托盘，9) 引擎启动（后台加载模型，主流程不阻塞）----
    host.start();

    // Ctrl+C 走与托盘 / 面板**同一条**收尾路径。
    host.watch_ctrl_c();

    let code = match mode {
        RunMode::SelfCheck => run_headless(&host, options),
        RunMode::Service => run_service(&host),
        RunMode::Gui => run_gui(),
    };

    // 所有退出路都从这一条收尾：presenter → 热键 → controller → 剪贴板。
    host.shutdown();

    // 托盘「重启」：收尾全部做完之后才拉新实例（热键已注销、模型已卸载）。
    host.spawn_restart_if_requested();

    // 自动化读的是管道里的关键字，退出前确保刷出去。
    let _ = std::io::stdout().flush();

    Ok(code)
}

/// GUI 形态：主线程跑消息循环，直到收到退出请求（`WM_QUIT`）。
fn run_gui() -> u8 {
    match native::run_message_loop() {
        LoopExit::Quit => {}
        LoopExit::Failed(code) => {
            get_logger("main").warning(format!("主线程消息循环异常退出（GetMessageW 返回 {code}）"));
        }
    }

    0
}

/// 无界面常驻服务：装配整条链，阻塞等退出信号（Ctrl+C 走 `watch_ctrl_c` 汇到
/// `QuitSignal`）。收尾顺序与 GUI 档同一条（`host.shutdown()`）。
///
/// 主线程**不跑消息循环** —— 热键有自己的线程与循环（`HotKeyWindow::start`），
/// 退出信号靠条件变量醒（`AppHost::wait_for_quit`），所以 `WM_QUIT` 投失败是预期的。
fn run_service(host: &AppHost) -> u8 {
    get_logger("main").info("无界面服务已启动。按 Ctrl+C 退出。");
    host.wait_for_quit();
    0
}

/// 无头自检（**只给命令行 `--headless`**）：等引擎就绪（或失败 / 超时）后**干净退出**。
///
/// 退出码：`0` = 就绪；`2` = 引擎加载失败 / 超时 / 中途收到退出请求。
fn run_headless(host: &AppHost, options: &AppOptions) -> u8 {
    // 超时值来自命令行：负数 / NaN / 无穷都要规整掉 —— `Duration::from_secs_f64`
    // 拿到这些值会 panic，自检不该死在参数上。
    let timeout = if options.timeout_seconds.is_finite() && options.timeout_seconds > 0.0 {
        options.timeout_seconds
    } else {
        DEFAULT_TIMEOUT_SECONDS
    };
    get_logger("main").info(format!("无头模式已启动(等待引擎就绪,上限 {timeout:.0} 秒)"));

    let deadline = Instant::now() + Duration::from_secs_f64(timeout);
    loop {
        let health = host.controller().state_snapshot().backend_health;

        if health.is_ready() {
            println!("[无头] 引擎就绪");
            return 0;
        }

        if health.is_failed() {
            println!("[无头] 引擎加载失败: {}", health.reason);
            return 2;
        }

        // Ctrl+C 打断自检：按"没就绪"算（2），但照样走完整条收尾。
        if host.quit_requested() {
            println!("[无头] 收到退出请求(引擎还没就绪)");
            return 2;
        }

        if Instant::now() >= deadline {
            println!("[无头] 等待引擎就绪超时");
            return 2;
        }

        std::thread::sleep(Duration::from_millis(HEADLESS_POLL_MS));
    }
}
