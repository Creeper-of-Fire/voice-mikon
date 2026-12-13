//! 全局热键接收窗口：message-only 窗口 + **独立线程**的消息循环。
//!
//! 翻译自 `VoiceMikonCSharp.Shell/HotKeyWindow.cs`（窗口本身）
//! 与 `VoiceMikonCSharp.Core/Controller/HotkeyBinding.cs`（线程模型 / 注册语义）。
//!
//! ## 为什么必须独立线程
//!
//! `RegisterHotKey` 把 `WM_HOTKEY` 投递给**注册时给的那个 hWnd**，
//! 而窗口消息要**它自己线程的循环**去取。主线程被 UI 占着，热键就永远收不到；
//! 跨线程注册更糟 —— 消息会投到错误的队列。所以本类型自己起一条线程：
//! 窗口在这条线程上建、`RegisterHotKey` / `UnregisterHotKey` 也在这条线程上做，
//! 外面只通过命令通道请求（见 `Command`）。
//!
//! ## 注册失败不该拖垮程序
//!
//! 注册失败（组合键被别的程序占了）**只发 warning**，返回 `Err` 由上层发
//! `hotkey_failed` 通知 —— 程序照常跑，只是这个热键没生效。
//!
//! ## 停止必须可靠
//!
//! 热键是**全局资源**：占着不放，"退出后马上重启"就会注册失败。
//! 所以收尾路径有三条保险：窗口过程收到 `Command::Shutdown` 时先注销全部再
//! `PostQuitMessage`；`stop()` 还会补一条线程级 `WM_QUIT`（命令消息丢了也能退出）；
//! 线程函数的最后一段无条件再注销一遍（幂等）。

use std::collections::HashSet;
use std::ffi::c_void;
use std::sync::atomic::{AtomicIsize, AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use parking_lot::Mutex;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DefWindowProcW, PostMessageW, PostQuitMessage, PostThreadMessageW, WM_APP, WM_HOTKEY, WM_QUIT,
};

use crate::native::{
    create_message_only_window, destroy_window, guard_ffi_call, register_window_class,
    run_message_loop, set_window_data, win32_error_text, window_data, LoopExit,
};
use voice_mikon_utils::get_logger;

/// 窗口类名 / 标题（message-only 窗口，不出现在屏幕上）。
const WINDOW_CLASS: PCWSTR = w!("VoiceMikonHotKeyWindow");
const WINDOW_TITLE: &str = "voice-mikon-hotkey";

/// 自定义消息：叫热键线程处理一条命令（注册 / 注销必须发生在窗口所属的线程上）。
const WM_HOTKEY_COMMAND: u32 = WM_APP + 1;

/// 热键线程最多等它起来多久（秒）—— 对齐 C# 的 `HotkeyBinding.ReadyTimeoutSeconds`。
const READY_TIMEOUT_SECONDS: f64 = 5.0;

/// 注册请求最多等多久（秒）—— 对齐 C# 的 `request.Done.Wait(3s)`。
const REGISTER_TIMEOUT_SECONDS: f64 = 3.0;

/// `stop()` 最多等线程收尾多久（秒）。
const STOP_TIMEOUT_SECONDS: f64 = 3.0;

/// 热键相关错误。
#[derive(Debug, thiserror::Error)]
pub enum HotkeyError {
    /// 热键线程没在限定时间内起来。
    #[error("热键线程 {0} 秒内没有起来")]
    ThreadStartTimeout(f64),
    /// 窗口类注册 / 建窗失败。
    #[error("热键窗口建不出来：{0}")]
    WindowFailed(String),
    /// 热键线程已经停了（进程退出途中才注册）。
    #[error("热键线程已经停了")]
    Stopped,
    /// `RegisterHotKey` 失败 —— 组合键多半已被别的程序占用。
    #[error("热键 id={id} 注册失败（{code}），可能已被其它程序占用")]
    RegisterFailed { id: i32, code: String },
    /// 注册请求发出去了，但线程没在限定时间内应答。
    #[error("热键注册请求 {0} 秒内没有应答")]
    RegisterTimeout(f64),
}

/// 发给热键线程的命令。
enum Command {
    Register {
        id: i32,
        modifiers: u32,
        virtual_key: u32,
        reply: Sender<Result<(), HotkeyError>>,
    },
    Unregister {
        id: i32,
    },
    /// 注销全部 + 停消息循环。
    Shutdown,
}

/// 热键线程上的状态（窗口过程通过 `GWLP_USERDATA` 拿到它）。
struct HotkeyState {
    /// 热键被按下时的回调，参数是注册时用的 id。
    on_hotkey: Box<dyn Fn(i32) + Send>,
    commands: Receiver<Command>,
    /// 当前占着的热键 id（注销 / 退出时照着它放）。
    registered: HashSet<i32>,
}

impl HotkeyState {
    /// 处理完队列里现有的命令。窗口过程在线程上跑，所以这里做的注册 / 注销
    /// 天然发生在**窗口所属的线程**上。
    fn drain_commands(&mut self, hwnd: HWND) {
        while let Ok(command) = self.commands.try_recv() {
            match command {
                Command::Register { id, modifiers, virtual_key, reply } => {
                    let result = register_on_thread(hwnd, id, modifiers, virtual_key);
                    if result.is_ok() {
                        self.registered.insert(id);
                    } else {
                        get_logger("shell.hotkey").warning(format!(
                            "全局热键 id={id} 注册失败（修饰键={modifiers:#x} 虚拟键={virtual_key:#x}）"
                        ));
                    }
                    // 调用方可能已经超时走了，收不到就算了。
                    let _ = reply.send(result);
                }
                Command::Unregister { id } => {
                    self.unregister_on_thread(hwnd, id);
                }
                Command::Shutdown => {
                    self.unregister_all_on_thread(hwnd);
                    // SAFETY: 无指针参数；投一条 WM_QUIT 让阻塞的 GetMessageW 返回 0。
                    unsafe { PostQuitMessage(0) };
                }
            }
        }
    }

    fn unregister_on_thread(&mut self, hwnd: HWND, id: i32) {
        if !self.registered.remove(&id) {
            return;
        }

        // SAFETY: hwnd 是本线程建的窗口；UnregisterHotKey 只能注销本线程注册的热键。
        let result = unsafe { UnregisterHotKey(Some(hwnd), id) };
        if let Err(err) = result {
            get_logger("shell.hotkey")
                .debug(format!("注销热键 id={id} 失败：{err}（可能已被系统回收）"));
        }
    }

    fn unregister_all_on_thread(&mut self, hwnd: HWND) {
        let ids: Vec<i32> = self.registered.iter().copied().collect();
        for id in ids {
            self.unregister_on_thread(hwnd, id);
        }
    }
}

/// 在热键线程上注册一个全局热键。
fn register_on_thread(hwnd: HWND, id: i32, modifiers: u32, virtual_key: u32) -> Result<(), HotkeyError> {
    // SAFETY: hwnd 是本线程刚建的 message-only 窗口 —— WM_HOTKEY 会被投递给它的消息队列，
    // 由本线程的消息循环取走（这正是"必须独立线程"的原因）。
    let result = unsafe { RegisterHotKey(Some(hwnd), id, HOT_KEY_MODIFIERS(modifiers), virtual_key) };

    result.map_err(|err| HotkeyError::RegisterFailed {
        id,
        code: win32_code_text(&err),
    })
}

/// 热键窗口过程。
///
/// # Safety
///
/// 只允许由 Win32 在创建窗口的线程上调用。
unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_HOTKEY => {
            // SAFETY: hwnd 是本线程的窗口；GWLP_USERDATA 里是我们自己存进去的 HotkeyState 指针，
            // 窗口存活期间它一直有效（线程收尾时才清掉）。
            let state = unsafe { window_data::<HotkeyState>(hwnd) };
            if !state.is_null() {
                let id = wparam.0 as i32;
                // SAFETY: 指针非空且指向存活的 HotkeyState；这里只取一个共享引用，
                // 回调执行期间不再有别的可变借用（drain_commands 与它在同一条线程上串行）。
                let callback = unsafe { &(*state).on_hotkey };
                // ⚠ 回调 panic 不能穿过 extern "system" 边界。
                guard_ffi_call("热键", || callback(id));
            }
            LRESULT(0)
        }
        WM_HOTKEY_COMMAND => {
            // SAFETY: 同上；这里要 &mut（会改 registered / 取命令），窗口过程不会重入
            // （本窗口过程不弹菜单、不发同步消息）。
            let state = unsafe { window_data::<HotkeyState>(hwnd) };
            if !state.is_null() {
                let state = unsafe { &mut *state };
                state.drain_commands(hwnd);
            }
            LRESULT(0)
        }
        // SAFETY: 标准默认窗口过程，参数由 Win32 给出。
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

/// 热键线程主体。
fn run_hotkey_thread(
    commands: Receiver<Command>,
    on_hotkey: Box<dyn Fn(i32) + Send>,
    ready: Sender<Result<(isize, u32), HotkeyError>>,
    done: Sender<()>,
) {
    if let Err(code) = register_window_class(WINDOW_CLASS, Some(wndproc)) {
        let _ = ready.send(Err(HotkeyError::WindowFailed(win32_error_text(code))));
        let _ = done.send(());
        return;
    }

    let hwnd = match create_message_only_window(WINDOW_CLASS, WINDOW_TITLE) {
        Ok(hwnd) => hwnd,
        Err(code) => {
            let _ = ready.send(Err(HotkeyError::WindowFailed(win32_error_text(code))));
            let _ = done.send(());
            return;
        }
    };

    // 状态挂在堆上，窗口过程靠 GWLP_USERDATA 找它；所有权留在这条线程手里，
    // 循环结束后自然释放。
    let mut state = Box::new(HotkeyState {
        on_hotkey,
        commands,
        registered: HashSet::new(),
    });

    // SAFETY: hwnd 是本线程刚建的窗口；指针指向的 Box 在本函数返回前一直存活，
    // 收尾时会把数据槽清空再销毁窗口。
    unsafe { set_window_data(hwnd, &mut *state as *mut HotkeyState) };

    // SAFETY: 无指针参数。
    let thread_id = unsafe { GetCurrentThreadId() };
    let _ = ready.send(Ok((hwnd.0 as isize, thread_id)));

    let exit = run_message_loop();
    if let LoopExit::Failed(code) = exit {
        get_logger("shell.hotkey").warning(format!("热键线程消息循环异常退出（GetMessageW 返回 {code}）"));
    }

    // 收尾：不管怎么退出的，热键都要放掉（全局资源，占着不放"退出后马上重启"会注册失败）。
    state.unregister_all_on_thread(hwnd);

    // SAFETY: 清掉数据槽（之后窗口过程再被调用只会拿到空指针），然后销毁本线程的窗口。
    unsafe { set_window_data::<HotkeyState>(hwnd, std::ptr::null_mut()) };
    destroy_window(hwnd);

    // 通知 stop()：线程已经收完尾，可以 join 了。
    let _ = done.send(());
}

/// 全局热键接收窗口。
///
/// 用法：[`HotKeyWindow::start`] 起线程建窗口 → [`HotKeyWindow::register`] 注册 →
/// 退出前 [`HotKeyWindow::stop`]（`Drop` 也会调）。
pub struct HotKeyWindow {
    /// 窗口句柄（0 = 线程没起来 / 已停）。存 isize 而不是 `HWND`：
    /// 裸指针句柄不是 `Send`，而这个结构体要跨线程用。
    hwnd: AtomicIsize,
    /// 热键线程 id（0 = 未启动 / 已停），`stop()` 补发 `WM_QUIT` 用。
    thread_id: AtomicU32,
    commands: Mutex<Sender<Command>>,
    thread: Mutex<Option<JoinHandle<()>>>,
    /// 线程收尾完成的信号（`stop()` 用它做带超时的等待）。
    done: Mutex<Option<Receiver<()>>>,
}

impl HotKeyWindow {
    /// 起热键线程并建好 message-only 窗口。
    ///
    /// `on_hotkey` 在**热键线程**上被调用，参数是注册时用的 id。
    pub fn start<F>(on_hotkey: F) -> Result<Self, HotkeyError>
    where
        F: Fn(i32) + Send + 'static,
    {
        let (command_tx, command_rx) = mpsc::channel::<Command>();
        let (ready_tx, ready_rx) = mpsc::channel::<Result<(isize, u32), HotkeyError>>();
        let (done_tx, done_rx) = mpsc::channel::<()>();

        let thread = thread::Builder::new()
            .name("voice-mikon-hotkey".to_string())
            .spawn(move || run_hotkey_thread(command_rx, Box::new(on_hotkey), ready_tx, done_tx))
            .map_err(|err| HotkeyError::WindowFailed(format!("起线程失败：{err}")))?;

        let (hwnd, thread_id) = match ready_rx.recv_timeout(Duration::from_secs_f64(READY_TIMEOUT_SECONDS)) {
            Ok(Ok(info)) => info,
            Ok(Err(err)) => {
                let _ = thread.join();
                return Err(err);
            }
            Err(RecvTimeoutError::Timeout) => {
                return Err(HotkeyError::ThreadStartTimeout(READY_TIMEOUT_SECONDS));
            }
            Err(RecvTimeoutError::Disconnected) => {
                let _ = thread.join();
                return Err(HotkeyError::WindowFailed("热键线程没起来就退出了".to_string()));
            }
        };

        Ok(Self {
            hwnd: AtomicIsize::new(hwnd),
            thread_id: AtomicU32::new(thread_id),
            commands: Mutex::new(command_tx),
            thread: Mutex::new(Some(thread)),
            done: Mutex::new(Some(done_rx)),
        })
    }

    /// 窗口句柄（0 = 线程没起来）。
    ///
    /// 测试用它 `PostMessage(hwnd, WM_HOTKEY, id, 0)` 模拟一次按键（运行时是系统自己投递的）。
    pub fn handle(&self) -> isize {
        self.hwnd.load(Ordering::SeqCst)
    }

    /// 注册一个全局热键。**失败只发 warning + 返回 `Err`**，不影响程序继续跑。
    ///
    /// `modifiers` 是 `MOD_*` 的按位或（用 `windows::Win32::UI::Input::KeyboardAndMouse` 里的常量），
    /// `virtual_key` 是 `VK_*`。注册必须发生在线程上，这里把请求转给热键线程并等它应答。
    pub fn register(&self, id: i32, modifiers: u32, virtual_key: u32) -> Result<(), HotkeyError> {
        let (reply_tx, reply_rx) = mpsc::channel();
        self.send(Command::Register { id, modifiers, virtual_key, reply: reply_tx })?;

        match reply_rx.recv_timeout(Duration::from_secs_f64(REGISTER_TIMEOUT_SECONDS)) {
            Ok(result) => result,
            Err(RecvTimeoutError::Timeout) => {
                get_logger("shell.hotkey").warning(format!(
                    "热键 id={id} 注册请求 {REGISTER_TIMEOUT_SECONDS} 秒内没有应答"
                ));
                Err(HotkeyError::RegisterTimeout(REGISTER_TIMEOUT_SECONDS))
            }
            Err(RecvTimeoutError::Disconnected) => Err(HotkeyError::Stopped),
        }
    }

    /// 注销一个全局热键（id 不存在时静默忽略）。
    pub fn unregister(&self, id: i32) -> Result<(), HotkeyError> {
        self.send(Command::Unregister { id })
    }

    /// 停热键线程：注销全部热键、销毁窗口、等线程收尾。**幂等**。
    ///
    /// 退出前务必调（`Drop` 会调）—— 热键是全局资源，占着不放"退出后马上重启"会注册失败。
    pub fn stop(&self) {
        if self.handle() == 0 {
            return;
        }

        // 第一条保险：命令消息 —— 窗口过程里注销全部 + PostQuitMessage。
        let _ = self.send(Command::Shutdown);

        // 第二条保险：线程级 WM_QUIT，命令消息丢了也能让阻塞的 GetMessageW 返回。
        let thread_id = self.thread_id.swap(0, Ordering::SeqCst);
        if thread_id != 0 {
            // SAFETY: 纯数值入参；目标线程 id 是我们自己的热键线程。
            // 投不进去 = 热键线程可能退不掉：全局热键还注册着，"退出后马上重启"会注册冲突。
            if let Err(error) =
                unsafe { PostThreadMessageW(thread_id, WM_QUIT, WPARAM(0), LPARAM(0)) }
            {
                get_logger("shell.hotkey").warning(format!("向热键线程投递退出消息失败: {error}"));
            }
        }

        // 带超时等线程收尾（线程函数最后会发 done）。
        let done = self.done.lock().take();
        if let Some(done) = done {
            if done.recv_timeout(Duration::from_secs_f64(STOP_TIMEOUT_SECONDS)).is_err() {
                get_logger("shell.hotkey").warning(format!(
                    "热键线程 {STOP_TIMEOUT_SECONDS} 秒内没收完尾，热键可能没注销干净"
                ));
            }
        }

        let thread = self.thread.lock().take();
        if let Some(thread) = thread {
            // 线程已经发过 done，这里 join 不会卡住；万一卡住也只影响退出这几百毫秒。
            // join 失败 = 热键线程自己 panic 过：它早就在某处哑了，收尾时必须留痕。
            if thread.join().is_err() {
                get_logger("shell.hotkey").warning("热键线程异常结束（join 失败）");
            }
        }

        self.hwnd.store(0, Ordering::SeqCst);
    }

    /// 把命令交给热键线程，并唤醒它的消息循环。
    fn send(&self, command: Command) -> Result<(), HotkeyError> {
        let hwnd = self.hwnd.load(Ordering::SeqCst);
        if hwnd == 0 {
            return Err(HotkeyError::Stopped);
        }

        {
            let sender = self.commands.lock();
            sender.send(command).map_err(|_| HotkeyError::Stopped)?;
        }

        // SAFETY: hwnd 是热键线程建的有效窗口（线程退出前会把它置 0）；
        // PostMessageW 不阻塞、不等待窗口过程跑完。
        unsafe {
            PostMessageW(
                Some(HWND(hwnd as *mut c_void)),
                WM_HOTKEY_COMMAND,
                WPARAM(0),
                LPARAM(0),
            )
        }
        .map_err(|_| HotkeyError::Stopped)
    }
}

impl Drop for HotKeyWindow {
    fn drop(&mut self) {
        self.stop();
    }
}

/// windows crate 把 Win32 错误折成了 HRESULT（`0x8007xxxx`），低 16 位才是 `GetLastError` 的原值 ——
/// 日志里记原值更好查。
fn win32_code_text(err: &windows::core::Error) -> String {
    let hresult = err.code().0;
    let win32 = (hresult & 0xFFFF) as u32;
    format!("{}，HRESULT {hresult:#010x}", win32_error_text(win32))
}
