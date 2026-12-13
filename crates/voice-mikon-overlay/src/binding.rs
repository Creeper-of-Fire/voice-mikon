//! 接线层：把 presenter 的显示状态翻译成三个原生窗口的指令，把窗口的用户动作接回 presenter。
//!
//! 对应 C# 的 `CapsuleBinder` + `CapsuleWindow` 里"显示状态怎么落到窗口上"的那一半。
//! 窗口本身、绘制与指针判定都在数据层与 `native_win/` 里，这里只做翻译与协调。
//!
//! ## 线程
//!
//! * **core → 窗口**：presenter 的事件在**触发它的那条线程**上发出（模型加载 / 识别 /
//!   电平泵 / 热键线程）。这里不做任何窗口调用，只把指令投进宿主层的命令队列 ——
//!   `native_win` 的 `set_*` 系列内部是 `Mutex<VecDeque>` + `PostMessageW` 唤醒唯一那条
//!   高优先级 UI 线程，所以**跨线程派发已经由宿主层完成**，这里不再包一层自己的投递，
//!   也就不存在"在事件回调里等 UI 线程"这回事。
//! * **窗口 → core**：窗口动作由宿主层投到应用层的 tokio blocking 池
//!   （`native_win::action::dispatch`），处理器里才调 presenter 的动作 ——
//!   那些调用会同步推进控制器，**绝不能**放进事件回调。
//!
//! ## 换算只有一套
//!
//! 位置的换算一律走数据层 `crate::orb`（相对工作区逻辑偏移 + 银行家舍入），
//! 设备名与 per-monitor DPI 一律走 `native_win::monitor`。这里只把两者接起来，
//! **不自己实现任何一套位置换算**。
//!
//! ## 与 core 的接口
//!
//! 直接接 `voice_mikon_core::VoiceBarPresenter`（具体类型，不套一层本地 trait）：
//! 早先为了不依赖 `voice-mikon-core` 在这里另定义了一套 `Presenter` trait + 本地 payload 类型，
//! 结果装配层要写几十行纯搬运的适配器，两套真相还得逐字段对齐 —— 依赖方向
//! （overlay → core）本来就是允许的，那层适配器没有任何收益。

use crate::capsule::{CapsuleAction, Mode, Payload};
use crate::geom::PxRect;
use crate::indicator::IndicatorAction;
use crate::look::{Look, Profile, Theme, Tone};
use crate::native_win::capsule::{self, CapsuleWindow};
use crate::native_win::host;
use crate::native_win::indicator::{self, IndicatorWindow};
use crate::native_win::monitor::{self, MonitorInfo};
use crate::native_win::orb_menu::{self, OrbMenuWindow};
use crate::orb;
use crate::orb_menu::OrbMenuAction;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use voice_mikon_core::levels::LevelFrame;
use voice_mikon_core::notify::Notification;
use voice_mikon_core::presenter::VoiceBarPresenter;
use voice_mikon_core::protocol::{DisplayModes, DisplayPayload};
use voice_mikon_utils::get_logger;
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetWindowThreadProcessId, SetForegroundWindow,
};

// ---------------------------------------------------------------- 装配层钩子

/// 接线层做不了、必须由装配层接手的事（面板 / 附属工具进程 / 退出顺序 / 持久化）。
///
/// 全部可选：缺省时对应动作什么也不做 —— 覆盖层不该因为"没接面板"就崩。
#[derive(Clone, Default)]
pub struct Hooks {
    /// 球菜单的「设置」：由宿主打开面板。
    pub open_panel: Option<Arc<dyn Fn() + Send + Sync>>,
    /// 球菜单的「二维码扫描」：宿主去拉起附属工具的独立进程。
    pub launch_qr_scanner: Option<Arc<dyn Fn() + Send + Sync>>,
    /// 球菜单的「屏幕画板」：同上。
    pub launch_screen_pen: Option<Arc<dyn Fn() + Send + Sync>>,
    /// 球菜单的「退出」：走与托盘同一条清理路径。
    pub quit_app: Option<Arc<dyn Fn() + Send + Sync>>,
    /// 记住球的位置：`(相对工作区的逻辑偏移 "dx,dy", 显示器设备名)`。
    pub save_orb_position: Option<Arc<dyn Fn(&str, &str) + Send + Sync>>,
    /// 读回记住的球位置：`(geometry, device)`；没有记忆就给空串。
    pub load_orb_position: Option<Arc<dyn Fn() -> (String, String) + Send + Sync>>,
    /// 通知原样转给装配层（面板 / 日志）；窗口侧不重复解释 kind。
    pub notification: Option<Arc<dyn Fn(&Notification) + Send + Sync>>,
    /// 文字条里选中了 `[start, start+len)`（UTF-16），宿主可据此提供复制。
    pub text_selected: Option<Arc<dyn Fn(u32, u32) + Send + Sync>>,
}

// ---------------------------------------------------------------- 常量

/// 观察"用户此刻在哪个窗口"的间隔。来源：capsule.py 的 `GUARD_SPARSE`
/// （C# 的 `CapsuleWindow.GuardIntervalSeconds = 0.15`）。
///
/// 点球那一下窗口已经被激活了，动作回调里再问前台只能问到覆盖层自己 ——
/// 所以必须**平时**就把用户所在的窗口记下来，到还焦点的时候才有得还。
const FOREGROUND_WATCH_INTERVAL: Duration = Duration::from_millis(150);

/// 复制写不进剪贴板时球上冒的那一句。来源：C# `CapsuleBinder.OnCopyRequest`。
/// 带原文的错误态不自动收回，用户可以再点一次重试。
const HINT_COPY_FAILED: &str = "复制失败，再试一次";

/// 前台观察线程的名字（排查时一眼认得出是谁）。
const WATCH_THREAD_NAME: &str = "voice-mikon-overlay-focus-watch";

// ---------------------------------------------------------------- 状态

/// 接线层自己的状态：都是"窗口此刻该怎么摆 / 该不该露脸"的判据，不参与显示状态决策。
#[derive(Default)]
struct State {
    /// 当前显示状态（presenter 推的 mode 字符串）。电平只在录音态推。
    mode: String,
    /// 球形态开着（界面形态四档里只有 `orb` 有球）。
    orb_enabled: bool,
    /// 这一轮的胶囊正在显示（`recording` 起、回到 `orb` 止）。
    round_active: bool,
    /// 文字条还在保留期（球收回了、框还留着）：窗口不能藏。
    textbar_held: bool,
    /// 窗口当前的物理矩形（接线层推给宿主的 / 拖拽后读回来的）。
    bounds: PxRect,
}

struct Shared {
    presenter: Arc<VoiceBarPresenter>,
    hooks: Hooks,
    state: Mutex<State>,
    /// 收尾后不再往窗口推东西，也不响应动作。
    closed: Arc<AtomicBool>,
    /// 最近一次"用户所在的窗口"；0 = 还不知道。
    user_foreground: AtomicIsize,
}

/// 接线层的句柄。装配层拿着它，退出时调 [`OverlayBinding::shutdown`]。
///
/// presenter 的 `on_*` 只增不减（没有退订入口），所以收尾只能"停止响应"。
pub struct OverlayBinding {
    closed: Arc<AtomicBool>,
}

impl OverlayBinding {
    /// 停止响应：之后 presenter 再推事件、窗口再回动作，接线层一律不动。
    pub fn shutdown(&self) {
        self.closed.store(true, Ordering::Release);
    }
}

// ---------------------------------------------------------------- 装配

/// 装上接线层：注册三个窗口的动作处理器、订阅 presenter 的 7 个事件。
///
/// ⚠ **装配顺序**：presenter 要先 `install()`（订阅即投递的那一次才推得出初始状态），
/// 覆盖层再装；动作处理器必须在任何窗口创建之前注册，否则最早一批动作会被丢弃。
pub fn install(presenter: Arc<VoiceBarPresenter>, hooks: Hooks) -> OverlayBinding {
    let closed = Arc::new(AtomicBool::new(false));
    let shared = Arc::new(Shared {
        presenter: Arc::clone(&presenter),
        hooks,
        state: Mutex::new(State::default()),
        closed: Arc::clone(&closed),
        user_foreground: AtomicIsize::new(0),
    });

    // 三个窗口各一个动作处理器（OnceLock，重复注册返回 false）。
    //
    // 注册被拒必须留痕：处理器装不上 = 这个窗口的点击全部落空，用户看到的是
    // "点了没反应"，而应用层以为已经接上了。重复注册说明装配链被跑了两遍
    //（旧处理器还活着，新事件会走旧的那份），这本身就是一条要查的线索。
    let for_capsule = Arc::clone(&shared);
    if !capsule::set_action_handler(move |action| for_capsule.on_capsule_action(action)) {
        get_logger("overlay.binding").warning("胶囊动作处理器已存在，本次注册被忽略（胶囊点击仍走旧处理器）");
    }
    let for_menu = Arc::clone(&shared);
    if !orb_menu::set_action_handler(move |action| for_menu.on_orb_menu_action(action)) {
        get_logger("overlay.binding").warning("球菜单动作处理器已存在，本次注册被忽略（菜单点击仍走旧处理器）");
    }
    let for_indicator = Arc::clone(&shared);
    if !indicator::set_action_handler(move |action| for_indicator.on_indicator_action(action)) {
        get_logger("overlay.binding").warning("提示气泡动作处理器已存在，本次注册被忽略（气泡点击仍走旧处理器）");
    }

    // 拖球期间窗口每挪一步都要让菜单 / 气泡重新摆位：它们是独立窗口，不会自己跟过来。
    // 宿主在窗口线程上同步回调（不走动作回传），菜单才跟得紧。
    let for_drag = Arc::clone(&shared);
    if !capsule::set_drag_observer(move |bounds| for_drag.on_orb_dragged(bounds)) {
        get_logger("overlay.binding").warning("拖拽跟随处理器已存在，本次注册被忽略（拖球时菜单 / 气泡可能不跟随）");
    }

    // ⚠ 订阅顺序即初始投递顺序（订阅即投递当前值）：球的显隐必须先于显示状态就位，
    // 否则装配期先收到一次 `orb` 模式时还不知道球开着，会把窗口误收一次。
    let s = Arc::clone(&shared);
    presenter.on_orb_visibility(move |visible| s.on_orb_visibility(visible));
    let s = Arc::clone(&shared);
    presenter.on_display_mode(move |mode, payload| s.on_display_mode(mode, payload));
    let s = Arc::clone(&shared);
    presenter.on_preview_text(move |text| s.on_preview_text(text));
    let s = Arc::clone(&shared);
    presenter.on_levels(move |frame| s.on_levels(frame));
    let s = Arc::clone(&shared);
    presenter.on_theme(move |theme| s.on_theme(theme));
    let s = Arc::clone(&shared);
    presenter.on_preview_enabled(move |enabled| s.on_preview_enabled(enabled));
    let s = Arc::clone(&shared);
    presenter.on_textbar_visibility(move |visible| s.on_textbar_visibility(visible));
    let s = Arc::clone(&shared);
    presenter.on_notification(move |note| s.on_notification(note));

    spawn_foreground_watch(Arc::clone(&shared));

    OverlayBinding { closed }
}

// ---------------------------------------------------------------- core → 窗口

impl Shared {
    fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    fn lock_state(&self) -> std::sync::MutexGuard<'_, State> {
        // 接线层的锁只保护自己的几个布尔量，被 panic 污染也不该让整条 UI 链哑掉。
        self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// 显示状态的唯一入口：presenter 推什么，窗口就演什么。
    fn on_display_mode(&self, mode: &str, payload: &DisplayPayload) {
        if self.is_closed() {
            return;
        }
        let Some(target) = map_mode(mode) else {
            // 认不出来的 mode 不能猜：猜错会把球演成胶囊（或反过来）。
            eprintln!("[voice-mikon-overlay] 认不出来的显示状态 `{mode}`，本次不推");
            return;
        };

        // 显隐规则对齐 C# `CapsuleWindow.SetMode`：回到 orb = 这一轮结束了；
        // 进录音 = 先亮窗口。球形态下窗口始终留着（球还在那儿等下一轮）。
        let mut hide_window = false;
        {
            let mut state = self.lock_state();
            state.mode = mode.to_string();
            match target {
                Mode::Recording => state.round_active = true,
                Mode::Orb => {
                    // 只有这一轮确实显示过才需要收窗口：没录过音就收到 orb 时窗口本来
                    // 就没东西可收，乱发一次 Hide 反而会把常驻的球一起藏掉。
                    let was_active = state.round_active;
                    state.round_active = false;
                    // 文字条还在保留期时窗口不能藏（无球档也一样）。
                    hide_window = was_active && !state.orb_enabled && !state.textbar_held;
                }
                _ => {}
            }
        }

        // 先亮窗口再改形态：模型的 visible 先为真，展开动画才演得出来。
        if target == Mode::Recording {
            capsule::show();
            // 新一轮录音：上一轮的菜单与气泡都该收掉（capsule.js 的 applyMode）。
            orb_menu::hide();
            indicator::hide();
        }
        capsule::set_mode(target, to_payload(payload));
        if hide_window {
            capsule::hide();
        }

        // 被拒：球上方冒一句（气泡的淡出是纯视觉，由 indicator 模型演）。
        if target == Mode::RejectedBounce {
            self.show_hint(&payload.message);
        }
    }

    /// 实时预览：**整段替换**（后端每次重新识别全部音频）。
    fn on_preview_text(&self, text: &str) {
        if self.is_closed() {
            return;
        }
        capsule::set_preview(text);
    }

    /// 30fps 电平 + 计时。
    ///
    /// ⚠ 推的是**绝对电平**（后端 dBFS 对数映射后的 0..1），这里不做任何归一化 ——
    /// 归一化之后条子永远是满的，用户就没法从条的高低看出自己说话声音大不大。
    fn on_levels(&self, frame: &LevelFrame) {
        if self.is_closed() {
            return;
        }
        // 只在录音态推（对齐 C# 的 PushLevels）：电平泵可能比状态流晚收尾。
        {
            let state = self.lock_state();
            if state.mode != DisplayModes::RECORDING && state.mode != DisplayModes::EXPANDING {
                return;
            }
        }
        capsule::set_levels(frame.levels.iter().map(|value| *value as f32).collect());
        capsule::set_elapsed(frame.elapsed.max(0.0) as u64);
    }

    /// 主题档位。`auto` 在这里解析成系统当前的色调 —— 数据层只认色调，不认"跟随系统"。
    fn on_theme(&self, theme: &str) {
        if self.is_closed() {
            return;
        }
        set_theme(theme);
    }

    fn on_preview_enabled(&self, enabled: bool) {
        if self.is_closed() {
            return;
        }
        capsule::set_preview_enabled(enabled);
    }

    /// 文字条保留期（球收回了，框再留一会儿；留多久由 presenter 的保留表定）。
    fn on_textbar_visibility(&self, visible: bool) {
        if self.is_closed() {
            return;
        }
        let hide_window = {
            let mut state = self.lock_state();
            state.textbar_held = visible;
            // 无球档：球一收回窗口就藏；框还在保留期就得等它自己消失。
            !visible && !state.orb_enabled && state.mode == DisplayModes::ORB
        };
        capsule::set_textbar_held(visible);
        if hide_window {
            capsule::hide();
        }
    }

    /// 球显隐（界面形态切换）。true = 摆好位置露球；false = 收球。
    fn on_orb_visibility(&self, visible: bool) {
        if self.is_closed() {
            return;
        }
        let hide_window = {
            let mut state = self.lock_state();
            state.orb_enabled = visible;
            // 正在录音时这一轮的胶囊还得留着（对齐 C# 的 HideOrb）；
            // 文字条还在保留期时同理。
            !visible && !state.round_active && !state.textbar_held
        };
        capsule::set_orb_mode(visible);
        if visible {
            self.place_orb();
            capsule::show();
        } else if hide_window {
            capsule::hide();
        }
    }

    /// 通知**不直接绑到窗口**：显示状态只有一个出口（presenter 翻译后的 mode），
    /// 这里不重复解释一遍 kind，只原样转给装配层。
    fn on_notification(&self, note: &Notification) {
        if self.is_closed() {
            return;
        }
        if let Some(forward) = &self.hooks.notification {
            forward(note);
        }
    }

    // ------------------------------------------------------------ 气泡与菜单

    /// 球上方冒一句提示（纯视觉，不是状态机命令；2200ms 自动收由 indicator 模型管）。
    fn show_hint(&self, text: &str) {
        if text.trim().is_empty() {
            return;
        }
        // 气泡要跟着球**此刻**的位置（接线层记下的那份只在拖完松手时更新）；
        // 窗口还没建好时退回记下的那份。
        let bounds = host::window_bounds::<CapsuleWindow>()
            .unwrap_or_else(|| self.lock_state().bounds);
        let (orb, work, dpi) = self.orb_rect_and_work(bounds);
        indicator::show(text, orb, work, dpi);
    }

    /// 球的屏幕矩形（DesktopPx）、它所在屏的工作区与该屏的有效 DPI。
    ///
    /// `bounds` 是球窗口此刻的物理矩形 —— 拖拽期间由宿主逐段报过来。
    fn orb_rect_and_work(&self, bounds: PxRect) -> (PxRect, PxRect, u32) {
        // 球的矩形用数据层同一套换算；所在屏现查（球可能被拖到另一块屏上）。
        let info = monitor_at_rect(bounds);
        let scale = info.as_ref().map(|info| f64::from(info.scale())).unwrap_or(1.0);
        let work = info.as_ref().map(|info| info.work).unwrap_or_default();
        let dpi = info.as_ref().map(|info| info.dpi).unwrap_or(0);
        let (x, y) = orb::orb_screen_position(
            bounds.x,
            bounds.y,
            bounds.width,
            bounds.height,
            scale,
        );
        let size = (f64::from(orb::ORB_SIZE) * scale).round() as i32;
        (PxRect::new(x, y, size, size), work, dpi)
    }

    fn on_open_orb_menu(&self, orb: PxRect) {
        // 菜单按球所在屏的工作区选边摆放（数据层的 orb_menu::place 负责夹取）；
        // 该屏的有效 DPI 一并交出去：菜单窗口的物理尺寸是按它算的，窗口因此跨屏时
        // 系统给的建议矩形是拿旧 DPI 再折算一遍，模型据此知道不该再折算。
        let info = monitor::monitor_at(orb.x + orb.width / 2, orb.y + orb.height / 2)
            .or_else(|| monitor_at_rect(self.lock_state().bounds));
        let work = info.as_ref().map(|info| info.work).unwrap_or_default();
        let dpi = info.as_ref().map(|info| info.dpi).unwrap_or(0);
        orb_menu::show(orb, work, dpi);
    }

    /// 拖球途中窗口每挪一步都会走到这里（宿主在窗口线程上同步调用）。
    ///
    /// 菜单与气泡是独立窗口，位置**相对球**算（球顶留 8px、水平居中、夹进所在屏的工作区）——
    /// 所以球动的时候要**重新摆位**而不是平移：球跨屏后工作区与缩放都换了，平移过去菜单会
    /// 跑到新屏外面或者尺寸对不上。
    fn on_orb_dragged(&self, bounds: PxRect) {
        if self.is_closed() {
            return;
        }
        let (orb, work, dpi) = self.orb_rect_and_work(bounds);
        orb_menu::reposition(orb, work, dpi);
        indicator::reposition(orb, work, dpi);
    }

    // ------------------------------------------------------------ 位置记忆

    /// 把窗口摆到球该在的位置：读记忆的相对偏移 + 设备名，没有就放工作区右下角。
    fn place_orb(&self) {
        let (geometry, device) = self
            .hooks
            .load_orb_position
            .as_ref()
            .map(|load| load())
            .unwrap_or_default();
        // 有记忆就按记住的设备名找屏；没有记忆 / 那块屏找不到了（拔了 / 改名了）才退回主屏
        // —— 球总得有个地方待。主屏是系统标的那块，不是「(0, 0) 所在的那块」。
        let Some(info) = monitor::monitor_by_device(&device).or_else(monitor::primary) else {
            return;
        };
        let scale = f64::from(info.scale());
        let (win_w, win_h) = window_physical_size(scale);
        let position =
            orb::orb_position_from_geometry(&geometry, info.work, scale, win_w, win_h, None)
                .unwrap_or_else(|| {
                    let (orb_x, orb_y) = orb::default_orb_position(info.work, scale);
                    orb::orb_window_position(orb_x, orb_y, win_w, win_h, scale, info.work, None)
                });
        let bounds = PxRect::new(position.0, position.1, win_w, win_h);
        self.lock_state().bounds = bounds;
        // 窗口尺寸是按目标屏的缩放算的，基准 DPI 一并交出去：窗口跨屏时系统给的建议矩形
        // 是拿建窗屏的 DPI 再折算一遍，模型据此知道这组 bounds 已经是新屏尺寸，不该被覆盖。
        capsule::set_bounds(bounds, info.dpi);
    }

    /// 拖完松手：记住球的位置（相对所在工作区的逻辑偏移 + 设备名）。
    ///
    /// 存相对偏移而不是绝对坐标：绝对坐标在多块缩放率不同的屏上没有意义。
    fn save_orb_position(&self) {
        let Some(rect) = host::window_bounds::<CapsuleWindow>() else {
            return;
        };
        let Some(info) = monitor_at_rect(rect) else {
            return;
        };
        let scale = f64::from(info.scale());
        let (orb_x, orb_y) =
            orb::orb_screen_position(rect.x, rect.y, rect.width, rect.height, scale);
        let geometry = orb::encode_offset(orb_x, orb_y, info.work, scale);
        self.lock_state().bounds = rect;
        if let Some(save) = &self.hooks.save_orb_position {
            save(&geometry, &info.device);
        }
    }

    // ------------------------------------------------------------ 窗口 → core

    fn on_capsule_action(&self, action: CapsuleAction) {
        if self.is_closed() {
            return;
        }
        match action {
            CapsuleAction::StartRecording => {
                let (ok, hint) = self.presenter.try_start_recording();

                // 点球那一下窗口已经被激活了：把前台还给用户，否则这一轮识别完的
                // 文字会贴到胶囊自己身上（C# 的 PrepareStartRecording / 焦点陷阱）。
                //
                // 焦点归还是给**注入落点**用的（落点 = 识别完成时的前台窗口），和录音启动
                // 没有顺序依赖 —— 所以排在启动之后：跨线程挂输入队列那一下就不挡在
                // "点了没反应"前面。
                self.give_back_focus();
                if !ok && !hint.is_empty() {
                    // 模型还在加载：controller 拒了，但"点了没反应"在用户眼里就是球坏了。
                    self.show_hint(&hint);
                }
            }
            CapsuleAction::StopRecording => {
                self.give_back_focus();
                self.presenter.try_stop_recording();
            }
            CapsuleAction::CancelRecording => {
                self.give_back_focus();
                self.presenter.try_cancel_recording();
            }
            CapsuleAction::Dismiss => {
                // 只有带原文的错误常驻态认这个动作；其它情况 presenter 静默忽略（幂等）。
                if self.presenter.on_dismissed() {
                    self.hide_capsule();
                }
            }
            CapsuleAction::CopyResult => {
                if self.presenter.try_copy_result() {
                    // 拿到了就收掉，不用等这一轮的 dwell（带原文的错误态本来就不排）。
                    self.hide_capsule();
                } else {
                    self.show_hint(HINT_COPY_FAILED);
                }
            }
            CapsuleAction::OpenOrbMenu { orb } => self.on_open_orb_menu(orb),
            CapsuleAction::TextSelected { start, len } => {
                if let Some(selected) = &self.hooks.text_selected {
                    selected(start, len);
                }
            }
            CapsuleAction::FocusTextbar => self.focus_capsule(),
            // 数据层当前不发这个动作（系统拖拽由指针层直接发起），留着分支免得以后漏接。
            CapsuleAction::DragStarted => {}
            CapsuleAction::DragFinished => {
                // 能收到这个动作就说明拖过了：系统拖拽只在越过阈值后才开始，
                // 点一下没动走的是 Click（开始录音），不会走到这里。
                self.save_orb_position();
                self.give_back_focus();
            }
        }
    }

    fn on_orb_menu_action(&self, action: OrbMenuAction) {
        if self.is_closed() {
            return;
        }
        let hook = match action {
            OrbMenuAction::OpenPanel => self.hooks.open_panel.as_ref(),
            OrbMenuAction::LaunchQrScanner => self.hooks.launch_qr_scanner.as_ref(),
            OrbMenuAction::LaunchScreenPen => self.hooks.launch_screen_pen.as_ref(),
            OrbMenuAction::QuitApp => self.hooks.quit_app.as_ref(),
            // 菜单自己收起（点了某一项 / 失去焦点）。
            OrbMenuAction::Close => {
                orb_menu::hide();
                return;
            }
        };
        if let Some(hook) = hook {
            hook();
        }
    }

    fn on_indicator_action(&self, action: IndicatorAction) {
        if self.is_closed() {
            return;
        }
        match action {
            // 气泡自己淡完收掉了，窗口侧没有要做的（它本来就不拦点击）。
            IndicatorAction::Dismissed => {}
        }
    }

    /// 收掉这一轮的胶囊；球形态下窗口留着（球还在那儿等下一轮）。
    fn hide_capsule(&self) {
        let hide_window = {
            let mut state = self.lock_state();
            state.round_active = false;
            !state.orb_enabled
        };
        if hide_window {
            capsule::hide();
        }
    }

    // ------------------------------------------------------------ 焦点

    /// 记下用户此刻所在的窗口（前台不是覆盖层自己时才记）。
    fn track_foreground(&self) {
        // SAFETY: GetForegroundWindow 只读，返回系统持有的句柄，不需要释放。
        let foreground = unsafe { GetForegroundWindow() };
        if foreground.is_invalid() || is_overlay_window(foreground) {
            return;
        }
        self.user_foreground
            .store(foreground.0 as isize, Ordering::Release);
    }

    /// 把前台还给用户 —— 只有前台确实被覆盖层占着时才还。
    fn give_back_focus(&self) {
        let target = self.user_foreground.load(Ordering::Acquire);
        if target == 0 {
            return;
        }
        // SAFETY: GetForegroundWindow 只读；目标句柄是本进程之前记下的前台窗口，
        // 窗口可能已经销毁 —— 失效句柄只会让后面的调用失败，不会越界。
        let foreground = unsafe { GetForegroundWindow() };
        if foreground.is_invalid() || !is_overlay_window(foreground) {
            return;
        }
        // 这条动作跑在应用层的 blocking 线程上：不挂线程输入的话，
        // SetForegroundWindow 会被前台锁拒绝，焦点就还不回用户手里。
        set_foreground(HWND(target as *mut c_void));
    }

    /// 文字条被按下：把键盘焦点给窗口，否则选完 Ctrl+C 使不上劲。
    ///
    /// ⚠ 不能在这里直接调 `SetFocus`：动作回传跑在应用层的 blocking 线程上，
    /// 而窗口属于覆盖层自己的 UI 线程（`voice-mikon-native-overlay`）—— `SetFocus` 只对
    /// **调用线程**消息队列里的窗口生效，跨线程必然失败。改走宿主层的命令队列，
    /// 由那条线程自己在 `WindowOp::Focus` 里取焦点。
    fn focus_capsule(&self) {
        capsule::focus();
    }
}

// ---------------------------------------------------------------- 装配层入口

/// 把主题档位推给覆盖层（面板改了主题 → 胶囊 / 菜单 / 气泡一起换）。
///
/// `auto` 在这里解析成系统当前的色调 —— 数据层只认色调，不认"跟随系统"。
/// 走宿主层统一入口，之后才建的窗口也从同一份外观起步。
pub fn set_theme(theme: &str) {
    host::set_look(Look {
        profile: Profile::WindowsLegacy,
        theme: Theme { tone: resolve_tone(theme), ..Theme::DEFAULT },
        glass: None,
    });
}

/// 把前台给指定窗口。
///
/// `AttachThreadInput` 是关键：后台线程调 `SetForegroundWindow` 会被前台锁拒绝
/// （仓库 AGENTS.md）。挂载**必须成对解绑** —— 不解绑的话两条线程的输入队列会一直
/// 连着，用户的键盘状态会被我们拖着走。写法与 `voice-mikon-shell::inject::restore_foreground`
/// 保持一致，两套做法不许分叉。
fn set_foreground(target: HWND) -> bool {
    // SAFETY: 纯线程查询，无参数、无副作用。
    let current = unsafe { GetCurrentThreadId() };

    let mut attached: Vec<u32> = Vec::new();
    // 前台窗口与目标窗口各自的线程都要挂上：只挂一半的话前台锁照样拒绝。
    // SAFETY: GetForegroundWindow 只读，返回系统持有的句柄，不需要释放。
    for window in [unsafe { GetForegroundWindow() }, target] {
        if window.is_invalid() {
            continue;
        }
        // SAFETY: 句柄可能已经失效，但 GetWindowThreadProcessId 对无效句柄只返回 0。
        let tid = unsafe { GetWindowThreadProcessId(window, None) };
        if tid != 0 && tid != current && !attached.contains(&tid) {
            // SAFETY: 线程 id 来自系统查询；挂载失败最多返回 FALSE（只记不报，
            // 后面照样成对解绑）。
            let _ = unsafe { AttachThreadInput(tid, current, true) };
            // 无论挂上没挂上都记下来 —— 解绑是成对的，没挂上时再解一次也无害。
            attached.push(tid);
        }
    }

    // SAFETY: target 可能是无效句柄，SetForegroundWindow 只会返回 FALSE。
    let ok = unsafe { SetForegroundWindow(target) }.as_bool();

    for tid in attached {
        // SAFETY: 与上面的挂载成对；不解绑的话两条线程的输入队列会一直连着，
        // 用户的键盘状态会被我们拖着走。
        let _ = unsafe { AttachThreadInput(tid, current, false) };
    }

    ok
}

// ---------------------------------------------------------------- 纯函数

/// presenter 的 mode 字符串 → 数据层的形态。
///
/// 字符串来自 `voice_mikon_core::protocol::DisplayModes`（直接引用，不再逐条写死一份）。
/// `expanding` 与 `recording` 是同一个形态：presenter 直接落到 recording，
/// expanding 只是过渡态，展开动画由前端自己演。
fn map_mode(mode: &str) -> Option<Mode> {
    Some(match mode {
        DisplayModes::ORB => Mode::Orb,
        DisplayModes::STARTING => Mode::Starting,
        DisplayModes::EXPANDING | DisplayModes::RECORDING => Mode::Recording,
        DisplayModes::PROCESSING => Mode::Processing,
        DisplayModes::RESULT => Mode::ResultTerminal,
        DisplayModes::ERROR => Mode::ErrorTerminal,
        DisplayModes::CANCELLED => Mode::CancelledTerminal,
        DisplayModes::REJECTED => Mode::RejectedBounce,
        _ => return None,
    })
}

/// presenter 的载荷 → 数据层的载荷（字段一一对应）。
fn to_payload(payload: &DisplayPayload) -> Payload {
    Payload {
        message: payload.message.clone(),
        text: payload.text.clone(),
        can_copy: payload.can_copy,
        warn: payload.warn,
        body: payload.body.clone(),
        reason: payload.reason.clone(),
    }
}

/// 窗口的物理尺寸（逻辑尺寸 × 该屏缩放）。
///
/// ⚠ 这不是位置记忆的那套换算（那套在 `orb::encode_offset` 里，银行家舍入）——
/// 这里只决定窗口缓冲有多大；球落在哪完全由 `orb::*` 的摆位函数说了算。
/// C# 用 ToEven，用户机器的 1.75 / 1.50 两档下 512×260 都乘得出整数，两种舍入一致。
fn window_physical_size(scale: f64) -> (i32, i32) {
    (
        (f64::from(orb::WINDOW_W) * scale).round() as i32,
        (f64::from(orb::WINDOW_H) * scale).round() as i32,
    )
}

/// 主题档位 → 色调。`auto`（以及认不出来的档位）按系统主题解析。
fn resolve_tone(theme: &str) -> Tone {
    match theme.trim().to_ascii_lowercase().as_str() {
        "light" => Tone::Light,
        "dark" => Tone::Dark,
        _ => system_tone(),
    }
}

/// 矩形中心所在的显示器。
fn monitor_at_rect(rect: PxRect) -> Option<MonitorInfo> {
    monitor::monitor_at(rect.x + rect.width / 2, rect.y + rect.height / 2)
}

/// 这个句柄是不是覆盖层自己的三个窗口之一。
///
/// 句柄从宿主层拿（`window_handle`），不靠类名 `FindWindowW`：类名是宿主层的实现细节。
fn is_overlay_window(hwnd: HWND) -> bool {
    let raw = hwnd.0 as isize;
    [
        host::window_handle::<CapsuleWindow>(),
        host::window_handle::<OrbMenuWindow>(),
        host::window_handle::<IndicatorWindow>(),
    ]
    .into_iter()
    .flatten()
    .any(|candidate| candidate == raw)
}

// ---------------------------------------------------------------- 系统主题（只读）

// 注册表只**读**不写：portable 的规矩是不往系统目录 / 注册表里写属于本程序的东西，
// 读系统当前的主题设置不属于"程序自己的数据"。windows crate 的 Registry feature
// 没在本 crate 打开（feature 是编译期开关），所以按宿主层手写 kernel32 导出的同一套办法
// 直接声明这几个只读 API。
#[link(name = "advapi32")]
extern "system" {
    fn RegOpenKeyExW(
        key: *mut c_void,
        sub_key: *const u16,
        options: u32,
        desired: u32,
        result: *mut *mut c_void,
    ) -> i32;
    fn RegQueryValueExW(
        key: *mut c_void,
        name: *const u16,
        reserved: *const u32,
        ty: *mut u32,
        data: *mut u8,
        len: *mut u32,
    ) -> i32;
    fn RegCloseKey(key: *mut c_void) -> i32;
}

/// `HKEY_CURRENT_USER` 的数值形式（winreg.h 的 0x80000001）。
const HKEY_CURRENT_USER: usize = 0x8000_0001;
/// `KEY_QUERY_VALUE`。
const KEY_QUERY_VALUE: u32 = 0x0001;
/// `REG_DWORD`。
const REG_DWORD: u32 = 4;

/// 主题设置所在的键。⚠ **不含**结尾 NUL —— 由 [`wide_nul`] 统一补。
///
/// 路径里的反斜杠写 `\\`，结尾的 NUL 写 `\0`；写成 `\\0` 是"反斜杠 + 字符 0"，不是终止符
/// —— 缓冲区没有终止符时 Win32 会顺着内存读下去，查到一个不存在的键后**静默**回落深色。
const PERSONALIZE_KEY: &str =
    "Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize";
/// 应用主题值名：`1` = 应用用浅色，`0` = 应用用深色。
const LIGHT_THEME_VALUE: &str = "AppsUseLightTheme";

/// `&str` → 以 NUL 结尾的 UTF-16（给 Win32 入参用）。
///
/// 手写 `"\0"` 太容易写成 `"\\0"`（那不是终止符），所以统一从这里取，调用方不再自己拼结尾。
fn wide_nul(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// 注册表查询结果 → 色调。
///
/// 抽成纯函数是为了能脱离本机注册表单测：测试不该依赖跑它的那台机器是亮是暗。
fn tone_from_registry(status: i32, ty: u32, value: u32) -> Tone {
    // 读不到（键不存在 / 权限不足 / 类型不是 DWORD）一律按深色 —— capsule.css 的深色是基准。
    if status == 0 && ty == REG_DWORD && value != 0 {
        Tone::Light
    } else {
        Tone::Dark
    }
}

/// 系统当前用的是浅色还是深色（读不到就按深色 —— capsule.css 的深色是基准）。
fn system_tone() -> Tone {
    let sub_key = wide_nul(PERSONALIZE_KEY);
    let name = wide_nul(LIGHT_THEME_VALUE);
    let mut key: *mut c_void = std::ptr::null_mut();
    // SAFETY: 两个字符串都以 NUL 结尾；出参指向栈上的指针，Win32 只写这一个值。
    let status = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER as *mut c_void,
            sub_key.as_ptr(),
            0,
            KEY_QUERY_VALUE,
            &mut key,
        )
    };
    if status != 0 {
        return Tone::Dark;
    }
    let mut value: u32 = 0;
    let mut ty: u32 = 0;
    let mut len: u32 = std::mem::size_of::<u32>() as u32;
    // SAFETY: data 指向栈上的 u32，len 告诉 Win32 这块有多大；类型不是 DWORD 时不用这个值。
    let status = unsafe {
        RegQueryValueExW(
            key,
            name.as_ptr(),
            std::ptr::null(),
            &mut ty,
            (&mut value as *mut u32).cast(),
            &mut len,
        )
    };
    // SAFETY: key 由上面的 RegOpenKeyExW 成功打开，这里归还。
    unsafe {
        RegCloseKey(key);
    }
    tone_from_registry(status, ty, value)
}

// ---------------------------------------------------------------- 前台观察线程

/// 平时记下用户所在的窗口，点球那一下才有得还。
fn spawn_foreground_watch(shared: Arc<Shared>) {
    let spawned = std::thread::Builder::new()
        .name(WATCH_THREAD_NAME.to_string())
        .spawn(move || {
            while !shared.is_closed() {
                shared.track_foreground();
                std::thread::sleep(FOREGROUND_WATCH_INTERVAL);
            }
        });
    if let Err(error) = spawned {
        // 起不来只是"点球后还不了焦点"，不该带垮装配。
        eprintln!("[voice-mikon-overlay] 前台观察线程起不来（{error}），点球后可能不还焦点");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_display_mode_maps_and_unknown_ones_are_rejected() {
        assert_eq!(map_mode(DisplayModes::ORB), Some(Mode::Orb));
        assert_eq!(map_mode(DisplayModes::STARTING), Some(Mode::Starting));
        // expanding 只是过渡态：presenter 直接落到 recording，前端自己演展开。
        assert_eq!(map_mode(DisplayModes::EXPANDING), Some(Mode::Recording));
        assert_eq!(map_mode(DisplayModes::RECORDING), Some(Mode::Recording));
        assert_eq!(map_mode(DisplayModes::PROCESSING), Some(Mode::Processing));
        assert_eq!(map_mode(DisplayModes::RESULT), Some(Mode::ResultTerminal));
        assert_eq!(map_mode(DisplayModes::ERROR), Some(Mode::ErrorTerminal));
        assert_eq!(map_mode(DisplayModes::CANCELLED), Some(Mode::CancelledTerminal));
        assert_eq!(map_mode(DisplayModes::REJECTED), Some(Mode::RejectedBounce));
        // 认不出来的不能猜：猜错会把球演成胶囊。
        assert_eq!(map_mode(""), None);
        assert_eq!(
            map_mode(DisplayModes::ERROR_WITH_TEXT),
            None,
            "那是 dwell 表的键，不是 mode"
        );
    }

    #[test]
    fn payload_fields_carry_over_one_to_one() {
        let source = DisplayPayload {
            message: "没贴出去".into(),
            text: "原文".into(),
            can_copy: true,
            reason: "keys_not_sent".into(),
            warn: true,
            body: "正文".into(),
        };
        let mapped = to_payload(&source);
        assert_eq!(mapped.message, source.message);
        assert_eq!(mapped.text, source.text);
        assert_eq!(mapped.can_copy, source.can_copy);
        assert_eq!(mapped.reason, source.reason);
        assert_eq!(mapped.warn, source.warn);
        assert_eq!(mapped.body, source.body);
    }

    #[test]
    fn window_size_follows_the_target_monitor_scale() {
        // 用户机器的两档缩放：512×260 乘出来都是整数。
        assert_eq!(window_physical_size(1.75), (896, 455));
        assert_eq!(window_physical_size(1.5), (768, 390));
        assert_eq!(window_physical_size(1.0), (512, 260));
    }

    #[test]
    fn explicit_theme_never_touches_the_system() {
        assert_eq!(resolve_tone("light"), Tone::Light);
        assert_eq!(resolve_tone(" DARK "), Tone::Dark);
    }

    /// 注册表结果 → 色调：读不到一律回落深色（capsule.css 的深色是基准）。
    #[test]
    fn registry_result_maps_to_tone() {
        assert_eq!(tone_from_registry(0, REG_DWORD, 1), Tone::Light);
        assert_eq!(tone_from_registry(0, REG_DWORD, 0), Tone::Dark);
        // 键不存在（ERROR_FILE_NOT_FOUND）/ 权限不足：不能猜浅色。
        assert_eq!(tone_from_registry(2, 0, 0), Tone::Dark);
        // 类型不是 DWORD 时那个值不可信。
        assert_eq!(tone_from_registry(0, 1, 1), Tone::Dark);
    }

    /// 传给 Win32 的两个串必须以 NUL 结尾 —— 少了它 RegOpenKeyExW 会去查一个不存在的键，
    /// 然后**静默**回落深色（`"…\\0"` 是"反斜杠 + 字符 0"，不是终止符）。
    #[test]
    fn registry_strings_are_nul_terminated() {
        for text in [PERSONALIZE_KEY, LIGHT_THEME_VALUE] {
            let wide = wide_nul(text);
            assert_eq!(wide.len(), text.encode_utf16().count() + 1);
            assert_eq!(wide.last(), Some(&0), "{text:?} 必须以 NUL 结尾");
            assert!(!text.ends_with("\\0"), "路径里不能混进字面的 \\0");
        }
    }

    /// auto（以及认不出来的档位）必须跟随系统 —— 不写死本机是亮是暗。
    #[test]
    fn auto_follows_the_system_tone() {
        assert_eq!(resolve_tone("auto"), system_tone());
        assert_eq!(resolve_tone(" AUTO "), system_tone());
        assert_eq!(resolve_tone("认不出来的档位"), system_tone());
    }



}
