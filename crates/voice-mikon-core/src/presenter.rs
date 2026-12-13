//! 胶囊（voicebar）的 presenter：把 core 的状态 / 通知翻译成**显示状态**。
//!
//! 翻译自 `VoiceMikonCSharp.Core/Presentation/VoiceBarPresenter.cs`。
//!
//! 显示状态的**唯一真相**是 `State::mode`：每次状态变化都先改它，再经
//! [`Shared::push_mode`] 推给前端。前端只演，不决策 ——
//! 什么时候发生（停多久、到点回哪）全归 [`DisplayProtocol`] 那张 dwell 表。
//!
//! ⚠ **不引用任何 UI 类型**：输出就是 mode 字符串 + [`DisplayPayload`]。
//!
//! ⚠ **线程**：所有事件都在**触发它的那条线程**上发出（后台线程 / 通知线程），
//! UI 侧要自己派发到 UI 线程；不要在回调里同步等控制器（识别在后台跑，
//! 状态到达时最终结果可能还没注入）。

use std::sync::Arc;
use std::sync::Weak;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use voice_mikon_utils::get_logger;

use crate::config::Config;
use crate::controller::{kinds, CoreController};
use crate::levels::LevelFrame;
use crate::notify::{Notification, NotificationHub, FIELD_REASON, FIELD_TEXT};
use crate::protocol::{DisplayModes, DisplayPayload, DisplayProtocol};
use crate::state::{AppState, AppStates, CommandResult};
use crate::traits::Clipboard;

// 胶囊的固定文案（对齐 Python presenter 的三个常量）。
const TEXT_RESULT: &str = "已输入";
const TEXT_CANCELLED: &str = "已取消";
const TEXT_PROCESSING: &str = "识别中…";
/// 注入在等用户松开修饰键时的胶囊短词（瞬态覆盖专用）。
const TEXT_MODIFIER_WAIT: &str = "等你松键";
/// 后端失败但没给原因时的兜底文案（`health.reason` 为空才用）。
const TEXT_BACKEND_UNAVAILABLE: &str = "识别引擎不可用";
/// 开始录音被拒且模型还在加载时，球上冒的那一句。
const HINT_MODEL_LOADING: &str = "模型加载中…";

// ---------------------------------------------------------------- 窄接口

/// presenter 真正用到的 core 能力（**窄接口**）。
///
/// 为什么收成 trait 而不是直接调 [`CoreController`]：胶囊只"演"不"决策"，
/// 它需要的东西很少（快照 / 订阅 / 三个动作 / 最近一次文本 / 复制）。
/// 收窄之后这一层可以用假实现单测，不必真的去造控制器、加载模型、碰剪贴板；
/// controller 那边改了方法名，也只需要动下面那个 `impl` 一处。
pub trait PresenterCore: Send + Sync {
    /// 当前状态快照。
    fn state_snapshot(&self) -> AppState;

    /// 订阅状态快照。⚠ **订阅即投递**：订阅的瞬间就会推一次当前快照 ——
    /// 装配期状态可能已经不是初始值，漏掉这一次的话订阅者得等下一次变化。
    fn subscribe_state(&self, callback: Box<dyn Fn(&AppState) + Send + Sync>);

    /// 订阅电平帧（30fps）。泵是每轮录音现造的，所以订阅入口必须长在控制器上。
    fn subscribe_levels(&self, callback: Box<dyn Fn(&LevelFrame) + Send + Sync>);

    /// 开始录音。
    fn try_start_recording(&self) -> CommandResult;

    /// 停止录音（无返回值；后续由状态流推进）。
    fn try_stop_recording(&self);

    /// 放弃当前这一轮（录音中丢音频、识别中作废结果；都不识别不注入）。
    fn try_cancel_recording(&self) -> CommandResult;

    /// 最近一次**最终识别文本**（不是预览拼接版）。
    fn last_text(&self) -> String;

    /// 剪贴板（owner 窗口归创建它的那条长命线程）。`None` = 没装配。
    fn clipboard(&self) -> Option<Arc<dyn Clipboard>>;
}

impl PresenterCore for CoreController {
    fn state_snapshot(&self) -> AppState {
        CoreController::state_snapshot(self)
    }

    fn subscribe_state(&self, callback: Box<dyn Fn(&AppState) + Send + Sync>) {
        CoreController::subscribe_state(self, callback)
    }

    fn subscribe_levels(&self, callback: Box<dyn Fn(&LevelFrame) + Send + Sync>) {
        CoreController::subscribe_levels(self, callback)
    }

    fn try_start_recording(&self) -> CommandResult {
        CoreController::try_start_recording(self)
    }

    fn try_stop_recording(&self) {
        // 控制器这个入口不返回结果（拒绝与失败都走通知流），所以这里没有可记的东西。
        let _ = CoreController::try_stop_recording(self);
    }

    fn try_cancel_recording(&self) -> CommandResult {
        CoreController::try_cancel_recording(self)
    }

    fn last_text(&self) -> String {
        CoreController::last_text(self)
    }

    fn clipboard(&self) -> Option<Arc<dyn Clipboard>> {
        CoreController::clipboard(self)
    }
}

// ---------------------------------------------------------------- 状态与订阅者

/// 显示状态的唯一真相。
struct State {
    mode: String,
    message: String,
    text: String,
    can_copy: bool,
    reason: String,
    preview_text: String,
    /// 文字条上**此刻**显示的可选文本（结果态 / 带原文的错误态 / 等松键的瞬态覆盖）。
    ///
    /// 与推给前端的是同一份（每次推送时一起写），所以「用户选中了什么就复制什么」
    /// 永远对得上屏幕 —— 装配层不必、也不该自己再缓存一份。
    bar_text: String,

    theme: String,
    show_preview: bool,
    /// 界面形态四档。胶囊这边只关心**是不是 orb**：orb 露球，其余无球。
    ui_mode: String,

    core_state: Option<AppState>,

    /// 本轮录音开始计时的时刻；`None` = 还没进过录音。
    round_start: Option<Instant>,
    /// 这一轮已经以失败告终（错误态在等着用户），别再用"结果"盖掉它。
    round_failed: bool,
    /// 用户点了取消、正在等控制器把这一轮收掉。
    pending_cancel: bool,

    /// 排表时期待的 (mode, dwell 表的键)。
    ///
    /// 到点只比 mode，对不上就作废 —— 不做"到处显式取消定时器"那套，
    /// 比一下就够了，也不会漏。带原文的错误态和普通错误态是同一个 mode，
    /// 查表用的键不一样，所以这里两个都留着。
    dwell_expect: Option<(String, String)>,
    /// 第几张表。旧表的线程到点时 token 对不上 → 作废（否则会提前触发新表）。
    dwell_token: u64,

    /// 文字条此刻是否处于保留期（球已收回、框还留着）。
    ///
    /// 与 mode 正交：mode 管胶囊形态（球 / 胶囊），这个管框。保留期内 `bar_text`
    /// 跟着屏幕走，不被"回 orb"那一下的空载荷清掉 —— 屏幕上演什么、选区复制取什么。
    textbar_held: bool,
    /// 第几张文字条保留表。新一轮录音会把它顶掉（旧表的线程到点 token 对不上）。
    textbar_token: u64,

    closed: bool,
    /// 已经订阅过 core / 通知（防重复订阅）。
    subscribed: bool,
    /// 初始显示状态已定、开始翻译。订阅即投递的那一次只记账不翻译 ——
    /// 否则装配期抢先推一个半成品状态给 UI。
    installed: bool,
}

type ModeCb = Arc<dyn Fn(&str, &DisplayPayload) + Send + Sync>;
type TextCb = Arc<dyn Fn(&str) + Send + Sync>;
type LevelCb = Arc<dyn Fn(&LevelFrame) + Send + Sync>;
type BoolCb = Arc<dyn Fn(bool) + Send + Sync>;
type NoteCb = Arc<dyn Fn(&Notification) + Send + Sync>;

#[derive(Default)]
struct Listeners {
    display_mode: Vec<ModeCb>,
    preview_text: Vec<TextCb>,
    levels: Vec<LevelCb>,
    theme: Vec<TextCb>,
    preview_enabled: Vec<BoolCb>,
    orb_visibility: Vec<BoolCb>,
    textbar_visibility: Vec<BoolCb>,
    notification: Vec<NoteCb>,
}

struct Shared {
    core: Arc<dyn PresenterCore>,
    /// 构造时读一次主题 / 预览开关 / 界面形态；运行期改配置由面板推事件过来。
    config: Arc<Mutex<Config>>,
    notifier: NotificationHub,
    state: Mutex<State>,
    listeners: Mutex<Listeners>,
    /// 自己的弱引用：dwell 线程只弱持有，presenter 关掉后不拖着它不放。
    weak_self: Mutex<Weak<Shared>>,
}

/// 把 core 的状态 / 通知翻译成胶囊的显示状态。
pub struct VoiceBarPresenter {
    shared: Arc<Shared>,
}

impl VoiceBarPresenter {
    /// 造一个 presenter（装在 controller 之后）。
    pub fn new(core: Arc<CoreController>, config: Arc<Mutex<Config>>, notifier: NotificationHub) -> Self {
        Self::with_core(core, config, notifier)
    }

    /// 同 [`Self::new`]，但 core 走窄接口（测试用假实现驱动）。
    pub(crate) fn with_core(
        core: Arc<dyn PresenterCore>,
        config: Arc<Mutex<Config>>,
        notifier: NotificationHub,
    ) -> Self {
        let (theme, show_preview, ui_mode) = {
            let cfg = config.lock();
            let theme = theme_of(&cfg);
            let show_preview = cfg.show_preview;
            let raw = if cfg.ui_mode.is_empty() { "orb".to_string() } else { cfg.ui_mode.clone() };
            let normalized = raw.trim().to_lowercase();
            // 认不出来的形态按 orb：球照常露着，比"窗口凭空消失"好排查。
            let ui_mode = if Config::UI_MODES.contains(&normalized.as_str()) { normalized } else { "orb".to_string() };
            (theme, show_preview, ui_mode)
        };

        let shared = Arc::new(Shared {
            core,
            config,
            notifier,
            state: Mutex::new(State {
                mode: DisplayModes::ORB.to_string(),
                message: String::new(),
                text: String::new(),
                can_copy: false,
                reason: String::new(),
                preview_text: String::new(),
                bar_text: String::new(),
                theme,
                show_preview,
                ui_mode,
                core_state: None,
                round_start: None,
                round_failed: false,
                pending_cancel: false,
                dwell_expect: None,
                dwell_token: 0,
                textbar_held: false,
                textbar_token: 0,
                closed: false,
                subscribed: false,
                installed: false,
            }),
            listeners: Mutex::new(Listeners::default()),
            weak_self: Mutex::new(Weak::new()),
        });
        *shared.weak_self.lock() = Arc::downgrade(&shared);

        Self { shared }
    }

    /// 当前显示状态（诊断 / 测试用）。
    pub fn current_mode(&self) -> String {
        self.shared.state.lock().mode.clone()
    }

    /// 当前界面形态（orb / resident / on_demand / headless）。
    pub fn ui_mode(&self) -> String {
        self.shared.state.lock().ui_mode.clone()
    }

    /// 当前配置（装配层要读别的项时用）。
    pub fn config(&self) -> Arc<Mutex<Config>> {
        Arc::clone(&self.shared.config)
    }

    // ------------------------------------------------------------ 装配

    /// 订阅 core 的状态 / 电平与通知流，并定下初始显示状态推出去（幂等）。
    ///
    /// 对应 C# 的 `Install()` + `Start()`：Rust 侧没有单独的 `start` ——
    /// "定初始状态"必须发生在订阅之后（要读订阅投递来的快照），合成一步。
    pub fn install(&self) {
        let s = &self.shared;

        {
            let mut st = s.state.lock();
            if st.closed || st.subscribed {
                return;
            }
            st.subscribed = true;
        }

        // 订阅即投递：这三行会同步回调下面的处理函数。此时 installed 还是 false，
        // 回调只记账不翻译 —— 初始显示状态由下面一次定下。
        let weak = Arc::downgrade(s);
        s.core.subscribe_state(Box::new(move |state| {
            if let Some(shared) = weak.upgrade() {
                shared.on_core_state(state.clone());
            }
        }));
        let weak = Arc::downgrade(s);
        s.core.subscribe_levels(Box::new(move |frame| {
            if let Some(shared) = weak.upgrade() {
                shared.on_levels(frame.clone());
            }
        }));
        let weak = Arc::downgrade(s);
        s.notifier.subscribe(move |note| {
            if let Some(shared) = weak.upgrade() {
                shared.on_notification(note);
            }
        });

        let (theme, show_preview, ui_mode, mode, payload, failed) = {
            let mut st = s.state.lock();
            if st.closed {
                return;
            }
            st.installed = true;

            // 启动态：后端失败 → 错误态；还在加载 → 启动中；否则回球。
            let health = st.core_state.as_ref().map(|c| c.backend_health.clone());
            match health {
                Some(h) if h.is_failed() => {
                    st.mode = DisplayModes::ERROR.to_string();
                    st.message = if h.reason.is_empty() { TEXT_BACKEND_UNAVAILABLE.to_string() } else { h.reason };
                }
                Some(h) if h.is_loading() => {
                    st.mode = DisplayModes::STARTING.to_string();
                }
                _ => {
                    st.mode = DisplayModes::ORB.to_string();
                }
            }

            let payload = DisplayPayload {
                message: st.message.clone(),
                text: st.text.clone(),
                can_copy: st.can_copy,
                reason: st.reason.clone(),
                warn: false,
                body: String::new(),
            };
            let failed = st.mode == DisplayModes::ERROR;
            (st.theme.clone(), st.show_preview, st.ui_mode.clone(), st.mode.clone(), payload, failed)
        };

        s.emit_theme(&theme);
        s.emit_preview_enabled(show_preview);

        // 启动态也走同一条出口：显示状态只有一个出口。
        s.emit_display_mode(&mode, &payload);

        if ui_mode != "orb" {
            // 无球形态（resident / on_demand）：窗口收着，热键才弹胶囊。
            s.emit_orb_visibility(false);
        }

        // 启动时的后端不可用：错误文案按 dwell 表走（和运行中一样）。
        if failed {
            s.schedule_dwell(DisplayModes::ERROR, DisplayModes::ERROR);
        }
    }

    /// 收尾（幂等）：之后不再往界面推东西。
    pub fn shutdown(&self) {
        self.shared.state.lock().closed = true;
    }

    // ------------------------------------------------------------ UI 订阅的事件

    /// 显示状态变化（mode + payload）。
    ///
    /// 订阅时会把**当前**显示状态立刻推一次（装配期状态可能已不是初始值）。
    pub fn on_display_mode(&self, cb: impl Fn(&str, &DisplayPayload) + Send + Sync + 'static) {
        let cb: ModeCb = Arc::new(cb);
        self.shared.listeners.lock().display_mode.push(Arc::clone(&cb));

        let snapshot = {
            let st = self.shared.state.lock();
            if st.installed && !st.closed {
                Some((st.mode.clone(), DisplayPayload {
                    message: st.message.clone(),
                    text: st.text.clone(),
                    can_copy: st.can_copy,
                    reason: st.reason.clone(),
                    warn: false,
                    body: String::new(),
                }))
            } else {
                None
            }
        };
        if let Some((mode, payload)) = snapshot {
            cb(&mode, &payload);
        }
    }

    /// 预览文字变化（**整段替换**，不是追加）。
    pub fn on_preview_text(&self, cb: impl Fn(&str) + Send + Sync + 'static) {
        let cb: TextCb = Arc::new(cb);
        self.shared.listeners.lock().preview_text.push(Arc::clone(&cb));

        let current = {
            let st = self.shared.state.lock();
            if st.installed && !st.closed { Some(st.preview_text.clone()) } else { None }
        };
        if let Some(text) = current {
            cb(&text);
        }
    }

    /// 电平帧（30fps）。流式事件，没有"当前值"可投递。
    pub fn on_levels(&self, cb: impl Fn(&LevelFrame) + Send + Sync + 'static) {
        let cb: LevelCb = Arc::new(cb);
        self.shared.listeners.lock().levels.push(cb);
    }

    /// 主题档位变化（auto / light / dark）。
    pub fn on_theme(&self, cb: impl Fn(&str) + Send + Sync + 'static) {
        let cb: TextCb = Arc::new(cb);
        self.shared.listeners.lock().theme.push(Arc::clone(&cb));

        let current = {
            let st = self.shared.state.lock();
            if st.installed && !st.closed { Some(st.theme.clone()) } else { None }
        };
        if let Some(theme) = current {
            cb(&theme);
        }
    }

    /// 预览开关变化。
    pub fn on_preview_enabled(&self, cb: impl Fn(bool) + Send + Sync + 'static) {
        let cb: BoolCb = Arc::new(cb);
        self.shared.listeners.lock().preview_enabled.push(Arc::clone(&cb));

        let current = {
            let st = self.shared.state.lock();
            if st.installed && !st.closed { Some(st.show_preview) } else { None }
        };
        if let Some(v) = current {
            cb(v);
        }
    }

    /// 悬浮球显隐变化（false = 收球）。
    pub fn on_orb_visibility(&self, cb: impl Fn(bool) + Send + Sync + 'static) {
        let cb: BoolCb = Arc::new(cb);
        self.shared.listeners.lock().orb_visibility.push(Arc::clone(&cb));

        let current = {
            let st = self.shared.state.lock();
            if st.installed && !st.closed { Some(st.ui_mode == "orb") } else { None }
        };
        if let Some(v) = current {
            cb(v);
        }
    }

    /// 文字条显隐（true = 球收回了、框还留着；false = 保留期结束）。
    ///
    /// 球与框是两条计时：球什么时候收回查 dwell 表，框再留多久查文字条保留表
    /// —— 两张表都在 presenter 这边，覆盖层一个定时器都不写。
    pub fn on_textbar_visibility(&self, cb: impl Fn(bool) + Send + Sync + 'static) {
        let cb: BoolCb = Arc::new(cb);
        self.shared.listeners.lock().textbar_visibility.push(Arc::clone(&cb));

        let current = {
            let st = self.shared.state.lock();
            if st.installed && !st.closed { Some(st.textbar_held) } else { None }
        };
        if let Some(v) = current {
            cb(v);
        }
    }

    /// 通知流（**原样**转发，presenter 不在这里再翻译一遍 kind）。
    pub fn on_notification(&self, cb: impl Fn(&Notification) + Send + Sync + 'static) {
        let cb: NoteCb = Arc::new(cb);
        self.shared.listeners.lock().notification.push(cb);
    }

    // ------------------------------------------------------------ UI 调回来的动作

    /// 点球开始录音。返回（成功, 提示语）—— 提示语非空时球上冒一句。
    pub fn try_start_recording(&self) -> (bool, String) {
        let s = &self.shared;
        let result = s.core.try_start_recording();
        if result.ok {
            return (true, String::new());
        }

        // 被拒时只有"模型还在加载"值得冒一句：其余拒绝原因走通知流
        // （recording_rejected → rejected_bounce），球上已经看得到。
        let loading = s.core.state_snapshot().backend_health.is_loading();
        if loading {
            (false, HINT_MODEL_LOADING.to_string())
        } else {
            (false, String::new())
        }
    }

    /// 点球 / 热键停止录音（无返回值；后续由状态流推进）。
    pub fn try_stop_recording(&self) {
        self.shared.core.try_stop_recording();
    }

    /// 放弃当前这一轮。
    pub fn try_cancel_recording(&self) {
        let s = &self.shared;
        s.state.lock().pending_cancel = true;

        // 控制器拒了（压根没有在录的这一轮）就把标记收回去 ——
        // 否则下一次 processing → idle 会被误判成"用户取消"。
        let result = s.core.try_cancel_recording();
        if !result.ok {
            s.state.lock().pending_cancel = false;
        }
    }

    /// 文字条上当前文本的 `[start, start + len)` 段。
    ///
    /// 偏移按 UTF-16 单元算 —— 原生窗口的选区就是这么报的（一个汉字 / emoji
    /// 占的单元数与前端一致），所以这里不做「按字符」那种会错位的换算。
    ///
    /// 文字条此刻显示什么由 presenter 说了算（见 `State::bar_text`）：选区复制与
    /// 屏幕显示同源，装配层不需要自己记一份「最近一次推给文字条的内容」。
    pub fn bar_selection(&self, start: u32, len: u32) -> Option<String> {
        let text = self.shared.state.lock().bar_text.clone();
        if text.is_empty() {
            return None;
        }

        let units: Vec<u16> = text.encode_utf16().collect();
        let begin = (start as usize).min(units.len());
        let end = (begin + len as usize).min(units.len());
        if end <= begin {
            return None;
        }
        String::from_utf16(&units[begin..end]).ok()
    }

    /// 面板改了主题：重新读配置并当场推事件。
    ///
    /// 与 [`Self::reload_preview_enabled`] 同一个道理：配置只有一份（`Arc<Mutex<Config>>`），
    /// 这边不存第二份 —— 面板写完只发信号，值以配置为准。值没变就不推。
    pub fn reload_theme(&self) {
        let s = &self.shared;
        let theme = theme_of(&s.config.lock());
        let changed = {
            let mut st = s.state.lock();
            if st.closed {
                return;
            }
            let changed = st.theme != theme;
            // 只更新"订阅即投递"要用的那份缓存（它必须与配置一致），不是第二份真相。
            st.theme = theme.clone();
            changed
        };

        if changed {
            s.emit_theme(&theme);
        }
    }

    /// 把最近一次识别结果复制到剪贴板（「复制」按钮那条路）。
    ///
    /// 收到 presenter 上是因为 UI 阶段只跟 core / presenter 打交道，
    /// 不该让 UI 直接摸剪贴板。没装配剪贴板就返回 false —— 不假装复制成功：
    /// 用户点了没反应比明确失败更难查。
    pub fn try_copy_result(&self) -> bool {
        let s = &self.shared;
        let text = s.core.last_text();
        if text.is_empty() {
            return false;
        }

        // 走 core 的剪贴板而不是自己开一个：owner 窗口归创建它的那条长命线程，
        // 换个线程写会让"退出时归还所有权"这件事失去意义。
        match s.core.clipboard() {
            Some(clipboard) => clipboard.write_text(&text).ok,
            None => {
                get_logger("apps.voicebar").debug("没装配剪贴板,复制结果作罢");
                false
            }
        }
    }

    /// 用户主动关掉了错误提示（带原文的错误常驻态）。
    ///
    /// 返回**是否真的处理了** —— 只有"带原文的错误常驻态"才认这个动作：
    /// 录音中、正常结果态、普通错误态收到 dismiss 一律静默忽略（幂等），
    /// 免得误点把正在录的一轮收掉。
    pub fn on_dismissed(&self) -> bool {
        let s = &self.shared;
        {
            let mut st = s.state.lock();
            if st.closed {
                return false;
            }
            if st.mode != DisplayModes::ERROR || !st.can_copy {
                return false;
            }

            st.mode = DisplayModes::ORB.to_string();
            st.message.clear();
            st.text.clear();
            st.can_copy = false;
            st.reason.clear();
        }

        s.push_mode();
        true
    }

    /// 面板改了界面形态（四档单选）：当场兑现。
    ///
    /// 面板那边改配置是**即时**的，这边不能只写 config —— 球的显隐得当场兑现，
    /// 不然用户点了档位什么都没发生。值没变就不动作。
    pub fn apply_ui_mode(&self, mode: &str) {
        let s = &self.shared;
        let mut normalized = mode.trim().to_lowercase();
        if !Config::UI_MODES.contains(&normalized.as_str()) {
            normalized = "orb".to_string();
        }

        let changed = {
            let mut st = s.state.lock();
            if st.closed {
                return;
            }
            let changed = normalized != st.ui_mode;
            st.ui_mode = normalized.clone();
            changed
        };

        if !changed {
            return;
        }

        s.emit_orb_visibility(normalized == "orb");
    }

    /// 面板改了预览开关：重新读配置并当场推事件。
    ///
    /// 为什么**现读配置**而不是收面板传来的值：配置只有一份（`Arc<Mutex<Config>>`），
    /// 这边不存第二份 —— 面板写完只发一个"配置变了"的信号，值以配置为准
    /// （对齐 C# 的 `PreviewEnabledProvider`：`() => config.ShowPreview`）。
    /// 值没变就不推：同值空推只会让前端白刷一遍。
    pub fn reload_preview_enabled(&self) {
        let s = &self.shared;
        let enabled = s.config.lock().show_preview;
        let changed = {
            let mut st = s.state.lock();
            if st.closed {
                return;
            }
            let changed = st.show_preview != enabled;
            // 只更新"订阅即投递"要用的那份缓存（它必须与配置一致），不是第二份真相。
            st.show_preview = enabled;
            changed
        };

        if changed {
            s.emit_preview_enabled(enabled);
        }
    }
}

impl Drop for VoiceBarPresenter {
    fn drop(&mut self) {
        self.shutdown();
    }
}

// ---------------------------------------------------------------- 翻译

impl Shared {
    /// 把当前显示状态推出去 —— 显示状态的**唯一出口**。
    ///
    /// payload 统一带齐字段，由前端按 mode 取用：前端不猜"这一态该有什么字段"。
    fn push_mode(&self) {
        let (mode, payload) = {
            let st = self.state.lock();
            if st.closed {
                return;
            }
            (
                st.mode.clone(),
                DisplayPayload {
                    message: st.message.clone(),
                    text: st.text.clone(),
                    can_copy: st.can_copy,
                    reason: st.reason.clone(),
                    warn: false,
                    body: String::new(),
                },
            )
        };

        self.emit_display_mode(&mode, &payload);
    }

    fn push_preview(&self) {
        let preview = {
            let st = self.state.lock();
            if st.closed {
                return;
            }
            st.preview_text.clone()
        };
        self.emit_preview_text(&preview);
    }

    fn on_core_state(&self, state: AppState) {
        let (preview_changed, current, installed) = {
            let mut st = self.state.lock();
            if st.closed {
                return;
            }
            st.core_state = Some(state.clone());
            let preview = state.preview_text.clone();
            // 先记下"变没变"再进 enter_*：enter_expanding 会清空预览，
            // 推出去的是清空后的值（新一轮开始，预览条就该空着）。
            let preview_changed = preview != st.preview_text;
            st.preview_text = preview;
            (preview_changed, state.state.clone(), st.installed)
        };

        if !installed {
            return;
        }

        match current.as_str() {
            AppStates::RECORDING => self.enter_expanding(),
            AppStates::PROCESSING => self.enter_processing(),
            AppStates::IDLE => self.enter_idle(),
            AppStates::STARTING => self.enter_starting(),
            _ => {}
        }

        if preview_changed {
            self.push_preview();
        }
    }

    fn enter_expanding(&self) {
        let drop_bar = {
            let mut st = self.state.lock();
            if st.closed {
                return;
            }
            if st.mode == DisplayModes::EXPANDING || st.mode == DisplayModes::RECORDING {
                return;
            }

            // 新一轮录音：上一条的保留期当场作废 —— 多轮连着说时不必等上一条自己消失，
            // 框直接换成这一轮的内容。
            let drop_bar = st.textbar_held;
            st.textbar_held = false;
            st.textbar_token = st.textbar_token.wrapping_add(1);

            st.round_start = Some(Instant::now());
            st.round_failed = false;
            st.pending_cancel = false;
            st.message.clear();
            st.text.clear();
            st.can_copy = false;
            st.reason.clear();
            st.preview_text.clear();
            // 直接落到 recording：expanding 只是过渡态，前端自己演展开动画。
            st.mode = DisplayModes::RECORDING.to_string();
            drop_bar
        };

        if drop_bar {
            self.emit_textbar_visibility(false);
        }
        self.push_mode();
    }

    fn enter_processing(&self) {
        {
            let mut st = self.state.lock();
            if st.closed {
                return;
            }
            if st.mode != DisplayModes::EXPANDING && st.mode != DisplayModes::RECORDING {
                return;
            }

            st.mode = DisplayModes::PROCESSING.to_string();
            st.message = TEXT_PROCESSING.to_string();
        }

        self.push_mode();
    }

    fn enter_idle(&self) {
        // 结果态的正文用**最终识别文本**。在锁外读：core 那边可能正在收尾，
        // 持锁去问它等于让两条线程互相等。
        let last_text = self.core.last_text();

        let (mode, dwell_key) = {
            let mut st = self.state.lock();
            if st.closed {
                return;
            }

            let dwell_key = if st.mode == DisplayModes::EXPANDING || st.mode == DisplayModes::RECORDING {
                // 录音中回到 idle = 这一轮被放弃
                st.mode = DisplayModes::CANCELLED.to_string();
                st.message = TEXT_CANCELLED.to_string();
                st.text.clear();
                st.can_copy = false;
                Some(DisplayModes::CANCELLED.to_string())
            } else if st.mode == DisplayModes::PROCESSING {
                if st.pending_cancel {
                    st.mode = DisplayModes::CANCELLED.to_string();
                    st.message = TEXT_CANCELLED.to_string();
                    st.text.clear();
                    st.can_copy = false;
                    Some(DisplayModes::CANCELLED.to_string())
                } else if st.round_failed {
                    // 这一轮已经以失败告终（错误态在等着用户）：别再用"结果"盖掉。
                    return;
                } else {
                    st.mode = DisplayModes::RESULT.to_string();
                    st.message = TEXT_RESULT.to_string();
                    st.text = last_text;
                    st.can_copy = false;
                    Some(DisplayModes::RESULT.to_string())
                }
            } else if st.mode == DisplayModes::STARTING {
                // 模型就绪：回球形态
                st.mode = DisplayModes::ORB.to_string();
                st.message.clear();
                None
            } else {
                return;
            };

            (st.mode.clone(), dwell_key)
        };

        self.push_mode();

        // 终态统一查表：停多久、到点回哪，dwell 表说了算。
        if let Some(key) = dwell_key {
            self.schedule_dwell(&mode, &key);
        }
    }

    fn enter_starting(&self) {
        {
            let mut st = self.state.lock();
            if st.closed {
                return;
            }
            if st.mode == DisplayModes::EXPANDING
                || st.mode == DisplayModes::RECORDING
                || st.mode == DisplayModes::PROCESSING
            {
                return;
            }

            let health = st.core_state.as_ref().map(|c| c.backend_health.clone());
            match health {
                Some(h) if h.is_failed() => {
                    // 失败态由 backend_load_failed 通知 / 启动态负责，别在这儿覆盖文案。
                    return;
                }
                Some(h) if h.is_ready() => {
                    st.mode = DisplayModes::ORB.to_string();
                    st.message.clear();
                }
                _ => {
                    st.mode = DisplayModes::STARTING.to_string();
                    st.message.clear();
                }
            }
        }

        self.push_mode();
    }

    fn on_notification(&self, note: &Notification) {
        // 先原样转发给 UI（UI 想按 kind 自己分支就分支），再翻译成显示状态。
        self.emit_notification(note);

        match note.kind.as_str() {
            kinds::RECORDING_REJECTED => self.enter_rejected(note),
            // 录音器起不来：状态流会跟着退回 idle，但「录音中 → idle」在 presenter 眼里
            // 是"这一轮被放弃"（已取消），会把错误盖掉 —— 所以失败必须由通知先进错误态。
            kinds::RECORDING_FAILED => self.enter_error(note, String::new()),
            kinds::ASR_FAILED => self.enter_error(note, String::new()),
            kinds::INJECT_FAILED => self.enter_error(note, field_text(note, FIELD_TEXT)),
            kinds::MODIFIER_WAIT => self.enter_modifier_wait(note),
            kinds::BACKEND_LOAD_FAILED | kinds::BACKEND_SWITCH_FAILED => self.enter_backend_failed(note),
            _ => {}
        }
    }

    /// 注入在等用户松开修饰键（识别太快、手指还在修饰键上）。
    ///
    /// 这是**瞬态显示覆盖**：状态位仍是 processing（松开后自然流转 result），
    /// 不改常驻字段，免得 result 流转时还要清理。
    fn enter_modifier_wait(&self, note: &Notification) {
        {
            let st = self.state.lock();
            if st.closed || st.mode != DisplayModes::PROCESSING {
                return;
            }
        }

        // 正文用通知带来的**最终识别文本**（等键发生在识别完成后，它就是
        // 即将贴出去的那份）—— 不用预览拼接版：预览与整段识别可能有差异，
        // 显示必须与事实一致。
        let payload = DisplayPayload {
            message: note.message.clone(),
            text: TEXT_MODIFIER_WAIT.to_string(),
            can_copy: false,
            reason: String::new(),
            warn: true,
            body: field_text(note, FIELD_TEXT),
        };
        self.emit_display_mode(DisplayModes::PROCESSING, &payload);
    }

    fn enter_error(&self, note: &Notification, text: String) {
        let can_copy = {
            let mut st = self.state.lock();
            if st.closed {
                return;
            }

            st.round_failed = true;
            st.mode = DisplayModes::ERROR.to_string();
            st.message = note.message.clone();
            st.can_copy = !text.trim().is_empty();
            st.text = text;
            st.reason = field_text(note, FIELD_REASON);
            st.can_copy
        };

        self.push_mode();

        // 带原文的错误态**无自动转移**（表里的值是 None）：用户要反复点「复制」
        // 重试，自动收回会把重试的口子堵上。
        if can_copy {
            self.schedule_dwell(DisplayModes::ERROR, DisplayModes::ERROR_WITH_TEXT);
        } else {
            self.schedule_dwell(DisplayModes::ERROR, DisplayModes::ERROR);
        }
    }

    fn enter_rejected(&self, note: &Notification) {
        {
            let mut st = self.state.lock();
            if st.closed {
                return;
            }

            st.mode = DisplayModes::REJECTED.to_string();
            st.message = note.message.clone();
            st.reason = field_text(note, FIELD_REASON);
            st.text.clear();
            st.can_copy = false;
        }

        self.push_mode();

        // 被拒的状态本身只停 0.6s（hint 气泡的淡出是纯视觉，留前端）。
        self.schedule_dwell(DisplayModes::REJECTED, DisplayModes::REJECTED);
    }

    fn enter_backend_failed(&self, note: &Notification) {
        {
            let mut st = self.state.lock();
            if st.closed {
                return;
            }
            if st.mode == DisplayModes::EXPANDING
                || st.mode == DisplayModes::RECORDING
                || st.mode == DisplayModes::PROCESSING
            {
                return;
            }

            st.mode = DisplayModes::ERROR.to_string();
            st.message = note.message.clone();
            st.text.clear();
            st.can_copy = false;
        }

        self.push_mode();
        self.schedule_dwell(DisplayModes::ERROR, DisplayModes::ERROR);
    }

    fn on_levels(&self, frame: LevelFrame) {
        let elapsed = {
            let st = self.state.lock();
            if st.closed || !st.installed {
                return;
            }
            if st.mode != DisplayModes::EXPANDING && st.mode != DisplayModes::RECORDING {
                return;
            }

            // 计时从 presenter 自己进录音那一刻算，不信录音器的 elapsed：
            // 录音器可能比状态流早启动 / 晚收尾，两边各算各的会让进度条跳。
            st.round_start.map(|t| Instant::now().saturating_duration_since(t).as_secs_f64()).unwrap_or(0.0)
        };

        let out = LevelFrame { levels: frame.levels, elapsed: elapsed.max(0.0) };
        self.emit_levels(&out);
    }

    // ------------------------------------------------------------ dwell

    /// 按 dwell 表排一次自动转移。
    ///
    /// `mode` 是**排表时**的状态，`key` 是表里的键：带原文的错误态和普通错误态
    /// 是同一个 mode，查表用的键不一样，所以分开传。排新表只覆盖期待值，
    /// 不去取消旧表的线程 —— 旧线程到点时 token / mode 对不上自然作废。
    fn schedule_dwell(&self, mode: &str, key: &str) {
        if key.is_empty() {
            return;
        }

        // None = 无自动转移（带原文的错误态）：不排。
        let Some(seconds) = DisplayProtocol::dwell_for(key) else {
            return;
        };

        let token = {
            let mut st = self.state.lock();
            if st.closed || st.mode != mode {
                return;
            }
            st.dwell_token = st.dwell_token.wrapping_add(1);
            st.dwell_expect = Some((mode.to_string(), key.to_string()));
            st.dwell_token
        };

        let weak = self.weak_self.lock().clone();
        let spawned = std::thread::Builder::new().name("voicebar-dwell".into()).spawn(move || {
            std::thread::sleep(Duration::from_secs_f64(seconds));
            if let Some(shared) = weak.upgrade() {
                shared.on_dwell_expired(token);
            }
        });
        if let Err(ex) = spawned {
            get_logger("apps.voicebar").warning(format!("dwell 定时线程起不来({ex}),本次自动收回作废"));
        }
    }

    fn on_dwell_expired(&self, token: u64) {
        let (drop_bar, hold) = {
            let mut st = self.state.lock();
            if st.closed {
                return;
            }

            // 到点先比：token 对不上（期间排过新表）或 mode 对不上（期间有新事实）
            // → 本次转移作废。不做"到处显式取消定时器"那套 —— 比一下就够了。
            let key = match &st.dwell_expect {
                Some((mode, key)) if st.dwell_token == token && *mode == st.mode => key.clone(),
                _ => return,
            };

            st.dwell_expect = None;
            st.mode = DisplayModes::ORB.to_string();
            st.message.clear();
            st.text.clear();
            st.can_copy = false;
            st.reason.clear();
            st.preview_text.clear();

            // 球收回了，框再留多久查保留表；框上本来就没内容时不留（空框没什么可留的）。
            let seconds = DisplayProtocol::textbar_hold_for(&key)
                .filter(|_| !st.bar_text.trim().is_empty());
            let drop_bar = st.textbar_held && seconds.is_none();
            // 不留框时旧表当场作废（保留期没走完就来了一个不留框的终态）。
            st.textbar_held = seconds.is_some();
            st.textbar_token = st.textbar_token.wrapping_add(1);
            (drop_bar, seconds.map(|seconds| (seconds, st.textbar_token)))
        };

        // 先让前端知道框的去留，再推 orb —— 反过来的话前端收到 orb 的那一刻框已经开始淡出。
        if drop_bar {
            self.emit_textbar_visibility(false);
        }
        if hold.is_some() {
            self.emit_textbar_visibility(true);
        }
        self.push_mode();

        // 回球形态后：orb 档窗口自然留着（前端收回球形态）；
        // 无球档（resident / on_demand）由 host 层在 orb 时把窗口藏掉。
        if let Some((seconds, token)) = hold {
            self.schedule_textbar_hold(seconds, token);
        }
    }

    /// 排文字条保留期：到点把框收掉（球早一步已经收回）。
    fn schedule_textbar_hold(&self, seconds: f64, token: u64) {
        let weak = self.weak_self.lock().clone();
        let spawned = std::thread::Builder::new().name("voicebar-textbar-hold".into()).spawn(move || {
            std::thread::sleep(Duration::from_secs_f64(seconds));
            if let Some(shared) = weak.upgrade() {
                shared.on_textbar_expired(token);
            }
        });
        if let Err(ex) = spawned {
            get_logger("apps.voicebar").warning(format!("文字条保留定时线程起不来({ex}),本次自动消失作废"));
        }
    }

    fn on_textbar_expired(&self, token: u64) {
        {
            let mut st = self.state.lock();
            // token 对不上 = 期间有新一轮录音顶掉了它。
            if st.closed || !st.textbar_held || st.textbar_token != token {
                return;
            }
            st.textbar_held = false;
            st.bar_text.clear();
        }

        self.emit_textbar_visibility(false);
    }

    // ------------------------------------------------------------ 事件分发

    fn emit_display_mode(&self, mode: &str, payload: &DisplayPayload) {
        // 文字条文本与推送同源写入：屏幕上演什么，选区复制就取什么。
        {
            let mut st = self.state.lock();
            // 框还在保留期：屏幕上的框仍是上一轮的内容，bar_text 必须跟着屏幕走，
            // 不能被空载荷清掉（新一轮录音进来之前 textbar_held 已经是 false，
            // 那时照常覆写）。
            let keep = st.textbar_held;
            if !keep {
                st.bar_text = bar_text_of(mode, payload, st.show_preview);
            }
        }

        let targets: Vec<ModeCb> = self.listeners.lock().display_mode.clone();
        for cb in targets {
            guarded("display_mode", || cb(mode, payload));
        }
    }

    fn emit_preview_text(&self, text: &str) {
        let targets: Vec<TextCb> = self.listeners.lock().preview_text.clone();
        for cb in targets {
            guarded("preview_text", || cb(text));
        }
    }

    fn emit_levels(&self, frame: &LevelFrame) {
        let targets: Vec<LevelCb> = self.listeners.lock().levels.clone();
        for cb in targets {
            guarded("levels", || cb(frame));
        }
    }

    fn emit_theme(&self, theme: &str) {
        let targets: Vec<TextCb> = self.listeners.lock().theme.clone();
        for cb in targets {
            guarded("theme", || cb(theme));
        }
    }

    fn emit_preview_enabled(&self, enabled: bool) {
        let targets: Vec<BoolCb> = self.listeners.lock().preview_enabled.clone();
        for cb in targets {
            guarded("preview_enabled", || cb(enabled));
        }
    }

    fn emit_orb_visibility(&self, visible: bool) {
        let targets: Vec<BoolCb> = self.listeners.lock().orb_visibility.clone();
        for cb in targets {
            guarded("orb_visibility", || cb(visible));
        }
    }

    fn emit_textbar_visibility(&self, visible: bool) {
        let targets: Vec<BoolCb> = self.listeners.lock().textbar_visibility.clone();
        for cb in targets {
            guarded("textbar_visibility", || cb(visible));
        }
    }

    fn emit_notification(&self, note: &Notification) {
        let targets: Vec<NoteCb> = self.listeners.lock().notification.clone();
        for cb in targets {
            guarded("notification", || cb(note));
        }
    }
}

/// 文字条此刻显示的可选文本。
///
/// 与覆盖层文字条取的是**同一批字段**（前端只是照着演）：等松键的瞬态覆盖正文在
/// `body`（`text` 那一格放的是胶囊短词）；结果态与带原文的错误态在 `text`；
/// 没有原文的错误态与取消态放的是文案 `message`；其余态文字条上没有可选文本。
/// 预览关着时文字条整块不显示，自然也没有可选文本。
///
/// 规则只此一处：屏幕上演什么、选区复制取什么，同出一源。
fn bar_text_of(mode: &str, payload: &DisplayPayload, show_preview: bool) -> String {
    if !show_preview {
        return String::new();
    }
    if payload.warn {
        return payload.body.clone();
    }
    match mode {
        DisplayModes::RESULT => payload.text.clone(),
        DisplayModes::ERROR => {
            if payload.can_copy {
                payload.text.clone()
            } else {
                payload.message.clone()
            }
        }
        DisplayModes::CANCELLED => payload.message.clone(),
        _ => String::new(),
    }
}

/// 配置里的主题档位（空 → `auto`）。
///
/// 构造与运行期重读共用这一处：主题只有一条推送路径，取值的规则也只该有一份。
fn theme_of(cfg: &Config) -> String {
    if cfg.theme.is_empty() {
        "auto".to_string()
    } else {
        cfg.theme.clone()
    }
}

/// 取通知字段（没有就空串）。
fn field_text(note: &Notification, key: &str) -> String {
    note.fields.get(key).cloned().unwrap_or_default()
}

/// 一个订阅者炸了不该带垮触发它的那条后台线程（对齐 notify.rs / levels.rs）。
fn guarded(what: &str, f: impl FnOnce()) {
    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).is_err() {
        get_logger("apps.voicebar").error(format!("订阅者回调 panic（{what}），已拦下"));
    }
}

// ---------------------------------------------------------------- 测试

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::BackendHealth;
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicBool, Ordering};

    /// 假 core：只记账，不录音不识别。
    struct FakeCore {
        state: Mutex<AppState>,
        last_text: Mutex<String>,
        state_subs: Mutex<Vec<Box<dyn Fn(&AppState) + Send + Sync>>>,
        level_subs: Mutex<Vec<Box<dyn Fn(&LevelFrame) + Send + Sync>>>,
        start_result: Mutex<CommandResult>,
        cancel_result: Mutex<CommandResult>,
        clipboard: Mutex<Option<Arc<dyn Clipboard>>>,
    }

    impl FakeCore {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                state: Mutex::new(AppState::default()),
                last_text: Mutex::new(String::new()),
                state_subs: Mutex::new(Vec::new()),
                level_subs: Mutex::new(Vec::new()),
                start_result: Mutex::new(CommandResult::ok()),
                cancel_result: Mutex::new(CommandResult::ok()),
                clipboard: Mutex::new(None),
            })
        }

        fn with_state(&self, state: &str) {
            self.notify_state(AppState { state: state.to_string(), ..AppState::default() });
        }

        fn notify_state(&self, snapshot: AppState) {
            *self.state.lock() = snapshot;
            let snapshot = self.state.lock().clone();
            let subs = self.state_subs.lock();
            for cb in subs.iter() {
                cb(&snapshot);
            }
        }

        fn notify_levels(&self, frame: LevelFrame) {
            let subs = self.level_subs.lock();
            for cb in subs.iter() {
                cb(&frame);
            }
        }

        fn note(kind: &str, message: &str, fields: &[(&str, &str)]) -> Notification {
            Notification {
                level: "warning".to_string(),
                kind: kind.to_string(),
                message: message.to_string(),
                fields: fields.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect::<HashMap<_, _>>(),
                timestamp: std::time::SystemTime::now(),
            }
        }
    }

    impl PresenterCore for FakeCore {
        fn state_snapshot(&self) -> AppState {
            self.state.lock().clone()
        }

        fn subscribe_state(&self, callback: Box<dyn Fn(&AppState) + Send + Sync>) {
            self.state_subs.lock().push(callback);
            let snapshot = self.state.lock().clone();
            let subs = self.state_subs.lock();
            if let Some(cb) = subs.last() {
                cb(&snapshot);
            }
        }

        fn subscribe_levels(&self, callback: Box<dyn Fn(&LevelFrame) + Send + Sync>) {
            self.level_subs.lock().push(callback);
        }

        fn try_start_recording(&self) -> CommandResult {
            self.start_result.lock().clone()
        }

        fn try_stop_recording(&self) {}

        fn try_cancel_recording(&self) -> CommandResult {
            self.cancel_result.lock().clone()
        }

        fn last_text(&self) -> String {
            self.last_text.lock().clone()
        }

        fn clipboard(&self) -> Option<Arc<dyn Clipboard>> {
            self.clipboard.lock().clone()
        }
    }

    /// 假剪贴板：只记写了什么。
    #[derive(Default)]
    struct FakeClipboard {
        written: Mutex<Vec<String>>,
    }

    impl Clipboard for FakeClipboard {
        fn read_text(&self) -> Result<Option<String>, String> {
            Ok(None)
        }

        fn write_text(&self, text: &str) -> crate::traits::ClipboardResult {
            self.written.lock().push(text.to_string());
            crate::traits::ClipboardResult::success()
        }

        fn sequence_number(&self) -> u32 {
            0
        }

        fn release_ownership(&self) {}
    }

    type ModeLog = Arc<Mutex<Vec<(String, DisplayPayload)>>>;

    fn make(core: Arc<FakeCore>) -> (VoiceBarPresenter, ModeLog) {
        let config = Arc::new(Mutex::new(Config::defaults()));
        let presenter = VoiceBarPresenter::with_core(core, config, NotificationHub::new(None));
        let log: ModeLog = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&log);
        presenter.on_display_mode(move |mode, payload| sink.lock().push((mode.to_string(), payload.clone())));
        (presenter, log)
    }

    fn modes(log: &ModeLog) -> Vec<String> {
        log.lock().iter().map(|(m, _)| m.clone()).collect()
    }

    #[test]
    fn 录音到结果走完整条链() {
        let core = FakeCore::new();
        let (presenter, log) = make(Arc::clone(&core));
        presenter.install();
        *core.last_text.lock() = "你好".to_string();

        core.with_state(AppStates::RECORDING);
        core.with_state(AppStates::PROCESSING);
        core.with_state(AppStates::IDLE);

        assert_eq!(modes(&log), vec!["starting", "recording", "processing", "result_terminal"]);
        let last = log.lock().last().cloned().unwrap();
        assert_eq!(last.1.message, "已输入");
        assert_eq!(last.1.text, "你好");
        assert!(!last.1.can_copy);
    }

    #[test]
    fn 带原文的错误态不排_dwell_且认_dismiss() {
        let core = FakeCore::new();
        let (presenter, log) = make(Arc::clone(&core));
        presenter.install();
        core.with_state(AppStates::RECORDING);
        core.with_state(AppStates::PROCESSING);

        let note = FakeCore::note(kinds::INJECT_FAILED, "没贴出去", &[(FIELD_TEXT, "原文"), (FIELD_REASON, "keys_not_sent")]);
        presenter.shared.on_notification(&note);

        let last = log.lock().last().cloned().unwrap();
        assert_eq!(last.0, "error_terminal");
        assert_eq!(last.1.text, "原文");
        assert!(last.1.can_copy);
        assert_eq!(last.1.reason, "keys_not_sent");

        // 常驻：dwell 表里这一档是"不排"。
        assert!(presenter.shared.state.lock().dwell_expect.is_none());

        // 普通态不认 dismiss（幂等）。
        core.with_state(AppStates::RECORDING);
        assert!(!presenter.on_dismissed());

        // 回到带原文的错误态才认。
        core.with_state(AppStates::PROCESSING);
        presenter.shared.on_notification(&note);
        assert!(presenter.on_dismissed());
        assert_eq!(presenter.current_mode(), "orb");
        assert!(!presenter.on_dismissed(), "第二次是幂等的");
    }

    #[test]
    fn 录音中取消走已取消终态() {
        let core = FakeCore::new();
        let (presenter, log) = make(Arc::clone(&core));
        presenter.install();
        core.with_state(AppStates::RECORDING);
        presenter.try_cancel_recording();
        core.with_state(AppStates::IDLE);

        let last = log.lock().last().cloned().unwrap();
        assert_eq!(last.0, "cancelled_terminal");
        assert_eq!(last.1.message, "已取消");
    }

    #[test]
    fn modifier_wait_是瞬态覆盖() {
        let core = FakeCore::new();
        let (presenter, log) = make(Arc::clone(&core));
        presenter.install();
        core.with_state(AppStates::RECORDING);
        core.with_state(AppStates::PROCESSING);

        let note = FakeCore::note(kinds::MODIFIER_WAIT, "等你松开按键", &[(FIELD_TEXT, "最终文本")]);
        presenter.shared.on_notification(&note);

        let last = log.lock().last().cloned().unwrap();
        assert_eq!(last.0, "processing");
        assert!(last.1.warn);
        assert_eq!(last.1.text, "等你松键");
        assert_eq!(last.1.body, "最终文本");

        // 常驻字段没被改：result 流转时不用清理。
        assert_eq!(presenter.current_mode(), "processing");
    }

    #[test]
    fn 开始录音被拒且模型加载中时冒提示语() {
        let core = FakeCore::new();
        let (presenter, _log) = make(Arc::clone(&core));
        presenter.install();
        *core.start_result.lock() = CommandResult::rejected("busy", "已经在录音了");

        let (ok, hint) = presenter.try_start_recording();
        assert!(!ok);
        assert_eq!(hint, "模型加载中…");

        *core.state.lock() = AppState {
            state: AppStates::IDLE.to_string(),
            backend_health: BackendHealth::ready(),
            ..AppState::default()
        };
        let (ok, hint) = presenter.try_start_recording();
        assert!(!ok);
        assert!(hint.is_empty(), "就绪之后被拒不冒提示语");
    }

    #[test]
    fn 界面形态没变就不动作() {
        let core = FakeCore::new();
        let (presenter, _log) = make(Arc::clone(&core));
        presenter.install();

        let seen = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&seen);
        presenter.on_orb_visibility(move |v| flag.store(v, Ordering::SeqCst));

        presenter.apply_ui_mode("orb");
        assert!(seen.load(Ordering::SeqCst), "订阅即投递当前值");

        presenter.apply_ui_mode("resident");
        assert!(!seen.load(Ordering::SeqCst));
    }

    #[test]
    fn 电平只在录音态推() {
        let core = FakeCore::new();
        let (presenter, _log) = make(Arc::clone(&core));
        presenter.install();

        let count = Arc::new(Mutex::new(0usize));
        let sink = Arc::clone(&count);
        presenter.on_levels(move |_f| *sink.lock() += 1);

        core.notify_levels(LevelFrame { levels: vec![0.5], elapsed: 0.1 });
        assert_eq!(*count.lock(), 0, "还没录音，不该推");

        core.with_state(AppStates::RECORDING);
        core.notify_levels(LevelFrame { levels: vec![0.5], elapsed: 0.1 });
        assert_eq!(*count.lock(), 1);
    }

    #[test]
    fn dwell_到点回球_中途换态则作废() {
        let core = FakeCore::new();
        let (presenter, _log) = make(Arc::clone(&core));
        presenter.install();

        let note = FakeCore::note(kinds::RECORDING_REJECTED, "已经在录音了", &[(FIELD_REASON, "already_recording")]);

        // 被拒：排一张 0.6s 的表；期间有新事实（进录音）→ 这张表到点也作废。
        presenter.shared.on_notification(&note);
        assert_eq!(presenter.current_mode(), "rejected_bounce");
        core.with_state(AppStates::RECORDING);
        std::thread::sleep(Duration::from_millis(900));
        assert_eq!(presenter.current_mode(), "recording", "中途换态,旧表作废");

        // 没人打扰的这张表：到点回球。
        presenter.shared.on_notification(&note);
        assert_eq!(presenter.current_mode(), "rejected_bounce");
        std::thread::sleep(Duration::from_millis(900));
        assert_eq!(presenter.current_mode(), "orb", "到点回球");
    }

    #[test]
    fn 球立刻收回_文字条按保留表多留一段() {
        let core = FakeCore::new();
        let (presenter, _log) = make(Arc::clone(&core));
        presenter.install();

        let seen = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&seen);
        presenter.on_textbar_visibility(move |v| sink.lock().push(v));
        assert_eq!(seen.lock().as_slice(), [false], "订阅即投递当前值");

        *core.last_text.lock() = "你好".to_string();
        core.with_state(AppStates::RECORDING);
        core.with_state(AppStates::PROCESSING);
        core.with_state(AppStates::IDLE);

        // 球那张表是 0：文字一注入就收回；框进保留期。
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(presenter.current_mode(), "orb", "球立刻收回");
        assert_eq!(seen.lock().as_slice(), [false, true], "框进入保留期");
        // 框还在屏幕上：选区复制取到的仍是这一轮的内容。
        assert_eq!(presenter.bar_selection(0, 2).as_deref(), Some("你好"));

        // 成功态的保留是 1.5s。
        std::thread::sleep(Duration::from_millis(1600));
        assert_eq!(seen.lock().as_slice(), [false, true, false], "保留期结束，框消失");
        assert!(presenter.bar_selection(0, 2).is_none(), "框没了就没有可选文本");
    }

    #[test]
    fn 多轮连说时新一轮顶掉上一条文字条() {
        let core = FakeCore::new();
        let (presenter, _log) = make(Arc::clone(&core));
        presenter.install();

        let seen = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&seen);
        presenter.on_textbar_visibility(move |v| sink.lock().push(v));

        *core.last_text.lock() = "第一轮".to_string();
        core.with_state(AppStates::RECORDING);
        core.with_state(AppStates::PROCESSING);
        core.with_state(AppStates::IDLE);
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(seen.lock().as_slice(), [false, true], "上一条进了保留期");

        // 上一条还在保留期，新一轮就开口了。
        core.with_state(AppStates::RECORDING);
        assert_eq!(seen.lock().as_slice(), [false, true, false], "新一轮当场顶掉上一条");
        assert!(presenter.bar_selection(0, 3).is_none(), "框上已经是这一轮的内容");

        // 上一条那张保留表到点也不能再动这一轮。
        std::thread::sleep(Duration::from_millis(1600));
        assert_eq!(seen.lock().as_slice(), [false, true, false], "旧表到点作废");
        assert_eq!(presenter.current_mode(), "recording");
    }

    #[test]
    fn 复制结果走_core_的剪贴板() {
        let core = FakeCore::new();
        let (presenter, _log) = make(Arc::clone(&core));
        presenter.install();

        assert!(!presenter.try_copy_result(), "没有文本可复制");

        *core.last_text.lock() = "识别结果".to_string();
        assert!(!presenter.try_copy_result(), "没装配剪贴板就不假装成功");

        let clipboard = Arc::new(FakeClipboard::default());
        *core.clipboard.lock() = Some(clipboard.clone());
        assert!(presenter.try_copy_result());
        assert_eq!(clipboard.written.lock().as_slice(), ["识别结果"]);
    }

    /// 面板侧的假配置：**写的就是胶囊那一份 `Arc<Mutex<Config>>`**（配置只有一份），
    /// 只把"保存"记成次数，不落盘。
    struct FakePanelConfig {
        inner: Arc<Mutex<Config>>,
        saves: Arc<Mutex<usize>>,
    }

    impl crate::panel::PanelConfig for FakePanelConfig {
        fn theme(&self) -> String {
            self.inner.lock().theme.clone()
        }
        fn set_theme(&self, value: &str) {
            self.inner.lock().theme = value.to_string();
        }
        fn ui_mode(&self) -> String {
            self.inner.lock().ui_mode.clone()
        }
        fn set_ui_mode(&self, value: &str) {
            self.inner.lock().ui_mode = value.to_string();
        }
        fn show_preview(&self) -> bool {
            self.inner.lock().show_preview
        }
        fn set_show_preview(&self, value: bool) {
            self.inner.lock().show_preview = value;
        }
        fn restore_clipboard(&self) -> bool {
            self.inner.lock().restore_clipboard
        }
        fn set_restore_clipboard(&self, value: bool) {
            self.inner.lock().restore_clipboard = value;
        }
        fn hotkey(&self) -> String {
            self.inner.lock().hotkey.clone()
        }
        fn save(&self) {
            *self.saves.lock() += 1;
        }
    }

    impl crate::panel::PanelCore for FakeCore {
        fn state_snapshot(&self) -> AppState {
            self.state.lock().clone()
        }

        fn subscribe_state(&self, callback: Box<dyn Fn(&AppState) + Send + Sync>) {
            self.state_subs.lock().push(callback);
            let snapshot = self.state.lock().clone();
            let subs = self.state_subs.lock();
            if let Some(cb) = subs.last() {
                cb(&snapshot);
            }
        }

        fn switch_model(&self, _model_tag: &str) {}

        fn switch_backend(&self, _kind: &str) {}
    }

    #[test]
    fn 面板改预览开关_胶囊当场推事件() {
        use crate::panel::{PanelCore, PanelPresenter};

        let core = FakeCore::new();
        // 配置只有一份：面板写的与胶囊读的是同一个句柄。
        let config = Arc::new(Mutex::new(Config::defaults()));
        let presenter = Arc::new(VoiceBarPresenter::with_core(
            Arc::clone(&core) as Arc<dyn PresenterCore>,
            Arc::clone(&config),
            NotificationHub::new(None),
        ));
        presenter.install();

        let saves = Arc::new(Mutex::new(0usize));
        let panel = PanelPresenter::new(
            Arc::clone(&core) as Arc<dyn PanelCore>,
            Some(Arc::new(FakePanelConfig { inner: Arc::clone(&config), saves: Arc::clone(&saves) })),
            NotificationHub::new(None),
        );
        panel.install();

        // 装配层（voice-mikon-app 的 install_windows）就是这么接的。
        let for_reload = Arc::clone(&presenter);
        panel.on_preview_changed(move || for_reload.reload_preview_enabled());

        let seen = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&seen);
        presenter.on_preview_enabled(move |v| sink.lock().push(v));
        assert_eq!(seen.lock().as_slice(), [true], "订阅即投递当前值");

        panel.set_preview(false);
        assert_eq!(seen.lock().as_slice(), [true, false], "面板一改，胶囊当场收到");
        assert!(!config.lock().show_preview, "面板写的值胶囊这边现读得到");
        assert_eq!(*saves.lock(), 1, "配置照常存盘");

        panel.set_preview(false);
        assert_eq!(seen.lock().as_slice(), [true, false], "同值不重复推");

        panel.set_preview(true);
        assert_eq!(seen.lock().as_slice(), [true, false, true]);
    }

    #[test]
    fn 面板改主题_胶囊当场推事件() {
        use crate::panel::{PanelCore, PanelPresenter};

        let core = FakeCore::new();
        let config = Arc::new(Mutex::new(Config::defaults()));
        let presenter = Arc::new(VoiceBarPresenter::with_core(
            Arc::clone(&core) as Arc<dyn PresenterCore>,
            Arc::clone(&config),
            NotificationHub::new(None),
        ));
        presenter.install();

        let saves = Arc::new(Mutex::new(0usize));
        let panel = PanelPresenter::new(
            Arc::clone(&core) as Arc<dyn PanelCore>,
            Some(Arc::new(FakePanelConfig { inner: Arc::clone(&config), saves: Arc::clone(&saves) })),
            NotificationHub::new(None),
        );
        panel.install();

        // 装配层（voice-mikon-app 的 install_windows）就是这么接的：面板只发信号，值以配置为准。
        let for_reload = Arc::clone(&presenter);
        panel.on_theme(move |_theme| for_reload.reload_theme());

        let seen = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&seen);
        presenter.on_theme(move |t| sink.lock().push(t.to_string()));
        assert_eq!(seen.lock().as_slice(), ["auto"], "订阅即投递当前值");

        panel.set_theme("dark");
        assert_eq!(seen.lock().as_slice(), ["auto", "dark"], "面板一改，胶囊当场收到");
        assert_eq!(config.lock().theme, "dark", "面板写的值胶囊这边现读得到");

        panel.set_theme("dark");
        assert_eq!(seen.lock().as_slice(), ["auto", "dark"], "同值不重复推");

        panel.set_theme("light");
        assert_eq!(seen.lock().as_slice(), ["auto", "dark", "light"]);

        // 运行期改过之后才订阅的人，拿到的必须是当前值而不是构造时的旧值。
        let late = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&late);
        presenter.on_theme(move |t| sink.lock().push(t.to_string()));
        assert_eq!(late.lock().as_slice(), ["light"]);
    }

    #[test]
    fn 文字条选区取的是当前显示的文本() {
        let core = FakeCore::new();
        let (presenter, _log) = make(Arc::clone(&core));
        presenter.install();

        assert!(presenter.bar_selection(0, 2).is_none(), "文字条空着时没有可选文本");

        core.with_state(AppStates::RECORDING);
        core.with_state(AppStates::PROCESSING);
        *core.last_text.lock() = "你好世界".to_string();
        core.with_state(AppStates::IDLE);

        assert_eq!(presenter.bar_selection(0, 2).as_deref(), Some("你好"));
        assert_eq!(presenter.bar_selection(2, 2).as_deref(), Some("世界"));
        assert_eq!(presenter.bar_selection(3, 99).as_deref(), Some("界"), "越界截到末尾");
        assert!(presenter.bar_selection(4, 2).is_none(), "选区落在文本之外");

        // 瞬态覆盖（等松键）期间文字条上显示的是 body —— 选区复制跟着屏幕走。
        core.with_state(AppStates::RECORDING);
        core.with_state(AppStates::PROCESSING);
        let note = FakeCore::note(kinds::MODIFIER_WAIT, "等你松开按键", &[(FIELD_TEXT, "最终文本")]);
        presenter.shared.on_notification(&note);
        assert_eq!(presenter.bar_selection(0, 4).as_deref(), Some("最终文本"));

        // 新一轮开始、文字条清空之后，选区复制不该再拿到上一轮的话。
        core.with_state(AppStates::RECORDING);
        assert!(presenter.bar_selection(0, 2).is_none());

        // 预览关着 → 文字条整块不显示，也就没有可选文本。
        core.with_state(AppStates::PROCESSING);
        *core.last_text.lock() = "关掉预览也拿得到吗".to_string();
        core.with_state(AppStates::IDLE);
        assert_eq!(presenter.bar_selection(0, 2).as_deref(), Some("关掉"));
        presenter.config().lock().show_preview = false;
        presenter.reload_preview_enabled();
        core.with_state(AppStates::RECORDING);
        core.with_state(AppStates::PROCESSING);
        core.with_state(AppStates::IDLE);
        assert!(presenter.bar_selection(0, 2).is_none(), "预览关着时文字条不显示,没有可选文本");
    }
}
