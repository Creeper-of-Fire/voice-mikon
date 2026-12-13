//! Win32 消息先生成有序副作用，再释放状态借用执行；系统拖拽可进入嵌套消息循环。
//! 全部生产原生悬浮窗共享唯一一条高优先级 UI 线程（`voice-mikon-native-overlay`）、一套 D2D/DWrite
//! 资源与一份按需裁剪的软件渲染目标；闲置后自动释放 WARP 渲染目标、本地 DIB 与隐藏的 GPU 设备。
//!
//! 移植自 henjicc/say-it（GPL-3.0-only）的 `src-tauri/src/desktop/native_win/host.rs`，
//! 依 GPL-3.0 第 13 条并入 voice-mikon（AGPL-3.0-or-later）。
//! SPDX-License-Identifier: AGPL-3.0-or-later
//! SPDX-FileCopyrightText: 2024 痕继痕迹 (henjicc/say-it) — GPL-3.0-only
//!
//! 与 say-it 的差异：剥离了主 crate 的诊断通道（`application::diagnostics` / `serde_json`），
//! 宿主层不依赖应用层的业务设施；卡顿与 GPU 后端仍在 stderr 留痕。
//!
//!
//! **为什么又接了 `voice_mikon_utils`**：宿主层的 Win32 调用失败原本只写 stderr，而本程序是
//! GUI 子系统（`#![windows_subsystem = "windows"]`）—— 双击运行时 stderr 句柄为空，那些
//! 记录直接丢弃，等于"窗口命令投不进去""定时器没装上"这类故障完全不可见。utils 是依赖图
//! 最底层的叶子节点（只管日志与路径），接它不引入新的依赖方向。
use super::d2d::{D2dCanvas, DWriteText, SharedGraphics};
use super::gpu::GpuSurface;
use super::{
    overlay_now, system_dpi, window_dpi, OverlaySurface, WM_COMMAND_QUEUED, WM_FRAME_TICK,
    WM_IDLE_TRIM,
};
use crate::geom::PxRect;
use crate::look::Look;
use crate::spec::{OverlaySpec, Placement};
use crate::window::*;
use std::any::{Any, TypeId};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use voice_mikon_utils::get_logger;
use windows::core::{HSTRING, PCWSTR};
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_CLASS_ALREADY_EXISTS, HANDLE, HINSTANCE, HWND, LPARAM, LRESULT,
    POINT, RECT, WPARAM,
};
use windows::Win32::Graphics::Dwm::{DwmGetCompositionTimingInfo, DWM_TIMING_INFO};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromPoint, ScreenToClient, MONITORINFO, MONITOR_DEFAULTTOPRIMARY,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{
    SetWaitableTimer, WaitForSingleObject, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, INFINITE,
    TIMER_ALL_ACCESS,
};

#[link(name = "kernel32")]
extern "system" {
    fn CreateWaitableTimerExW(
        timer_attributes: *const std::ffi::c_void,
        timer_name: PCWSTR,
        flags: u32,
        desired_access: u32,
    ) -> HANDLE;
}
use windows::Win32::UI::Input::Ime::{
    ImmAssociateContext, ImmGetCompositionStringW, ImmGetContext, ImmReleaseContext,
    ImmSetCandidateWindow, ImmSetCompositionWindow, CANDIDATEFORM, CFS_EXCLUDE, CFS_POINT,
    COMPOSITIONFORM, GCS_COMPSTR, GCS_CURSORPOS, GCS_RESULTSTR, HIMC, IME_COMPOSITION_STRING,
    ISC_SHOWUICOMPOSITIONWINDOW,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetCapture, GetKeyState, ReleaseCapture, SetCapture, SetFocus, TrackMouseEvent, TME_LEAVE,
    TRACKMOUSEEVENT, VIRTUAL_KEY, VK_BACK, VK_CONTROL, VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE,
    VK_HOME, VK_LEFT, VK_MENU, VK_NEXT, VK_PRIOR, VK_RETURN, VK_RIGHT, VK_SHIFT, VK_TAB, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetCursorPos, GetMessageW,
    GetWindowLongPtrW, GetWindowRect, KillTimer, PostMessageW, RegisterClassW, SetCursor,
    SetForegroundWindow, SetTimer, SetWindowLongPtrW, SetWindowPos, ShowWindow,
    SystemParametersInfoW, TranslateMessage, WindowFromPoint, GWLP_USERDATA, GWL_EXSTYLE,
    HTCLIENT, HTTRANSPARENT,
    HWND_MESSAGE, HWND_TOPMOST, MA_NOACTIVATE, MSG, SPI_GETWHEELSCROLLLINES, SWP_FRAMECHANGED,
    SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SW_HIDE,
    SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, WHEEL_DELTA, WINDOW_EX_STYLE, WINDOW_STYLE,
    WM_CAPTURECHANGED, WM_CHAR, WM_DESTROY, WM_DISPLAYCHANGE, WM_DPICHANGED, WM_IME_COMPOSITION,
    WM_IME_ENDCOMPOSITION, WM_IME_SETCONTEXT, WM_IME_STARTCOMPOSITION, WM_KEYDOWN, WM_KILLFOCUS,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEACTIVATE, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_MOVE,
    WM_NCHITTEST, WM_RBUTTONUP, WM_SETCURSOR, WM_SETFOCUS, WM_SETTINGCHANGE, WM_TIMER,
    WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

pub(crate) const FRAME_TIMER: usize = 1;
const IDLE_TRIM_TIMER: usize = 2;
const WAKEUP_TIMER: usize = 3;
const CURSOR_POLL_TIMER: usize = 4;
const IDLE_TRIM_MS: u32 = 5_000;
/// 帧间隔超过这个时长就记一条卡顿：区分卡顿出在窗口出帧，还是数据没送到。
const FRAME_STALL_SECONDS: f32 = 0.1;
const CURSOR_POLL_MS: u32 = CURSOR_POLL_INTERVAL.as_millis() as u32;
/// 高精度节拍周期上下限：60Hz 保底（16.67ms），高刷屏上限 120Hz（8.33ms），兼顾顺滑度与低 CPU 占用。
const MAX_FRAME_PERIOD: Duration = Duration::from_nanos(16_666_667);
const MIN_FRAME_PERIOD: Duration = Duration::from_nanos(8_333_333);
// windows crate 将此常量放在未启用的 UI_Controls 特性中，值来自 winuser.h。
const WM_MOUSELEAVE_MSG: u32 = 0x02A3;

type Model<W> = <W as OverlaySpec>::Model<DWriteText>;
type Command<W> = <W as OverlaySpec>::Command;
type Action<W> = <W as OverlaySpec>::Action;
type Pointer<W> = <Model<W> as OverlayModel<DWriteText>>::Pointer;
type Hit<W> = <Pointer<W> as PointerModel>::Hit;

struct Host<W: OverlaySpec> {
    model: Model<W>,
    /// WM_CHAR 逐个送来 UTF-16 码元；高代理项先存着，等低代理项到了再拼成一个字。
    high_surrogate: Option<u16>,
    pointer: Pointer<W>,
    graphics: Rc<SharedGraphics>,
    surface: OverlaySurface,
    /// 自上次完整重绘以来是否发生过非帧时钟状态变化；为 false 且模型处于静态过渡时直接零重绘上屏。
    surface_dirty: bool,
    /// 最近一次模型对应的命中表缓存；任何模型变更后失效，避免鼠标移动与 WM_SETCURSOR 反复重建。
    cached_hit: Option<Hit<W>>,
    cached_dpi: u32,
    cached_area: Option<PxRect>,
    /// 最近一帧光栅化与上屏耗时（微秒），仅在触发 frameStall 诊断事件时上报，用于定位卡顿阶段。
    last_draw_us: u64,
    last_present_us: u64,
    clock: FrameClock,
    pacer: Option<PacerHandle>,
    cursor_polling: bool,
    /// 应用层拖拽会话的窗口原点（DesktopPx）；`None` = 当前没有拖拽会话。
    ///
    /// 拖拽不交给系统的标题栏移动循环：那条路要求窗口已经处于活动状态，
    /// 而常驻球平时从不激活，第一次按住它时那次拖拽起不来。
    drag_origin: Option<(i32, i32)>,
}

impl<W: OverlaySpec> Host<W> {
    fn layout_context(&mut self, refresh_area: bool) -> (u32, PxRect) {
        #[cfg(test)]
        let dpi = super::test_seams::dpi().unwrap_or(self.cached_dpi);
        #[cfg(not(test))]
        let dpi = self.cached_dpi;
        let area = if refresh_area || self.cached_area.is_none() {
            let next = placement_area(W::PLACEMENT);
            self.cached_area = Some(next);
            next
        } else {
            self.cached_area.unwrap_or_default()
        };
        (dpi, area)
    }
}

/// 非阻塞读取 DWM 当前显示刷新周期（不调用会随 GPU/Vulkan 计算阻塞的 `DwmFlush`），
/// 锁定在 `[8.33ms, 16.67ms]`（120Hz..60Hz）之间。
fn display_frame_period() -> Duration {
    let mut info = DWM_TIMING_INFO {
        cbSize: std::mem::size_of::<DWM_TIMING_INFO>() as u32,
        ..Default::default()
    };
    if unsafe { DwmGetCompositionTimingInfo(HWND::default(), &mut info) }.is_ok()
        && info.rateRefresh.uiNumerator > 0
        && info.rateRefresh.uiDenominator > 0
    {
        let nanos =
            (1_000_000_000u128 * u128::from(info.rateRefresh.uiDenominator))
                / u128::from(info.rateRefresh.uiNumerator);
        let clamped = nanos.clamp(
            MIN_FRAME_PERIOD.as_nanos(),
            MAX_FRAME_PERIOD.as_nanos(),
        ) as u64;
        return Duration::from_nanos(clamped);
    }
    MAX_FRAME_PERIOD
}

struct HighResTimer(HANDLE);
impl HighResTimer {
    fn create() -> Option<Self> {
        unsafe {
            let mut handle = CreateWaitableTimerExW(
                std::ptr::null(),
                PCWSTR::null(),
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                TIMER_ALL_ACCESS.0,
            );
            if handle.is_invalid() {
                handle = CreateWaitableTimerExW(
                    std::ptr::null(),
                    PCWSTR::null(),
                    0,
                    TIMER_ALL_ACCESS.0,
                );
            }
            (!handle.is_invalid()).then_some(Self(handle))
        }
    }
    fn wait_until(&self, deadline: Instant) {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return;
        }
        // 负值表示相对当前时刻的 100ns 单位时长。
        let due_100ns = -((remaining.as_nanos() / 100).max(1) as i64);
        unsafe {
            if SetWaitableTimer(self.0, &due_100ns, 0, None, None, false).is_ok() {
                let _ = WaitForSingleObject(self.0, INFINITE);
            } else {
                std::thread::sleep(remaining);
            }
        }
    }
}
impl Drop for HighResTimer {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// 进程级共享高精度帧节拍：所有原生悬浮窗共用唯一一条高精度可等待定时器线程（空闲时 park 零占用），
/// 通过非阻塞 `DwmGetCompositionTimingInfo` 对齐显示器刷新周期，彻底消除 `DwmFlush` 在本地 Vulkan
/// 推理或高负载 GPU 场景下阻塞 200~390ms 导致的掉帧，同时通过普通优先级 `WM_FRAME_TICK` 杜绝 `WM_TIMER` 饿死。
struct PacerSlot {
    hwnd: isize,
    active: AtomicBool,
    pending: AtomicBool,
}
struct SharedFramePacer {
    slots: Arc<Mutex<Vec<Arc<PacerSlot>>>>,
    thread: std::thread::Thread,
}
fn shared_pacer() -> Option<&'static SharedFramePacer> {
    static PACER: OnceLock<Option<SharedFramePacer>> = OnceLock::new();
    PACER
        .get_or_init(|| {
            let slots: Arc<Mutex<Vec<Arc<PacerSlot>>>> = Arc::new(Mutex::new(Vec::new()));
            let worker_slots = slots.clone();
            let handle = std::thread::Builder::new()
                .name("voice-mikon-overlay-pacer".to_string())
                .spawn(move || {
                    super::raise_overlay_thread_priority();
                    let timer = HighResTimer::create();
                    let mut next_tick: Option<Instant> = None;
                    let mut period = display_frame_period();
                    let mut ticks_since_refresh: u32 = 0;
                    let mut targets: Vec<Arc<PacerSlot>> = Vec::new();
                    loop {
                        let any_active = {
                            let guard = worker_slots.lock().unwrap_or_else(|e| e.into_inner());
                            guard.iter().any(|slot| slot.active.load(Ordering::Acquire))
                        };
                        if !any_active {
                            next_tick = None;
                            std::thread::park();
                            continue;
                        }
                        ticks_since_refresh = ticks_since_refresh.wrapping_add(1);
                        if next_tick.is_none() || ticks_since_refresh >= 120 {
                            period = display_frame_period();
                            ticks_since_refresh = 0;
                        }
                        let now = Instant::now();
                        let target = match next_tick {
                            Some(prev) => {
                                let stepped = prev + period;
                                if stepped > now {
                                    stepped
                                } else {
                                    now + period
                                }
                            }
                            None => now + period,
                        };
                        next_tick = Some(target);
                        if let Some(timer) = &timer {
                            timer.wait_until(target);
                        } else {
                            let remaining = target.saturating_duration_since(Instant::now());
                            if !remaining.is_zero() {
                                std::thread::sleep(remaining);
                            }
                        }
                        targets.clear();
                        {
                            let guard = worker_slots.lock().unwrap_or_else(|e| e.into_inner());
                            for slot in guard.iter() {
                                if slot.active.load(Ordering::Acquire) {
                                    targets.push(slot.clone());
                                }
                            }
                        }
                        for slot in targets.drain(..) {
                            if slot.active.load(Ordering::Acquire)
                                && !slot.pending.swap(true, Ordering::AcqRel)
                            {
                                let posted = unsafe {
                                    PostMessageW(
                                        Some(HWND(slot.hwnd as *mut _)),
                                        WM_FRAME_TICK,
                                        WPARAM(0),
                                        LPARAM(0),
                                    )
                                };
                                if posted.is_err() {
                                    slot.pending.store(false, Ordering::Release);
                                }
                            }
                        }
                    }
                })
                .map_err(|error| eprintln!("[voice-mikon-overlay] 共享帧节拍线程启动失败：{error}"))
                .ok()?;
            Some(SharedFramePacer {
                slots,
                thread: handle.thread().clone(),
            })
        })
        .as_ref()
}

struct PacerHandle {
    slot: Arc<PacerSlot>,
}
impl PacerHandle {
    fn register(hwnd: HWND) -> Option<Self> {
        let pacer = shared_pacer()?;
        let slot = Arc::new(PacerSlot {
            hwnd: hwnd.0 as isize,
            active: AtomicBool::new(false),
            pending: AtomicBool::new(false),
        });
        let mut guard = pacer.slots.lock().unwrap_or_else(|e| e.into_inner());
        guard.push(slot.clone());
        Some(Self { slot })
    }
    fn set_active(&self, active: bool) {
        self.slot.active.store(active, Ordering::Release);
        if active {
            if let Some(pacer) = shared_pacer() {
                pacer.thread.unpark();
            }
        }
    }
    fn frame_delivered(&self) {
        self.slot.pending.store(false, Ordering::Release);
    }
}
impl Drop for PacerHandle {
    fn drop(&mut self) {
        self.slot.active.store(false, Ordering::Release);
        if let Some(pacer) = shared_pacer() {
            let mut guard = pacer.slots.lock().unwrap_or_else(|e| e.into_inner());
            guard.retain(|s| !Arc::ptr_eq(s, &self.slot));
        }
    }
}

/// 仅用于不调用窗口系统的闭包；返回值必须拥有全部数据，不能把借用带到副作用中。
fn with_state<W: OverlaySpec, R>(hwnd: HWND, f: impl FnOnce(&mut Host<W>) -> R) -> Option<R> {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const RefCell<Host<W>>;
    if ptr.is_null() {
        None
    } else {
        Some(f(&mut unsafe { &*ptr }.borrow_mut()))
    }
}

/// 只读借用窗口状态；状态正被借用（系统拖拽的嵌套消息循环）时返回 `None`。
///
/// 命中测试只有这一条只读路径：`WM_NCHITTEST` 可能嵌在别的消息处理中间到达，
/// 用 `borrow_mut` 会在那种时刻 panic 成"窗口彻底不响应"。
fn with_state_ref<W: OverlaySpec, R>(hwnd: HWND, f: impl FnOnce(&Host<W>) -> R) -> Option<R> {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const RefCell<Host<W>>;
    if ptr.is_null() {
        return None;
    }
    // SAFETY: 同 `with_state` —— 指针由 `create_window` 写入、`WM_DESTROY` 才清零，
    // 期间指向的 Box 一直存活；`try_borrow` 失败只会返回 None，不会 panic。
    let state = unsafe { &*ptr };
    let borrowed = state.try_borrow().ok()?;
    Some(f(&borrowed))
}

enum HostMessage<C> {
    Command(C),
    SetLook(Look),
}

trait WindowSlot: Any + Send + Sync {
    fn as_any(&self) -> &dyn Any;
    fn enqueue_look(&self, look: Look) -> bool;
    /// 仅在共享 UI 线程上调用：按批消费命令并按需创建窗口。
    fn drain_and_dispatch(&self);
    /// 仅在共享 UI 线程上调用：检查该窗口当前是否有活跃动画。
    fn is_animating(&self) -> bool;
    /// 仅在共享 UI 线程上调用：闲置裁剪表面资源与命中表缓存。
    fn trim_idle(&self) -> bool;
}

struct TypedSlot<W: OverlaySpec> {
    queue: Mutex<VecDeque<HostMessage<Command<W>>>>,
    scheduled: AtomicBool,
    /// 0 = 尚未创建；-1 = 创建失败；其它为共享 UI 线程上的窗口句柄。
    hwnd: AtomicIsize,
}

impl<W: OverlaySpec> TypedSlot<W> {
    fn new() -> Self {
        Self {
            queue: Mutex::new(VecDeque::new()),
            scheduled: AtomicBool::new(false),
            hwnd: AtomicIsize::new(0),
        }
    }

    fn enqueue(&self, message: HostMessage<Command<W>>) -> bool {
        let Ok(mut queue) = self.queue.lock() else {
            return false;
        };
        queue.push_back(message);
        drop(queue);
        !self.scheduled.swap(true, Ordering::AcqRel)
    }
}

impl<W: OverlaySpec> WindowSlot for TypedSlot<W> {
    fn as_any(&self) -> &dyn Any {
        self
    }

    fn enqueue_look(&self, look: Look) -> bool {
        self.enqueue(HostMessage::SetLook(look))
    }

    fn drain_and_dispatch(&self) {
        loop {
            let batch: Vec<HostMessage<Command<W>>> = self
                .queue
                .lock()
                .ok()
                .map(|mut queue| queue.drain(..).collect())
                .unwrap_or_default();
            if batch.is_empty() {
                self.scheduled.store(false, Ordering::Release);
                let has_more = self
                    .queue
                    .lock()
                    .ok()
                    .is_some_and(|queue| !queue.is_empty());
                if has_more && !self.scheduled.swap(true, Ordering::AcqRel) {
                    continue;
                }
                break;
            }
            let mut raw = self.hwnd.load(Ordering::Acquire);
            if raw == 0 {
                raw = match create_window::<W>() {
                    Some(hwnd) => hwnd.0 as isize,
                    None => -1,
                };
                self.hwnd.store(raw, Ordering::Release);
            }
            if raw > 0 {
                dispatch_batch::<W>(HWND(raw as *mut _), batch);
            }
        }
    }

    fn is_animating(&self) -> bool {
        let raw = self.hwnd.load(Ordering::Acquire);
        if raw <= 0 {
            return false;
        }
        with_state::<W, _>(HWND(raw as *mut _), |state| state.clock.is_active()).unwrap_or(false)
    }

    fn trim_idle(&self) -> bool {
        let raw = self.hwnd.load(Ordering::Acquire);
        if raw <= 0 {
            return false;
        }
        with_state::<W, _>(HWND(raw as *mut _), |state| {
            state.cached_hit = None;
            state.surface.trim_idle()
        })
        .unwrap_or(false)
    }
}

struct OverlayHub {
    hwnd: isize,
    slots: Mutex<HashMap<TypeId, Arc<dyn WindowSlot>>>,
    ready: Mutex<VecDeque<Arc<dyn WindowSlot>>>,
}

thread_local! {
    static HUB_HWND: Cell<isize> = const { Cell::new(0) };
    static IDLE_TRIM_ARMED: Cell<bool> = const { Cell::new(false) };
}

static HUB: OnceLock<Option<OverlayHub>> = OnceLock::new();

fn hub() -> Option<&'static OverlayHub> {
    HUB.get_or_init(|| match start_overlay_hub() {
        Ok(hub) => Some(hub),
        Err(error) => {
            eprintln!("[voice-mikon-overlay] {error}");
            None
        }
    })
    .as_ref()
}

fn start_overlay_hub() -> Result<OverlayHub, String> {
    let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel::<Result<isize, String>>(1);
    std::thread::Builder::new()
        .name("voice-mikon-native-overlay".to_string())
        .spawn(move || {
            super::raise_overlay_thread_priority();
            let hwnd = match create_hub_window() {
                Ok(hwnd) => hwnd,
                Err(error) => {
                    let _ = ready_tx.send(Err(error));
                    return;
                }
            };
            HUB_HWND.with(|cell| cell.set(hwnd.0 as isize));
            let _ = ready_tx.send(Ok(hwnd.0 as isize));
            let mut message = MSG::default();
            unsafe {
                while GetMessageW(&mut message, None, 0, 0).as_bool() {
                    let _ = TranslateMessage(&message);
                    DispatchMessageW(&message);
                }
                let _ = DestroyWindow(hwnd);
            }
            HUB_HWND.with(|cell| cell.set(0));
            IDLE_TRIM_ARMED.with(|cell| cell.set(false));
        })
        .map_err(|error| format!("创建原生窗口共享线程失败：{error}"))?;
    let hwnd = ready_rx
        .recv_timeout(Duration::from_secs(5))
        .map_err(|_| "启动原生窗口共享线程超时".to_string())??;
    Ok(OverlayHub {
        hwnd,
        slots: Mutex::new(HashMap::new()),
        ready: Mutex::new(VecDeque::new()),
    })
}

fn create_hub_window() -> Result<HWND, String> {
    let class_name = HSTRING::from("VoiceMikonNativeOverlayHub");
    unsafe {
        let instance = GetModuleHandleW(None).map_err(|e| e.to_string())?;
        let class = WNDCLASSW {
            lpfnWndProc: Some(hub_window_proc),
            hInstance: instance.into(),
            lpszClassName: PCWSTR(class_name.as_ptr()),
            ..Default::default()
        };
        if RegisterClassW(&class) == 0 && GetLastError() != ERROR_CLASS_ALREADY_EXISTS {
            return Err(format!("注册消息中枢窗口类失败：{:?}", GetLastError()));
        }
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            &class_name,
            PCWSTR::null(),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            Some(HINSTANCE(instance.0)),
            None,
        )
        .map_err(|error| format!("创建消息中枢窗口失败：{error}"))
    }
}

unsafe extern "system" fn hub_window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        WM_COMMAND_QUEUED => {
            if let Some(hub) = HUB.get().and_then(Option::as_ref) {
                loop {
                    let next = hub.ready.lock().ok().and_then(|mut q| q.pop_front());
                    let Some(slot) = next else {
                        break;
                    };
                    slot.drain_and_dispatch();
                }
            }
            schedule_idle_trim_if_quiet();
            LRESULT(0)
        }
        WM_IDLE_TRIM => {
            disarm_idle_trim();
            perform_idle_trim();
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == IDLE_TRIM_TIMER => {
            disarm_idle_trim();
            perform_idle_trim();
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, message, wparam, lparam),
    }
}

fn any_window_animating() -> bool {
    let Some(hub) = HUB.get().and_then(Option::as_ref) else {
        return false;
    };
    let slots: Vec<Arc<dyn WindowSlot>> = hub
        .slots
        .lock()
        .map(|map| map.values().cloned().collect())
        .unwrap_or_default();
    slots.iter().any(|slot| slot.is_animating())
}

fn disarm_idle_trim() {
    let raw = HUB_HWND.with(Cell::get);
    if raw != 0 && IDLE_TRIM_ARMED.with(|cell| cell.replace(false)) {
        unsafe {
            let _ = KillTimer(Some(HWND(raw as *mut _)), IDLE_TRIM_TIMER);
        }
    }
}

fn schedule_idle_trim_if_quiet() {
    let raw = HUB_HWND.with(Cell::get);
    if raw == 0 || IDLE_TRIM_ARMED.with(Cell::get) {
        return;
    }
    if any_window_animating() {
        return;
    }
    unsafe {
        if SetTimer(Some(HWND(raw as *mut _)), IDLE_TRIM_TIMER, IDLE_TRIM_MS, None) != 0 {
            IDLE_TRIM_ARMED.with(|cell| cell.set(true));
        }
    }
}

fn perform_idle_trim() {
    if any_window_animating() {
        return;
    }
    if let Some(hub) = HUB.get().and_then(Option::as_ref) {
        let slots: Vec<Arc<dyn WindowSlot>> = hub
            .slots
            .lock()
            .map(|map| map.values().cloned().collect())
            .unwrap_or_default();
        for slot in slots {
            slot.trim_idle();
        }
    }
    SharedGraphics::trim_idle_current_thread();
}

/// 各调用点失败次数的账本（限流用）。
///
/// 宿主层的这些调用在动画 / 拖拽 / 30fps 电平推送期间是**每帧**都在发的：
/// 全记会把日志刷满，反而把真正的那一条淹掉。
static WIN32_FAILURE_COUNTS: OnceLock<Mutex<HashMap<&'static str, u64>>> = OnceLock::new();

/// 首次之后每隔多少次再记一条汇总。
const WIN32_FAILURE_REPORT_INTERVAL: u64 = 600;

/// 记一次 Win32 调用失败（首次记完整原因，之后按间隔记汇总）。
///
/// `what` 用**全称**写清楚是哪个调用、失败意味着什么 —— 日志里只写"PostMessageW 失败"
/// 等于没写，读的人得自己回去猜它投的是哪条消息。
fn report_win32_failure(what: &'static str, detail: impl std::fmt::Display) {
    let counts = WIN32_FAILURE_COUNTS.get_or_init(|| Mutex::new(HashMap::new()));
    let count = match counts.lock() {
        Ok(mut guard) => {
            let entry = guard.entry(what).or_insert(0);
            *entry += 1;
            *entry
        }
        // 账本锁中毒不该让宿主层跟着哑：照常记数，至少这一条不丢。
        Err(poisoned) => {
            let mut guard = poisoned.into_inner();
            let entry = guard.entry(what).or_insert(0);
            *entry += 1;
            *entry
        }
    };

    if count == 1 {
        get_logger("overlay.host").warning(format!("{what}失败: {detail}"));
    } else if count % WIN32_FAILURE_REPORT_INTERVAL == 0 {
        get_logger("overlay.host").warning(format!("{what}仍在失败（累计 {count} 次）"));
    }
}

/// 通知共享 UI 线程立刻回收空闲的软件渲染目标、已上传 DIB 与隐藏窗口的 GPU 设备。
pub(crate) fn trim_idle() {
    let Some(hub) = HUB.get().and_then(Option::as_ref) else {
        return;
    };
    unsafe {
        if let Err(error) = PostMessageW(
            Some(HWND(hub.hwnd as *mut _)),
            WM_IDLE_TRIM,
            WPARAM(0),
            LPARAM(0),
        ) {
            // 投不进去 = 空闲裁剪这轮不做：显存 / 内存继续占着，用户只会看到内存下不来。
            report_win32_failure("向悬浮窗线程投递空闲裁剪消息", error);
        }
    }
}

fn wake_hub(hub: &OverlayHub, slot: Arc<dyn WindowSlot>) {
    if let Ok(mut ready) = hub.ready.lock() {
        ready.push_back(slot);
    }
    unsafe {
        if let Err(error) = PostMessageW(
            Some(HWND(hub.hwnd as *mut _)),
            WM_COMMAND_QUEUED,
            WPARAM(0),
            LPARAM(0),
        ) {
            // 投不进去 = 这条命令**进了队列却没人取**：窗口会停在上一个状态上
            //（显示状态 / 预览文字 / 电平都不再更新），而应用层以为已经发出去了。
            report_win32_failure("向悬浮窗线程投递命令消息", error);
        }
    }
}

fn look_store() -> &'static Mutex<Look> {
    static CURRENT_LOOK: OnceLock<Mutex<Look>> = OnceLock::new();
    CURRENT_LOOK.get_or_init(|| Mutex::new(Look::WINDOWS_LEGACY))
}

fn current_look() -> Look {
    *look_store().lock().expect("overlay look poisoned")
}

/// 更新全部 Windows 原生悬浮窗的明暗与强调色外观。
pub(crate) fn set_look(look: Look) {
    *look_store().lock().expect("overlay look poisoned") = look;
    let Some(hub) = HUB.get().and_then(Option::as_ref) else {
        return;
    };
    let slots: Vec<Arc<dyn WindowSlot>> = hub
        .slots
        .lock()
        .expect("overlay slot registry poisoned")
        .values()
        .cloned()
        .collect();
    for slot in slots {
        if slot.enqueue_look(look) {
            wake_hub(hub, slot);
        }
    }
}

fn enqueue_command<W: OverlaySpec>(hub: &OverlayHub, slot: Arc<dyn WindowSlot>, command: Command<W>) {
    if let Some(typed) = slot.as_any().downcast_ref::<TypedSlot<W>>() {
        if typed.enqueue(HostMessage::Command(command)) {
            wake_hub(hub, slot);
        }
    }
}

/// 第一条命令按需注册窗口槽并唤醒共享 UI 线程创建窗口。
pub(crate) fn post<W: OverlaySpec>(command: Command<W>) {
    let Some(hub) = hub() else {
        return;
    };
    let slot = {
        let mut slots = hub.slots.lock().expect("overlay slot registry poisoned");
        slots
            .entry(TypeId::of::<W>())
            .or_insert_with(|| Arc::new(TypedSlot::<W>::new()))
            .clone()
    };
    enqueue_command::<W>(hub, slot, command);
}

/// 只在窗口槽已经注册时投递。
pub(crate) fn post_if_started<W: OverlaySpec>(command: Command<W>) {
    let Some(hub) = HUB.get().and_then(Option::as_ref) else {
        return;
    };
    let slot = {
        let slots = hub.slots.lock().expect("overlay slot registry poisoned");
        slots.get(&TypeId::of::<W>()).cloned()
    };
    if let Some(slot) = slot {
        enqueue_command::<W>(hub, slot, command);
    }
}

/// 覆盖层窗口的句柄（`HWND` 的 isize 形式）；窗口还没创建或创建失败时为 `None`。
///
/// 接线层与装配层用它替代 `FindWindowW(类名)`：类名是宿主层的实现细节，
/// 改名不该让"找窗口"悄悄失效。返回 isize 而不是 `HWND` 是为了让调用方自己决定
/// 要不要把裸指针带过线程边界。
pub fn window_handle<W: OverlaySpec>() -> Option<isize> {
    let hub = HUB.get().and_then(Option::as_ref)?;
    let slot = hub
        .slots
        .lock()
        .ok()?
        .get(&TypeId::of::<W>())
        .cloned()?;
    let typed = slot.as_any().downcast_ref::<TypedSlot<W>>()?;
    let raw = typed.hwnd.load(Ordering::Acquire);
    (raw > 0).then_some(raw)
}

/// 覆盖层窗口当前的物理矩形（屏幕坐标）；窗口还没创建或已经销毁时为 `None`。
///
/// 拖拽由系统接管，接线层记下的那份只在松手时更新 —— 气泡要跟着球**此刻**的位置，
/// 就得从窗口上读回来。
pub fn window_bounds<W: OverlaySpec>() -> Option<PxRect> {
    let raw = window_handle::<W>()?;
    let mut rect = RECT::default();
    // SAFETY: 出参指向栈上的 RECT，Win32 只写这一块；句柄由宿主层登记，
    // 窗口已销毁时 GetWindowRect 只会失败，不会越界。
    unsafe { GetWindowRect(HWND(raw as *mut _), &mut rect) }.ok()?;
    Some(px_rect(rect))
}

pub(crate) fn started<W: OverlaySpec>() -> bool {
    let Some(hub) = HUB.get().and_then(Option::as_ref) else {
        return false;
    };
    hub.slots
        .lock()
        .expect("overlay slot registry poisoned")
        .contains_key(&TypeId::of::<W>())
}

/// 合并同一批队列命令里的冗余重绘：两次 `Redraw` 之间只要没有越过隐藏、聚焦、拖拽或回调屏障，
/// 前一次中间态重绘即可跳过，避免突发命令在一毫秒内连续触发多次完整 D2D 光栅化。
fn coalesce_redraws<A>(ops: Ops<A>) -> Ops<A> {
    let mut keep = vec![true; ops.len()];
    let mut pending_redraw: Option<usize> = None;
    for (idx, op) in ops.iter().enumerate() {
        match op {
            WindowOp::Redraw => {
                if let Some(prev) = pending_redraw {
                    keep[prev] = false;
                }
                pending_redraw = Some(idx);
            }
            WindowOp::Hide
            | WindowOp::Focus
            | WindowOp::BeginDrag
            | WindowOp::EndDrag
            | WindowOp::Action(_) => {
                pending_redraw = None;
            }
            _ => {}
        }
    }
    ops.into_iter()
        .zip(keep)
        .filter_map(|(op, k)| k.then_some(op))
        .collect()
}

fn dispatch_batch<W: OverlaySpec>(hwnd: HWND, messages: Vec<HostMessage<Command<W>>>) {
    let now = overlay_now();
    let result = with_state::<W, _>(hwnd, |state| {
        let (dpi, area) = state.layout_context(true);
        state.surface_dirty = true;
        state.cached_hit = None;
        let cx = Cx {
            now,
            dpi,
            area,
            text: &state.graphics.text,
        };
        let mut combined = Vec::new();
        for message in messages {
            let step = match message {
                HostMessage::Command(command) => state.model.apply(command, &cx),
                HostMessage::SetLook(look) => state.model.set_look(&look),
            };
            combined.extend(step);
        }
        (coalesce_redraws(combined), dpi, area)
    });
    if let Some((ops, dpi, area)) = result {
        execute::<W>(hwnd, ops, now, Some((dpi, area)));
        finish::<W>(hwnd, now);
        sync_cursor_if_hovered::<W>(hwnd);
    }
}

fn update_inner<W: OverlaySpec>(
    hwnd: HWND,
    now: Instant,
    mark_dirty: bool,
    refresh_area: bool,
    f: impl FnOnce(&mut Model<W>, &Cx<'_, DWriteText>) -> Ops<Action<W>>,
) {
    let result = with_state::<W, _>(hwnd, |state| {
        let (dpi, area) = state.layout_context(refresh_area);
        if mark_dirty {
            state.surface_dirty = true;
        }
        state.cached_hit = None;
        let ops = f(
            &mut state.model,
            &Cx {
                now,
                dpi,
                area,
                text: &state.graphics.text,
            },
        );
        (ops, dpi, area)
    });
    if let Some((ops, dpi, area)) = result {
        execute::<W>(hwnd, ops, now, Some((dpi, area)));
        finish::<W>(hwnd, now);
        if mark_dirty {
            sync_cursor_if_hovered::<W>(hwnd);
        }
    }
}
fn update<W: OverlaySpec>(
    hwnd: HWND,
    now: Instant,
    f: impl FnOnce(&mut Model<W>, &Cx<'_, DWriteText>) -> Ops<Action<W>>,
) {
    update_inner::<W>(hwnd, now, true, false, f);
}
#[cfg(test)]
pub(crate) fn apply<W: OverlaySpec>(hwnd: HWND, command: Command<W>) {
    update_inner::<W>(hwnd, overlay_now(), true, true, |model, cx| {
        model.apply(command, cx)
    });
}
#[cfg(test)]
pub(crate) fn set_window_look<W: OverlaySpec>(hwnd: HWND, look: Look) {
    update_inner::<W>(hwnd, overlay_now(), true, false, |model, _| {
        model.set_look(&look)
    });
}
fn window_event<W: OverlaySpec>(hwnd: HWND, event: WindowEvent, now: Instant) {
    update::<W>(hwnd, now, |model, cx| model.window_event(event, cx));
}
fn sync_timer<W: OverlaySpec>(hwnd: HWND, now: Instant) {
    let (transition, wakeup_change, cursor_poll_change) = with_state::<W, _>(hwnd, |state| {
        let want_frames = state.model.wants_frames(now);
        let transition = state.clock.sync(want_frames);
        if let Some(active) = transition {
            if active && state.pacer.is_none() {
                state.pacer = PacerHandle::register(hwnd);
            }
            if let Some(pacer) = &state.pacer {
                pacer.set_active(active);
            }
        }
        let wakeup = (!want_frames)
            .then(|| state.model.next_wakeup(now))
            .flatten();
        let wakeup_change = state.clock.sync_wakeup(wakeup);
        let want_cursor_poll = state.model.wants_cursor_poll();
        let cursor_poll_change = (want_cursor_poll != state.cursor_polling).then(|| {
            state.cursor_polling = want_cursor_poll;
            want_cursor_poll
        });
        (transition, wakeup_change, cursor_poll_change)
    })
    .unwrap_or((None, None, None));
    #[cfg(test)]
    let offscreen = super::test_seams::offscreen();
    #[cfg(not(test))]
    let offscreen = false;
    if let Some(next_wakeup) = wakeup_change {
        if !offscreen {
            unsafe {
                match next_wakeup {
                    Some(deadline) => {
                        let delay_ms = deadline
                            .saturating_duration_since(now)
                            .as_millis()
                            .clamp(1, u32::MAX as u128) as u32;
                        // SetTimer 失败时返回 0（不是 Result）：定时器装不上 = 动画不会被唤醒，
                        // 过渡会停在半路。
                        if SetTimer(Some(hwnd), WAKEUP_TIMER, delay_ms, None) == 0 {
                            report_win32_failure("安装动画唤醒定时器", GetLastError().0);
                        }
                    }
                    None => {
                        let _ = KillTimer(Some(hwnd), WAKEUP_TIMER);
                    }
                }
            }
        }
    }
    if let Some(enable) = cursor_poll_change {
        if !offscreen {
            unsafe {
                if enable {
                    // 光标轮询装不上 = 鼠标移出窗口时收不到离开事件，悬停态会卡住。
                    if SetTimer(Some(hwnd), CURSOR_POLL_TIMER, CURSOR_POLL_MS, None) == 0 {
                        report_win32_failure("安装光标轮询定时器", GetLastError().0);
                    }
                } else {
                    let _ = KillTimer(Some(hwnd), CURSOR_POLL_TIMER);
                }
            }
        }
    }
    match transition {
        Some(true) => disarm_idle_trim(),
        Some(false) => schedule_idle_trim_if_quiet(),
        None => {}
    }
}
fn finish<W: OverlaySpec>(hwnd: HWND, now: Instant) {
    sync_timer::<W>(hwnd, now);
}
fn redraw<W: OverlaySpec>(hwnd: HWND, now: Instant, cached_layout: Option<(u32, PxRect)>) {
    let draw_started = Instant::now();
    let presentation = with_state::<W, _>(hwnd, |state| {
        let (dpi, area) = cached_layout.unwrap_or_else(|| state.layout_context(false));
        let cx = Cx {
            now,
            dpi,
            area,
            text: &state.graphics.text,
        };
        state.cached_hit = None;
        let frame = state.model.prepare_frame(&cx)?;
        let alpha = (frame.alpha * 255.0).round() as u8;
        if !state.surface_dirty && state.model.is_static_transition() {
            if let Some(cached) = state.surface.present_cached(
                frame.bounds.x,
                frame.bounds.y,
                frame.bounds.width,
                frame.bounds.height,
                alpha,
            ) {
                state.last_draw_us = 0;
                return cached;
            }
        }
        let dirty = state.model.dirty_bounds();
        let mut resources = state.graphics.resources.borrow_mut();
        let mut software = state.graphics.software.borrow_mut();
        let presented = state.surface.draw_frame(
            &state.graphics.d2d,
            &mut software,
            frame.dpi,
            frame.bounds.x,
            frame.bounds.y,
            frame.bounds.width,
            frame.bounds.height,
            alpha,
            dirty,
            W::NAME,
            |target, brush, tint_brushes, blur_scratch| {
                let mut canvas = D2dCanvas::new(
                    target,
                    brush,
                    tint_brushes,
                    &state.graphics.text,
                    &state.graphics.d2d,
                    &mut resources,
                    frame.dpi,
                )
                .with_blur_scratch(blur_scratch);
                state.model.draw(&mut canvas, now);
            },
        );
        drop(software);
        drop(resources);
        #[cfg(test)]
        let drew = presented.is_some() || super::test_seams::offscreen();
        #[cfg(not(test))]
        let drew = presented.is_some();
        if drew {
            state.surface_dirty = false;
        }
        state.last_draw_us = draw_started.elapsed().as_micros() as u64;
        presented
    })
    .flatten();
    // Presentation 拥有当帧缓冲；ShowWindow/ULW 重入时窗口状态已可重新借用。
    if let Some(presentation) = presentation {
        let present_started = Instant::now();
        presentation.present(W::NAME);
        let present_us = present_started.elapsed().as_micros() as u64;
        with_state::<W, _>(hwnd, |state| {
            state.last_present_us = present_us;
        });
        schedule_idle_trim_if_quiet();
    }
}
fn execute<W: OverlaySpec>(
    hwnd: HWND,
    ops: Ops<Action<W>>,
    now: Instant,
    mut cached_layout: Option<(u32, PxRect)>,
) {
    let last_redraw = ops
        .iter()
        .rposition(|op| matches!(op, WindowOp::Redraw));
    for (idx, op) in ops.into_iter().enumerate() {
        match op {
            WindowOp::Redraw => redraw::<W>(hwnd, now, cached_layout),
            WindowOp::Hide => {
                with_state::<W, _>(hwnd, |state| {
                    state.surface.mark_hidden();
                    state.surface_dirty = true;
                    state.cached_hit = None;
                });
                unsafe {
                    // 藏不掉 = 该消失的球 / 胶囊还挂在屏幕上，用户会以为界面卡死了。
                    if !ShowWindow(hwnd, SW_HIDE).as_bool() {
                        report_win32_failure("隐藏悬浮窗", GetLastError().0);
                    }
                }
                schedule_idle_trim_if_quiet();
            }
            WindowOp::RaiseTopmost => unsafe {
                if let Err(error) = SetWindowPos(
                    hwnd,
                    Some(HWND_TOPMOST),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                ) {
                    // 提不上去 = 悬浮窗会被别的窗口盖住，用户以为球没了。
                    report_win32_failure("把悬浮窗提到最前", error);
                }
            },
            WindowOp::SetBounds(bounds) => {
                with_state::<W, _>(hwnd, |state| state.surface.invalidate_bounds());
                // GPU 合成窗口随后紧跟 Redraw 时，由 GpuPresentation::present 在新帧提交后
                // 原子执行 SetWindowPos + dcomp.Commit，避免旧交换链提前挪位导致 1 帧闪烁。
                let defer_to_gpu_present =
                    W::GPU_COMPOSITION && last_redraw.is_some_and(|r| r > idx);
                if !defer_to_gpu_present {
                    unsafe {
                        if let Err(error) = SetWindowPos(
                            hwnd,
                            Some(HWND_TOPMOST),
                            bounds.x,
                            bounds.y,
                            bounds.width,
                            bounds.height,
                            SWP_NOACTIVATE,
                        ) {
                            // 摆不到位 = 窗口尺寸 / 位置与模型算出来的对不上，画面会被拉伸或错位。
                            report_win32_failure("设置悬浮窗位置与尺寸", error);
                        }
                    }
                }
                // 窗口可能因此落到缩放率不同的屏上：系统在 SetWindowPos 里同步发
                // WM_DPICHANGED 并更新 cached_dpi，这批命令开头取的那份 dpi 已经是旧的。
                // 后续 Redraw 必须现取，否则内容按旧 DPI 画进新尺寸的缓冲。
                cached_layout = None;
            }
            WindowOp::MoveTo { x, y } => {
                with_state::<W, _>(hwnd, |state| state.surface.invalidate_bounds());
                unsafe {
                    if let Err(error) = SetWindowPos(
                        hwnd,
                        Some(HWND_TOPMOST),
                        x,
                        y,
                        0,
                        0,
                        SWP_NOSIZE | SWP_NOACTIVATE,
                    ) {
                        // 挪不动 = 位置记忆失效：用户拖好的球下次启动会回到旧位置。
                        report_win32_failure("移动悬浮窗", error);
                    }
                }
                cached_layout = None; // 同 SetBounds：跨屏后 dpi 可能已经变了。
            }
            WindowOp::SetInteractive(interactive) => unsafe {
                let style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
                let next = if interactive {
                    style & !(WS_EX_TRANSPARENT.0 as isize)
                } else {
                    style | (WS_EX_TRANSPARENT.0 as isize)
                };
                if next != style {
                    SetWindowLongPtrW(hwnd, GWL_EXSTYLE, next);
                    if let Err(error) = SetWindowPos(
                        hwnd,
                        None,
                        0,
                        0,
                        0,
                        0,
                        SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
                    ) {
                        // 刷不上 = 穿透样式没生效：要么点不穿（挡着用户的窗口），
                        // 要么该接点击的时候接不到。
                        report_win32_failure("刷新悬浮窗扩展样式", error);
                    }
                }
            },
            WindowOp::TrackMouseLeave => unsafe {
                let mut track = TRACKMOUSEEVENT {
                    cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                if let Err(error) = TrackMouseEvent(&mut track) {
                    // 登记不上 = 鼠标移出窗口收不到 WM_MOUSELEAVE，悬停态会一直卡着。
                    report_win32_failure("登记鼠标离开事件", error);
                }
            },
            WindowOp::BeginDrag => {
                // 记下按下那一刻的窗口原点：之后的位移一律相对它算，
                // 窗口挪动途中回来的 WM_MOVE 才不会把原点带偏。
                // SAFETY: 出参指向栈上的 RECT，Win32 只写这一块。
                let rect = unsafe {
                    let mut rect = RECT::default();
                    GetWindowRect(hwnd, &mut rect).ok().map(|()| rect)
                };
                with_state::<W, _>(hwnd, |state| {
                    state.drag_origin = rect.map(|rect| (rect.left, rect.top));
                });
                if let Some(rect) = rect {
                    W::drag_moved(px_rect(rect));
                }
            }
            WindowOp::DragBy { dx, dy } => {
                let origin = with_state::<W, _>(hwnd, |state| state.drag_origin).flatten();
                if let Some((x, y)) = origin {
                    // SWP_NOACTIVATE：挪窗口不该把前台从用户所在的窗口抢走
                    // （点球那一下不抢焦点的规矩）。
                    unsafe {
                        if let Err(error) = SetWindowPos(
                            hwnd,
                            None,
                            x + dx,
                            y + dy,
                            0,
                            0,
                            SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
                        ) {
                            // 拖不动 = 球不跟手，用户会以为拖拽功能坏了。
                            report_win32_failure("拖拽悬浮窗", error);
                        }
                    }
                    cached_layout = None; // 同 SetBounds：拖过屏的边界后 dpi 已经变了。
                    // 报的是挪完之后读回来的矩形：跨屏时系统已在 SetWindowPos 里同步发过
                    // WM_DPICHANGED 并改过窗口尺寸，此刻的矩形才是真的。
                    let mut rect = RECT::default();
                    // SAFETY: 同 BeginDrag。
                    if unsafe { GetWindowRect(hwnd, &mut rect) }.is_ok() {
                        W::drag_moved(px_rect(rect));
                    }
                }
            }
            WindowOp::EndDrag => {
                let origin =
                    with_state::<W, _>(hwnd, |state| state.drag_origin.take()).flatten();
                if origin.is_some() {
                    let mut rect = RECT::default();
                    // SAFETY: 同 BeginDrag。
                    if unsafe { GetWindowRect(hwnd, &mut rect) }.is_ok() {
                        let bounds = px_rect(rect);
                        window_event::<W>(
                            hwnd,
                            WindowEvent::SystemDragEnded { bounds },
                            overlay_now(),
                        );
                        W::drag_moved(bounds);
                    }
                }
            }
            WindowOp::Focus => unsafe {
                if W::FOCUSABLE {
                    // 抢不到前台 = 注入落点算错：识别完的文字会被贴到别的窗口上。
                    if !SetForegroundWindow(hwnd).as_bool() {
                        report_win32_failure("把悬浮窗设为前台窗口", GetLastError().0);
                    }
                    if let Err(error) = SetFocus(Some(hwnd)) {
                        report_win32_failure("把键盘焦点交给悬浮窗", error);
                    }
                }
            },
            WindowOp::Action(action) => W::dispatch(action),
        }
    }
}
fn key_input<W: OverlaySpec>(hwnd: HWND, input: KeyInput, now: Instant) {
    update::<W>(hwnd, now, |model, cx| model.key(input, cx));
    place_ime::<W>(hwnd);
}

/// 模型当前的输入框光标（DIP）；没有获得焦点的输入框时为 None，此时输入法用系统默认窗口。
fn ime_caret<W: OverlaySpec>(hwnd: HWND) -> Option<crate::geom::Rect> {
    with_state::<W, _>(hwnd, |state| {
        let hit = state.cached_hit.get_or_insert_with(|| state.model.hit());
        state.pointer.ime_rect(hit)
    })
    .flatten()
}

/// 把输入法的组字与候选窗口贴到输入框光标下方，候选窗不遮住光标所在行。
fn place_ime<W: OverlaySpec>(hwnd: HWND) {
    let Some(caret) = ime_caret::<W>(hwnd) else {
        return;
    };
    let scale = window_dpi(hwnd) as f32 / 96.0;
    let px = |value: f32| (value * scale).round() as i32;
    let area = RECT {
        left: px(caret.left),
        top: px(caret.top),
        right: px(caret.right),
        bottom: px(caret.bottom),
    };
    unsafe {
        let context = ImmGetContext(hwnd);
        if context.is_invalid() {
            return;
        }
        if !ImmSetCompositionWindow(
            context,
            &COMPOSITIONFORM {
                dwStyle: CFS_POINT,
                ptCurrentPos: POINT {
                    x: area.left,
                    y: area.top,
                },
                rcArea: area,
            },
        )
        .as_bool()
        {
            // 定位失败 = 输入法的组字窗跑到别处去了（常见是屏幕左上角），用户打字时看不见。
            report_win32_failure("设置输入法组字窗口位置", GetLastError().0);
        }
        if !ImmSetCandidateWindow(
            context,
            &CANDIDATEFORM {
                dwIndex: 0,
                dwStyle: CFS_EXCLUDE,
                ptCurrentPos: POINT {
                    x: area.left,
                    y: area.bottom,
                },
                rcArea: area,
            },
        )
        .as_bool()
        {
            // 候选窗定位失败 = 它会盖住正在输入的那一行。
            report_win32_failure("设置输入法候选窗口位置", GetLastError().0);
        }
        let _ = ImmReleaseContext(hwnd, context);
    }
}

fn composition_string(hwnd: HWND, kind: IME_COMPOSITION_STRING) -> Option<String> {
    unsafe {
        let context = ImmGetContext(hwnd);
        if context.is_invalid() {
            return None;
        }
        let bytes = ImmGetCompositionStringW(context, kind, None, 0);
        let text = (bytes >= 0).then(|| {
            let mut buffer = vec![0u16; bytes as usize / 2];
            ImmGetCompositionStringW(
                context,
                kind,
                Some(buffer.as_mut_ptr().cast()),
                bytes as u32,
            );
            String::from_utf16_lossy(&buffer)
        });
        let _ = ImmReleaseContext(hwnd, context);
        text
    }
}

fn composition_cursor(hwnd: HWND) -> u32 {
    unsafe {
        let context = ImmGetContext(hwnd);
        if context.is_invalid() {
            return 0;
        }
        let cursor = ImmGetCompositionStringW(context, GCS_CURSORPOS, None, 0);
        let _ = ImmReleaseContext(hwnd, context);
        cursor.max(0) as u32
    }
}
fn modifiers() -> Modifiers {
    let down = |key: VIRTUAL_KEY| unsafe { GetKeyState(i32::from(key.0)) } < 0;
    Modifiers {
        command: down(VK_CONTROL),
        shift: down(VK_SHIFT),
        alt: down(VK_MENU),
    }
}
fn key_of(code: u16, modifiers: Modifiers) -> Option<Key> {
    Some(match VIRTUAL_KEY(code) {
        VK_ESCAPE => Key::Escape,
        VK_RETURN => Key::Enter,
        VK_TAB => Key::Tab,
        VK_BACK => Key::Backspace,
        VK_DELETE => Key::Delete,
        VK_LEFT => Key::Left,
        VK_RIGHT => Key::Right,
        VK_UP => Key::Up,
        VK_DOWN => Key::Down,
        VK_HOME => Key::Home,
        VK_END => Key::End,
        VK_PRIOR => Key::PageUp,
        VK_NEXT => Key::PageDown,
        // 字母键的虚拟键码就是大写 ASCII；只在组合键时上报，单独按下走 WM_CHAR。
        _ if modifiers.command && (b'A' as u16..=b'Z' as u16).contains(&code) => {
            Key::Letter(char::from(code as u8))
        }
        _ => return None,
    })
}
fn wheel_lines(wparam: WPARAM) -> f32 {
    let notches = f32::from((wparam.0 >> 16) as i16) / WHEEL_DELTA as f32;
    let mut lines: u32 = 3;
    unsafe {
        let _ = SystemParametersInfoW(
            SPI_GETWHEELSCROLLLINES,
            0,
            Some(&mut lines as *mut u32 as *mut _),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        );
    }
    notches * lines as f32
}
fn pointer_event<W: OverlaySpec>(hwnd: HWND, event: PointerEvent, now: Instant) {
    let steps = with_state::<W, _>(hwnd, |state| {
        let hit = state.cached_hit.get_or_insert_with(|| state.model.hit());
        state.pointer.event(event, hit)
    })
    .unwrap_or_default();
    if matches!(event, PointerEvent::LeftDown { .. }) {
        // 只在还没捕获时才拿捕获：在已捕获的窗口上再调 SetCapture，系统会同步投递一条
        // WM_CAPTURECHANGED（lParam 就是本窗口），把一次并没有丢的捕获报成丢失。
        // 未捕获时照旧捕获 —— 按下期间指针移出窗口也跟手。
        unsafe {
            if GetCapture() != hwnd {
                SetCapture(hwnd);
            }
        }
    }
    for step in steps {
        match step {
            PointerStep::Op(op) => execute::<W>(hwnd, vec![op], now, None),
            PointerStep::Model(input) => update::<W>(hwnd, now, |model, cx| model.input(input, cx)),
        }
    }
    // 等点击引发的模型状态切换完成后再释放捕获，避免 ReleaseCapture 提前触发 WM_SETCURSOR 闪烁旧光标。
    if matches!(event, PointerEvent::LeftUp { .. }) {
        unsafe {
            if let Err(error) = ReleaseCapture() {
                // 放不掉 = 鼠标捕获一直挂在窗口上，用户点别的窗口会没反应。
                report_win32_failure("释放鼠标捕获", error);
            }
        }
    }
    finish::<W>(hwnd, now);
    sync_cursor_if_hovered::<W>(hwnd);
}
/// 状态或点击改变命中区后，若指针正落在本窗口上，立刻同步光标形状，不必等下一次 WM_MOUSEMOVE。
fn sync_cursor_if_hovered<W: OverlaySpec>(hwnd: HWND) {
    #[cfg(test)]
    if super::test_seams::offscreen() {
        return;
    }
    let mut point = POINT::default();
    unsafe {
        if GetCursorPos(&mut point).is_err() || WindowFromPoint(point) != hwnd {
            return;
        }
    }
    let cursor = with_state::<W, _>(hwnd, |state| {
        let hit = state.cached_hit.get_or_insert_with(|| state.model.hit());
        let shape = state.pointer.cursor(hit);
        state.graphics.cursor(shape)
    })
    .flatten();
    if let Some(cursor) = cursor {
        unsafe {
            SetCursor(Some(cursor));
        }
    }
}
pub(crate) fn client_point(lparam: LPARAM) -> (i32, i32) {
    ((lparam.0 as i16) as i32, ((lparam.0 >> 16) as i16) as i32)
}

/// 像素 alpha 低于这个值就不算命中（0..=255）。
///
/// 阈值取 8（约 3%）：D2D 的抗锯齿边缘与渐隐会留下极淡的像素，8 能把它们挡掉；
/// 而半透明元素（淡入中的胶囊、电平条）远高于它，不会被误判成穿透。
const ALPHA_HIT_THRESHOLD: u8 = 8;

/// 按像素 alpha 判定这一下该不该落在这个窗口上。
///
/// 分层窗口（`WS_EX_LAYERED` + `UpdateLayeredWindow`）的系统命中测试只看窗口矩形：
/// 球形态下窗口是 512×260，透明区会把点击整片吞掉，用户点球旁边就点不到底下的应用。
/// 圆形可点区域只能靠这里按像素判定 —— **不是** `SetWindowRgn`：裁形会把描边两端切掉
/// （C# WebView 时代踩过），而且裁出来的区域是死的，形态切换时还得跟着重建。
fn hit_test<W: OverlaySpec>(hwnd: HWND, lparam: LPARAM) -> isize {
    // 非交互态整体穿透。判据是 ex-style 而不是另存一份布尔量：`SetInteractive` 与
    // `CLICK_THROUGH` 最终都落在 `WS_EX_TRANSPARENT` 上，另存一份就会有两套真相。
    // SAFETY: 只读查询；hwnd 是本窗口过程收到的句柄。
    let style = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) };
    if style & (WS_EX_TRANSPARENT.0 as isize) != 0 {
        return HTTRANSPARENT as isize;
    }
    // `WM_NCHITTEST` 的 lparam 带的是**屏幕**坐标。进程是 per-monitor V2 感知
    // （voice-mikon-shell::dpi，装配链第 1 步），屏幕坐标与客户区坐标都是物理像素，
    // `ScreenToClient` 相减即可 —— **不要**再按窗口 DPI 缩放，掩码的格子也是物理像素。
    let (x, y) = client_point(lparam);
    let mut point = POINT { x, y };
    // SAFETY: 出参指向栈上的 POINT，Win32 只改这一个结构。
    if !unsafe { ScreenToClient(hwnd, &mut point) }.as_bool() {
        return HTCLIENT as isize;
    }
    // 外层 `None` = 状态正被借用（嵌套消息循环），内层 `None` = 掩码缺失
    // （GPU 合成 / 还没出过帧 / 尺寸对不上）：这两种都保守地交给数据层的 hit() 矩形判定。
    match with_state_ref::<W, _>(hwnd, |state| state.surface.hit_alpha(point.x, point.y)) {
        Some(Some(alpha)) if alpha < ALPHA_HIT_THRESHOLD => HTTRANSPARENT as isize,
        _ => HTCLIENT as isize,
    }
}
fn cursor_position() -> (i32, i32) {
    let mut point = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut point);
    }
    (point.x, point.y)
}
fn px_rect(rect: RECT) -> PxRect {
    PxRect::new(
        rect.left,
        rect.top,
        rect.right - rect.left,
        rect.bottom - rect.top,
    )
}
fn placement_area(placement: Placement) -> PxRect {
    match placement {
        Placement::FollowFocus => primary_area(true),
        Placement::Screen => primary_area(false),
        Placement::Free => PxRect::default(),
    }
}
fn primary_area(work: bool) -> PxRect {
    let mut area = RECT {
        left: 0,
        top: 0,
        right: 1920,
        bottom: 1080,
    };
    unsafe {
        let monitor = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(monitor, &mut info).as_bool() {
            area = if work { info.rcWork } else { info.rcMonitor };
        }
    }
    px_rect(area)
}
unsafe extern "system" fn window_proc<W: OverlaySpec>(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let now = overlay_now();
    match message {
        WM_FRAME_TICK | WM_TIMER if message == WM_FRAME_TICK || wparam.0 == FRAME_TIMER => {
            let (dt, prev_draw_us, prev_present_us) = with_state::<W, _>(hwnd, |state| {
                if let Some(pacer) = &state.pacer {
                    pacer.frame_delivered();
                }
                state.clock.clear_wakeup();
                (
                    state.clock.delta(now),
                    state.last_draw_us,
                    state.last_present_us,
                )
            })
            .unwrap_or((FIRST_FRAME_DT, 0, 0));
            // 卡顿留痕：区分卡顿出在窗口出帧（这里），还是数据没送到（应用层自己的通道）。
            // say-it 在这里上报诊断事件；宿主层不依赖应用层设施，只写 stderr。
            if dt >= FRAME_STALL_SECONDS {
                eprintln!(
                    "[voice-mikon-overlay] {} 帧间隔 {}ms（上帧绘制 {}ms / 上屏 {}ms）",
                    W::NAME,
                    (dt * 1000.0) as u64,
                    prev_draw_us / 1000,
                    prev_present_us / 1000
                );
            }
            update_inner::<W>(hwnd, now, false, false, |model, cx| model.on_frame(dt, cx));
        }
        WM_TIMER if wparam.0 == WAKEUP_TIMER => {
            let _ = KillTimer(Some(hwnd), WAKEUP_TIMER);
            with_state::<W, _>(hwnd, |state| {
                state.clock.clear_wakeup();
            });
            update_inner::<W>(hwnd, now, false, false, |model, cx| {
                model.on_frame(FIRST_FRAME_DT, cx)
            });
        }
        WM_TIMER if wparam.0 == CURSOR_POLL_TIMER => {
            let cursor = cursor_position();
            let result = with_state::<W, _>(hwnd, |state| {
                let (dpi, area) = state.layout_context(false);
                state.cached_hit = None;
                let ops = state.model.on_cursor_poll(
                    cursor,
                    &Cx {
                        now,
                        dpi,
                        area,
                        text: &state.graphics.text,
                    },
                );
                if ops.iter().any(|op| matches!(op, WindowOp::Redraw)) {
                    state.surface_dirty = true;
                }
                (ops, dpi, area)
            });
            if let Some((ops, dpi, area)) = result {
                execute::<W>(hwnd, ops, now, Some((dpi, area)));
                finish::<W>(hwnd, now);
            }
        }
        // 必须在其它鼠标消息之前判：系统先问这一下落在谁身上，穿透掉的像素根本收不到后续消息。
        WM_NCHITTEST => return LRESULT(hit_test::<W>(hwnd, lparam)),
        WM_MOUSEACTIVATE if !W::FOCUSABLE => return LRESULT(MA_NOACTIVATE as isize),
        WM_MOUSEMOVE => pointer_event::<W>(
            hwnd,
            PointerEvent::Move {
                client: client_point(lparam),
                screen: cursor_position(),
            },
            now,
        ),
        WM_LBUTTONDOWN => pointer_event::<W>(
            hwnd,
            PointerEvent::LeftDown {
                client: client_point(lparam),
                screen: cursor_position(),
            },
            now,
        ),
        WM_LBUTTONUP => pointer_event::<W>(
            hwnd,
            PointerEvent::LeftUp {
                client: client_point(lparam),
            },
            now,
        ),
        WM_RBUTTONUP => pointer_event::<W>(
            hwnd,
            PointerEvent::RightUp {
                client: client_point(lparam),
            },
            now,
        ),
        WM_MOUSELEAVE_MSG => pointer_event::<W>(hwnd, PointerEvent::Leave, now),
        WM_MOUSEWHEEL => {
            // 滚轮消息带的是屏幕坐标。
            let (x, y) = client_point(lparam);
            let mut point = POINT { x, y };
            let _ = ScreenToClient(hwnd, &mut point);
            let dip = crate::ui::gesture::client_to_dip(
                (point.x, point.y),
                window_dpi(hwnd),
            );
            let lines = wheel_lines(wparam);
            update::<W>(hwnd, now, |model, cx| model.wheel(dip, lines, cx));
        }
        // 输入框获得焦点时自己画组字串：隐藏系统的组字窗口，只留候选窗。
        WM_IME_SETCONTEXT if ime_caret::<W>(hwnd).is_some() => {
            let lparam = LPARAM(lparam.0 & !(ISC_SHOWUICOMPOSITIONWINDOW as isize));
            return DefWindowProcW(hwnd, message, wparam, lparam);
        }
        WM_IME_STARTCOMPOSITION if ime_caret::<W>(hwnd).is_some() => place_ime::<W>(hwnd),
        WM_IME_COMPOSITION if ime_caret::<W>(hwnd).is_some() => {
            let flags = lparam.0 as u32;
            if flags & GCS_RESULTSTR.0 != 0 {
                if let Some(text) = composition_string(hwnd, GCS_RESULTSTR) {
                    key_input::<W>(hwnd, KeyInput::Text(text), now);
                }
            }
            if flags & GCS_COMPSTR.0 != 0 {
                let text = composition_string(hwnd, GCS_COMPSTR).unwrap_or_default();
                let caret = composition_cursor(hwnd);
                key_input::<W>(hwnd, KeyInput::Compose { text, caret }, now);
            }
        }
        WM_IME_ENDCOMPOSITION if ime_caret::<W>(hwnd).is_some() => key_input::<W>(
            hwnd,
            KeyInput::Compose {
                text: String::new(),
                caret: 0,
            },
            now,
        ),
        WM_SETFOCUS => window_event::<W>(hwnd, WindowEvent::Focus(true), now),
        WM_KILLFOCUS => window_event::<W>(hwnd, WindowEvent::Focus(false), now),
        WM_KEYDOWN => {
            let modifiers = modifiers();
            match key_of(wparam.0 as u16, modifiers) {
                Some(key) => key_input::<W>(hwnd, KeyInput::Down { key, modifiers }, now),
                None => return DefWindowProcW(hwnd, message, wparam, lparam),
            }
        }
        WM_CHAR => {
            let unit = wparam.0 as u16;
            let text = if (0xD800..0xDC00).contains(&unit) {
                with_state::<W, _>(hwnd, |state| state.high_surrogate = Some(unit));
                None
            } else if (0xDC00..0xE000).contains(&unit) {
                with_state::<W, _>(hwnd, |state| state.high_surrogate.take())
                    .flatten()
                    .and_then(|high| String::from_utf16(&[high, unit]).ok())
            } else {
                // 控制字符（回车、退格、Ctrl 组合）已由 WM_KEYDOWN 处理。
                char::from_u32(u32::from(unit))
                    .filter(|c| !c.is_control())
                    .map(String::from)
            };
            if let Some(text) = text {
                key_input::<W>(hwnd, KeyInput::Text(text), now);
            }
        }
        WM_CAPTURECHANGED => {
            // lParam 是**获得**捕获的窗口句柄：捕获转给了别的窗口（或没人拿到，lParam 为 0）
            // 才是丢失。本窗口自己拿到捕获时也会收到这条消息 —— 在已捕获的窗口上再调
            // SetCapture，系统就同步投递一条 lParam = 本窗口的 WM_CAPTURECHANGED，捕获仍在
            // 本窗口，此时报丢失会把一次正常按下作废。
            if lparam.0 as isize != hwnd.0 as isize {
                pointer_event::<W>(hwnd, PointerEvent::CaptureLost, now);
            }
        }
        WM_MOVE => {
            with_state::<W, _>(hwnd, |state| state.surface.invalidate_bounds());
            let (x, y) = client_point(lparam);
            window_event::<W>(hwnd, WindowEvent::Moved { x, y }, now);
        }
        WM_DPICHANGED => {
            let dpi = (wparam.0 & 0xFFFF) as u32;
            let suggested = if lparam.0 != 0 {
                px_rect(*(lparam.0 as *const RECT))
            } else {
                PxRect::default()
            };
            with_state::<W, _>(hwnd, |state| {
                if dpi != 0 {
                    state.cached_dpi = dpi;
                }
                state.cached_area = None;
                state.cached_hit = None;
                state.surface.discard_dib();
                state.surface_dirty = true;
            });
            window_event::<W>(hwnd, WindowEvent::DpiChanged { dpi, suggested }, now);
        }
        WM_DISPLAYCHANGE | WM_SETTINGCHANGE => {
            with_state::<W, _>(hwnd, |state| {
                state.cached_area = None;
            });
            return DefWindowProcW(hwnd, message, wparam, lparam);
        }
        WM_SETCURSOR if (lparam.0 & 0xffff) == HTCLIENT as isize => {
            let cursor = with_state::<W, _>(hwnd, |state| {
                let hit = state.cached_hit.get_or_insert_with(|| state.model.hit());
                let shape = state.pointer.cursor(hit);
                state.graphics.cursor(shape)
            })
            .flatten();
            if let Some(cursor) = cursor {
                SetCursor(Some(cursor));
            }
            return LRESULT(1);
        }
        WM_DESTROY => {
            let ptr = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) as *mut RefCell<Host<W>>;
            if !ptr.is_null() {
                drop(Box::from_raw(ptr));
            }
        }
        _ => return DefWindowProcW(hwnd, message, wparam, lparam),
    }
    LRESULT(0)
}
pub(crate) fn create_window<W: OverlaySpec>() -> Option<HWND> {
    let result = (|| -> Result<_, String> {
        let graphics = SharedGraphics::for_current_thread()?;
        let dpi = system_dpi();
        let look = current_look();
        let mut model = W::model::<DWriteText>(dpi, &look);
        let area = placement_area(W::PLACEMENT);
        let bounds = model
            .prepare_frame(&Cx {
                now: overlay_now(),
                dpi,
                area,
                text: &graphics.text,
            })
            .map(|frame| frame.bounds)
            .unwrap_or_default();
        let class_name = HSTRING::from(W::NAME);
        let title = HSTRING::from(W::TITLE);
        let mut base_ex_style = WS_EX_TOPMOST.0 | WS_EX_TOOLWINDOW.0;
        if !W::FOCUSABLE {
            base_ex_style |= WS_EX_NOACTIVATE.0;
        }
        if W::CLICK_THROUGH {
            base_ex_style |= WS_EX_TRANSPARENT.0;
        }
        #[cfg(test)]
        let want_gpu = W::GPU_COMPOSITION && !super::test_seams::offscreen();
        #[cfg(not(test))]
        let want_gpu = W::GPU_COMPOSITION;
        unsafe {
            let instance = GetModuleHandleW(None).map_err(|e| e.to_string())?;
            let class = WNDCLASSW {
                lpfnWndProc: Some(window_proc::<W>),
                hInstance: instance.into(),
                lpszClassName: PCWSTR(class_name.as_ptr()),
                ..Default::default()
            };
            if RegisterClassW(&class) == 0 && GetLastError() != ERROR_CLASS_ALREADY_EXISTS {
                return Err(format!("注册窗口类失败：{:?}", GetLastError()));
            }
            let make_hwnd = |surface_style: u32| {
                CreateWindowExW(
                    WINDOW_EX_STYLE(base_ex_style | surface_style),
                    &class_name,
                    &title,
                    WS_POPUP,
                    bounds.x,
                    bounds.y,
                    bounds.width,
                    bounds.height,
                    None,
                    None,
                    Some(HINSTANCE(instance.0)),
                    None,
                )
            };
            let (hwnd, surface) = if want_gpu {
                match make_hwnd(WS_EX_NOREDIRECTIONBITMAP.0) {
                    Ok(gpu_hwnd) => match GpuSurface::new(gpu_hwnd, &graphics.d2d) {
                        Ok(gpu) => {
                            eprintln!(
                                "[{}] 已启用 GPU 合成（d3d11-d2d1-dcomp）",
                                W::NAME
                            );
                            (gpu_hwnd, OverlaySurface::gpu(gpu))
                        }
                        Err(error) => {
                            let _ = DestroyWindow(gpu_hwnd);
                            eprintln!("[{}] GPU 合成初始化失败，回退软件分层表面：{error}", W::NAME);
                            let sw_hwnd = make_hwnd(WS_EX_LAYERED.0)
                                .map_err(|e| format!("创建窗口失败：{e}"))?;
                            (sw_hwnd, OverlaySurface::software(sw_hwnd))
                        }
                    },
                    Err(error) => {
                        eprintln!("[{}] 创建无重定向窗口失败，回退软件分层表面：{error}", W::NAME);
                        let sw_hwnd = make_hwnd(WS_EX_LAYERED.0)
                            .map_err(|e| format!("创建窗口失败：{e}"))?;
                        (sw_hwnd, OverlaySurface::software(sw_hwnd))
                    }
                }
            } else {
                let sw_hwnd =
                    make_hwnd(WS_EX_LAYERED.0).map_err(|e| format!("创建窗口失败：{e}"))?;
                (sw_hwnd, OverlaySurface::software(sw_hwnd))
            };
            if !W::FOCUSABLE {
                // 非聚焦悬浮窗不需要输入法上下文，解绑后避免系统为其分配 TSF/IMM 结构。
                let _ = ImmAssociateContext(hwnd, HIMC::default());
            }
            let actual_dpi = window_dpi(hwnd);
            let state = Box::new(RefCell::new(Host::<W> {
                model,
                high_surrogate: None,
                pointer: Default::default(),
                graphics,
                surface,
                surface_dirty: true,
                cached_hit: None,
                cached_dpi: actual_dpi,
                cached_area: Some(area),
                last_draw_us: 0,
                last_present_us: 0,
                clock: FrameClock::new(),
                pacer: None,
                cursor_polling: false,
                drag_origin: None,
            }));
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, Box::into_raw(state) as isize);
            Some(hwnd).ok_or_else(|| "创建窗口失败".to_string())
        }
    })();
    result
        .map_err(|error| eprintln!("[{}] {error}", W::NAME))
        .ok()
}

#[cfg(test)]
pub(crate) fn frame_timer_active<W: OverlaySpec>(hwnd: HWND) -> bool {
    let now = overlay_now();
    with_state::<W, _>(hwnd, |state| {
        state.clock.is_active() || state.clock.wakeup_due(now)
    })
    .unwrap_or(false)
}
#[cfg(test)]
pub(crate) fn with_model<W: OverlaySpec, R>(hwnd: HWND, f: impl FnOnce(&Model<W>) -> R) -> Option<R> {
    with_state::<W, _>(hwnd, |state| f(&state.model))
}
#[cfg(test)]
pub(crate) fn capture<W: OverlaySpec>(hwnd: HWND) -> Option<super::test_seams::Capture> {
    with_state::<W, _>(hwnd, |state| state.surface.capture()).flatten()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::canvas::{Canvas, TextEngine};
    use crate::geom::{Color, Point, Rect};
    use crate::ui::{HitKind, HitMap, UiInput, UiPointer};
    use windows::Win32::UI::WindowsAndMessaging::{DestroyWindow, SendMessageW};

    #[derive(Default)]
    struct TestPointer;
    impl PointerModel for TestPointer {
        type Hit = u32;
        type Input = PointerEvent;
        type Action = usize;
        fn event(&mut self, event: PointerEvent, _: &u32) -> Vec<PointerStep<usize, PointerEvent>> {
            vec![PointerStep::Model(event)]
        }
        fn cursor(&self, _: &u32) -> CursorShape {
            CursorShape::Move
        }
    }
    #[derive(Default)]
    struct TestModel {
        events: Vec<WindowEvent>,
        pointer: Vec<PointerEvent>,
        deltas: Vec<f32>,
    }
    impl<T: TextEngine> OverlayModel<T> for TestModel {
        type Command = usize;
        type Action = usize;
        type Pointer = TestPointer;
        fn apply(&mut self, hwnd: usize, _: &Cx<'_, T>) -> Ops<usize> {
            vec![
                WindowOp::SetBounds(PxRect::new(10, 20, 100, 80)),
                WindowOp::MoveTo { x: 30, y: 40 },
                WindowOp::Action(hwnd),
            ]
        }
        fn input(&mut self, input: PointerEvent, _: &Cx<'_, T>) -> Ops<usize> {
            self.pointer.push(input);
            Vec::new()
        }
        fn window_event(&mut self, event: WindowEvent, _: &Cx<'_, T>) -> Ops<usize> {
            self.events.push(event);
            Vec::new()
        }
        fn set_look(&mut self, _: &Look) -> Ops<usize> {
            Vec::new()
        }
        fn on_frame(&mut self, dt: f32, _: &Cx<'_, T>) -> Ops<usize> {
            self.deltas.push(dt);
            Vec::new()
        }
        fn wants_frames(&self, _: Instant) -> bool {
            true
        }
        fn prepare_frame(&mut self, cx: &Cx<'_, T>) -> Option<FrameSpec> {
            Some(FrameSpec {
                bounds: PxRect::new(0, 0, 64, 64),
                dpi: cx.dpi,
                alpha: 1.0,
            })
        }
        fn draw<C: Canvas<Text = T>>(&self, _: &mut C, _: Instant) {}
        fn hit(&self) -> u32 {
            self.events.len() as u32
        }
    }
    thread_local! {
        static DRAG_REPORTS: std::cell::RefCell<Vec<PxRect>> =
            const { std::cell::RefCell::new(Vec::new()) };
    }

    struct TestWindow;
    impl OverlaySpec for TestWindow {
        const NAME: &'static str = "VoiceMikonOverlayHostRegression";
        const TITLE: &'static str = "";
        const PLACEMENT: Placement = Placement::Free;
        const CLICK_THROUGH: bool = false;
        type Command = usize;
        type Action = usize;
        type Model<T: TextEngine + 'static> = TestModel;
        fn model<T: TextEngine + 'static>(_: u32, _: &Look) -> TestModel {
            TestModel::default()
        }
        fn dispatch(hwnd: usize) {
            // 动作回调同步重入窗口过程，必须能重新借用模型。
            unsafe {
                SendMessageW(
                    HWND(hwnd as _),
                    WM_TIMER,
                    Some(WPARAM(FRAME_TIMER)),
                    Some(LPARAM(0)),
                );
            }
        }

        fn drag_moved(bounds: PxRect) {
            DRAG_REPORTS.with(|reports| reports.borrow_mut().push(bounds));
        }
    }
    struct TestWindowGuard(HWND);
    impl Drop for TestWindowGuard {
        fn drop(&mut self) {
            unsafe {
                let _ = DestroyWindow(self.0);
            }
        }
    }
    #[test]
    fn native_host_releases_state_before_reentrant_window_ops_and_actions() {
        let _seams = super::super::test_seams::OffscreenGuard::new(96);
        let window = TestWindowGuard(create_window::<TestWindow>().unwrap());
        apply::<TestWindow>(window.0, window.0 .0 as usize);
        with_state::<TestWindow, _>(window.0, |state| {
            assert_eq!(
                state.model.events,
                vec![
                    WindowEvent::Moved { x: 10, y: 20 },
                    WindowEvent::Moved { x: 30, y: 40 }
                ]
            );
            assert_eq!(state.model.deltas, vec![FIRST_FRAME_DT]);
        });
    }
    #[test]
    fn native_host_routes_pointer_dpi_move_and_cursor_messages() {
        let _seams = super::super::test_seams::OffscreenGuard::new(96);
        let window = TestWindowGuard(create_window::<TestWindow>().unwrap());
        let point = LPARAM(((7_i32 << 16) | 0xfffe) as isize);
        let bounds = RECT {
            left: -10,
            top: 5,
            right: 90,
            bottom: 85,
        };
        unsafe {
            for message in [
                WM_MOUSEMOVE,
                WM_LBUTTONDOWN,
                WM_LBUTTONUP,
                WM_RBUTTONUP,
                WM_MOUSELEAVE_MSG,
                WM_CAPTURECHANGED,
            ] {
                SendMessageW(window.0, message, Some(WPARAM(0)), Some(point));
            }
            SendMessageW(
                window.0,
                WM_DPICHANGED,
                Some(WPARAM(144)),
                Some(LPARAM(&bounds as *const _ as isize)),
            );
            assert_eq!(
                SendMessageW(
                    window.0,
                    WM_SETCURSOR,
                    Some(WPARAM(0)),
                    Some(LPARAM(HTCLIENT as isize)),
                ),
                LRESULT(1)
            );
        }
        with_state::<TestWindow, _>(window.0, |state| {
            assert!(matches!(
                state.model.pointer[0],
                PointerEvent::Move {
                    client: (-2, 7),
                    ..
                }
            ));
            assert!(state
                .model
                .pointer
                .contains(&PointerEvent::LeftUp { client: (-2, 7) }));
            assert!(state
                .model
                .pointer
                .contains(&PointerEvent::RightUp { client: (-2, 7) }));
            assert!(state.model.pointer.contains(&PointerEvent::Leave));
            assert!(state.model.pointer.contains(&PointerEvent::CaptureLost));
            assert_eq!(
                state.model.events.last(),
                Some(&WindowEvent::DpiChanged {
                    dpi: 144,
                    suggested: PxRect::new(-10, 5, 100, 80)
                })
            );
        });
    }

    #[test]
    fn native_host_skips_redraw_on_static_transition_and_releases_dib_on_hide() {
        use std::cell::Cell;

        #[derive(Default)]
        struct StaticFadeModel {
            visible: bool,
            alpha: f32,
            draws: Cell<usize>,
        }
        enum FadeCmd {
            Show,
            Hide,
        }
        impl<T: TextEngine> OverlayModel<T> for StaticFadeModel {
            type Command = FadeCmd;
            type Action = usize;
            type Pointer = TestPointer;
            fn apply(&mut self, cmd: FadeCmd, _: &Cx<'_, T>) -> Ops<usize> {
                match cmd {
                    FadeCmd::Show => {
                        self.visible = true;
                        self.alpha = 0.2;
                        vec![WindowOp::Redraw]
                    }
                    FadeCmd::Hide => {
                        self.visible = false;
                        vec![WindowOp::Hide]
                    }
                }
            }
            fn input(&mut self, _: PointerEvent, _: &Cx<'_, T>) -> Ops<usize> {
                Vec::new()
            }
            fn window_event(&mut self, _: WindowEvent, _: &Cx<'_, T>) -> Ops<usize> {
                Vec::new()
            }
            fn set_look(&mut self, _: &Look) -> Ops<usize> {
                Vec::new()
            }
            fn on_frame(&mut self, _: f32, _: &Cx<'_, T>) -> Ops<usize> {
                self.alpha = (self.alpha + 0.2).min(1.0);
                vec![WindowOp::Redraw]
            }
            fn wants_frames(&self, _: Instant) -> bool {
                self.visible && self.alpha < 1.0
            }
            fn is_static_transition(&self) -> bool {
                self.visible
            }
            fn prepare_frame(&mut self, cx: &Cx<'_, T>) -> Option<FrameSpec> {
                self.visible.then_some(FrameSpec {
                    bounds: PxRect::new(10, 20, 64, 64),
                    dpi: cx.dpi,
                    alpha: self.alpha,
                })
            }
            fn draw<C: Canvas<Text = T>>(&self, _: &mut C, _: Instant) {
                self.draws.set(self.draws.get() + 1);
            }
            fn hit(&self) -> u32 {
                0
            }
        }
        struct StaticFadeWindow;
        impl OverlaySpec for StaticFadeWindow {
            const NAME: &'static str = "VoiceMikonOverlayStaticFadeRegression";
            const TITLE: &'static str = "";
            const PLACEMENT: Placement = Placement::Free;
            const CLICK_THROUGH: bool = true;
            type Command = FadeCmd;
            type Action = usize;
            type Model<T: TextEngine + 'static> = StaticFadeModel;
            fn model<T: TextEngine + 'static>(_: u32, _: &Look) -> StaticFadeModel {
                StaticFadeModel::default()
            }
            fn dispatch(_: usize) {}
        }

        let _seams = super::super::test_seams::OffscreenGuard::new(96);
        let window = TestWindowGuard(create_window::<StaticFadeWindow>().unwrap());
        apply::<StaticFadeWindow>(window.0, FadeCmd::Show);
        assert_eq!(
            with_state::<StaticFadeWindow, _>(window.0, |s| s.model.draws.get()),
            Some(1)
        );
        // 后续静态过渡帧经由 WM_FRAME_TICK 推进透明度，但不得触发完整 D2D 重绘。
        for _ in 0..3 {
            unsafe {
                SendMessageW(window.0, WM_FRAME_TICK, Some(WPARAM(0)), Some(LPARAM(0)));
            }
        }
        assert_eq!(
            with_state::<StaticFadeWindow, _>(window.0, |s| s.model.draws.get()),
            Some(1),
            "静态过渡期间应复用已有 DIB 零重绘上屏"
        );
        let cap = capture::<StaticFadeWindow>(window.0).expect("visible capture");
        assert!(cap.presented.alpha > 150);
        // 隐藏后立刻释放 DIB 与上屏快照。
        apply::<StaticFadeWindow>(window.0, FadeCmd::Hide);
        assert!(capture::<StaticFadeWindow>(window.0).is_none());
    }

    /// 只画中心一颗圆的窗口：四角是透明像素，圆心是不透明像素。
    #[derive(Default)]
    struct HitTestModel;
    impl<T: TextEngine> OverlayModel<T> for HitTestModel {
        type Command = usize;
        type Action = usize;
        type Pointer = TestPointer;
        fn apply(&mut self, command: usize, _: &Cx<'_, T>) -> Ops<usize> {
            match command {
                0 => vec![WindowOp::Redraw],
                _ => vec![WindowOp::SetInteractive(false)],
            }
        }
        fn input(&mut self, _: PointerEvent, _: &Cx<'_, T>) -> Ops<usize> {
            Vec::new()
        }
        fn window_event(&mut self, _: WindowEvent, _: &Cx<'_, T>) -> Ops<usize> {
            Vec::new()
        }
        fn set_look(&mut self, _: &Look) -> Ops<usize> {
            Vec::new()
        }
        fn on_frame(&mut self, _: f32, _: &Cx<'_, T>) -> Ops<usize> {
            Vec::new()
        }
        fn wants_frames(&self, _: Instant) -> bool {
            false
        }
        fn prepare_frame(&mut self, cx: &Cx<'_, T>) -> Option<FrameSpec> {
            Some(FrameSpec {
                bounds: PxRect::new(100, 100, 64, 64),
                dpi: cx.dpi,
                alpha: 1.0,
            })
        }
        fn draw<C: Canvas<Text = T>>(&self, canvas: &mut C, _: Instant) {
            canvas.fill_circle(Point::new(32.0, 32.0), 16.0, Color::new(1.0, 1.0, 1.0, 1.0));
        }
        fn hit(&self) -> u32 {
            0
        }
    }
    struct HitTestWindow;
    impl OverlaySpec for HitTestWindow {
        const NAME: &'static str = "VoiceMikonOverlayAlphaHitTest";
        const TITLE: &'static str = "";
        const PLACEMENT: Placement = Placement::Free;
        const CLICK_THROUGH: bool = false;
        type Command = usize;
        type Action = usize;
        type Model<T: TextEngine + 'static> = HitTestModel;
        fn model<T: TextEngine + 'static>(_: u32, _: &Look) -> HitTestModel {
            HitTestModel
        }
        fn dispatch(_: usize) {}
    }

    #[test]
    fn native_host_lets_clicks_fall_through_transparent_pixels() {
        let _seams = super::super::test_seams::OffscreenGuard::new(96);
        let window = TestWindowGuard(create_window::<HitTestWindow>().unwrap());
        apply::<HitTestWindow>(window.0, 0);
        let mut rect = RECT::default();
        // SAFETY: 出参指向栈上的 RECT；窗口刚建好，必然有效。
        unsafe { GetWindowRect(window.0, &mut rect).unwrap() };
        let probe = |dx: i32, dy: i32| -> isize {
            let x = (rect.left + dx) as u16 as isize;
            let y = (rect.top + dy) as u16 as isize;
            // SAFETY: 窗口存在；WM_NCHITTEST 的 lparam 是屏幕坐标（低 16 位 x、高 16 位 y）。
            unsafe {
                SendMessageW(
                    window.0,
                    WM_NCHITTEST,
                    Some(WPARAM(0)),
                    Some(LPARAM((y << 16) | x)),
                )
                .0
            }
        };
        assert_eq!(probe(32, 32), HTCLIENT as isize, "圆心必须可点");
        assert_eq!(probe(2, 2), HTTRANSPARENT as isize, "透明角必须穿透");
        assert_eq!(probe(61, 61), HTTRANSPARENT as isize, "透明角必须穿透");
        // 非交互态整体穿透：圆心也不该再吞点击。
        apply::<HitTestWindow>(window.0, 1);
        assert_eq!(
            probe(32, 32),
            HTTRANSPARENT as isize,
            "非交互态必须整体穿透"
        );
    }

    /// 拖拽由宿主自己挪窗口：窗口从头到尾没被激活过，按下后越过阈值就照常跟手，
    /// 松手补发 `SystemDragEnded` 让模型与接线层收尾（记位置 / 还焦点）。
    #[test]
    fn native_host_moves_the_window_itself_during_a_drag_session() {
        let _seams = super::super::test_seams::OffscreenGuard::new(96);
        let window = TestWindowGuard(create_window::<TestWindow>().unwrap());
        apply::<TestWindow>(window.0, window.0 .0 as usize);
        let origin = |hwnd: HWND| {
            let mut rect = RECT::default();
            // SAFETY: 出参指向栈上的 RECT；窗口刚建好，必然有效。
            unsafe { GetWindowRect(hwnd, &mut rect).unwrap() };
            (rect.left, rect.top)
        };
        let before = origin(window.0);
        let now = overlay_now();
        execute::<TestWindow>(window.0, vec![WindowOp::BeginDrag], now, None);
        execute::<TestWindow>(
            window.0,
            vec![WindowOp::DragBy { dx: 30, dy: -20 }],
            now,
            None,
        );
        let after = origin(window.0);
        assert_eq!(
            (after.0 - before.0, after.1 - before.1),
            (30, -20),
            "拖拽位移必须原样落到窗口上"
        );
        execute::<TestWindow>(window.0, vec![WindowOp::EndDrag], now, None);
        with_state::<TestWindow, _>(window.0, |state| {
            assert!(
                state.model.events.iter().any(|event| matches!(
                    event,
                    WindowEvent::SystemDragEnded { bounds }
                        if bounds.x == after.0 && bounds.y == after.1
                )),
                "松手必须补发 SystemDragEnded：接线层靠它记住球的位置"
            );
        });
        // 会话已收掉：再来一次位移不该再挪窗口。
        execute::<TestWindow>(
            window.0,
            vec![WindowOp::DragBy { dx: 500, dy: 500 }],
            now,
            None,
        );
        assert_eq!(origin(window.0), after, "收掉之后不该再跟着动");
    }

    /// 球菜单 / 气泡要跟着球走，靠的是宿主在拖拽会话的每一步把窗口矩形报给 spec。
    #[test]
    fn native_host_reports_every_drag_step_to_the_spec() {
        let _seams = super::super::test_seams::OffscreenGuard::new(96);
        let window = TestWindowGuard(create_window::<TestWindow>().unwrap());
        DRAG_REPORTS.with(|reports| reports.borrow_mut().clear());
        let now = overlay_now();
        execute::<TestWindow>(window.0, vec![WindowOp::BeginDrag], now, None);
        execute::<TestWindow>(
            window.0,
            vec![WindowOp::DragBy { dx: 30, dy: -20 }],
            now,
            None,
        );
        execute::<TestWindow>(window.0, vec![WindowOp::EndDrag], now, None);

        let mut rect = RECT::default();
        // SAFETY: 出参指向栈上的 RECT，窗口刚建好必然有效。
        unsafe { GetWindowRect(window.0, &mut rect) }.unwrap();
        let reports = DRAG_REPORTS.with(|reports| reports.borrow().clone());
        assert_eq!(reports.len(), 3, "开始 / 位移 / 结束各报一次");
        assert_eq!(
            reports[2],
            px_rect(rect),
            "报的是窗口此刻的真实矩形（跨屏时系统可能已经改过它的尺寸）"
        );
    }

    #[test]
    fn native_host_high_res_pacer_period_and_timer_stay_within_60fps_floor() {
        let period = display_frame_period();
        assert!(
            period >= MIN_FRAME_PERIOD && period <= MAX_FRAME_PERIOD,
            "unexpected frame period: {period:?}"
        );
        let timer = HighResTimer::create().expect("high-resolution waitable timer");
        let start = Instant::now();
        let mut target = start;
        for _ in 0..4 {
            target += Duration::from_millis(16);
            timer.wait_until(target);
        }
        let elapsed = start.elapsed();
        assert!(
            elapsed >= Duration::from_millis(55) && elapsed < Duration::from_millis(200),
            "4x16ms high-res timer elapsed unexpectedly: {elapsed:?}"
        );
    }

    #[test]
    fn native_host_shares_graphics_across_windows_and_trims_software_target_when_idle() {
        let _seams = super::super::test_seams::OffscreenGuard::new(96);
        let first = TestWindowGuard(create_window::<TestWindow>().unwrap());
        let second = TestWindowGuard(create_window::<TestWindow>().unwrap());
        let first_graphics =
            with_state::<TestWindow, _>(first.0, |state| Rc::clone(&state.graphics)).unwrap();
        let second_graphics =
            with_state::<TestWindow, _>(second.0, |state| Rc::clone(&state.graphics)).unwrap();
        assert!(
            Rc::ptr_eq(&first_graphics, &second_graphics),
            "同线程原生悬浮窗必须共享唯一一份 D2D/DWrite 图形资源"
        );
        redraw::<TestWindow>(first.0, overlay_now(), None);
        assert!(SharedGraphics::has_software_target_on_current_thread());
        assert!(SharedGraphics::trim_idle_current_thread());
        assert!(!SharedGraphics::has_software_target_on_current_thread());
        // 闲置释放 WARP 渲染目标后，下次重绘应无缝按需重建。
        redraw::<TestWindow>(second.0, overlay_now(), None);
        assert!(SharedGraphics::has_software_target_on_current_thread());
    }

    /// 真实指针状态机 + 一个按钮：把宿主转来的 `UiInput` 原样记下来。
    const BUTTON: u16 = 7;
    #[derive(Default)]
    struct ClickModel {
        inputs: Vec<UiInput>,
    }
    impl<T: TextEngine> OverlayModel<T> for ClickModel {
        type Command = usize;
        type Action = usize;
        type Pointer = UiPointer<usize>;
        fn apply(&mut self, _: usize, _: &Cx<'_, T>) -> Ops<usize> {
            Vec::new()
        }
        fn input(&mut self, input: UiInput, _: &Cx<'_, T>) -> Ops<usize> {
            self.inputs.push(input);
            Vec::new()
        }
        fn window_event(&mut self, _: WindowEvent, _: &Cx<'_, T>) -> Ops<usize> {
            Vec::new()
        }
        fn set_look(&mut self, _: &Look) -> Ops<usize> {
            Vec::new()
        }
        fn on_frame(&mut self, _: f32, _: &Cx<'_, T>) -> Ops<usize> {
            Vec::new()
        }
        fn wants_frames(&self, _: Instant) -> bool {
            false
        }
        fn prepare_frame(&mut self, cx: &Cx<'_, T>) -> Option<FrameSpec> {
            Some(FrameSpec {
                bounds: PxRect::new(0, 0, 200, 40),
                dpi: cx.dpi,
                alpha: 1.0,
            })
        }
        fn draw<C: Canvas<Text = T>>(&self, _: &mut C, _: Instant) {}
        fn hit(&self) -> HitMap {
            let mut map = HitMap::new(96);
            map.push(BUTTON, Rect::new(0.0, 0.0, 180.0, 38.0), HitKind::Button);
            map
        }
    }
    struct ClickWindow;
    impl OverlaySpec for ClickWindow {
        const NAME: &'static str = "VoiceMikonOverlayFirstClick";
        const TITLE: &'static str = "";
        const PLACEMENT: Placement = Placement::Free;
        const CLICK_THROUGH: bool = false;
        const FOCUSABLE: bool = true;
        type Command = usize;
        type Action = usize;
        type Model<T: TextEngine + 'static> = ClickModel;
        fn model<T: TextEngine + 'static>(_: u32, _: &Look) -> ClickModel {
            ClickModel::default()
        }
        fn dispatch(_: usize) {}
    }

    /// 窗口从未激活时，第一下点击会激活窗口并让系统把这次按下重发一遍；重发时宿主在已捕获的
    /// 窗口上再调 SetCapture，系统同步投递一条 lParam = 本窗口的 WM_CAPTURECHANGED（实测日志）。
    /// 捕获并没有丢，这一下必须照常算点击。
    #[test]
    fn native_host_keeps_the_first_click_when_capture_changed_names_the_window_itself() {
        let _seams = super::super::test_seams::OffscreenGuard::new(96);
        let window = TestWindowGuard(create_window::<ClickWindow>().unwrap());
        let at = |x: i32, y: i32| LPARAM(((y << 16) | x) as isize);
        // SAFETY: 窗口刚建好；SendMessage 同步在当前线程跑窗口过程。
        unsafe {
            SendMessageW(window.0, WM_LBUTTONDOWN, Some(WPARAM(0)), Some(at(40, 18)));
            // 系统重发的那一次按下。
            SendMessageW(window.0, WM_LBUTTONDOWN, Some(WPARAM(0)), Some(at(40, 18)));
            // 重发时 SetCapture 在已捕获的窗口上触发的捕获变更：新捕获窗口就是本窗口。
            SendMessageW(
                window.0,
                WM_CAPTURECHANGED,
                Some(WPARAM(0)),
                Some(LPARAM(window.0 .0 as isize)),
            );
            // 按下期间的轻微移动。
            SendMessageW(window.0, WM_MOUSEMOVE, Some(WPARAM(0)), Some(at(41, 18)));
            SendMessageW(window.0, WM_LBUTTONUP, Some(WPARAM(0)), Some(at(41, 18)));
        }
        with_state::<ClickWindow, _>(window.0, |state| {
            assert!(
                state.model.inputs.contains(&UiInput::Click(BUTTON)),
                "第一次点击不能被吞：{:?}",
                state.model.inputs
            );
        });
    }
}
