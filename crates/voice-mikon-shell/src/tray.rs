//! 托盘图标（Win32 `Shell_NotifyIcon` + `TrackPopupMenu`）。
//!
//! 翻译自 `VoiceMikonCSharp.Shell/TrayIcon.cs`。
//!
//! 和 [`crate::hotkey::HotKeyWindow`] 是同一类东西：**没有任何 UI 框架控件**，
//! 靠 Win32 消息驱动。它自己起一条线程跑消息循环 —— 托盘图标不依赖任何一个窗口，
//! 胶囊窗口关了它也该还在。
//!
//! ## 三个踩过的坑（漏了就出怪现象）
//!
//! 1. **`uCallbackMessage` 必须是自定义消息，且按 lParam 分发**。
//!    Shell 把托盘区域的**各种**鼠标交互（移动 / 按下 / 抬起 / 双击）都用这个 ID 发过来，
//!    **具体是什么事件放在 lParam 里**。用系统鼠标消息 ID（如 `WM_RBUTTONUP`）当载体，
//!    悬停（lParam = `WM_MOUSEMOVE`）也会命中那个 case → **鼠标碰到图标就弹菜单**；
//!    `WM_LBUTTONDBLCLK` 那个 case 则永远走不到。
//! 2. **弹菜单前必须 `SetForegroundWindow`**：Win32 的规矩是**只有调用菜单的窗口当时是前台窗口**，
//!    用户点别处才会自动关掉菜单。不设前台 → 菜单失去焦点也不消失，一直挂在屏幕上。
//!    弹完还要 `PostMessage(WM_NULL)` 解锁，否则下次弹不动。
//! 3. **后台线程调 `SetForegroundWindow` 会被「前台锁」拒绝** → 先 `AttachThreadInput`
//!    挂上前台线程的输入队列（**必须成对解绑**，否则键盘事件串线）。
//!
//! ## 图标尺寸必须跟任务栏那块屏的 DPI 走
//!
//! `GetSystemMetrics(SM_CXSMICON)` 返回的是**系统 DPI**（主显示器）的值；
//! 托盘图标实际画在**任务栏所在显示器**上，多屏且各屏 DPI 不同时会挑错档
//! （用户机器是 1.75 / 1.50 混搭）。正确做法：
//! `FindWindow("Shell_TrayWnd")` → `MonitorFromWindow` → `GetDpiForMonitor`
//! → `GetSystemMetricsForDpi(SM_CXSMICON, dpi)`，并且**定时复查**（任务栏拖到别的屏后要重载）。
//!
//! Windows 各档 DPI 下 `SM_CXSMICON` = ` 16 * dpi/96 `：
//! 100%=16 / 125%=20 / 150%=24 / 175%=28 / 200%=32 / 225%=36 / 250%=40 / 300%=48 / 400%=64。

use std::ffi::c_void;
use std::mem::size_of;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use parking_lot::Mutex;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, WPARAM, TRUE};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, CreatePen, CreateRoundRectRgn, CreateSolidBrush, DeleteDC,
    DeleteObject, Ellipse, FillRgn, GetDC, LineTo, MonitorFromWindow, MoveToEx, PolyBezier,
    ReleaseDC, RoundRect, SelectObject, SetBkMode, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS,
    HDC, HGDIOBJ, BI_RGB, MONITOR_DEFAULTTONEAREST, PS_SOLID, TRANSPARENT,
};
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NOTIFYICONDATAW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE,
    NIM_MODIFY, NOTIFY_ICON_DATA_FLAGS,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreateIconIndirect, CreatePopupMenu, DefWindowProcW, DestroyIcon, DestroyMenu,
    FindWindowW, GetCursorPos, GetForegroundWindow, GetSystemMetrics, GetWindowThreadProcessId,
    KillTimer, LoadImageW, PostMessageW, PostQuitMessage, SetForegroundWindow, SetTimer,
    TrackPopupMenu, HICON, HMENU, ICONINFO, IMAGE_ICON, LR_LOADFROMFILE, MF_SEPARATOR, MF_STRING,
    SM_CXSMICON, TPM_RETURNCMD, TPM_RIGHTBUTTON, WM_APP, WM_CONTEXTMENU, WM_LBUTTONDBLCLK,
    WM_LBUTTONUP, WM_NULL, WM_RBUTTONUP, WM_TIMER,
};

use crate::dpi::{dpi_for_monitor, system_metrics_for_dpi};
use crate::native::{
    create_message_only_window, destroy_window, guard_ffi_call, last_error, register_window_class,
    run_message_loop, set_window_data, wide, win32_error_text, window_data, LoopExit,
};
use voice_mikon_utils::get_logger;

/// 窗口类名 / 标题（message-only 窗口，不出现在屏幕上）。
const WINDOW_CLASS: PCWSTR = w!("VoiceMikonTrayWindow");
const WINDOW_TITLE: &str = "voice-mikon-tray";

/// 自定义消息：按当前状态 / 提示文字重画图标并 `NIM_MODIFY` 推给 Shell。
const WM_TRAY_APPLY: u32 = WM_APP + 1;

/// 自定义消息：收尾（退出前用）。
const WM_TRAY_SHUTDOWN: u32 = WM_APP + 2;

/// **托盘图标的事件回调消息**（`uCallbackMessage`）。
///
/// ⚠ **必须是自定义消息，不能用系统鼠标消息 ID** —— 见模块文档的坑 1。
/// Shell 用这个 ID 把托盘区域的**各种**鼠标交互都发过来，具体事件在 lParam 里，
/// 所以这个 ID 只是"载体"，必须按 lParam 分发。
const WM_TRAY_CALLBACK: u32 = WM_APP + 4;

/// 图标 id（同一个窗口里可以有多枚图标，用它区分）。
const TRAY_ICON_ID: u32 = 1;

/// 菜单项的命令 id 起点（`TrackPopupMenu` 用 `TPM_RETURNCMD` 直接返回它）。
const MENU_COMMAND_BASE: usize = 1000;

/// GDI 现画图标的边长（像素）。来源：tray.py 的 `make_icon` 里的 `size = 64`。
const ICON_SIZE: i32 = 64;

/// DPI 复查定时器 id / 间隔（毫秒）。
const DPI_TIMER_ID: usize = 1;
const DPI_CHECK_INTERVAL_MS: u32 = 2000;

/// `shutdown()` 最多等线程收尾多久（秒）。
const SHUTDOWN_TIMEOUT_SECONDS: f64 = 3.0;

/// 状态色（`COLORREF` = 0x00BBGGRR）。来源：tray.py 的 `STATE_COLORS`。
const COLOR_IDLE: u32 = 0x0046_4646; // rgba(70,70,70,255)
const COLOR_RECORDING: u32 = 0x0028_28C8; // rgba(200,40,40,255)
const COLOR_PROCESSING: u32 = 0x001E_A0D2; // rgba(210,160,30,255)
const COLOR_WHITE: u32 = 0x00FF_FFFF;

/// 托盘图标的状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayIconState {
    /// 待机（灰）。
    Idle,
    /// 录音中（红）。
    Recording,
    /// 识别中（黄）。
    Processing,
    /// 警告（黄）—— 与 processing 同色（Python 版 `warn` 也是这个值）。
    Warn,
    /// 错误（红）—— 与 recording 同色。
    Error,
}

impl TrayIconState {
    /// 表情图标文件名（不含扩展名）。
    fn file_stem(self) -> &'static str {
        match self {
            TrayIconState::Idle => "idle",
            TrayIconState::Recording => "recording",
            TrayIconState::Processing => "processing",
            TrayIconState::Warn => "warn",
            TrayIconState::Error => "error",
        }
    }

    /// GDI 回落图标用的状态色。
    fn color(self) -> COLORREF {
        let raw = match self {
            TrayIconState::Recording | TrayIconState::Error => COLOR_RECORDING,
            TrayIconState::Processing | TrayIconState::Warn => COLOR_PROCESSING,
            TrayIconState::Idle => COLOR_IDLE,
        };
        COLORREF(raw)
    }
}

/// 托盘菜单项。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrayMenuEntry {
    /// 显示文字。
    pub label: String,
    /// 回调时传回的标识。
    pub key: String,
    /// 是不是分隔线。
    pub is_separator: bool,
    /// 是不是默认项（左键单击托盘图标时执行）。
    pub is_default: bool,
}

impl TrayMenuEntry {
    /// 普通菜单项。
    pub fn item(label: impl Into<String>, key: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            key: key.into(),
            is_separator: false,
            is_default: false,
        }
    }

    /// 默认项（左键单击托盘图标时执行）。
    pub fn default_item(label: impl Into<String>, key: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            key: key.into(),
            is_separator: false,
            is_default: true,
        }
    }

    /// 分隔线。
    pub fn separator() -> Self {
        Self {
            label: String::new(),
            key: String::new(),
            is_separator: true,
            is_default: false,
        }
    }
}

/// 托盘起不来的原因。
#[derive(Debug, thiserror::Error)]
pub enum TrayError {
    /// 窗口类注册 / 建窗失败。
    #[error("托盘窗口建不出来：{0}")]
    WindowFailed(String),
    /// 线程没起来。
    #[error("托盘线程没起来：{0}")]
    ThreadFailed(String),
}

/// 跨线程共享的托盘状态（任何线程都能改，托盘线程只读）。
struct TrayShared {
    state: Mutex<TrayIconState>,
    tip: Mutex<String>,
    menu: Mutex<Vec<TrayMenuEntry>>,
    icon_dir: Mutex<Option<PathBuf>>,
    /// 用户选了某个菜单项。⚠ 在**托盘线程**上触发，不是 UI 线程。
    on_menu_item: Box<dyn Fn(&str) + Send + Sync>,
    /// 左键单击托盘图标时触发的默认项。⚠ 同样在托盘线程上。
    on_default_item: Box<dyn Fn(&str) + Send + Sync>,
}

/// 只属于托盘线程的状态（窗口过程通过 `GWLP_USERDATA` 拿到它）。
struct TrayThread {
    shared: Arc<TrayShared>,
    /// 当前推给 Shell 的图标句柄（只在托盘线程上用 / 销毁）。
    icon: HICON,
    /// 上一次加载图标时用的像素尺寸（变了就要重载）。
    loaded_icon_size: i32,
}

/// 托盘图标。
///
/// 用法：[`TrayIcon::new`]（带两个回调）→ [`TrayIcon::start`] →
/// [`TrayIcon::set_state`] / [`TrayIcon::set_menu`] / [`TrayIcon::set_tip`]（任意线程）
/// → 退出前 [`TrayIcon::shutdown`]（`Drop` 也会调，否则托盘里留一枚死图标）。
pub struct TrayIcon {
    shared: Arc<TrayShared>,
    hwnd: AtomicIsize,
    started: AtomicBool,
    thread: Mutex<Option<JoinHandle<()>>>,
    done: Mutex<Option<Receiver<()>>>,
}

impl TrayIcon {
    /// 建托盘对象（还没起线程）。
    ///
    /// 两个回调都在**托盘线程**上触发 —— 要动 UI / controller 的东西，调用方自己切线程。
    pub fn new<M, D>(on_menu_item: M, on_default_item: D) -> Self
    where
        M: Fn(&str) + Send + Sync + 'static,
        D: Fn(&str) + Send + Sync + 'static,
    {
        Self {
            shared: Arc::new(TrayShared {
                state: Mutex::new(TrayIconState::Idle),
                tip: Mutex::new("voice-mikon".to_string()),
                menu: Mutex::new(Vec::new()),
                icon_dir: Mutex::new(None),
                on_menu_item: Box::new(on_menu_item),
                on_default_item: Box::new(on_default_item),
            }),
            hwnd: AtomicIsize::new(0),
            started: AtomicBool::new(false),
            thread: Mutex::new(None),
            done: Mutex::new(None),
        }
    }

    /// 指定表情图标资源目录（里面放 `<状态>.ico`）。
    ///
    /// 为空 = 走 GDI 现画的麦克风图标；非空 = 从目录里挑对应状态的 `.ico` 加载，
    /// **加载不到就回落到 GDI 画法**（不至于托盘空着）。
    pub fn set_icon_directory(&self, directory: Option<PathBuf>) {
        *self.shared.icon_dir.lock() = directory;
    }

    /// 起托盘（建窗口 + 注册图标 + 进消息循环）。失败返回 `Err`（调用方应发通知，别静默）。
    pub fn start(&self) -> Result<(), TrayError> {
        if self.started.swap(true, Ordering::SeqCst) {
            return Ok(());
        }

        let (ready_tx, ready_rx) = mpsc::channel::<Result<isize, TrayError>>();
        let (done_tx, done_rx) = mpsc::channel::<()>();
        let shared = self.shared.clone();

        let thread = thread::Builder::new()
            .name("voice-mikon-tray".to_string())
            .spawn(move || run_tray_thread(shared, ready_tx, done_tx))
            .map_err(|err| {
                self.started.store(false, Ordering::SeqCst);
                TrayError::ThreadFailed(err.to_string())
            })?;

        match ready_rx.recv_timeout(Duration::from_secs(5)) {
            Ok(Ok(hwnd)) => {
                self.hwnd.store(hwnd, Ordering::SeqCst);
                *self.thread.lock() = Some(thread);
                *self.done.lock() = Some(done_rx);
                Ok(())
            }
            Ok(Err(err)) => {
                let _ = thread.join();
                self.started.store(false, Ordering::SeqCst);
                Err(err)
            }
            Err(_) => {
                // 线程还在跑（可能只是建窗慢了）—— 不 join，让它自己收尾。
                self.started.store(false, Ordering::SeqCst);
                Err(TrayError::ThreadFailed("托盘线程 5 秒内没起来".to_string()))
            }
        }
    }

    /// 窗口句柄（0 = 还没起来 / 已停）。
    pub fn handle(&self) -> isize {
        self.hwnd.load(Ordering::SeqCst)
    }

    /// 换图标状态（灰 / 黄 / 红）。可以从任意线程调用。
    pub fn set_state(&self, state: TrayIconState) {
        *self.shared.state.lock() = state;
        self.wake(WM_TRAY_APPLY);
    }

    /// 换悬停提示文字。可以从任意线程调用。
    pub fn set_tip(&self, tip: impl Into<String>) {
        *self.shared.tip.lock() = tip.into();
        self.wake(WM_TRAY_APPLY);
    }

    /// 换菜单。可以从任意线程调用。
    pub fn set_menu(&self, entries: Vec<TrayMenuEntry>) {
        *self.shared.menu.lock() = entries;
        self.wake(WM_TRAY_APPLY);
    }

    /// 收尾：删托盘图标（`NIM_DELETE`）、销毁窗口、停线程。**幂等**。
    ///
    /// 必须在进程退出前调 —— 否则托盘里会留一枚死图标（进程没了，图标还在，用户点了没反应）。
    pub fn shutdown(&self) {
        let hwnd = self.hwnd.swap(0, Ordering::SeqCst);
        if hwnd == 0 {
            return;
        }

        // 让托盘线程自己做 NIM_DELETE + 销毁（图标句柄属于那一条线程的窗口）。
        // SAFETY: hwnd 是托盘线程建的有效窗口；PostMessageW 不阻塞。
        // 投不进去 = 托盘线程收不到收尾指令，图标和窗口都会随进程被杀而留下残骸。
        if let Err(error) = unsafe {
            PostMessageW(
                Some(HWND(hwnd as *mut c_void)),
                WM_TRAY_SHUTDOWN,
                WPARAM(0),
                LPARAM(0),
            )
        } {
            get_logger("shell.tray").warning(format!("向托盘线程投递收尾消息失败: {error}"));
        }

        let done = self.done.lock().take();
        if let Some(done) = done {
            if done
                .recv_timeout(Duration::from_secs_f64(SHUTDOWN_TIMEOUT_SECONDS))
                .is_err()
            {
                get_logger("shell.tray").warning(format!(
                    "托盘线程 {SHUTDOWN_TIMEOUT_SECONDS} 秒内没收完尾，托盘里可能留着一枚死图标"
                ));
            }
        }

        let thread = self.thread.lock().take();
        if let Some(thread) = thread {
            let _ = thread.join();
        }
    }

    /// 往托盘线程投递一条消息（窗口还没建好时静默忽略）。
    fn wake(&self, message: u32) {
        let hwnd = self.hwnd.load(Ordering::SeqCst);
        if hwnd == 0 {
            return;
        }

        // SAFETY: hwnd 是托盘线程建的有效窗口（收尾时先置 0 再销毁）。
        // 投不进去 = 这次状态更新丢了：托盘图标会停在旧状态上（录音中却显示空闲）。
        if let Err(error) = unsafe {
            PostMessageW(
                Some(HWND(hwnd as *mut c_void)),
                message,
                WPARAM(0),
                LPARAM(0),
            )
        } {
            get_logger("shell.tray").warning(format!("向托盘线程投递消息 {message:#x} 失败: {error}"));
        }
    }
}

impl Drop for TrayIcon {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// 托盘线程主体。
fn run_tray_thread(
    shared: Arc<TrayShared>,
    ready: Sender<Result<isize, TrayError>>,
    done: Sender<()>,
) {
    if let Err(code) = register_window_class(WINDOW_CLASS, Some(wndproc)) {
        let _ = ready.send(Err(TrayError::WindowFailed(win32_error_text(code))));
        let _ = done.send(());
        return;
    }

    let hwnd = match create_message_only_window(WINDOW_CLASS, WINDOW_TITLE) {
        Ok(hwnd) => hwnd,
        Err(code) => {
            let _ = ready.send(Err(TrayError::WindowFailed(win32_error_text(code))));
            let _ = done.send(());
            return;
        }
    };

    // 状态挂在堆上，窗口过程靠 GWLP_USERDATA 找它；所有权留在这条线程手里。
    let mut state = Box::new(TrayThread {
        shared,
        icon: HICON(ptr::null_mut()),
        loaded_icon_size: 0,
    });

    // SAFETY: hwnd 是本线程刚建的窗口；指针指向的 Box 在本函数返回前一直存活，
    // 收尾时先把数据槽清空再销毁窗口。
    unsafe { set_window_data(hwnd, &mut *state as *mut TrayThread) };

    add_icon(hwnd, &mut state);

    // DPI 变化监测：托盘图标尺寸跟着任务栏所在显示器的 DPI 走，定时问一次。
    // SAFETY: hwnd 有效；TIMERPROC 传 None = 定时器消息走窗口过程。
    unsafe { SetTimer(Some(hwnd), DPI_TIMER_ID, DPI_CHECK_INTERVAL_MS, None) };

    let _ = ready.send(Ok(hwnd.0 as isize));

    if let LoopExit::Failed(code) = run_message_loop() {
        get_logger("shell.tray").warning(format!("托盘线程消息循环异常退出（GetMessageW 返回 {code}）"));
    }

    // 收尾：进程退出前一定要把图标从托盘里删掉，否则留一枚点不动的死图标。
    // SAFETY: hwnd 有效且属于本线程。
    let _ = unsafe { KillTimer(Some(hwnd), DPI_TIMER_ID) };
    remove_icon(hwnd, &mut state);

    // SAFETY: 清掉数据槽（之后窗口过程只会拿到空指针），再销毁本线程的窗口。
    unsafe { set_window_data::<TrayThread>(hwnd, ptr::null_mut()) };
    destroy_window(hwnd);

    let _ = done.send(());
}

/// 托盘窗口过程。
///
/// # Safety
///
/// 只允许由 Win32 在创建窗口的线程上调用。
unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // SAFETY: hwnd 是本线程的窗口；GWLP_USERDATA 里是我们自己存进去的 TrayThread 指针，
    // 窗口存活期间它一直有效。
    let thread_state = unsafe { window_data::<TrayThread>(hwnd) };

    match msg {
        WM_TRAY_APPLY => {
            if !thread_state.is_null() {
                // SAFETY: 指针非空且指向存活的 TrayThread；apply_state 里没有嵌套消息循环，
                // 不存在窗口过程重入导致的 &mut 别名。
                unsafe { apply_state(hwnd, &mut *thread_state) };
            }
            LRESULT(0)
        }
        WM_TRAY_SHUTDOWN => {
            // SAFETY: 无指针参数；投一条 WM_QUIT 让阻塞的 GetMessageW 返回 0。
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        WM_TRAY_CALLBACK => {
            // ⚠ Shell 的所有托盘事件都走这一条 —— **具体是什么事件在 lParam 里**。
            // 必须按事件类型分发，不能一律弹菜单（否则鼠标一碰到图标就弹）。
            if !thread_state.is_null() {
                // SAFETY: 只取一个共享引用并克隆 Arc —— 弹菜单期间窗口过程会被重入
                // （TrackPopupMenu 内部跑一层消息循环），所以这里**不能**持有 &mut。
                let shared = unsafe { (*thread_state).shared.clone() };
                handle_tray_event(hwnd, &shared, (lparam.0 as u32) & 0xFFFF);
            }
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == DPI_TIMER_ID => {
            if !thread_state.is_null() {
                // SAFETY: 同 WM_TRAY_APPLY；check_dpi_changed 里没有嵌套消息循环。
                unsafe { check_dpi_changed(hwnd, &mut *thread_state) };
            }
            LRESULT(0)
        }
        // SAFETY: 标准默认窗口过程，参数由 Win32 给出。
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

/// 处理一个托盘事件（`lParam` 里的事件 ID）。
fn handle_tray_event(hwnd: HWND, shared: &TrayShared, event: u32) {
    match event {
        // 右键 → 弹菜单（菜单键 / Shift+F10 也走这里）。
        WM_RBUTTONUP | WM_CONTEXTMENU => show_context_menu(hwnd, shared),
        // 左键单击 → 默认动作（开始 / 停止录音）。
        // ⚠ 用**单击**不是双击：pystray 的 Windows 后端也是 `if lparam == WM_LBUTTONUP: self()`。
        WM_LBUTTONUP | WM_LBUTTONDBLCLK => invoke_default(shared),
        // 悬停（WM_MOUSEMOVE）等其余事件一律不理会 ——
        // **鼠标碰到图标就弹菜单**就是没按 lParam 分发来的。
        _ => {}
    }
}

// ==================== 图标 ====================

/// 按当前状态 / 提示文字重画图标并 `NIM_MODIFY` 推给 Shell。
fn apply_state(hwnd: HWND, state: &mut TrayThread) {
    let icon_state = *state.shared.state.lock();
    let tip = state.shared.tip.lock().clone();

    let new_icon = create_tray_icon(state, icon_state);
    let old_icon = std::mem::replace(&mut state.icon, new_icon);

    let mut data = notify_data(hwnd, NIF_ICON | NIF_TIP);
    data.hIcon = new_icon;
    write_wide(&mut data.szTip, &tip);

    // SAFETY: `data` 是栈上完整的 NOTIFYICONDATAW（cbSize 已按 sizeof 填好），Shell 只读它。
    let ok = unsafe { Shell_NotifyIconW(NIM_MODIFY, &data) }.as_bool();
    if !ok {
        get_logger("shell.tray").warning(format!(
            "更新托盘图标失败（{}）",
            win32_error_text(last_error())
        ));
    }

    destroy_icon(old_icon);
}

/// 把图标加进托盘（`NIM_ADD`）。
fn add_icon(hwnd: HWND, state: &mut TrayThread) {
    let icon_state = *state.shared.state.lock();
    let tip = state.shared.tip.lock().clone();

    let icon = create_tray_icon(state, icon_state);
    state.icon = icon;

    let mut data = notify_data(hwnd, NIF_MESSAGE | NIF_ICON | NIF_TIP);
    // ⚠ 自定义消息 + 按 lParam 分发，见 WM_TRAY_CALLBACK 的注释。
    data.uCallbackMessage = WM_TRAY_CALLBACK;
    data.hIcon = icon;
    write_wide(&mut data.szTip, &tip);

    // SAFETY: 同 apply_state。
    let ok = unsafe { Shell_NotifyIconW(NIM_ADD, &data) }.as_bool();
    if !ok {
        // 资源管理器没起来 / 托盘满了都会走到这儿：记一条，别静默。
        get_logger("shell.tray").warning(format!(
            "托盘图标注册失败（{}），托盘里可能没有图标",
            win32_error_text(last_error())
        ));
    }
}

/// 把图标从托盘里删掉（`NIM_DELETE`）并销毁图标句柄。
fn remove_icon(hwnd: HWND, state: &mut TrayThread) {
    let data = notify_data(hwnd, NOTIFY_ICON_DATA_FLAGS(0));

    // SAFETY: 同 apply_state；NIM_DELETE 只用 hWnd + uID 定位图标。
    // 删不掉 = 进程退出后托盘里还留着一枚点不动的死图标，用户会以为程序没退干净。
    if !unsafe { Shell_NotifyIconW(NIM_DELETE, &data) }.as_bool() {
        get_logger("shell.tray").warning("托盘图标删除失败，退出后可能残留一枚死图标");
    }

    let icon = std::mem::replace(&mut state.icon, HICON(ptr::null_mut()));
    destroy_icon(icon);
}

/// 造托盘图标：表情 `.ico` 优先，找不到 / 加载失败回落到 GDI 现画的麦克风。
fn create_tray_icon(state: &mut TrayThread, icon_state: TrayIconState) -> HICON {
    if let Some(icon) = load_custom_icon(state, icon_state) {
        return icon;
    }

    match draw_microphone_icon(icon_state) {
        Some(icon) => icon,
        None => {
            get_logger("shell.tray").error("GDI 画托盘图标失败，托盘图标会是空的");
            HICON(ptr::null_mut())
        }
    }
}

/// 从表情图标目录里加载某个状态的 `.ico`（`LoadImage(LR_LOADFROMFILE)`）。
///
/// Win32 原生吃 `.ico`，还会自己从多尺寸 ico 里挑最接近 `size` 的那一档 —— 不用我们解 PNG。
/// 尺寸必须对上任务栏那块屏的实际 DPI（见模块文档），否则挑到的那一帧不是精确尺寸，
/// Windows 只能缩放，图标发糊。
fn load_custom_icon(state: &mut TrayThread, icon_state: TrayIconState) -> Option<HICON> {
    let dir = state.shared.icon_dir.lock().clone()?;
    let path = dir.join(format!("{}.ico", icon_state.file_stem()));
    if !path.is_file() {
        // 缺这个状态的图标 → 回落 GDI 画法，别让托盘空着。
        return None;
    }

    let size = tray_icon_pixel_size();
    let wide_path = wide_path(&path);

    // SAFETY: hinst 传 None（LR_LOADFROMFILE 时从磁盘加载）；`wide_path` 是本函数持有的
    // null 结尾缓冲，LoadImageW 只在调用期间读它。
    let result = unsafe {
        LoadImageW(
            None,
            PCWSTR::from_raw(wide_path.as_ptr()),
            IMAGE_ICON,
            size,
            size,
            LR_LOADFROMFILE,
        )
    };

    match result {
        Ok(handle) => {
            // 记下这次用的尺寸 —— DPI 变了要按新尺寸重载（见 check_dpi_changed）。
            state.loaded_icon_size = size;
            Some(HICON(handle.0))
        }
        Err(err) => {
            // 加载失败（文件损坏 / 不是合法 ico）→ 回落 GDI 画法。
            get_logger("shell.tray").warning(format!(
                "托盘表情图标加载失败（{}，{err}），回落到默认图标",
                path.display()
            ));
            None
        }
    }
}

/// 托盘图标应该用多少像素画 —— **按任务栏所在显示器的 DPI** 算。
///
/// 托盘画在任务栏上，任务栏在多屏环境下可能不在主显示器上，各屏 DPI 还不一样。所以：
/// 找任务栏窗口 → 取它所在的显示器 → 取该屏 DPI → `GetSystemMetricsForDpi(SM_CXSMICON, dpi)`。
/// 任何一步取不到就退回 `GetSystemMetrics(SM_CXSMICON)`（系统 DPI 的值，单屏机器上那就是对的）。
fn tray_icon_pixel_size() -> i32 {
    // SAFETY: 纯句柄 / 数值入参，没有需要保证有效期的指针；
    // MonitorFromWindow / GetSystemMetricsForDpi / GetSystemMetrics 失败都只是返回空值 / 0。
    unsafe {
        if let Ok(taskbar) = FindWindowW(w!("Shell_TrayWnd"), None::<&PCWSTR>) {
            let monitor = MonitorFromWindow(taskbar, MONITOR_DEFAULTTONEAREST);
            if !monitor.0.is_null() {
                let dpi = dpi_for_monitor(monitor);
                let size = system_metrics_for_dpi(SM_CXSMICON, dpi);
                if size > 0 {
                    return size;
                }
            }
        }

        let fallback = GetSystemMetrics(SM_CXSMICON);
        if fallback > 0 {
            fallback
        } else {
            ICON_SIZE
        }
    }
}

/// 定时检查托盘图标的尺寸是不是该变了（任务栏换了屏 / 显示设置改了）。
///
/// 没配表情图标目录时直接返回：走 GDI 画法，尺寸固定 64，不用管 DPI。
fn check_dpi_changed(hwnd: HWND, state: &mut TrayThread) {
    if state.shared.icon_dir.lock().is_none() {
        return;
    }

    let size = tray_icon_pixel_size();
    if size == state.loaded_icon_size {
        return;
    }

    apply_state(hwnd, state);
}

/// 运行时画托盘图标（GDI）。
///
/// 画法逐条照 `tray.py` 的 `make_icon`：状态色的圆 + 白色麦克风（圆角头 + U 形支架 + 立杆）。
/// 背景透明：GDI 位图没有 alpha 通道，所以画完补一遍 alpha。
fn draw_microphone_icon(icon_state: TrayIconState) -> Option<HICON> {
    // SAFETY: 这一整段是 GDI 对象的手工管理：每个 DC / 位图 / 画刷 / 画笔 / 区域都在本函数内
    // 创建并销毁，且每条 early-return 分支都把已建的对象清干净。
    // `bits` 指向 CreateDIBSection 分配并由位图持有的像素内存，位图在本函数内才被删，
    // 所以在它上面开 slice 是安全的（长度按 64*64*4 算，与位图尺寸一致）。
    unsafe {
        let screen_dc = GetDC(None);
        if screen_dc.0.is_null() {
            return None;
        }

        let mem_dc = CreateCompatibleDC(Some(screen_dc));
        if mem_dc.0.is_null() {
            ReleaseDC(None, screen_dc);
            return None;
        }

        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: ICON_SIZE,
                // 负数 = 自上而下排列（和屏幕坐标一致，画完不用翻转）。
                biHeight: -ICON_SIZE,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };

        let mut bits: *mut c_void = ptr::null_mut();
        let bitmap = match CreateDIBSection(Some(screen_dc), &info, DIB_RGB_COLORS, &mut bits, None, 0) {
            Ok(bitmap) if !bits.is_null() => bitmap,
            Ok(bitmap) => {
                let _ = DeleteObject(HGDIOBJ(bitmap.0));
                let _ = DeleteDC(mem_dc);
                ReleaseDC(None, screen_dc);
                return None;
            }
            Err(_) => {
                let _ = DeleteDC(mem_dc);
                ReleaseDC(None, screen_dc);
                return None;
            }
        };

        let old_bitmap = SelectObject(mem_dc, HGDIOBJ(bitmap.0));

        // DIB 的初始内容是未定义的 → 先整块清零（= 全透明）。
        let byte_count = (ICON_SIZE * ICON_SIZE * 4) as usize;
        let pixels = std::slice::from_raw_parts_mut(bits as *mut u8, byte_count);
        pixels.fill(0);

        SetBkMode(mem_dc, TRANSPARENT);

        draw_state_circle(mem_dc, icon_state.color());
        draw_microphone(mem_dc);

        // GDI 不写 alpha 通道 → 补一遍：有颜色的像素不透明，其余透明。
        fix_alpha_channel(pixels);

        let icon_info = ICONINFO {
            fIcon: TRUE,
            xHotspot: 0,
            yHotspot: 0,
            hbmMask: bitmap,
            hbmColor: bitmap,
        };
        // CreateIconIndirect 会把位图内容拷进图标，所以下面可以放心删位图。
        let icon = CreateIconIndirect(&icon_info).ok();

        SelectObject(mem_dc, old_bitmap);
        let _ = DeleteObject(HGDIOBJ(bitmap.0));
        let _ = DeleteDC(mem_dc);
        ReleaseDC(None, screen_dc);

        icon
    }
}

/// 画状态色的圆（`d.ellipse([2, 2, size - 2, size - 2], fill=color)`）。
///
/// # Safety
///
/// `hdc` 必须是有效的 DC，且调用方负责恢复选入的对象。
unsafe fn draw_state_circle(hdc: HDC, color: COLORREF) {
    // SAFETY: 画刷 / 画笔都是本函数建的，用完在函数内恢复并销毁。
    unsafe {
        let brush = CreateSolidBrush(color);
        let pen = CreatePen(PS_SOLID, 1, color);

        let old_brush = SelectObject(hdc, HGDIOBJ(brush.0));
        let old_pen = SelectObject(hdc, HGDIOBJ(pen.0));

        let _ = Ellipse(hdc, 2, 2, ICON_SIZE - 2, ICON_SIZE - 2);

        SelectObject(hdc, old_brush);
        SelectObject(hdc, old_pen);
        let _ = DeleteObject(HGDIOBJ(brush.0));
        let _ = DeleteObject(HGDIOBJ(pen.0));
    }
}

/// 画白色的麦克风（`make_icon` 的后三行）。
///
/// ⚠ 三个坑，逐条都是像素比对实测出来的：
/// 1. PIL 的 `[28,12,36,34]` 是**闭区间**，GDI 的 right/bottom 是**排他边界** → 各 +1。
/// 2. GDI 的圆角椭圆参数是**直径不是半径**（PIL 的 radius=4 对应 widthEllipse=8）。
/// 3. `RoundRect` 会**用当前 pen 描边** → 边缘外扩一圈，形状也不是 PIL 那种"切角"圆角。
/// → 改用**区域填充**（`CreateRoundRectRgn` + `FillRgn`）：只填充、不描边。
///
/// # Safety
///
/// `hdc` 必须是有效的 DC，且调用方负责恢复选入的对象。
unsafe fn draw_microphone(hdc: HDC) {
    // SAFETY: 画刷 / 画笔 / 区域都是本函数建的，用完在函数内恢复并销毁。
    unsafe {
        let brush = CreateSolidBrush(COLORREF(COLOR_WHITE));
        let pen = CreatePen(PS_SOLID, 3, COLORREF(COLOR_WHITE));

        let old_brush = SelectObject(hdc, HGDIOBJ(brush.0));
        let old_pen = SelectObject(hdc, HGDIOBJ(pen.0));

        // 麦克风头：圆角矩形 [28,12,36,34]，圆角 4 → 区域参数 (38,36,(8,6))，
        // 与 Python 版的头部逐像素一致（IoU=1.000）。
        let head_region = CreateRoundRectRgn(28, 12, 38, 36, 8, 6);
        if head_region.0.is_null() {
            // 区域建不出来就退回方块（总比不画强）。
            let _ = RoundRect(hdc, 28, 12, 37, 35, 6, 10);
        } else {
            let _ = FillRgn(hdc, head_region, brush);
            let _ = DeleteObject(HGDIOBJ(head_region.0));
        }

        // U 形支架：椭圆 [21,24,43,46] 的**下半弧**（中心 (32,35)，半径 11），
        // 用两段三次 Bezier 近似。
        //
        // ⚠ **必须分两次调用，每次 4 个点**：GDI 的 PolyBezier 把点数组当成若干条
        // **互相独立**的三次曲线，**不连接相邻段**（那是 Polyline 的行为）。
        // 一次传 8 个点 = 2 条独立曲线，接缝处不补线 —— 实测整条弧**一像素都没画出来**，
        // 图标只剩"麦克风头 + 一根竖线"。拆成两次 4 点调用后接缝正好落在 (32,46)。
        //
        // 路径端点比 PIL 的弧**内缩 1 像素**：GDI 的 pen 以路径为中心向两侧各铺 1.5px，
        // 而 PIL 的 arc 把宽度画在半径**内侧**。
        let _ = PolyBezier(
            hdc,
            &[
                POINT { x: 42, y: 35 },
                POINT { x: 42, y: 41 },
                POINT { x: 38, y: 45 },
                POINT { x: 32, y: 45 },
            ],
        );
        let _ = PolyBezier(
            hdc,
            &[
                POINT { x: 32, y: 45 },
                POINT { x: 26, y: 45 },
                POINT { x: 22, y: 41 },
                POINT { x: 22, y: 35 },
            ],
        );

        // 支架立杆：[32,42] → [32,52]。
        let _ = MoveToEx(hdc, 32, 42, None);
        let _ = LineTo(hdc, 32, 52);

        SelectObject(hdc, old_brush);
        SelectObject(hdc, old_pen);
        let _ = DeleteObject(HGDIOBJ(brush.0));
        let _ = DeleteObject(HGDIOBJ(pen.0));
    }
}

/// 补 alpha 通道：像素不是纯黑就当作不透明（0xFF），否则全透明。
///
/// 边缘的抗锯齿像素会带上一点底色 —— 托盘图标缩到 16×16 之后看不出来。
fn fix_alpha_channel(pixels: &mut [u8]) {
    for pixel in pixels.chunks_exact_mut(4) {
        // 像素内存是 BGRA：A 在第 4 个字节。
        let opaque = pixel[0] != 0 || pixel[1] != 0 || pixel[2] != 0;
        pixel[3] = if opaque { 0xFF } else { 0 };
    }
}

/// 销毁图标句柄（`CreateIconIndirect` / `LoadImage` 造出来的必须销毁）。
fn destroy_icon(icon: HICON) {
    if icon.0.is_null() {
        return;
    }

    // SAFETY: icon 是我们自己在本线程上造出来的句柄（LoadImage / CreateIconIndirect），
    // 销毁后不再使用。
    let _ = unsafe { DestroyIcon(icon) };
}

// ==================== 菜单 ====================

/// 弹出右键菜单。
fn show_context_menu(hwnd: HWND, shared: &TrayShared) {
    let entries = shared.menu.lock().clone();
    if entries.is_empty() {
        return;
    }

    // SAFETY: 菜单句柄由本函数创建并在末尾销毁；AppendMenuW 只在调用期间读宽字符串缓冲。
    let menu: HMENU = match unsafe { CreatePopupMenu() } {
        Ok(menu) => menu,
        Err(err) => {
            get_logger("shell.tray").warning(format!("创建托盘菜单失败（{err}）"));
            return;
        }
    };

    for (index, entry) in entries.iter().enumerate() {
        if entry.is_separator {
            // 分隔线不显示文字，lpNewItem 传空指针。
            // SAFETY: 同上；分隔线不读文本。
            let _ = unsafe { AppendMenuW(menu, MF_SEPARATOR, 0, None::<&PCWSTR>) };
        } else {
            let label = wide(&entry.label);
            // SAFETY: `label` 是本循环持有的 null 结尾缓冲，AppendMenuW 会把文本拷进菜单。
            let _ = unsafe {
                AppendMenuW(
                    menu,
                    MF_STRING,
                    MENU_COMMAND_BASE + index,
                    PCWSTR::from_raw(label.as_ptr()),
                )
            };
        }
    }

    let mut cursor = POINT::default();
    // SAFETY: `cursor` 是栈上的 POINT，GetCursorPos 只往它写。
    if unsafe { GetCursorPos(&mut cursor) }.is_err() {
        cursor = POINT { x: 0, y: 0 };
    }

    // ⚠ **菜单失去焦点不自动消失 —— 根因在这里。**
    // TrackPopupMenu 弹出的菜单，只有在**调用它的窗口当时是前台窗口**时，
    // 用户点别处才会自动把它关掉。托盘窗口是后台的、从来不是前台 → 菜单一直挂在屏幕上。
    // SAFETY: 纯句柄查询。
    let was_foreground = unsafe { GetForegroundWindow() } == hwnd;
    if !was_foreground {
        bring_to_foreground_for_menu(hwnd);
    }

    // SAFETY: `menu` 有效；TPM_RETURNCMD 让 TrackPopupMenu 直接返回命令 id（不发 WM_COMMAND）。
    // ⚠ 这里会进入一层**嵌套消息循环**，窗口过程可能被重入 —— 所以调用期间不能持有
    // TrayThread 的可变借用（上面的 wndproc 分支只克隆了 Arc）。
    let command = unsafe {
        TrackPopupMenu(
            menu,
            TPM_RIGHTBUTTON | TPM_RETURNCMD,
            cursor.x,
            cursor.y,
            None,
            hwnd,
            None,
        )
    };

    // 解锁：菜单已经关掉了。不发这条的话前台锁会一直挂着 —— 下次弹菜单可能直接失败。
    // SAFETY: hwnd 有效；PostMessageW 不阻塞。
    let _ = unsafe { PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0)) };

    // SAFETY: `menu` 是本函数创建的，销毁后不再使用。
    let _ = unsafe { DestroyMenu(menu) };

    let command = command.0 as usize;
    if command == 0 {
        // 用户取消。
        return;
    }

    let index = command.wrapping_sub(MENU_COMMAND_BASE);
    if let Some(entry) = entries.get(index) {
        if !entry.is_separator {
            guard_ffi_call("托盘菜单项", || (shared.on_menu_item)(&entry.key));
        }
    }
}

/// 把托盘窗口设为前台窗口（弹菜单前必须做，否则菜单不会自动消失）。
///
/// ⚠ 后台线程直接调 `SetForegroundWindow` 会被 Windows 的「前台锁」策略拒绝
/// （调用线程没有前台权，返回 false）。绕法：`AttachThreadInput` 把**前台窗口所在线程**
/// 的输入队列挂到我们这条线程上 —— 挂上之后我们就像前台线程一样，`SetForegroundWindow` 就能成功。
///
/// ⚠ **必须成对解绑**：挂上了就要摘下来，否则我们的输入队列会一直和前台线程连着
/// （键盘事件串线）。这里用 RAII guard 保证解绑，panic / 提前返回都跑不掉。
fn bring_to_foreground_for_menu(hwnd: HWND) {
    // SAFETY: 纯句柄查询，无指针。
    let foreground = unsafe { GetForegroundWindow() };
    if foreground.0.is_null() || foreground == hwnd {
        return;
    }

    // SAFETY: 第二个参数传 None = 不需要进程 id。
    let fg_thread = unsafe { GetWindowThreadProcessId(foreground, None) };
    // SAFETY: 无指针参数。
    let my_thread = unsafe { GetCurrentThreadId() };

    if fg_thread == 0 || fg_thread == my_thread {
        // 已经是前台线程（或拿不到线程 id）→ 直接设。
        // SAFETY: hwnd 是本线程的有效窗口。
        let _ = unsafe { SetForegroundWindow(hwnd) };
        return;
    }

    // SAFETY: 两个线程 id 都来自上面刚查出来的真实线程。
    let attached = unsafe { AttachThreadInput(my_thread, fg_thread, true) }.as_bool();
    let _guard = ThreadInputGuard {
        attached,
        me: my_thread,
        other: fg_thread,
    };

    // SAFETY: hwnd 是本线程的有效窗口。
    let _ = unsafe { SetForegroundWindow(hwnd) };
}

/// `AttachThreadInput` 的成对解绑 guard。
struct ThreadInputGuard {
    attached: bool,
    me: u32,
    other: u32,
}

impl Drop for ThreadInputGuard {
    fn drop(&mut self) {
        if !self.attached {
            return;
        }

        // SAFETY: 与 attach 时相同的两个线程 id；只解绑我们成功挂上的那一对。
        let _ = unsafe { AttachThreadInput(self.me, self.other, false) };
    }
}

/// 执行默认项（左键单击托盘图标 → 开始 / 停止录音）。
fn invoke_default(shared: &TrayShared) {
    let entries = shared.menu.lock().clone();
    let Some(entry) = entries
        .iter()
        .find(|entry| entry.is_default && !entry.is_separator)
    else {
        return;
    };

    guard_ffi_call("托盘默认项", || (shared.on_default_item)(&entry.key));
}

// ==================== 小工具 ====================

/// 造一份 `NOTIFYICONDATAW`（`cbSize` / `hWnd` / `uID` 已填好）。
fn notify_data(hwnd: HWND, flags: NOTIFY_ICON_DATA_FLAGS) -> NOTIFYICONDATAW {
    let mut data = NOTIFYICONDATAW::default();
    // cbSize 必须等于 sizeof(NOTIFYICONDATAW)，Shell 靠它认结构体版本。
    data.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
    data.hWnd = hwnd;
    data.uID = TRAY_ICON_ID;
    data.uFlags = flags;
    data
}

/// 把文本写进定长宽字符缓冲区（留一个位置给结尾的 0）。
fn write_wide(target: &mut [u16], text: &str) {
    let capacity = target.len().saturating_sub(1);
    let mut written = 0;
    for unit in text.encode_utf16() {
        if written >= capacity {
            // 超长就截断：托盘提示最多 127 个字符，截断比让 Shell 读到越界内存好。
            break;
        }
        target[written] = unit;
        written += 1;
    }
    target[written] = 0;
}

/// 路径 → null 结尾的 UTF-16。
///
/// 不用 `to_string_lossy` 再转：路径里的非 UTF-8 字节会被替换成 U+FFFD，
/// 结果就是"文件明明在，LoadImage 说找不到"。
fn wide_path(path: &Path) -> Vec<u16> {
    let mut buffer: Vec<u16> = path.as_os_str().encode_wide().collect();
    buffer.push(0);
    buffer
}
