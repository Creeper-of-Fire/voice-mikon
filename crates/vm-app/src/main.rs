//! 应用入口。
//!
//! 翻译自 `VoiceMikonCSharp.App/Program.cs`。
//!
//! ## 两种运行形态
//!
//! * **默认（GUI）**：装配整条链，主线程跑消息循环。覆盖层 / 面板窗口的接入点见
//!   [`host::AppHost::install_windows`]。
//! * **无头自检**（`--headless`，或配置 `ui_mode = "headless"`）：装配整条链，
//!   等引擎就绪后**干净退出** —— 退出码 `0` = 就绪，`2` = 引擎加载失败 / 超时。
//!   它不是常驻服务。
//!
//! ## 控制台
//!
//! Rust 的 bin 默认是**控制台子系统**：从 cmd / PowerShell 启动时继承父控制台，
//! 输出照常走；双击启动时系统自己开一个控制台窗口。
//!
//! ⚠ 因此这里**不调 `AttachConsole`**：输出被重定向成管道 / 文件时，附加到父控制台
//! 会把输出改道过去，管道里的内容就丢了 —— 自动化读不到「引擎就绪」这类关键字。
//! 不附加，继承下来的句柄本来就指向该去的地方。输出统一 UTF-8（Rust 默认），
//! 重定向时字节是确定的。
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

mod host;
mod options;

use std::io::Write;
use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::{Duration, Instant};

use vm_core::Config;
use vm_shell::clipboard::ClipboardService;
use vm_shell::native::{self, LoopExit};
use vm_shell::dpi;
use vm_utils::{get_logger, setup_log, Paths};

use crate::host::AppHost;
use crate::options::AppOptions;

/// 无头自检的轮询间隔（对齐 C# 版）。
const HEADLESS_POLL_MS: u64 = 200;

/// 无头自检等待引擎就绪的默认上限（秒）—— 命令行给了非法值时兜底。
const DEFAULT_TIMEOUT_SECONDS: f64 = 300.0;

fn main() -> ExitCode {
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

    // 无头两来路：命令行 `--headless`，或者配置里的 `ui_mode=headless`
    // （面板里的"无界面"档 —— 那个值到不了 GUI，只能改 config 手动开启）。
    let headless = options.headless || config.ui_mode.trim().eq_ignore_ascii_case("headless");

    // ---- 4 / 5 / 6) 通知出口 → controller → presenter ----
    let mut host = AppHost::new(options.clone(), config, headless, clipboard)?;

    // ---- 7) 覆盖层 / 面板窗口（接入点；无头自检不建窗）----
    // 必须在热键与引擎启动**之前**：动作回传的运行时要先于任何窗口注册，
    // 接线层订阅 presenter 的那一刻初始状态就会投出去（窗口按需创建）。
    host.install_windows();

    // ---- 8) 热键 + 托盘，9) 引擎启动（后台加载模型，主流程不阻塞）----
    host.start();

    // Ctrl+C 走与托盘 / 面板**同一条**收尾路径。
    host.watch_ctrl_c();

    let code = if headless { run_headless(&host, options) } else { run_gui() };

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

/// 无头自检：等引擎就绪（或失败 / 超时）后**干净退出**。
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
