//! 设置面板窗口：Win32 壳 + WebView2 前端。
//!
//! 翻译自 `VoiceMikonCSharp.WebView/PanelWindow.cs` + `WebViewForm.cs` + `DragSession.cs`。
//!
//! 与胶囊**相反**的三点：
//! * **普通不透明**：窗口底色是实色，可以用圆角卡片与阴影。
//! * **可激活**：面板是要拿焦点做交互的（点分段、点开关）—— 所以**不加** `WS_EX_NOACTIVATE`，
//!   只保留"不进任务栏 / Alt+Tab"。
//! * **按需创建、关闭即销毁**：托盘菜单或球菜单才打开。
//!
//! **线程**：WebView2 的 COM 对象是 STA 的，窗口与控件都建在面板自己的 UI 线程上
//! （[`PanelHost::open`] 现起的 `panel-ui` 线程）。presenter 的事件在**触发它的那条线程**
//! 上发出（模型加载线程 / 识别线程 / 调用方线程），所以这里一律经消息队列切回 UI 线程。

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;

use parking_lot::Mutex;
use serde_json::{json, Value};
use voice_mikon_core::panel::{PanelPresenter, PanelSnapshot};
use voice_mikon_utils::get_logger;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{
    COLORREF, ERROR_CLASS_ALREADY_EXISTS, ERROR_SUCCESS, GetLastError, HINSTANCE, HWND, LPARAM,
    LRESULT, RECT, WPARAM,
};
use windows::Win32::Graphics::Gdi::{
    CreateSolidBrush, DeleteObject, FillRect, HBRUSH, HDC, HGDIOBJ,
};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows::Win32::System::Registry::{
    RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER, KEY_READ, REG_DWORD,
    REG_VALUE_TYPE,
};
use windows::Win32::UI::HiDpi::{
    GetDpiForWindow, SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
    GetClientRect, GetForegroundWindow, GetMessageW, GetWindowLongPtrW, GetWindowRect,
    GetWindowThreadProcessId, KillTimer, PostMessageW, PostQuitMessage, RegisterClassW,
    SetForegroundWindow, SetTimer, SetWindowLongPtrW, SetWindowPos, ShowWindow, TranslateMessage,
    CREATESTRUCTW, CS_HREDRAW, CS_VREDRAW, GWLP_USERDATA, MSG, SWP_NOACTIVATE, SWP_NOSIZE,
    SWP_NOZORDER, SW_SHOW, WM_APP, WM_CLOSE, WM_DESTROY, WM_ERASEBKGND, WM_NCCREATE,
    WM_NCDESTROY, WM_SIZE, WM_TIMER, WNDCLASSW, WS_EX_TOOLWINDOW, WS_POPUP,
};

use crate::bridge::{invoke_script, BridgeMessage};
use crate::geometry::{round_even, PanelGeometry};
use crate::monitors::{monitor_at_point, monitor_by_device, primary_monitor, Monitor};
use crate::webview::WebView;

/// 窗口类名（进程内注册一次，第二次开面板时它已经在了）。
const CLASS_NAME: PCWSTR = w!("VoiceMikonPanel");

/// "宿主 → UI 线程"的唤醒消息：命令队列里有东西要处理。
const WM_PANEL_COMMAND: u32 = WM_APP + 1;

/// 提示语到点消息（`WM_TIMER` 的定时器 id）。
const NOTICE_TIMER_ID: usize = 1;

/// 提示语的停留时长（毫秒）。
///
/// 与前端 `panel.js` 的 `NOTICE_MS` 是同一个数：前端自己淡掉视觉（怎么呈现），
/// 这里让"提示语还在"这个事实也归零（否则状态一变，旧提示语又被快照顶回来）。
const NOTICE_LIFETIME_MS: u32 = 8000;

/// 窗口离工作区边缘的最小留白（物理像素）。来源：panel.py 的 `EDGE_MARGIN`。
const EDGE_MARGIN: i32 = 8;

/// 默认摆位离工作区右 / 下边的留白（逻辑像素）。来源：panel.py。
const DEFAULT_MARGIN_X: i32 = 30;
const DEFAULT_MARGIN_Y: i32 = 60;

// ---------------------------------------------------------------- 对外接口

/// 打开面板要用的初值。
///
/// 由装配层从配置里读好传进来 —— **UI 层不直接碰 `Config`**。
#[derive(Clone, Debug, Default)]
pub struct PanelOptions {
    /// 主题档位（auto / light / dark）—— 只决定页面加载前那一瞬间的窗口底色。
    pub theme: String,
    /// 上次记住的位置（`"dx,dy,w,h"`，dx/dy 是相对所在显示器工作区的逻辑偏移）。
    ///
    /// ⚠ 必须建窗时就有：位置在窗口显示**之前**就要摆好，
    /// 否则会先在默认位置闪一下再瞬移。
    pub saved_geometry: String,
    /// 上次记住位置时所在的那块显示器（设备名）。
    pub saved_monitor: String,
    /// 关掉 WebView2 的 GPU 硬件加速（命令行 `--disable-gpu`，默认开）。
    ///
    /// ⚠ 必须在**建环境之前**就定下来：硬件加速是 WebView2 环境的启动参数，
    /// 环境建好之后再改就来不及了。
    pub disable_gpu: bool,
}

/// 打开面板失败的原因。
#[derive(Debug, thiserror::Error)]
pub enum PanelError {
    #[error("起面板线程失败: {0}")]
    Thread(#[source] std::io::Error),
    #[error("面板初始化失败: {0}")]
    Init(String),
}

/// 面板窗口的宿主句柄（可克隆、可跨线程）。
///
/// 一次 [`PanelHost::open`] = 一个窗口 + 一条 `panel-ui` 线程；关掉（用户点 ✕ / Alt+F4 /
/// [`PanelHost::close`]）即销毁，下次打开重新建 —— 面板不常驻。
#[derive(Clone)]
pub struct PanelHost {
    shared: Arc<Shared>,
}

impl PanelHost {
    /// 打开面板。
    ///
    /// `geometry_saver` 收到的是 `(geometry, monitor)`：`"dx,dy,w,h"` + 设备名，
    /// 由装配层写进配置（UI 层不直接碰 `Config`）。
    ///
    /// 阻塞到窗口与 WebView2 都建好才返回 —— 静态资源找不到、WebView2 运行时没装之类的
    /// 失败在这里就报出来，而不是"打开成功"然后屏幕上什么都没有。
    pub fn open(
        presenter: Arc<PanelPresenter>,
        options: PanelOptions,
        geometry_saver: impl Fn(&str, &str) + Send + Sync + 'static,
    ) -> Result<Self, PanelError> {
        let (tx, rx) = mpsc::channel();
        let (ready_tx, ready_rx) = mpsc::channel::<Result<(), String>>();
        let shared = Arc::new(Shared {
            tx: Mutex::new(tx),
            hwnd: AtomicIsize::new(0),
            closed: AtomicBool::new(false),
        });

        let thread_shared = Arc::clone(&shared);
        std::thread::Builder::new()
            .name("panel-ui".into())
            .spawn(move || {
                run_ui(
                    presenter,
                    options,
                    Box::new(geometry_saver),
                    rx,
                    thread_shared,
                    ready_tx,
                );
            })
            .map_err(PanelError::Thread)?;

        match ready_rx.recv() {
            Ok(Ok(())) => Ok(Self { shared }),
            Ok(Err(message)) => Err(PanelError::Init(message)),
            Err(_) => Err(PanelError::Init("面板线程没等到初始化结果就退出了".into())),
        }
    }

    /// 关掉面板（**不是**退出程序）。幂等、不阻塞。
    pub fn close(&self) {
        self.shared.post(UiCommand::Close);
    }

    /// 面板是不是还开着。
    pub fn is_open(&self) -> bool {
        !self.shared.closed.load(Ordering::SeqCst)
    }

    /// 把已经开着的面板提到前面（托盘 / 球菜单再点一次「设置」）。
    ///
    /// 返回是否投出去了：面板已经关掉就投不出去，调用方据此走"重新建窗"那条路。
    /// 不阻塞 —— 真正的激活发生在面板自己的 UI 线程上。
    pub fn activate(&self) -> bool {
        if self.shared.closed.load(Ordering::SeqCst) {
            return false;
        }
        self.shared.post(UiCommand::Activate);
        true
    }
}

impl Drop for PanelHost {
    fn drop(&mut self) {
        // 只发关闭请求，不 join：装配层可能在面板自己的 UI 线程上丢这个句柄
        // （比如 quit_app 的回调），join 自己会死锁。
        self.close();
    }
}

// ---------------------------------------------------------------- 跨线程的那一小块

/// 记住位置（写回配置由装配层做）。
type GeometrySaver = Box<dyn Fn(&str, &str) + Send + Sync>;

/// UI 线程与其它线程之间共享的状态。
struct Shared {
    tx: Mutex<Sender<UiCommand>>,
    hwnd: AtomicIsize,
    closed: AtomicBool,
}

impl Shared {
    /// 把一条命令丢给 UI 线程，并踢一下它的消息循环。
    fn post(&self, command: UiCommand) {
        if self.closed.load(Ordering::SeqCst) {
            return;
        }

        let sent = self.tx.lock().send(command).is_ok();
        let hwnd = self.hwnd.load(Ordering::SeqCst);
        if sent && hwnd != 0 {
            // SAFETY: `hwnd` 是本进程里还活着的面板窗口 —— UI 线程销毁它之前会先把
            // `hwnd` 清零、`closed` 置位；PostMessage 只往它的消息队列里塞一条，
            // 不等处理、不跨线程拿对象，窗口已经没了也只是返回失败。
            let _ = unsafe {
                PostMessageW(Some(HWND(hwnd as *mut c_void)), WM_PANEL_COMMAND, WPARAM(0), LPARAM(0))
            };
        }
    }
}

/// 丢给 UI 线程的命令。
enum UiCommand {
    /// presenter 推来的新快照（装箱：快照比其它变体大得多，命令走通道，没必要每次都搬 272 字节）。
    Snapshot(Box<PanelSnapshot>),
    /// 装配层 / 句柄要关面板。
    Close,
    /// 已经开着时再点「设置」：把面板提到前面（**不**重复建窗）。
    Activate,
}

// ---------------------------------------------------------------- UI 线程

/// 面板的 UI 线程：建窗 → 跑消息循环 → 销毁。
fn run_ui(
    presenter: Arc<PanelPresenter>,
    options: PanelOptions,
    saver: GeometrySaver,
    rx: Receiver<UiCommand>,
    shared: Arc<Shared>,
    ready: Sender<Result<(), String>>,
) {
    // SAFETY: 面板的 COM 对象全是 STA 的，必须在用它们的那条线程上初始化；
    // 配对的 `CoUninitialize` 在函数末尾（这条线程退出前）。
    if let Err(e) = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.ok() {
        shared.closed.store(true, Ordering::SeqCst);
        let _ = ready.send(Err(format!("COM 初始化失败: {e}")));
        return;
    }

    match build_panel(&presenter, options, saver, rx, &shared) {
        Ok(hwnd) => {
            let _ = ready.send(Ok(()));
            message_loop();

            // 循环退出（WM_QUIT / GetMessage 出错）：窗口正常已经在 WM_DESTROY 里收过了；
            // 这里只在它还活着时兜底销毁一次（`teardown` 会把 `hwnd` 清零）。
            if shared.hwnd.load(Ordering::SeqCst) != 0 {
                // SAFETY: 窗口是这条线程建的，销毁它也在这条线程上。
                let _ = unsafe { DestroyWindow(hwnd) };
            }
        }
        Err(message) => {
            shared.closed.store(true, Ordering::SeqCst);
            let _ = ready.send(Err(message));
        }
    }

    shared.hwnd.store(0, Ordering::SeqCst);
    shared.closed.store(true, Ordering::SeqCst);
    // SAFETY: 与上面的 `CoInitializeEx` 配对。
    unsafe { CoUninitialize() };
}

/// 建窗口 + WebView2 + 订阅 presenter，然后显示出来。
fn build_panel(
    presenter: &Arc<PanelPresenter>,
    options: PanelOptions,
    saver: GeometrySaver,
    rx: Receiver<UiCommand>,
    shared: &Arc<Shared>,
) -> Result<HWND, String> {
    // DPI 感知是进程级声明，必须在建任何窗口之前 —— 高分屏下不声明的话尺寸与字体全是错的。
    // 已经声明过会返回错误，忽略即可（谁先声明谁生效）。
    // SAFETY: 没有输出参数，只声明本进程的感知模式。
    let _ = unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };

    register_class()?;

    let background = theme_background(&options.theme);
    let (r, g, b) = background;
    // SAFETY: 纯 GDI 调用，返回的刷子句柄由调用方负责（放进窗口状态，销毁时删）。
    let brush = unsafe { CreateSolidBrush(COLORREF(u32::from(r) | u32::from(g) << 8 | u32::from(b) << 16)) };

    // ⚠ **立刻摆位**，别等到前端就绪才摆：窗口是在建好之后才显示的，
    // 摆位放在"前端就绪"回调里就会先在默认位置闪一下，再瞬移到记忆位置。
    let (monitor, (dx, dy)) = resolve_placement(&options);
    let area = monitor.work_area;
    let (x, y) = PanelGeometry::to_physical(dx, dy, area.left, area.top, monitor.scale);

    // 窗口尺寸按**逻辑像素**给（CSS 像素），实际按目标屏的缩放换算成物理像素 ——
    // 这样页面视口的 CSS 尺寸就是 320×340，同一份 CSS 在任何缩放下都画出同一张图。
    let width = round_even(f64::from(PanelGeometry::BASE_WIDTH) * monitor.scale);
    let height = round_even(f64::from(PanelGeometry::BASE_HEIGHT) * monitor.scale);

    let saved = PanelGeometry::try_parse(&options.saved_geometry);
    let state = Box::new(WindowState {
        presenter: Arc::clone(presenter),
        shared: Arc::clone(shared),
        saver,
        rx,
        webview: None,
        frontend_ready: false,
        pos: saved,
        saved_monitor: if saved.is_some() { options.saved_monitor.clone() } else { String::new() },
        drag: Drag::default(),
        brush,
    });
    let state_ptr = Box::into_raw(state);

    // SAFETY: 无输出参数的纯查询（拿本进程的模块句柄）。
    let hinstance = unsafe { GetModuleHandleW(None) }.map_err(|e| {
        // SAFETY: 窗口没建成，那个 Box 还没人接手。
        drop(unsafe { Box::from_raw(state_ptr) });
        // SAFETY: 刷子是本函数刚建的。
        unsafe { let _ = DeleteObject(HGDIOBJ(brush.0)); }
        format!("拿模块句柄失败: {e}")
    })?;

    // ⚠ `WS_EX_NOACTIVATE` **不加** —— 面板要能拿焦点做交互，这一点和胶囊正好相反
    // （胶囊抢了焦点，识别出来的文字就没有落点了）。
    // SAFETY: 类名是静态宽串；`state_ptr` 是刚 `Box::into_raw` 出来的窗口状态，
    // 所有权交给窗口（WM_NCCREATE 挂到 GWLP_USERDATA，WM_NCDESTROY 收回）。
    let created = unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW,
            CLASS_NAME,
            w!("语音输入"),
            WS_POPUP,
            x,
            y,
            width,
            height,
            None,
            None,
            Some(HINSTANCE(hinstance.0)),
            Some(state_ptr as *const c_void),
        )
    };
    let hwnd = match created {
        Ok(hwnd) => hwnd,
        Err(e) => {
            // 窗口没建成 → WM_NCCREATE 没跑过，那个 Box 还没人接手，这里自己收回来。
            // SAFETY: `state_ptr` 来自上面那次 `Box::into_raw`，所有权还在调用方手里。
            drop(unsafe { Box::from_raw(state_ptr) });
            // SAFETY: 刷子是本函数刚建的。
            unsafe { let _ = DeleteObject(HGDIOBJ(brush.0)); }
            return Err(format!("建面板窗口失败: {e}"));
        }
    };

    shared.hwnd.store(hwnd.0 as isize, Ordering::SeqCst);

    let webview = match WebView::create(hwnd, background, options.disable_gpu, on_web_message) {
        Ok(webview) => webview,
        Err(e) => {
            // 销毁窗口（WM_DESTROY / WM_NCDESTROY 会把状态收回去）。
            // SAFETY: 窗口是这条线程建的。
            let _ = unsafe { DestroyWindow(hwnd) };
            return Err(format!("WebView2 初始化失败: {e}"));
        }
    };
    // SAFETY: `hwnd` 活着，GWLP_USERDATA 上挂着的就是上面那个状态。
    unsafe { (*state_ptr).webview = Some(webview) };

    // presenter → 面板：快照在**触发它的那条线程**上发出来（模型加载 / 识别 / 调用方），
    // 这里只往队列里丢，由 UI 线程的消息循环取。
    //
    // ⚠ presenter 没有退订接口：回调里只拿 `Weak`，窗口关掉、句柄丢光之后它自动失效，
    // 不会把已经销毁的面板状态一直拽在内存里。
    let weak = Arc::downgrade(shared);
    presenter.on_snapshot(move |snapshot| {
        if let Some(shared) = weak.upgrade() {
            shared.post(UiCommand::Snapshot(Box::new(snapshot.clone())));
        }
    });

    // 面板本来就要拿焦点做交互（与胶囊相反）—— 显示时激活。
    // SAFETY: 窗口是这条线程建的。
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
    }

    Ok(hwnd)
}

/// 注册窗口类（进程内只需一次；第二次开面板时它已经在了）。
fn register_class() -> Result<(), String> {
    // SAFETY: 无输出参数的纯查询（拿本进程的模块句柄）。
    let hinstance = unsafe { GetModuleHandleW(None) }.map_err(|e| format!("拿模块句柄失败: {e}"))?;

    let class = WNDCLASSW {
        style: CS_HREDRAW | CS_VREDRAW,
        lpfnWndProc: Some(wnd_proc),
        hInstance: HINSTANCE(hinstance.0),
        lpszClassName: CLASS_NAME,
        // 底色不在类上给：主题是每次开面板现定的，WM_ERASEBKGND 里用窗口自己的刷子。
        ..Default::default()
    };

    // SAFETY: `class` 是栈上的完整结构，`RegisterClassW` 只读它。
    let atom = unsafe { RegisterClassW(&class) };
    if atom == 0 {
        // SAFETY: 无参数无输出的纯查询。
        let err = unsafe { GetLastError() };
        if err != ERROR_CLASS_ALREADY_EXISTS {
            return Err(format!("注册窗口类失败: {err:?}"));
        }
    }

    Ok(())
}

fn message_loop() {
    let mut msg = MSG::default();
    loop {
        // SAFETY: `msg` 是栈上的 MSG；`GetMessageW` 阻塞到有消息或 WM_QUIT。
        let got = unsafe { GetMessageW(&mut msg, None, 0, 0) };
        if got.0 <= 0 {
            // 0 = WM_QUIT，-1 = 出错
            break;
        }
        // SAFETY: 消息结构由系统填好；派发发生在建窗线程上。
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

// ---------------------------------------------------------------- 窗口状态与消息处理

/// 挂在窗口上的状态（**只碰 UI 线程**）。
struct WindowState {
    presenter: Arc<PanelPresenter>,
    shared: Arc<Shared>,
    /// 记住位置（写回配置由装配层做）。
    saver: GeometrySaver,
    /// 其它线程丢过来的命令。
    rx: Receiver<UiCommand>,
    webview: Option<WebView>,
    /// 前端就绪（就绪之前不推任何东西）。
    frontend_ready: bool,
    /// 上次记住的位置（相对所在工作区的逻辑偏移）。
    pos: Option<(i32, i32)>,
    /// 记住位置时所在的那块显示器（设备名）。
    saved_monitor: String,
    drag: Drag,
    /// 页面加载完成前的窗口底色刷子。
    brush: HBRUSH,
}

/// 拖拽会话：按下 → 拖 → 松手这一段。
///
/// 前端持续发**绝对目标位置**（不是增量）→ 换算成物理像素 → 夹回允许的范围 → 挪窗口；
/// 松手时**拖过才**记位置（点一下没动就别写配置）。
#[derive(Default)]
struct Drag {
    /// 按下时的窗口左上角（物理像素）。
    start: Option<(i32, i32)>,
}

extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_NCCREATE {
        // SAFETY: WM_NCCREATE 的 lparam 是系统给的 `CREATESTRUCTW*`，在这次调用期间有效；
        // `lpCreateParams` 是 `build_panel` 传进来的那个 Box 的裸指针（还没人接手）。
        unsafe {
            let create = lparam.0 as *const CREATESTRUCTW;
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, (*create).lpCreateParams as isize);
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        }
    }

    // SAFETY: 纯查询，读的是本窗口自己挂上去的 GWLP_USERDATA。
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut WindowState;

    if msg == WM_NCDESTROY {
        // 最后一个消息：把状态收回来，之后 GWLP_USERDATA 归零。
        if !ptr.is_null() {
            // SAFETY: `ptr` 来自 `Box::into_raw`，到这一刻之前没人释放过它
            // （窗口消息都在建窗线程上派发，状态只在 UI 线程上被碰）。
            unsafe {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                drop(Box::from_raw(ptr));
            }
        }
        return LRESULT(0);
    }

    if ptr.is_null() {
        // WM_NCCREATE 之前 / WM_NCDESTROY 之后：没有状态可处理。
        // SAFETY: 交给系统默认处理。
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }

    // SAFETY: `ptr` 是挂在 GWLP_USERDATA 上的窗口状态，到 WM_NCDESTROY 才收回；
    // 窗口消息都在建窗线程上派发，所以这条引用是这条线程上唯一的。
    let state = unsafe { &mut *ptr };

    // 窗口过程里 panic 不能穿过 `extern "system"` 的 FFI 边界（那是未定义行为 / 直接 abort）。
    let handled = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        state.handle(hwnd, msg, wparam)
    }));

    match handled {
        Ok(Some(result)) => result,
        // SAFETY: 不归我们管的消息交给系统默认处理（参数都是系统给的）。
        Ok(None) => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        Err(_) => {
            get_logger("webview.panel").error("面板窗口过程 panic，已拦下");
            LRESULT(0)
        }
    }
}

impl WindowState {
    /// 处理一条窗口消息；不归我们管的返回 `None`（交给 `DefWindowProcW`）。
    fn handle(&mut self, hwnd: HWND, msg: u32, wparam: WPARAM) -> Option<LRESULT> {
        match msg {
            WM_ERASEBKGND => {
                // 页面加载前 / WebView2 铺不满时露出来的那层底色，必须与 panel.css 的 `--bg` 一致。
                let hdc = HDC(wparam.0 as *mut c_void);
                let mut rect = RECT::default();
                // SAFETY: `hdc` 是系统给的设备上下文；`rect` 是栈上的输出参数。
                unsafe {
                    let _ = GetClientRect(hwnd, &mut rect);
                    FillRect(hdc, &rect, self.brush);
                }
                Some(LRESULT(1))
            }
            WM_SIZE => {
                if let Some(webview) = self.webview.as_ref() {
                    let mut rect = RECT::default();
                    // SAFETY: 输出参数是栈上的 RECT。
                    unsafe { let _ = GetClientRect(hwnd, &mut rect); }
                    webview.set_bounds(rect);
                }
                Some(LRESULT(0))
            }
            WM_PANEL_COMMAND => {
                self.drain_commands(hwnd);
                Some(LRESULT(0))
            }
            WM_TIMER if wparam.0 == NOTICE_TIMER_ID => {
                // 提示语到点：前端自己已经淡掉了，这里让"提示语还在"这个事实也归零。
                // SAFETY: 定时器是本窗口的。
                let _ = unsafe { KillTimer(Some(hwnd), NOTICE_TIMER_ID) };
                self.presenter.clear_notice();
                Some(LRESULT(0))
            }
            WM_CLOSE => {
                // 关窗前把位置记下来 —— 用户可能拖完就直接点关闭，之后程序退出，
                // 这中间没有"松手"事件（松手才触发拖拽会话的保存），位置就丢了。
                // ⚠ 只能在这里存：再晚窗口就销毁了，`GetWindowRect` 拿不到有效矩形。
                self.save_geometry(hwnd);
                // SAFETY: 窗口是这条线程建的，销毁也在这条线程上。
                let _ = unsafe { DestroyWindow(hwnd) };
                Some(LRESULT(0))
            }
            WM_DESTROY => {
                self.teardown(hwnd);
                // SAFETY: 无参数无输出的线程消息。
                unsafe { PostQuitMessage(0) };
                Some(LRESULT(0))
            }
            _ => None,
        }
    }

    /// 把面板提到前面（已经开着时再点「设置」）。
    fn activate_window(&self, hwnd: HWND) {
        // 先确保它是可见的：面板被别的窗口盖住时只置前台不一定能露出来。
        // SAFETY: 窗口是这条线程建的，调用期间有效。
        unsafe {
            let _ = ShowWindow(hwnd, SW_SHOW);
        }
        if !bring_to_front(hwnd) {
            get_logger("apps.panel").debug("面板激活被前台锁拒绝（窗口已显示）");
        }
    }

    /// 窗口要没了：先让外面别再往它丢东西，再把 WebView2 和 GDI 资源收掉。
    fn teardown(&mut self, hwnd: HWND) {
        self.shared.hwnd.store(0, Ordering::SeqCst);
        self.shared.closed.store(true, Ordering::SeqCst);

        // 关 WebView2：先摘事件回调，再关控件 —— 控件关掉后回调就不会再打进来。
        if let Some(webview) = self.webview.take() {
            webview.close();
        }

        // SAFETY: 定时器与刷子都是本窗口自己建的，句柄在这次调用期间有效。
        unsafe {
            let _ = KillTimer(Some(hwnd), NOTICE_TIMER_ID);
            let _ = DeleteObject(HGDIOBJ(self.brush.0));
        }
    }

    /// 取完命令队列里的东西。
    fn drain_commands(&mut self, hwnd: HWND) {
        while let Ok(command) = self.rx.try_recv() {
            match command {
                UiCommand::Snapshot(snapshot) => self.apply_snapshot(hwnd, &snapshot),
                UiCommand::Close => {
                    // 走和 Alt+F4 同一条路（WM_CLOSE → 先存位置再销毁）。
                    // SAFETY: 往自己的消息队列里投一条。
                    let _ = unsafe { PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) };
                }
                UiCommand::Activate => self.activate_window(hwnd),
            }
        }
    }

    /// 把面板快照铺到前端（面板 UI 的**唯一**数据入口）。
    fn apply_snapshot(&mut self, hwnd: HWND, snapshot: &PanelSnapshot) {
        if self.frontend_ready {
            if let Some(webview) = self.webview.as_ref() {
                push(webview, "setState", &[json!(snapshot.state)]);
                push(
                    webview,
                    "setHealth",
                    &[json!(snapshot.health_status), json!(snapshot.health_reason)],
                );
                push(webview, "setModel", &[json!(snapshot.model)]);
                push(webview, "setBackend", &[json!(snapshot.backend)]);
                push(webview, "setTheme", &[json!(snapshot.theme)]);
                push(webview, "setPreviewEnabled", &[json!(snapshot.preview_enabled)]);
                push(
                    webview,
                    "setRestoreClipboardEnabled",
                    &[json!(snapshot.restore_clipboard_enabled)],
                );
                push(webview, "setUiMode", &[json!(snapshot.ui_mode)]);
                push(webview, "setNotice", &[json!(snapshot.notice)]);
                push(webview, "setHotkey", &[json!(snapshot.hotkey)]);
            }
        }

        self.schedule_notice_expire(hwnd, &snapshot.notice);
    }

    /// 提示语 8 秒后自己淡掉 —— 事实也归零，免得下一条快照把它顶回来。
    fn schedule_notice_expire(&mut self, hwnd: HWND, notice: &str) {
        // SAFETY: 定时器挂在自己的窗口上。
        let _ = unsafe { KillTimer(Some(hwnd), NOTICE_TIMER_ID) };
        if notice.is_empty() {
            return;
        }
        // SAFETY: 同上；回调传 None = 到点发 WM_TIMER。
        unsafe { SetTimer(Some(hwnd), NOTICE_TIMER_ID, NOTICE_LIFETIME_MS, None) };
    }

    /// 用窗口的**真实物理位置**回填「相对所在工作区的逻辑偏移」，并记下那块屏。
    ///
    /// 先用 `GetWindowRect` 读真实位置再存 —— 记账式的 `pos` 可能和真实窗口脱钩
    /// （取整、夹取），读为准。
    fn save_geometry(&mut self, hwnd: HWND) {
        let mut rect = RECT::default();
        // SAFETY: 输出参数是栈上的 RECT。
        if unsafe { GetWindowRect(hwnd, &mut rect) }.is_err() {
            return;
        }

        // 找窗口当前所在的那块屏（用中心点，再用左上角兜底）。
        let cx = (rect.left + rect.right) / 2;
        let cy = (rect.top + rect.bottom) / 2;
        match monitor_at_point(cx, cy).or_else(|| monitor_at_point(rect.left, rect.top)) {
            Some(mon) => {
                let area = mon.work_area;
                self.pos = Some(PanelGeometry::to_offset(
                    rect.left,
                    rect.top,
                    area.left,
                    area.top,
                    mon.scale,
                ));
                self.saved_monitor = mon.device;
            }
            None => {
                // 问不到屏就退回"按窗口自己的缩放算相对主屏的偏移" —— 至少不会崩。
                let s = current_scale(hwnd);
                self.pos = Some((round_even(f64::from(rect.left) / s), round_even(f64::from(rect.top) / s)));
            }
        }

        let Some((dx, dy)) = self.pos else {
            return;
        };
        let geometry = PanelGeometry::format(dx, dy);
        (self.saver)(&geometry, &self.saved_monitor);
    }

    /// 用户开始拖（按下不放）。
    fn drag_begin(&mut self, hwnd: HWND) {
        self.drag.start = window_origin(hwnd);
    }

    /// 拖动中：窗口左上角 → (x, y) 逻辑像素（前端发的是**绝对目标位置**，不是增量）。
    fn drag_move(&mut self, hwnd: HWND, x: f64, y: f64) {
        let scale = current_scale(hwnd);
        let Some((win_w, win_h)) = window_size(hwnd) else {
            return;
        };

        let px = round_even(x * scale);
        let py = round_even(y * scale);

        // 夹取按**目标点所在的显示器**算 —— 按窗口所在屏夹的话，拖到边界就被原屏边缘
        // 挡住，跨屏拖不过去。
        let area = work_area_at(px, py);
        let (nx, ny) = PanelGeometry::clamp_to_work_area(px, py, win_w, win_h, area, EDGE_MARGIN);

        move_to(hwnd, nx, ny);
    }

    /// 用户松手：拖过才记位置（点一下没动就别写配置）。
    fn drag_end(&mut self, hwnd: HWND) {
        let start = self.drag.start.take();
        let now = window_origin(hwnd);
        let moved = match (start, now) {
            // 按下时就没读到位置：按"动过"处理，别丢这次拖拽。
            (None, _) => true,
            // 松手时读不到位置：不知道动没动，宁可不写。
            (Some(_), None) => false,
            (Some(from), Some(to)) => from != to,
        };
        if moved {
            self.save_geometry(hwnd);
        }
    }
}

/// 前端 → 宿主的消息入口（UI 线程）。
fn on_web_message(hwnd: HWND, json: &str) {
    let log = get_logger("webview.panel");

    // SAFETY: `hwnd` 是本面板的窗口；GWLP_USERDATA 上挂的是 `build_panel` 里
    // `Box::into_raw` 出来的窗口状态。WebView2 的回调只在这条（建窗）线程上跑，
    // 而且控件关掉（WM_DESTROY）之后不会再有回调。
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut WindowState;
    if ptr.is_null() {
        return;
    }
    // SAFETY: 同上 —— 状态到 WM_NCDESTROY 才收回，回调期间它一定活着。
    let state = unsafe { &mut *ptr };

    let Some(message) = BridgeMessage::parse(json) else {
        log.debug("收到无法解析的前端消息");
        return;
    };

    log.debug(format!("前端消息: {}", message.method));
    match message.method.as_str() {
        "ready" => {
            log.info("前端就绪");
            state.frontend_ready = true;
            // 就绪之前的所有推送都被丢弃了 —— 把当前快照重推一遍，否则界面停在默认值上。
            let snapshot = state.presenter.snapshot();
            state.apply_snapshot(hwnd, &snapshot);
        }
        "switch_model" => state.presenter.switch_model(&message.arg_string(0)),
        "switch_backend" => state.presenter.switch_backend(&message.arg_string(0)),
        "set_theme" => state.presenter.set_theme(&message.arg_string(0)),
        "set_preview" => state.presenter.set_preview(message.arg_bool(0)),
        "set_ui_mode" => state.presenter.set_ui_mode(&message.arg_string(0)),
        "set_restore_clipboard" => state.presenter.set_restore_clipboard(message.arg_bool(0)),
        // 关面板 / 退出：走 presenter 的同名动作（翻译层收口），
        // 由装配层在 on_close / on_quit 里落地（调 PanelHost::close / 走退出顺序）。
        "close_panel" => state.presenter.close_panel(),
        "quit_app" => state.presenter.quit_app(),
        "begin_drag" => state.drag_begin(hwnd),
        "move_window" => state.drag_move(hwnd, message.arg_f64(0), message.arg_f64(1)),
        "end_drag" => state.drag_end(hwnd),
        other => log.debug(format!("未知的前端消息: {other}")),
    }
}

/// 往前端推一个方法（`window.__panel.<method>(...)`）。
fn push(webview: &WebView, method: &str, args: &[Value]) {
    webview.execute(&invoke_script("__panel", method, args));
}

// ---------------------------------------------------------------- 摆位 / 尺寸 / 主题

/// 摆位：有保存位置就精确校准，没有就摆到主屏**工作区**右下角。
///
/// 返回 `(目标显示器, 相对那块屏工作区的逻辑偏移)`。
fn resolve_placement(options: &PanelOptions) -> (Monitor, (i32, i32)) {
    if let Some((dx, dy)) = PanelGeometry::try_parse(&options.saved_geometry) {
        // 记忆里存的是**相对那块屏工作区的逻辑偏移** + 设备名 —— 还原时按设备名找到那块屏，
        // 用**它的工作区和缩放**换算成绝对物理坐标。
        // ⚠ 不能用"窗口当前的缩放"：摆位发生在窗口还没挪过去的时候，此刻它还在默认位置
        // （主屏），拿主屏的缩放去算副屏的记忆 → 位置偏。
        // 设备名对不上（换机器 / 拔了显示器）→ 退回主屏，别硬套旧坐标。
        let mon = monitor_by_device(&options.saved_monitor)
            .or_else(primary_monitor)
            .unwrap_or_else(fallback_monitor);

        // 夹回那块屏的工作区：上次是在更大的屏上记的，换到小屏上不该有一半露在外面。
        let (sw, sh) = logical_work_size(&mon);
        let dx = dx.clamp(0, (sw - PanelGeometry::BASE_WIDTH).max(0));
        let dy = dy.clamp(0, (sh - PanelGeometry::BASE_HEIGHT).max(0));
        return (mon, (dx, dy));
    }

    // 没有保存过位置：主屏**工作区**右下角（不是整块屏幕的右下角 ——
    // 任务栏在下面时面板不会被遮住）。
    let mon = primary_monitor().unwrap_or_else(fallback_monitor);
    let (sw, sh) = logical_work_size(&mon);
    let dx = (sw - PanelGeometry::BASE_WIDTH - DEFAULT_MARGIN_X).max(0);
    let dy = (sh - PanelGeometry::BASE_HEIGHT - DEFAULT_MARGIN_Y).max(0);
    (mon, (dx, dy))
}

/// 枚举不到任何显示器时的兜底（正常机器走不到）：一块 1920×1080、100% 的假屏。
fn fallback_monitor() -> Monitor {
    let rect = RECT { left: 0, top: 0, right: 1920, bottom: 1080 };
    Monitor {
        device: String::new(),
        work_area: rect,
        monitor_rect: rect,
        scale: 1.0,
        is_primary: false,
    }
}

/// 工作区的逻辑尺寸（物理 ÷ 缩放）。
fn logical_work_size(mon: &Monitor) -> (i32, i32) {
    let (w, h) = mon.work_size();
    ((f64::from(w) / mon.scale) as i32, (f64::from(h) / mon.scale) as i32)
}

/// 物理像素点所在显示器的工作区（问不到就退回主屏，再不行给一块兜底矩形）。
fn work_area_at(x: i32, y: i32) -> (i32, i32, i32, i32) {
    match monitor_at_point(x, y).or_else(primary_monitor) {
        Some(mon) => (
            mon.work_area.left,
            mon.work_area.top,
            mon.work_area.right,
            mon.work_area.bottom,
        ),
        None => (0, 0, 1920, 1080),
    }
}

/// 窗口所在显示器的缩放系数（拿不到按 1.0）。
fn current_scale(hwnd: HWND) -> f64 {
    // SAFETY: 纯查询，只读窗口的 DPI。
    let dpi = unsafe { GetDpiForWindow(hwnd) };
    if dpi > 0 {
        (f64::from(dpi) / 96.0).max(1.0)
    } else {
        1.0
    }
}

/// 窗口当前的左上角（物理像素）。
fn window_origin(hwnd: HWND) -> Option<(i32, i32)> {
    let mut rect = RECT::default();
    // SAFETY: 输出参数是栈上的 RECT。
    unsafe { GetWindowRect(hwnd, &mut rect) }.ok().map(|_| (rect.left, rect.top))
}

/// 窗口当前的**物理**像素尺寸。
fn window_size(hwnd: HWND) -> Option<(i32, i32)> {
    let mut rect = RECT::default();
    // SAFETY: 输出参数是栈上的 RECT。
    if unsafe { GetWindowRect(hwnd, &mut rect) }.is_err() {
        return None;
    }

    let (w, h) = (rect.right - rect.left, rect.bottom - rect.top);
    if w <= 0 || h <= 0 {
        None
    } else {
        Some((w, h))
    }
}

/// 把窗口左上角移到物理像素 (x, y)（不改大小、不抢焦点、不动 Z 序）。
fn move_to(hwnd: HWND, x: i32, y: i32) {
    // SAFETY: 窗口是这条线程建的；这里只改位置。
    let _ = unsafe { SetWindowPos(hwnd, None, x, y, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE) };
}

/// 把面板窗口提到前面。
///
/// `AttachThreadInput` 是关键：这条命令跑在 `panel-ui` 线程上，而触发它的用户输入
/// （托盘菜单 / 球菜单那一下）投给的是**别的线程**的消息队列 —— 不挂线程输入的话
/// `SetForegroundWindow` 会被前台锁拒绝，窗口就只是"闪一下"而不会到前面。
/// 挂载**必须成对解绑** —— 不解绑的话两条线程的输入队列会一直连着，用户的键盘状态
/// 会被我们拖着走。写法与 `voice-mikon-shell::inject::restore_foreground` 保持一致，不许分叉。
fn bring_to_front(hwnd: HWND) -> bool {
    // SAFETY: 纯线程查询，无参数、无副作用。
    let current = unsafe { GetCurrentThreadId() };

    let mut attached: Vec<u32> = Vec::new();
    // 前台窗口与目标窗口各自的线程都要挂上：只挂一半的话前台锁照样拒绝。
    // SAFETY: GetForegroundWindow 只读，返回系统持有的句柄，不需要释放。
    for window in [unsafe { GetForegroundWindow() }, hwnd] {
        if window.is_invalid() {
            continue;
        }
        // SAFETY: 句柄可能已经失效，但 GetWindowThreadProcessId 对无效句柄只返回 0。
        let tid = unsafe { GetWindowThreadProcessId(window, None) };
        if tid != 0 && tid != current && !attached.contains(&tid) {
            // SAFETY: 线程 id 来自系统查询；挂载失败最多返回 FALSE（只记不报，后面照样成对解绑）。
            let _ = unsafe { AttachThreadInput(tid, current, true) };
            // 无论挂上没挂上都记下来 —— 解绑是成对的，没挂上时再解一次也无害。
            attached.push(tid);
        }
    }

    // SAFETY: hwnd 是本进程里还活着的面板窗口，SetForegroundWindow 只会返回 TRUE / FALSE。
    let ok = unsafe { SetForegroundWindow(hwnd) }.as_bool();

    for tid in attached {
        // SAFETY: 与上面的挂载成对。
        let _ = unsafe { AttachThreadInput(tid, current, false) };
    }

    ok
}

/// 页面加载完成前的窗口底色（RGB）。必须与 panel.css 的 `--bg` 一致。
fn theme_background(theme: &str) -> (u8, u8, u8) {
    const LIGHT: (u8, u8, u8) = (0xff, 0xff, 0xff);
    const DARK: (u8, u8, u8) = (0x0f, 0x0f, 0x11);

    match theme {
        "light" => LIGHT,
        "dark" => DARK,
        _ => {
            if system_prefers_dark() {
                DARK
            } else {
                LIGHT
            }
        }
    }
}

/// 系统是不是深色主题。
///
/// 读 `HKCU\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize\AppsUseLightTheme`。
/// 这是一次**只读**查询（读系统的应用主题设置），不是往注册表里写运行时数据 ——
/// portable 约定禁的是后者。
fn system_prefers_dark() -> bool {
    let subkey = wide(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize");
    let value_name = wide("AppsUseLightTheme");

    let mut key = HKEY(std::ptr::null_mut());
    // SAFETY: `subkey` 是以 NUL 结尾的 UTF-16；`key` 是栈上的输出参数。
    let opened = unsafe {
        RegOpenKeyExW(HKEY_CURRENT_USER, PCWSTR(subkey.as_ptr()), None, KEY_READ, &mut key)
    };
    if opened != ERROR_SUCCESS {
        return false;
    }

    let mut data: u32 = 0;
    let mut data_len = std::mem::size_of::<u32>() as u32;
    let mut value_type = REG_VALUE_TYPE(0);
    // SAFETY: `data` / `data_len` / `value_type` 都是栈上的输出参数，
    // `data_len` 写的是 `data` 的字节数。
    let queried = unsafe {
        RegQueryValueExW(
            key,
            PCWSTR(value_name.as_ptr()),
            None,
            Some(&mut value_type),
            Some(&mut data as *mut u32 as *mut u8),
            Some(&mut data_len),
        )
    };
    // SAFETY: `key` 是上面成功打开的键。
    unsafe { let _ = RegCloseKey(key); };

    queried == ERROR_SUCCESS && value_type == REG_DWORD && data == 0
}

/// `&str` → 以 NUL 结尾的 UTF-16（给 Win32 入参用；返回值必须在调用期间活着）。
fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}
