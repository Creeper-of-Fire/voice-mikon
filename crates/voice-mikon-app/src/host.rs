//! 装配链 + 退出收尾。
//!
//! 翻译自 `VoiceMikonCSharp.App/AppHost.cs`；装配顺序的唯一依据是 `docs/core-api.md` §1。
//!
//! ## 装配链（顺序有讲究，每一步都不能换位置）
//!
//! | # | 做什么 | 为什么必须在这个位置 |
//! |---|---|---|
//! | 1 | DPI 感知 | 必须在**任何窗口**创建之前 —— 实际落在 `main.rs`（比这里更早） |
//! | 2 | 剪贴板 owner 窗口 | owner 窗口归创建它的线程；线程退出窗口就没了，而 Windows 在 owner 窗口销毁时**连带清空剪贴板** |
//! | 3 | 配置 + 日志 | 之后才有地方写日志 —— 也在 `main.rs` |
//! | 4 | 通知出口 | 拒绝 / 失败路径都要落到它（`data/notify.log`） |
//! | 5 | controller | 业务核心 |
//! | 6 | presenter | 翻译层，装在 controller 之后 |
//! | 7 | 覆盖层 / 面板窗口 | **接入点**，见 [`AppHost::install_windows`] |
//! | 8 | 热键 + 托盘 | 热键是全局资源；注册失败只发通知，不影响程序 |
//! | 9 | 引擎启动 | 后台加载模型，主流程不阻塞 |
//!
//! ## 退出顺序（同样不能换）
//!
//! `presenter.shutdown()` → `hotkey.stop()` → `controller.shutdown()` → `clipboard.release_ownership()`。
//! 三条退出路（托盘菜单 / 面板按钮 / Ctrl+C）都汇到 [`AppHost::shutdown`] 这一条。

use std::collections::HashMap;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use parking_lot::{Condvar, Mutex};

use voice_mikon_audio::{CpalMicProbe, FileReplayRecorder, Recorder, RecordingStore};
use voice_mikon_core::controller::{
    kinds, BackendFactory, ControllerDeps, RecorderFactory, RecorderHandle, RecordingSaver,
    BACKEND_MINIMAX,
};
use voice_mikon_core::panel::{PanelConfig, PanelCore, PanelPresenter};
use voice_mikon_core::traits::{
    AsrBackend, Clipboard, DrainableRecorder, Injector, LevelSource,
    Recorder as RecorderTrait, RecorderStopResult,
};
use voice_mikon_core::{
    hotkey_binding, AppState, Config, CoreController, DisplayPayload, Notification,
    NotificationHub, VoiceBarPresenter,
};
use voice_mikon_core::notify::FIELD_REASON;
use voice_mikon_engines::local::LocalBackend;
use voice_mikon_engines::minimax::MinimaxBackend;
use voice_mikon_engines::streaming::make_preview_engine;
use voice_mikon_overlay::binding::{self, Hooks};
use voice_mikon_panel::{PanelHost, PanelOptions};
use voice_mikon_shell::clipboard::ClipboardService;
use voice_mikon_shell::hotkey::HotKeyWindow;
use voice_mikon_shell::inject::Win32Injector;
use voice_mikon_shell::tray::{TrayIcon, TrayIconState, TrayMenuEntry};
use voice_mikon_utils::{get_logger, Paths};

use crate::options::AppOptions;

// ---------------------------------------------------------------- 常量

/// 全局热键的注册 id（同一个窗口里可以注册多枚，用它区分）。
const HOTKEY_ID: i32 = 1;

/// 托盘菜单 key —— 与文案一一对应，回调按 key 分发（key 名沿用 C# 的 `OnTrayMenuItem`）。
const TRAY_KEY_RECORD: &str = "record";
const TRAY_KEY_SETTINGS: &str = "settings";
const TRAY_KEY_RELOAD_MIC: &str = "reload_mic";
const TRAY_KEY_OPEN_CONFIG: &str = "open_config";
const TRAY_KEY_OPEN_LOG: &str = "open_log";
const TRAY_KEY_RESTART: &str = "restart";
const TRAY_KEY_QUIT: &str = "quit";

/// `WM_QUIT`：投给主线程的消息队列，让 `run_message_loop` 的 `GetMessageW` 返回 0。
const WM_QUIT: u32 = 0x0012;

// ---------------------------------------------------------------- 退出信号

/// 退出请求的统一入口。
///
/// 三条退出路（托盘菜单 / 面板按钮 / Ctrl+C）**都**走 `request()`：
/// 置标志 + 唤醒主线程。标志是幂等的，重复请求不会把收尾做两遍。
pub struct QuitSignal {
    requested: AtomicBool,
    /// 主线程 id —— 退出请求来自别的线程时，用它把 `WM_QUIT` 投回主线程的消息队列。
    main_thread_id: u32,
    /// 阻塞等待用的锁 + 条件变量。
    ///
    /// 只给**无界面常驻档**用：那一档主线程没有消息循环，`WM_QUIT` 投进去也没人取，
    /// 只能靠条件变量醒（C# 那边是 `ManualResetEventSlim.Wait()`，同款语义）。
    wait_lock: Mutex<()>,
    wait_cv: Condvar,
}

impl QuitSignal {
    /// 记下**当前线程**作为主线程（必须是跑消息循环的那一条）。
    fn new() -> Self {
        Self {
            requested: AtomicBool::new(false),
            // SAFETY: 纯线程查询，无参数、无副作用。
            main_thread_id: unsafe { GetCurrentThreadId() },
            wait_lock: Mutex::new(()),
            wait_cv: Condvar::new(),
        }
    }

    /// 请求退出（幂等）。可以在任何线程调用。
    pub fn request(&self) {
        if self.requested.swap(true, Ordering::SeqCst) {
            return;
        }

        // 唤醒阻塞在 `wait()` 上的主线程（无界面常驻档没有消息循环）。
        // ⚠ 必须**持锁再 notify**：等待方是"持锁检查 → wait 原子放锁"，这样唤醒不会丢。
        {
            let _guard = self.wait_lock.lock();
            self.wait_cv.notify_all();
        }

        // GUI 形态下主线程阻塞在 GetMessageW，不唤醒它就永远退不出去。
        // ⚠ 不能用 PostQuitMessage：它只投给**调用线程自己**的队列，
        // 从托盘线程 / Ctrl+C 线程调用等于投给了没人读的那条线程。
        // SAFETY: main_thread_id 是启动时在本线程上取到的真实线程 id；
        // PostThreadMessageW 不阻塞、不等待目标线程处理完，参数全是数值。
        let posted = unsafe { PostThreadMessageW(self.main_thread_id, WM_QUIT, 0, 0) };
        if posted == 0 {
            // 无头自检没有消息循环，这里失败是预期内的（轮询会发现标志）。
            get_logger("main").debug("投 WM_QUIT 失败（主线程可能没有消息队列）");
        }
    }

    /// 是否已经请求过退出。
    pub fn is_requested(&self) -> bool {
        self.requested.load(Ordering::SeqCst)
    }

    /// 阻塞等退出请求（无界面常驻档的主线程用）。
    ///
    /// 自检档不用它 —— 那一档要边等引擎就绪边看退出标志（轮询），不能死等。
    pub fn wait(&self) {
        let mut guard = self.wait_lock.lock();
        while !self.is_requested() {
            self.wait_cv.wait(&mut guard);
        }
    }
}

// SAFETY: 只声明我们真正用到的那一个 Win32 入口。user32 / kernel32 已经由
// 依赖链里的 windows crate 链接进进程，这里不引入新库。
#[link(name = "kernel32")]
extern "system" {
    fn GetCurrentThreadId() -> u32;
}

#[link(name = "user32")]
extern "system" {
    fn PostThreadMessageW(id_thread: u32, msg: u32, wparam: usize, lparam: isize) -> i32;
}

// ---------------------------------------------------------------- 窗口接入点

/// 窗口动作的收口。
///
/// 托盘菜单 / 球菜单 / 面板按钮都来自**别的线程**（托盘线程 / 动作回传的 blocking 池），
/// 而窗口各自有自己的 UI 线程：覆盖层是宿主层起的 `voice-mikon-native-overlay`，面板是
/// `PanelHost::open` 现起的 `panel-ui`（WebView2 的 COM 对象是 STA 的，只能在那条线程上用）。
/// **没有一个窗口建在主线程上** —— 主线程只负责跑消息循环 / 自检轮询。
/// 把这两个动作收成一个可替换的闭包，调用方那一侧不用关心窗口在哪条线程上。
#[derive(Clone)]
pub struct UiBridge {
    quit: Arc<QuitSignal>,
    open_panel: Arc<dyn Fn() + Send + Sync>,
    launch_qr_scanner: Arc<dyn Fn() + Send + Sync>,
}

impl UiBridge {
    /// 默认实现：窗口 crate 还没就绪，两个动作只落一条日志。
    ///
    /// 刻意留成**空动作**而不是 `todo!()`：这条路径是用户点得出来的
    /// （托盘菜单），真到那一步不该 panic 把进程带走。
    #[allow(dead_code)]
    pub fn new(quit: Arc<QuitSignal>) -> Self {
        Self {
            quit,
            open_panel: Arc::new(|| {
                get_logger("main").info("「设置」：面板窗口还没接进来（voice-mikon-panel 未就绪）");
            }),
            launch_qr_scanner: Arc::new(|| {
                get_logger("main").info("「二维码扫描」：附属工具还没接进来");
            }),
        }
    }

    /// 换掉「打开面板」的实现（等 `voice-mikon-panel` 就绪后由装配层接上）。
    #[allow(dead_code)]
    pub fn with_open_panel(mut self, action: impl Fn() + Send + Sync + 'static) -> Self {
        self.open_panel = Arc::new(action);
        self
    }

    /// 换掉「二维码扫描」的实现（附属工具是**独立进程**，拉起后不等它、不看它的输出）。
    #[allow(dead_code)]
    pub fn with_qr_scanner(mut self, action: impl Fn() + Send + Sync + 'static) -> Self {
        self.launch_qr_scanner = Arc::new(action);
        self
    }

    fn open_panel(&self) {
        (self.open_panel)();
    }

    /// 「二维码扫描」的入口 —— C# 里它挂在**球菜单**（`binder.QrScanRequested`），
    /// 托盘菜单没有这一项，所以这里暂时没人调；等覆盖层接进来就走这条。
    #[allow(dead_code)]
    fn launch_qr_scanner(&self) {
        (self.launch_qr_scanner)();
    }

    fn quit(&self) {
        self.quit.request();
    }
}

// ---------------------------------------------------------------- 运行形态

/// 运行形态 —— 决定"装配哪些东西"与"什么时候退出"。
///
/// ⚠ 三档的差别不只是窗口：**常驻档必须注册全局热键**，否则用户根本没有办法触发录音，
/// 这一档就成了"没窗口就残缺"。自检档反过来**绝不能**注册热键 —— 它装配完就退出，
/// 占着全局资源会污染用户环境，还会让"退出后马上重启"注册失败。
///
/// 两条"无界面"来路（命令行 `--headless` / 配置 `ui_mode = "headless"`）在 C# 里是
/// 分开的（`RunHeadless` 自检 vs `RunConsoleService` 常驻），这里同样不能合成一个标志。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunMode {
    /// 默认：覆盖层 + 面板 + 托盘 + 热键，主线程跑消息循环，等 `WM_QUIT`。
    Gui,
    /// 命令行 `--headless`：**自检**。装配整条链，等引擎就绪后干净退出（退出码 0 / 2）。
    /// 不建窗、不建托盘、**不注册热键**。
    SelfCheck,
    /// 配置 `ui_mode = "headless"`：**无界面常驻服务**。装配整条链，不建窗也不建托盘，
    /// 但**注册全局热键**，等 Ctrl+C / 退出信号后按顺序收尾。
    Service,
}

impl RunMode {
    /// 装覆盖层 / 面板窗口吗。
    pub fn has_windows(self) -> bool {
        matches!(self, RunMode::Gui)
    }

    /// 建托盘图标吗 —— 托盘是**界面**（要用户去点），无界面常驻档不建：
    /// 留一枚点不动的图标在任务栏上，那不叫"无界面"。
    pub fn has_tray(self) -> bool {
        matches!(self, RunMode::Gui)
    }

    /// 注册全局热键吗 —— 两档常驻都要（没有它用户没法触发录音），自检档不要。
    pub fn has_hotkey(self) -> bool {
        matches!(self, RunMode::Gui | RunMode::Service)
    }
}

// ---------------------------------------------------------------- 主机

/// 装配好的整条链。
pub struct AppHost {
    #[allow(dead_code)]
    options: AppOptions,
    /// 运行形态（决定建不建窗口 / 托盘 / 热键）。
    mode: RunMode,
    /// 全程序**唯一**的一份配置：控制器 / presenter / 面板拿的是同一个句柄。
    /// 面板改了设置，控制器下一轮录音现读到的就是新值。
    config: Arc<Mutex<Config>>,
    notifier: NotificationHub,
    clipboard: Arc<dyn Clipboard>,
    controller: Arc<CoreController>,
    /// 包在 `Arc` 里：覆盖层接线层要拿走一份（`binding::install` 的签名是 `Arc<VoiceBarPresenter>`）。
    presenter: Arc<VoiceBarPresenter>,
    /// 同上：面板窗口按需创建，但 presenter 常驻（订阅只订一次）。
    panel_presenter: Arc<PanelPresenter>,
    /// 覆盖层接线层的句柄（收尾时停止响应）。
    overlay: Option<binding::OverlayBinding>,
    /// 覆盖层动作回传用的 tokio 运行时 —— 句柄交给宿主层之后必须一直活着。
    overlay_runtime: Option<tokio::runtime::Runtime>,
    /// 当前的面板窗口（按需创建、关闭即销毁；同一时刻只该有一个）。
    panel: Arc<Mutex<Option<PanelHost>>>,
    /// 全局热键窗口（自检档不注册 —— 常驻两档都要）。
    hotkey: Option<Arc<HotKeyWindow>>,
    /// 托盘图标（自检档与无界面常驻档都不建）。
    ///
    /// 包在 `Arc` 里：状态订阅的回调要 `'static` 长驻，托盘本身又要留给 host 收尾 ——
    /// 共享同一个对象最省事（`TrayIcon` 自身就是 `Send + Sync`，不需要裸指针转发）。
    tray: Option<Arc<TrayIcon>>,
    ui: UiBridge,
    quit: Arc<QuitSignal>,
    /// 退出收尾只做一次。
    finalized: AtomicBool,
    /// 托盘「重启」置位：收尾全部做完之后才拉新实例
    ///（热键是全局资源，旧实例没注销就起新的，新实例注册热键会失败）。
    restart_requested: Arc<AtomicBool>,
}

impl AppHost {
    /// 装配整条链（装配链第 4 / 5 / 6 步；1、2、3 步在 `main.rs`）。
    ///
    /// ⚠ **必须在主线程调用**：剪贴板 owner 窗口归创建它的线程（由 `main.rs` 在第 2 步建好传进来）。
    pub fn new(
        options: AppOptions,
        config: Config,
        mode: RunMode,
        clipboard: Arc<ClipboardService>,
    ) -> Result<Self, String> {
        let log = get_logger("main");

        // ---- 2) 剪贴板 owner 窗口：**必须在主线程创建**（`main.rs` 已经建好）----
        // owner 窗口归创建它的线程，线程退出窗口就没了，而 Windows 在 owner 窗口
        // 销毁时会**连带清空剪贴板** —— 写在录音线程上会把"识别结果留在剪贴板"
        // 这个兜底直接废掉。建窗发生在日志就绪之前，所以这里只补一条警告。
        if clipboard.owner_window() == 0 {
            log.warning("剪贴板 owner 窗口建不出来：写入会降级为无 owner（功能不受影响）");
        }
        let clipboard: Arc<dyn Clipboard> = clipboard;

        // ---- 4) 通知出口 ----
        let notifier = NotificationHub::default();
        notifier.subscribe(print_notification);
        log.info(format!("通知出口: {}", Paths::notify_log_path().display()));

        // 配置只有一份真相：控制器 / presenter / 面板共享同一个句柄。
        let config = Arc::new(Mutex::new(config));

        // 回放模式（--replay，测试用）下**不碰麦克风**：探测会真的开采集流占住音频端点
        // （每个候选设备 2 秒），夜里跑测试不该动用户的麦克风。留存也关掉 —— 回放的是
        // 同一段音频，再存一遍只会污染 data/recordings/，还会触发轮转删掉用户真正的录音。
        let replay_path = options
            .replay_path
            .as_deref()
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .map(PathBuf::from);
        let replay = replay_path.is_some();
        if let Some(path) = replay_path.as_deref() {
            if !path.is_file() {
                // 不静默：路径写错要在启动时就看得见（真到录音那一轮还会再报一次）。
                log.error(format!(
                    "--replay 指定的文件不存在: {}（回放模式不会回落到麦克风）",
                    path.display()
                ));
            } else {
                log.info(format!("回放模式: 用 {} 代替麦克风(不探测音频设备)", path.display()));
            }
        }

        // ---- 5) controller ----
        let backend_factory = make_backend_factory(Arc::clone(&config), options.mock);
        let recorder_factory = make_recorder_factory(replay_path, notifier.clone());
        let injector: Arc<dyn Injector> =
            Arc::new(Win32Injector::with_notifier(Arc::clone(&clipboard), notifier.clone()));

        let mut deps = ControllerDeps::new(
            Arc::clone(&config),
            backend_factory,
            recorder_factory,
            injector,
        )
        .with_notifier(notifier.clone())
        .with_clipboard(Arc::clone(&clipboard))
        .with_preview_engine_factory(Box::new(make_preview_engine));

        if !replay {
            let (explicit, hints) = {
                let cfg = config.lock();
                (cfg.input_device.and_then(|d| i32::try_from(d).ok()), cfg.device_hints.clone())
            };
            deps = deps.with_mic_probe(Arc::new(CpalMicProbe::new(explicit, hints)));

            // 录音留存（调试用）：存盘失败绝不影响主流程。
            let saver: RecordingSaver = Box::new(|audio: &[i16], rate: u32| {
                match RecordingStore::save_recording(audio, rate) {
                    Ok(path) => path,
                    Err(err) => {
                        // 留存失败不影响这一轮识别，但"没存上"对复盘是实打实的损失：
                        // 那一段音频不会再来一次，日后排查"预览零出字"就没有素材可比对。
                        // 藏在 debug 里等于默认用户永远不需要它 —— 用 WARNING 让人看得见。
                        get_logger("main").warning(format!("录音留存失败: {err}"));
                        None
                    }
                }
            });
            deps = deps.with_recording_saver(saver);
        }

        let controller = Arc::new(CoreController::new(deps));
        controller.subscribe_state(print_state);

        // MiniMax 的 key 只在装配期看一眼**长度** —— 绝不进配置文件、绝不进日志正文。
        // 后端自己在 load 时再读一次（环境变量优先，data/.env 兜底）。
        if config.lock().backend.trim().eq_ignore_ascii_case(BACKEND_MINIMAX) {
            let key = MinimaxBackend::load_api_key(None);
            log.info(if key.is_empty() {
                "MiniMax API key: 未配置（设 MINIMAX_API_KEY 或写 data/.env）".to_string()
            } else {
                format!("MiniMax API key: 已就绪（长度 {}）", key.chars().count())
            });
        }

        // ---- 6) presenter ----
        let presenter = Arc::new(VoiceBarPresenter::new(
            Arc::clone(&controller),
            Arc::clone(&config),
            notifier.clone(),
        ));
        presenter.install();
        // 覆盖层接线层（install_windows）会自己再订阅一次；这一条只负责控制台留痕。
        presenter.on_display_mode(print_display_mode);

        // 面板的 presenter 是**纯逻辑**（voice-mikon-core）；窗口那层（voice-mikon-panel）在 install_windows 接。
        let panel_presenter = Arc::new(PanelPresenter::new(
            Arc::clone(&controller) as Arc<dyn PanelCore>,
            Some(Arc::clone(&config) as Arc<dyn PanelConfig>),
            notifier.clone(),
        ));
        panel_presenter.install();

        let quit = Arc::new(QuitSignal::new());
        let ui = UiBridge::new(Arc::clone(&quit))
            .with_qr_scanner(qr_scanner_launcher(notifier.clone()));

        Ok(Self {
            options,
            mode,
            config,
            notifier,
            clipboard,
            controller,
            presenter,
            panel_presenter,
            overlay: None,
            overlay_runtime: None,
            panel: Arc::new(Mutex::new(None)),
            hotkey: None,
            tray: None,
            ui,
            quit,
            finalized: AtomicBool::new(false),
            restart_requested: Arc::new(AtomicBool::new(false)),
        })
    }

    /// 控制器（自检轮询 / 面板都要它）。
    pub fn controller(&self) -> &Arc<CoreController> {
        &self.controller
    }

    /// 退出请求是否已经来过（无头自检的轮询要看它）。
    pub fn quit_requested(&self) -> bool {
        self.quit.is_requested()
    }

    /// 窗口接入点（装配链第 7 步）。
    ///
    /// ⚠ 窗口**不在主线程上**：覆盖层自带一条高优先级 UI 线程（`voice-mikon-native-overlay`），
    /// 面板每次打开现起一条 `panel-ui` 线程。这一步只把两头接上，真正的建窗发生在
    /// 第一条命令投进去的时候（宿主层按需建窗）。
    ///
    /// * **覆盖层**：`set_action_runtime` → `binding::install(presenter, hooks)`。
    ///   ⚠ 顺序不能换：动作运行时必须早于任何窗口（否则最早一批动作会退化成
    ///   在窗口线程上同步执行）；`presenter.install()` 已经先于这里做过
    ///   （订阅即投递，接线层再订阅才推得出初始状态）。
    /// * **面板**：托盘「设置」与球菜单「设置」都走 `UiBridge::with_open_panel`。
    ///   WebView2 用户数据目录由 voice-mikon-panel 自己指到 `Paths::webview_dir()`（portable），
    ///   `options.disable_gpu` 经 `PanelOptions` 传到 WebView2 环境上。
    ///
    /// 自检档与无界面常驻档都不建任何窗口（后者只有热键 + 控制台留痕）。
    pub fn install_windows(&mut self) {
        if !self.mode.has_windows() {
            return;
        }
        let log = get_logger("main");

        // ---- 动作回传的运行时：必须早于任何悬浮窗 ----
        // 窗口线程把用户动作投到 blocking 池（动作会同步推进控制器，绝不能在窗口线程上跑）。
        match tokio::runtime::Builder::new_multi_thread().enable_all().build() {
            Ok(runtime) => {
                voice_mikon_overlay::native_win::action::set_action_runtime(runtime.handle().clone());
                self.overlay_runtime = Some(runtime);
            }
            Err(err) => log.error(format!(
                "动作回传用的 tokio 运行时起不来（覆盖层动作会退化为在窗口线程上同步执行）: {err}"
            )),
        }

        // ---- 覆盖层接线 ----
        let hooks = self.make_overlay_hooks();
        self.overlay = Some(binding::install(Arc::clone(&self.presenter), hooks));

        // ---- 面板：presenter 常驻，窗口按需创建 ----
        // 「关闭」只关面板（不是退出程序）；「退出」与托盘 / 球菜单汇到同一条收尾路径。
        let for_close = Arc::clone(&self.panel);
        self.panel_presenter.on_close(move || {
            if let Some(host) = for_close.lock().take() {
                host.close();
            }
        });
        let quit = Arc::clone(&self.quit);
        self.panel_presenter.on_quit(move || {
            get_logger("main").info("面板请求退出");
            quit.request();
        });
        // 面板改了界面形态 → 球当场收 / 露（只写配置的话用户点了没反应）。
        let presenter = Arc::clone(&self.presenter);
        self.panel_presenter.on_ui_mode(move |mode| presenter.apply_ui_mode(mode));
        // 面板改了预览开关 → 胶囊当场重读配置并推事件（只写配置的话文字条不会当场变）。
        let for_preview = Arc::clone(&self.presenter);
        self.panel_presenter.on_preview_changed(move || for_preview.reload_preview_enabled());
        // 面板改了主题 → 胶囊 presenter 现读配置并推事件（值以配置为准）。
        // 覆盖层只订阅 presenter 这一条主题路径，装配层不再直推窗口。
        let for_theme = Arc::clone(&self.presenter);
        self.panel_presenter.on_theme(move |_theme| for_theme.reload_theme());

        // 托盘「设置」与球菜单「设置」走同一个入口。
        let open_panel: Arc<dyn Fn() + Send + Sync> = {
            let presenter = Arc::clone(&self.panel_presenter);
            let config = Arc::clone(&self.config);
            let slot = Arc::clone(&self.panel);
            let disable_gpu = self.options.disable_gpu;
            Arc::new(move || open_panel_window(&presenter, &config, &slot, disable_gpu))
        };
        let for_tray = Arc::clone(&open_panel);
        self.ui = self.ui.clone().with_open_panel(move || for_tray());

        log.info("覆盖层与面板接线完成");
    }

    /// 覆盖层接线层做不了、必须由装配层接手的事。
    fn make_overlay_hooks(&self) -> Hooks {
        // 球的位置记忆：存相对工作区的逻辑偏移 + 设备名（绝对坐标在多屏不同缩放下没意义）。
        let for_save = Arc::clone(&self.config);
        let save_orb_position: Arc<dyn Fn(&str, &str) + Send + Sync> =
            Arc::new(move |geometry: &str, device: &str| {
                let mut cfg = for_save.lock();
                cfg.orb.geometry = geometry.to_string();
                cfg.orb.monitor = device.to_string();
                if let Err(err) = cfg.save(None) {
                    get_logger("main").error(format!("保存球的位置失败: {err}"));
                }
            });

        let for_load = Arc::clone(&self.config);
        let load_orb_position: Arc<dyn Fn() -> (String, String) + Send + Sync> =
            Arc::new(move || {
                let cfg = for_load.lock();
                (cfg.orb.geometry.clone(), cfg.orb.monitor.clone())
            });

        // 文字条选中：把选中段写进剪贴板（原生窗口没有浏览器那套"选中即可复制"）。
        // 选中的是哪一段由 presenter 说了算（它知道文字条上此刻显示什么）——
        // 装配层不自己缓存一份文本，那份缓存必然与屏幕脱节。
        let for_selection = Arc::clone(&self.presenter);
        let clipboard = Arc::clone(&self.clipboard);
        let text_selected: Arc<dyn Fn(u32, u32) + Send + Sync> =
            Arc::new(move |start: u32, len: u32| {
                let Some(text) = for_selection.bar_selection(start, len) else {
                    return;
                };
                if !clipboard.write_text(&text).ok {
                    get_logger("main").warning("文字条选中段写不进剪贴板");
                }
            });

        // 通知：presenter 已经原样转过一次，控制台打印由 NotificationHub 的订阅负责；
        // 这里只留一条不含正文的痕迹（通知正文可能带识别原文）。
        let notification: Arc<dyn Fn(&Notification) + Send + Sync> =
            Arc::new(|note: &Notification| {
                get_logger("main").debug(format!("覆盖层收到通知: {} | {}", note.level, note.kind));
            });

        let quit = Arc::clone(&self.quit);
        let quit_app: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            get_logger("main").info("球菜单：退出");
            quit.request();
        });

        let open_panel: Arc<dyn Fn() + Send + Sync> = {
            let presenter = Arc::clone(&self.panel_presenter);
            let config = Arc::clone(&self.config);
            let slot = Arc::clone(&self.panel);
            let disable_gpu = self.options.disable_gpu;
            Arc::new(move || open_panel_window(&presenter, &config, &slot, disable_gpu))
        };

        Hooks {
            open_panel: Some(open_panel),
            // 附属工具都是**独立进程**：只 spawn，不引用它们的任何类型。
            launch_qr_scanner: Some(Arc::clone(&self.ui.launch_qr_scanner)),
            launch_screen_pen: Some(Arc::new(screen_pen_launcher(self.notifier.clone()))),
            quit_app: Some(quit_app),
            save_orb_position: Some(save_orb_position),
            load_orb_position: Some(load_orb_position),
            notification: Some(notification),
            text_selected: Some(text_selected),
        }
    }

    /// 起托盘 + 热键 + 引擎（装配链第 8 / 9 步）。
    ///
    /// 顺序不能换：热键是全局资源，注册得太早会在退出时跟"引擎卸载"抢时间。
    pub fn start(&mut self) {
        let log = get_logger("main");

        // ---- 托盘（界面形态的一部分，必须在热键之前就位）----
        // 无界面常驻档也不建：托盘是界面，留个点不动的图标不叫"无界面"。
        if self.mode.has_tray() {
            self.start_tray();
        }

        // ---- 8) 热键（独立线程）----
        // ⚠ 常驻两档都要注册；自检档不注册（理由见 `RunMode`）。
        if self.mode.has_hotkey() {
            self.start_hotkey();
        }

        // ---- 9) 引擎启动（后台加载模型，主流程不阻塞）----
        self.controller.start();

        let hotkey = self.config.lock().hotkey.clone();
        log.info(format!("已就绪。按 {hotkey} 开始录音,再按一次结束。"));
    }

    /// 建托盘图标 + 右键菜单（失败只发通知，不拖垮程序）。
    fn start_tray(&mut self) {
        let ui = self.ui.clone();
        let controller = Arc::clone(&self.controller);
        let restart = Arc::clone(&self.restart_requested);

        // 菜单项与默认项（左键单击托盘图标）走**同一个**分发 —— 对齐 C# 的
        // `MenuItemActivated` / `DefaultItemActivated` 都进 `OnTrayMenuItem`。
        // ⚠ 回调在**托盘线程**上跑：这里做的都是同步动作（重新探测麦克风要 2 秒），
        // 与 C# 在 UI 线程上同步做完是同一个取舍 —— 放热键路径上会把用户说话的开头吃掉。
        let handle = move |key: &str| match key {
            TRAY_KEY_RECORD => controller.toggle_recording(),
            TRAY_KEY_SETTINGS => ui.open_panel(),
            TRAY_KEY_RELOAD_MIC => controller.reload_mic(),
            TRAY_KEY_OPEN_CONFIG => open_in_shell(&Paths::config_path()),
            TRAY_KEY_OPEN_LOG => open_in_shell(&Paths::log_path()),
            TRAY_KEY_RESTART => {
                get_logger("main").info("托盘菜单：重启");
                // 只置标记 + 走同一条退出路；新实例等收尾做完再拉（见 spawn_restart_if_requested）。
                restart.store(true, Ordering::SeqCst);
                ui.quit();
            }
            TRAY_KEY_QUIT => {
                get_logger("main").info("托盘菜单：退出");
                ui.quit();
            }
            _ => {}
        };

        let tray = Arc::new(TrayIcon::new(handle.clone(), handle));

        tray.set_icon_directory(resolve_tray_icon_dir());
        // 菜单项 / 顺序 / 默认项 / 分隔线逐项照 C# 的 `GuiHost.StartTray`：
        // 7 项、没有分隔线、第一项是默认项。（C# 托盘里**没有**「二维码扫描」——
        // 那条在球菜单，见 `UiBridge::launch_qr_scanner`。）
        tray.set_menu(vec![
            TrayMenuEntry::default_item("开始 / 停止录音", TRAY_KEY_RECORD),
            TrayMenuEntry::item("设置", TRAY_KEY_SETTINGS),
            TrayMenuEntry::item("重新探测麦克风", TRAY_KEY_RELOAD_MIC),
            TrayMenuEntry::item("打开配置文件", TRAY_KEY_OPEN_CONFIG),
            TrayMenuEntry::item("查看日志", TRAY_KEY_OPEN_LOG),
            TrayMenuEntry::item("重启", TRAY_KEY_RESTART),
            TrayMenuEntry::item("退出", TRAY_KEY_QUIT),
        ]);

        if let Err(err) = tray.start() {
            get_logger("main").error(format!("托盘启动失败(菜单功能将不可用): {err}"));
            self.notifier.notify("error", kinds::TRAY_FAILED, "托盘图标创建失败");
            return;
        }

        // 图标状态跟着 controller 的状态走（灰 / 红 / 黄）。
        let tray_for_state = Arc::clone(&tray);
        self.controller.subscribe_state(move |state: &AppState| {
            tray_for_state.set_state(tray_state_for(&state.state));
        });

        self.tray = Some(tray);
    }

    /// 起热键线程并注册配置里的热键（失败只发通知，不影响程序）。
    fn start_hotkey(&mut self) {
        let log = get_logger("main");
        let spec = self.config.lock().hotkey.clone();

        // 解析失败只发通知 —— 热键串来自用户配置，写错了不该把程序搞死。
        let parsed = match hotkey_binding::parse(&spec) {
            Ok(parsed) => parsed,
            Err(err) => {
                self.notifier.notify(
                    "warning",
                    kinds::HOTKEY_INVALID,
                    format!("热键 {spec} 解析失败: {err}"),
                );
                return;
            }
        };

        let controller = Arc::clone(&self.controller);
        let notifier = self.notifier.clone();
        let window = match HotKeyWindow::start(move |_id: i32| {
            // 回调在热键线程上跑，panic 不能穿过去；controller 内部已经拦过一层，
            // 这里再兜一层，保证"热键按了没反应"能落到通知上而不是把热键线程带走。
            let result = catch_unwind(AssertUnwindSafe(|| controller.toggle_recording()));
            if let Err(payload) = result {
                let reason = panic_text(payload);
                let mut fields = HashMap::new();
                fields.insert(FIELD_REASON.to_string(), reason);
                notifier.publish(
                    "error",
                    kinds::HOTKEY_CALLBACK_FAILED,
                    "快捷键触发的动作失败了",
                    fields,
                );
            }
        }) {
            Ok(window) => Arc::new(window),
            Err(err) => {
                log.error(format!("热键窗口起不来: {err}"));
                self.notifier.notify(
                    "warning",
                    kinds::HOTKEY_FAILED,
                    format!("热键 {spec} 注册失败: {err}"),
                );
                return;
            }
        };

        // 注册失败（组合键被别的程序占了 —— 比如用户自己的 C# 版 voice-mikon 正开着）
        // 只发一条通知，程序照常跑。
        if let Err(err) = window.register(HOTKEY_ID, parsed.modifiers, parsed.vk) {
            log.warning(format!("热键 {spec} 没注册上,只能用别的办法触发录音: {err}"));
            self.notifier.notify(
                "warning",
                kinds::HOTKEY_FAILED,
                format!("热键 {spec} 注册失败: {err}"),
            );
        }

        // 退出时由 controller 也会再停一次（幂等）；这里挂上是为了"两条路都别漏"。
        let for_stop = Arc::clone(&window);
        self.controller.attach_hotkey_stop(Box::new(move || for_stop.stop()));

        self.hotkey = Some(window);
    }

    /// 拦下 Ctrl+C，汇到与托盘菜单 / 面板按钮**同一条**收尾路径。
    ///
    /// 默认行为是立刻杀进程（退出顺序一步都走不完，热键和剪贴板都留尾巴）。
    /// tokio 的 signal 在 Windows 上装的是 `SetConsoleCtrlHandler`：收到 Ctrl+C 只唤醒
    /// 等待者，不再让默认 handler 杀进程。独立线程 + current-thread runtime ——
    /// 主线程要留给消息循环 / 自检轮询。
    pub fn watch_ctrl_c(&self) {
        let quit = Arc::clone(&self.quit);
        let spawned = std::thread::Builder::new()
            .name("voice-mikon-app-ctrlc".to_string())
            .spawn(move || {
                let Ok(runtime) = tokio::runtime::Builder::new_current_thread().enable_all().build()
                else {
                    get_logger("main").warning("起 Ctrl+C 监听的 runtime 失败");
                    return;
                };

                // 连按 Ctrl+C 必须**接住**而不是静默丢弃：收尾是幂等的，再请求一次是安全的。
                // 更要紧的是这条线程不能退 —— 它一结束 runtime 就卸载 tokio 装的
                // `SetConsoleCtrlHandler`,第二次 Ctrl+C 会落回默认 handler 直接杀进程,
                // 收尾（停热键 / 归还剪贴板）一步都走不完。
                runtime.block_on(async move {
                    loop {
                        if tokio::signal::ctrl_c().await.is_err() {
                            get_logger("main").warning("Ctrl+C 监听出错,不再等待");
                            break;
                        }
                        get_logger("main").info("收到 Ctrl+C");
                        quit.request();
                    }
                });
            });

        if let Err(err) = spawned {
            get_logger("main").warning(format!("起 Ctrl+C 监听线程失败: {err}"));
        }
    }

    /// 请求退出（面板按钮 / 托盘菜单 / Ctrl+C 都汇到这一条）。
    #[allow(dead_code)]
    pub fn request_quit(&self) {
        get_logger("main").info("收到退出请求");
        self.quit.request();
    }

    /// 阻塞等退出请求（无界面常驻服务档的主线程用 —— 那一档没有消息循环）。
    pub fn wait_for_quit(&self) {
        self.quit.wait();
    }

    /// 收尾全部做完之后拉新实例（只在托盘「重启」置位时）。
    ///
    /// 为什么不在菜单回调里直接拉:热键是全局资源,旧实例还没注销就起新的,
    /// 新实例注册热键会失败（C# 版踩过:退出后马上重启注册冲突）。
    ///
    /// 带着**原始命令行参数**再起一个（`AppOptions::raw_args`）——
    /// 解析过的开关再拼回去容易漏,所以留了一份原样。
    pub fn spawn_restart_if_requested(&self) {
        if !self.restart_requested.load(Ordering::SeqCst) {
            return;
        }

        let log = get_logger("main");
        let Ok(exe) = std::env::current_exe() else {
            log.error("重启失败: 拿不到当前进程路径");
            return;
        };

        match Command::new(exe)
            .args(&self.options.raw_args)
            .current_dir(Paths::project_dir())
            .spawn()
        {
            Ok(_) => log.info("已拉起新实例"),
            Err(ex) => log.error(format!("重启失败: {ex}")),
        }
    }

    /// 退出收尾（幂等）。顺序照 `docs/core-api.md` §1，**不能换**。
    pub fn shutdown(&self) {
        if self.finalized.swap(true, Ordering::SeqCst) {
            return;
        }

        // 1) 先停"往界面推东西" —— 推给一个没人看的界面没有意义，还会拖慢退出。
        // 接线层先停：presenter 的 on_* 只增不减（没有退订入口），只能"停止响应"。
        if let Some(overlay) = self.overlay.as_ref() {
            overlay.shutdown();
        }
        // 面板窗口开着就关掉 —— 程序要退了，面板不能留着。
        if let Some(panel) = self.panel.lock().take() {
            panel.close();
        }
        self.presenter.shutdown();
        self.panel_presenter.shutdown();
        // 托盘图标一定要删：进程退出后图标还在 = 托盘里留一枚点不动的死图标。
        if let Some(tray) = self.tray.as_ref() {
            tray.shutdown();
        }

        // 2) 再注销热键 —— 它是全局资源，占着不放的话，"退出后马上重启"
        //    会因为注册冲突而失败。
        if let Some(hotkey) = self.hotkey.as_ref() {
            hotkey.stop();
        }

        // 3) core 收尾（里面还会再停一次热键 —— 幂等）
        self.controller.shutdown();

        // 4) 剪贴板 owner 窗口随进程退出被销毁时，Windows 会连带清空剪贴板 ——
        //    注入失败时留在剪贴板里的识别结果就没了。
        //    退出前先把所有权交还系统（owner 置 NULL），内容留住。
        self.clipboard.release_ownership();

        get_logger("main").info("退出收尾完成");
    }
}

impl Drop for AppHost {
    fn drop(&mut self) {
        self.shutdown();
    }
}

// ---------------------------------------------------------------- 装配用的工厂

/// 后端工厂：按 kind（`local` / `minimax`）造一颗**未加载**的后端。
///
/// 每轮现造是控制器的规矩（切换时"造新的 → 加载新的 → 卸旧的"），工厂捕获的只有配置。
fn make_backend_factory(config: Arc<Mutex<Config>>, mock: bool) -> BackendFactory {
    Box::new(move |kind: &str| -> Arc<dyn AsrBackend> {
        let cfg = config.lock();
        if kind == BACKEND_MINIMAX {
            // MiniMax **没有** context biasing 通道，热词这一路不注入（后端自己会明说）。
            return Arc::new(MinimaxBackend::new(
                cfg.minimax_model.clone(),
                cfg.minimax_base_url.clone(),
            ));
        }

        Arc::new(
            LocalBackend::new(cfg.model_root.clone(), cfg.model.clone())
                .with_language(cfg.language.clone())
                .with_hotwords(cfg.hotwords.clone(), Some(Paths::hotwords_path()))
                // 自检 / 测试不能加载真模型：一来用户的 voice-mikon 正占着显存，
                // 二来真模型加载要几十秒。
                .with_mock(mock),
        )
    })
}

/// 录音器工厂：Core 只认接口，具体设备在这里接进去。
fn make_recorder_factory(
    replay_path: Option<PathBuf>,
    notifier: NotificationHub,
) -> RecorderFactory {
    Box::new(move |device: Option<i32>| -> RecorderHandle {
        if let Some(path) = replay_path.as_deref() {
            // 测试用的回放器：按真实时序把 WAV 喂进 Core（块粒度与真录音器一致）。
            // **不回落**：文件不存在 / 格式不对就报出来，绝不偷偷改用麦克风。
            return match FileReplayRecorder::new(path, 0) {
                Ok(recorder) => RecorderHandle::Drainable(Box::new(recorder)),
                Err(err) => {
                    get_logger("main").error(format!("回放器造不出来: {err}"));
                    notifier.notify("error", kinds::RECORDING_FAILED, format!("回放模式不可用: {err}"));
                    RecorderHandle::Drainable(Box::new(UnavailableRecorder {
                        reason: err,
                        native_rate: 0,
                    }))
                }
            };
        }

        // 控制器给的是"探测出来的端点序号"，负数当"没给"（自动挑选）。
        let index = device.filter(|d| *d >= 0).map(|d| d as usize);
        RecorderHandle::Drainable(Box::new(Recorder::new(index, 0)))
    })
}

/// 起不来的录音器：任何一轮录音都在 `start()` 上明确失败。
///
/// 存在只为"回放文件坏了"这一种情况 —— 工厂签名返回不了 `Err`，
/// 又绝不能静默改用真麦克风（那会让"夜里跑测试"真的去开用户的麦克风）。
struct UnavailableRecorder {
    reason: String,
    native_rate: u32,
}

impl LevelSource for UnavailableRecorder {
    fn levels(&self) -> Vec<f64> {
        Vec::new()
    }

    fn noise_floor(&self) -> Option<f64> {
        None
    }

    fn elapsed(&self) -> f64 {
        0.0
    }
}

impl RecorderTrait for UnavailableRecorder {
    fn start(&mut self) -> Result<(), String> {
        Err(self.reason.clone())
    }

    fn stop(&mut self) -> RecorderStopResult {
        RecorderStopResult { samples: Vec::new(), sample_rate: self.native_rate }
    }

    fn snapshot(&self) -> Vec<i16> {
        Vec::new()
    }

    fn native_rate(&self) -> u32 {
        self.native_rate
    }
}

impl DrainableRecorder for UnavailableRecorder {
    fn drain_chunks(&mut self) -> Vec<i16> {
        Vec::new()
    }
}

// ---------------------------------------------------------------- 小工具

/// 用系统默认程序打开一个文件（托盘「打开配置文件」/「查看日志」）。
///
/// 对齐 C# 的 `Process.Start(UseShellExecute = true)`。这里走 `explorer.exe <文件>`:
/// 它把文件交给默认程序,参数不经 shell 解析 —— 路径里有空格 / `&` 都不会被吃掉
///（`cmd /C start` 会被 `&` 当成命令分隔符）。
fn open_in_shell(path: &std::path::Path) {
    let log = get_logger("main");
    if !path.is_file() {
        log.warning(format!("要打开的文件不存在: {}", path.display()));
        return;
    }

    if let Err(ex) = Command::new("explorer.exe").arg(path).spawn() {
        log.error(format!("打开文件失败: {ex}"));
    }
}

/// 打开设置面板（托盘「设置」与球菜单「设置」都走这里）。
///
/// 面板**按需创建、关闭即销毁**；已经开着就不重复建。
/// ⚠ `PanelHost::open` 会阻塞到窗口与 WebView2 都建好 —— 调用线程必须是
/// 托盘线程 / 动作回传的 blocking 线程，绝不能是面板自己的 `panel-ui` 线程。
fn open_panel_window(
    presenter: &Arc<PanelPresenter>,
    config: &Arc<Mutex<Config>>,
    slot: &Arc<Mutex<Option<PanelHost>>>,
    disable_gpu: bool,
) {
    let log = get_logger("main");

    // 已经开着：激活到前面就行，别重复建（对齐 C# 的 `_panel.Activate()`）。
    let existing = slot.lock().as_ref().filter(|host| host.is_open()).cloned();
    if let Some(host) = existing {
        if host.activate() {
            log.info("设置面板已经开着，激活到前面");
            return;
        }
        // 投不出去 = 面板刚被关掉：落到下面重新建一个。
    }

    // 位置记忆必须**建窗时就有**：窗口是在显示之前就摆好位的。
    let options = {
        let cfg = config.lock();
        PanelOptions {
            theme: cfg.theme.clone(),
            saved_geometry: cfg.panel_geometry.clone(),
            saved_monitor: cfg.panel_monitor.clone(),
            disable_gpu,
        }
    };

    let for_saver = Arc::clone(config);
    let saver = move |geometry: &str, monitor: &str| {
        let mut cfg = for_saver.lock();
        cfg.panel_geometry = geometry.to_string();
        cfg.panel_monitor = monitor.to_string();
        if let Err(err) = cfg.save(None) {
            get_logger("main").error(format!("保存面板位置失败: {err}"));
        }
    };

    match PanelHost::open(Arc::clone(presenter), options, saver) {
        Ok(host) => {
            log.info("设置面板已打开");
            *slot.lock() = Some(host);
        }
        Err(err) => log.error(format!("打开设置面板失败: {err}")),
    }
}

/// 「屏幕画板」：拉起 `companions/ScreenPen/` **独立进程**（与二维码扫描同一套语义）。
///
/// 零 import：主程序只 `spawn` 它，不引用它的任何类型；不等它、不看它的输出、不管它的死活
/// —— 第三方画板的许可证与本仓库无关。工具缺失时**明确报错并报路径**（不静默、不崩）。
fn screen_pen_launcher(notifier: NotificationHub) -> impl Fn() + Send + Sync + 'static {
    move || {
        let log = get_logger("main");
        log.info("屏幕画板：收到菜单请求");

        let expected = std::env::current_exe().ok().and_then(|exe| {
            exe.parent().map(|dir| dir.join("companions").join("ScreenPen").join("ScreenPen.exe"))
        });

        let Some(exe) = expected else {
            notifier.notify("error", kinds::SCREEN_PEN_LAUNCH_FAILED, "拿不到程序目录,找不到屏幕画板工具");
            return;
        };

        if !exe.is_file() {
            log.error(format!("屏幕画板工具不见了: {}", exe.display()));
            notifier.notify(
                "error",
                kinds::SCREEN_PEN_MISSING,
                format!("屏幕画板工具缺失：{}", exe.display()),
            );
            return;
        }

        let mut cmd = Command::new(&exe);
        if let Some(dir) = exe.parent() {
            cmd.current_dir(dir);
        }

        match cmd.spawn() {
            Ok(_) => log.info(format!("屏幕画板：已拉起附属工具({})", exe.display())),
            Err(ex) => {
                log.error(format!("拉起屏幕画板工具失败: {ex}"));
                notifier.notify(
                    "error",
                    kinds::SCREEN_PEN_LAUNCH_FAILED,
                    format!("拉起屏幕画板工具失败：{ex}"),
                );
            }
        }
    }
}

/// 「二维码扫描」：拉起 `companions/QrScanner/` **独立进程**。
///
/// 零 import:主程序只 `spawn` 它,不引用它的任何类型;不等它、不看它的输出、不管它的死活
/// —— 它崩了不影响主程序。工具缺失时**明确报错并报路径**（不静默、不崩）。
fn qr_scanner_launcher(notifier: NotificationHub) -> impl Fn() + Send + Sync + 'static {
    move || {
        let log = get_logger("main");
        // 入口先落一条:排查时能区分「菜单根本没走到这里」与「走到了但后面炸了」。
        log.info("二维码扫描：收到菜单请求");

        let expected = std::env::current_exe().ok().and_then(|exe| {
            exe.parent().map(|dir| dir.join("companions").join("QrScanner").join("QrScanner.exe"))
        });

        let Some(exe) = expected else {
            notifier.notify("error", kinds::QR_SCANNER_LAUNCH_FAILED, "拿不到程序目录,找不到二维码扫描工具");
            return;
        };

        if !exe.is_file() {
            log.error(format!("二维码扫描工具不见了: {}", exe.display()));
            notifier.notify(
                "error",
                kinds::QR_SCANNER_MISSING,
                format!("二维码扫描工具缺失：{}", exe.display()),
            );
            return;
        }

        let mut cmd = Command::new(&exe);
        if let Some(dir) = exe.parent() {
            cmd.current_dir(dir);
        }

        match cmd.spawn() {
            Ok(_) => log.info(format!("二维码扫描：已拉起附属工具({})", exe.display())),
            Err(ex) => {
                log.error(format!("拉起二维码扫描工具失败: {ex}"));
                notifier.notify(
                    "error",
                    kinds::QR_SCANNER_LAUNCH_FAILED,
                    format!("拉起二维码扫描工具失败：{ex}"),
                );
            }
        }
    }
}

/// 托盘表情图标的目录。
///
/// 两个候选：exe 同目录的 `tray/`（发布形态，图标跟着 exe 走）与仓库里的
/// `crates/voice-mikon-app/resources/tray`（开发形态，资源已在位）。都没有就返回 `None` ——
/// 托盘会回落到 GDI 现画的麦克风图标，不至于托盘空着。
///
/// ⚠ 图标是 TYPE-MOON 的 IP，**不可商用**（见仓库根 `NOTICE.md`）。
fn resolve_tray_icon_dir() -> Option<PathBuf> {
    let exe_dir = std::env::current_exe().ok()?.parent()?.to_path_buf();
    let candidates = [
        exe_dir.join("tray"),
        Paths::project_dir().join("crates").join("voice-mikon-app").join("resources").join("tray"),
    ];
    candidates.into_iter().find(|dir| dir.is_dir())
}

/// controller 状态 → 托盘图标状态（对照 C# 的 `ToTrayIconState`）。
fn tray_state_for(app_state: &str) -> TrayIconState {
    match app_state {
        voice_mikon_core::AppStates::RECORDING => TrayIconState::Recording,
        voice_mikon_core::AppStates::PROCESSING => TrayIconState::Processing,
        // 模型还在加载：标黄，让用户知道"按了没反应"是因为还没起来。
        voice_mikon_core::AppStates::STARTING => TrayIconState::Warn,
        _ => TrayIconState::Idle,
    }
}

/// 把 panic 载荷还原成一句话（写通知用）。
fn panic_text(payload: Box<dyn std::any::Any + Send>) -> String {
    if let Some(text) = payload.downcast_ref::<&str>() {
        return (*text).to_string();
    }
    if let Some(text) = payload.downcast_ref::<String>() {
        return text.clone();
    }
    "未知异常".to_string()
}

// ---------------------------------------------------------------- 控制台输出

/// 状态快照打印（对齐 C# 的 `PrintState`）。
fn print_state(state: &AppState) {
    let health = &state.backend_health;
    let detail = if health.reason.is_empty() { String::new() } else { format!(" ({})", health.reason) };
    let model = if state.model.is_empty() { "-" } else { state.model.as_str() };
    println!(
        "[状态] {} | 后端={} | 健康={}{} | 模型={}",
        state.state, state.backend, health.status, detail, model
    );

    if !state.preview_text.is_empty() {
        println!("[预览] {}", state.preview_text);
    }
}

/// 通知打印（对齐 C# 的 `PrintNotification`）。
fn print_notification(note: &Notification) {
    println!("[通知] {} | {} | {}", note.level, note.kind, note.message);
}

/// 显示状态打印（对齐 C# 的 `OnDisplayModeChanged`）。
fn print_display_mode(mode: &str, payload: &DisplayPayload) {
    if payload.message.is_empty() {
        println!("[显示] {mode}");
    } else {
        println!("[显示] {mode} | {}", payload.message);
    }
}

