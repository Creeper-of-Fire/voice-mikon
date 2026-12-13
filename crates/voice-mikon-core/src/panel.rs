//! 面板的 presenter 与契约：把 core 的状态 / 通知翻译成面板的呈现。
//!
//! 翻译自 `VoiceMikonCSharp.Core/Presentation/PanelPresenter.cs` + `PanelContracts.cs`。
//!
//! ⚠ **只通过窄接口碰 core 和 config**（[`PanelCore`] / [`PanelConfig`]）：
//! 不直接摸控制器的内部状态、不直接写剪贴板。好处是这一层能用假实现单测，
//! 不必真的去造控制器、加载模型、往 `data/config.json` 里写。
//!
//! ⚠ **切后端 / 切模型不返回结果**：切换在后台做，拒绝与失败只走**通知流** ——
//! 面板想给用户反馈必须订阅通知，而不是等一个返回值。
//!
//! ⚠ **线程**：事件在**触发它的那条线程**上发出（模型加载线程 / 识别线程 /
//! 调用方线程），UI 侧要自己派发到 UI 线程。

use std::sync::Arc;

use parking_lot::Mutex;
use voice_mikon_utils::get_logger;

use crate::config::Config;
use crate::controller::{kinds, CoreController};
use crate::notify::{Notification, NotificationHub};
use crate::state::{AppState, AppStates, HealthStatuses};

// ---------------------------------------------------------------- 窄接口

/// 面板 presenter 需要的 core 能力。
///
/// 对应 C# 的 `IPanelCore`：那边 `core` 形参写的是 `Any`（鸭子类型），
/// 只用得到"订阅快照 / 切模型 / 切后端"这三样。
pub trait PanelCore: Send + Sync {
    /// 当前状态快照（只读）。
    fn state_snapshot(&self) -> AppState;

    /// 订阅状态快照。
    ///
    /// ⚠ **订阅即投递**：新订阅者会**立刻**收到当前快照一次 —— 装配期状态可能
    /// 已经不是初始值了（引擎甚至已经就绪），漏掉这一次的话订阅者得一直等到
    /// 下一次变化才知道自己身处什么状态。
    fn subscribe_state(&self, callback: Box<dyn Fn(&AppState) + Send + Sync>);

    /// 切模型规格（只对**本地**后端有意义：0.6B / 1.7B）。
    ///
    /// ⚠ **不返回结果**：拒绝与失败只走通知流。
    fn switch_model(&self, model_tag: &str);

    /// 切识别后端（local / minimax）。录音 / 识别中会被拒绝，
    /// 拒绝原因同样只走通知流。
    fn switch_backend(&self, kind: &str);
}

impl PanelCore for CoreController {
    fn state_snapshot(&self) -> AppState {
        CoreController::state_snapshot(self)
    }

    fn subscribe_state(&self, callback: Box<dyn Fn(&AppState) + Send + Sync>) {
        CoreController::subscribe_state(self, callback)
    }

    fn switch_model(&self, model_tag: &str) {
        CoreController::switch_model(self, model_tag)
    }

    fn switch_backend(&self, kind: &str) {
        CoreController::switch_backend(self, kind)
    }
}

/// 面板 presenter 需要的配置能力。
///
/// 对应 C# 的 `IPanelConfig`：单元测试可以用假配置记录"有没有 Save"，
/// 不用真的往 `data/config.json` 里写。
pub trait PanelConfig: Send + Sync {
    /// 主题档位（auto / light / dark）。
    fn theme(&self) -> String;
    fn set_theme(&self, value: &str);

    /// 界面形态四档（orb / resident / on_demand / headless）。
    fn ui_mode(&self) -> String;
    fn set_ui_mode(&self, value: &str);

    /// 录音时要不要显示实时预览文字条。
    fn show_preview(&self) -> bool;
    fn set_show_preview(&self, value: bool);

    /// 粘贴后要不要归还原剪贴板内容。
    fn restore_clipboard(&self) -> bool;
    fn set_restore_clipboard(&self, value: bool);

    /// 热键字符串（原始，不含"热键"前缀）。
    fn hotkey(&self) -> String;

    /// 保存配置。
    fn save(&self);
}

/// 给 `Mutex<Config>` 本身实现（不是 `Arc<Mutex<Config>>`）：
/// 装配层要的是 `Arc<dyn PanelConfig>`，而 `Arc<T> → Arc<dyn Trait>` 的
/// unsize coercion 要求 **T 自己**实现那个 trait —— 给 `Arc<...>` 实现的话
/// 转换会直接报 E0277。
impl PanelConfig for Mutex<Config> {
    fn theme(&self) -> String {
        self.lock().theme.clone()
    }

    fn set_theme(&self, value: &str) {
        self.lock().theme = value.to_string();
    }

    fn ui_mode(&self) -> String {
        self.lock().ui_mode.clone()
    }

    fn set_ui_mode(&self, value: &str) {
        self.lock().ui_mode = value.to_string();
    }

    fn show_preview(&self) -> bool {
        self.lock().show_preview
    }

    fn set_show_preview(&self, value: bool) {
        self.lock().show_preview = value;
    }

    fn restore_clipboard(&self) -> bool {
        self.lock().restore_clipboard
    }

    fn set_restore_clipboard(&self, value: bool) {
        self.lock().restore_clipboard = value;
    }

    fn hotkey(&self) -> String {
        self.lock().hotkey.clone()
    }

    fn save(&self) {
        // 写不进去不该拖垮面板：配置改动已经在内存里生效了，下次保存会补上。
        // 但"改了没存上"意味着用户下次启动设置就丢了 —— 必须看得见，不能只留 debug。
        if let Err(error) = self.lock().save(None) {
            get_logger("apps.panel").warning(format!("保存配置失败: {error}"));
        }
    }
}

// ---------------------------------------------------------------- 快照

/// 面板的完整快照（不可变）。
///
/// 翻译自 C# 的 `PanelSnapshot`：那边 Python 版是一串"具名 setter"，
/// 这里收成**一个结构体** —— 字段一个不漏，值逐字对应。
///
/// ⚠ 纯数据：没有 UI 类型。面板 UI 只认这份快照。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PanelSnapshot {
    /// 状态机（starting / idle / recording / processing）。
    pub state: String,
    /// 识别后端（local / minimax）。
    pub backend: String,
    /// 模型规格。本地后端给 `0.6B` / `1.7B`，网络后端给**远端模型名**（asr-1.0）。
    pub model: String,
    /// 网络后端下的远端模型名（本地后端为空串）。
    pub network_model: String,
    /// 后端健康（loading / ready / failed）。
    pub health_status: String,
    /// 失败原因（只有 failed 时有值，常驻显示）。
    pub health_reason: String,
    /// 主题档位（auto / light / dark）。
    pub theme: String,
    /// 界面形态四档（orb / resident / on_demand / headless）。
    pub ui_mode: String,
    /// 录音时要不要显示实时预览文字条。
    pub preview_enabled: bool,
    /// 粘贴后要不要归还原剪贴板内容。
    pub restore_clipboard_enabled: bool,
    /// 热键字符串（原始，不含"热键"前缀）。
    pub hotkey: String,
    /// 提示语文本（切模型 / 切后端的进展、拒绝与失败）。
    pub notice: String,
    /// 提示语级别（info / warning / error）—— 决定提示语的配色。
    pub notice_level: String,
}

impl Default for PanelSnapshot {
    fn default() -> Self {
        Self {
            state: AppStates::IDLE.to_string(),
            backend: BACKEND_LOCAL.to_string(),
            model: String::new(),
            network_model: String::new(),
            health_status: HealthStatuses::LOADING.to_string(),
            health_reason: String::new(),
            theme: "auto".to_string(),
            ui_mode: "orb".to_string(),
            preview_enabled: true,
            restore_clipboard_enabled: true,
            hotkey: String::new(),
            notice: String::new(),
            notice_level: "info".to_string(),
        }
    }
}

/// 本地后端名（`Config::ASR_BACKENDS` 的第一个；写成常量是为了面板默认值不依赖控制器）。
const BACKEND_LOCAL: &str = "local";
/// 网络后端名。
const BACKEND_NETWORK: &str = "minimax";

// ---------------------------------------------------------------- presenter

/// 会变成面板提示语的通知 kind。
///
/// 只收**面板发起的操作**这一类（切模型 / 切后端）：它们的进展、拒绝、失败
/// 都需要用户看见 —— "点了没反应"在用户眼里就是"程序坏了"。
/// 别的通知（录音失败、注入失败…）归胶囊的 presenter，面板不重复显示。
pub const NOTICE_KINDS: [&str; 6] = [
    kinds::MODEL_SWITCHING,
    kinds::MODEL_SWITCHED,
    kinds::MODEL_SWITCH_FAILED,
    kinds::BACKEND_SWITCHING,
    kinds::BACKEND_SWITCHED,
    kinds::BACKEND_SWITCH_FAILED,
];

struct PanelState {
    /// 最近一次已知的 core 快照（订阅时立刻会收到一次）。
    core_state: AppState,
    /// 当前提示语（切模型 / 切后端的进展与失败）。
    notice: String,
    /// 当前提示语的级别。
    notice_level: String,
    /// 已经推出去过的快照（用来去重：同值不重复推）。
    pushed: Option<PanelSnapshot>,
    closed: bool,
    subscribed: bool,
    installed: bool,
}

type SnapshotCb = Arc<dyn Fn(&PanelSnapshot) + Send + Sync>;
type TextCb = Arc<dyn Fn(&str) + Send + Sync>;
type VoidCb = Arc<dyn Fn() + Send + Sync>;

#[derive(Default)]
struct PanelListeners {
    snapshot: Vec<SnapshotCb>,
    theme: Vec<TextCb>,
    ui_mode: Vec<TextCb>,
    quit: Vec<VoidCb>,
    close: Vec<VoidCb>,
    preview: Vec<VoidCb>,
}

struct PanelShared {
    core: Arc<dyn PanelCore>,
    /// `None` = 没给配置（缺省值按 C# 的 `?.` 兜底）。
    config: Option<Arc<dyn PanelConfig>>,
    notifier: NotificationHub,
    state: Mutex<PanelState>,
    listeners: Mutex<PanelListeners>,
}

/// 面板的 presenter。
pub struct PanelPresenter {
    shared: Arc<PanelShared>,
}

impl PanelPresenter {
    /// 造一个面板 presenter。
    pub fn new(
        core: Arc<dyn PanelCore>,
        config: Option<Arc<dyn PanelConfig>>,
        notifier: NotificationHub,
    ) -> Self {
        Self {
            shared: Arc::new(PanelShared {
                core,
                config,
                notifier,
                state: Mutex::new(PanelState {
                    core_state: AppState::default(),
                    notice: String::new(),
                    notice_level: "info".to_string(),
                    pushed: None,
                    closed: false,
                    subscribed: false,
                    installed: false,
                }),
                listeners: Mutex::new(PanelListeners::default()),
            }),
        }
    }

    /// 当前快照（没推过就现算一份）。
    pub fn snapshot(&self) -> PanelSnapshot {
        let s = &self.shared;
        let cached = s.state.lock().pushed.clone();
        cached.unwrap_or_else(|| s.build_snapshot())
    }

    // ------------------------------------------------------------ 装配

    /// 订阅 core 与通知流（幂等）。
    ///
    /// core 的订阅是**订阅即投递**的：订阅的瞬间就会把当前快照推过来。
    pub fn install(&self) {
        let s = &self.shared;
        {
            let mut st = s.state.lock();
            if st.closed || st.subscribed {
                return;
            }
            st.subscribed = true;
        }

        // 订阅即投递的那一次只记账（installed 还是 false），装配完成后再推。
        let weak = Arc::downgrade(s);
        s.core.subscribe_state(Box::new(move |state| {
            if let Some(shared) = weak.upgrade() {
                shared.on_core_state(state.clone());
            }
        }));
        let weak = Arc::downgrade(s);
        s.notifier.subscribe(move |note| {
            if let Some(shared) = weak.upgrade() {
                shared.on_notification(note);
            }
        });

        {
            let mut st = s.state.lock();
            if st.closed {
                return;
            }
            st.installed = true;
        }
        s.push_snapshot();
    }

    /// 收尾（幂等）：之后不再往界面推东西。
    pub fn shutdown(&self) {
        self.shared.state.lock().closed = true;
    }

    // ------------------------------------------------------------ UI 订阅的事件

    /// 快照变化（面板 UI 的**唯一**数据入口）。订阅时立刻收到当前快照一次。
    pub fn on_snapshot(&self, cb: impl Fn(&PanelSnapshot) + Send + Sync + 'static) {
        let cb: SnapshotCb = Arc::new(cb);
        self.shared.listeners.lock().snapshot.push(Arc::clone(&cb));

        let current = {
            let st = self.shared.state.lock();
            if st.installed && !st.closed { st.pushed.clone() } else { None }
        };
        if let Some(snapshot) = current {
            cb(&snapshot);
        }
    }

    /// 主题档位变化（面板改了主题 —— 胶囊要跟着换，由装配层接）。
    pub fn on_theme(&self, cb: impl Fn(&str) + Send + Sync + 'static) {
        let cb: TextCb = Arc::new(cb);
        self.shared.listeners.lock().theme.push(cb);
    }

    /// 界面形态变化（面板改了 ui_mode —— 胶囊要当场收球 / 露球，由装配层接）。
    pub fn on_ui_mode(&self, cb: impl Fn(&str) + Send + Sync + 'static) {
        let cb: TextCb = Arc::new(cb);
        self.shared.listeners.lock().ui_mode.push(cb);
    }

    /// 预览开关被面板改了（**刻意不带值** —— 胶囊那边现读配置，配置只有一份）。
    pub fn on_preview_changed(&self, cb: impl Fn() + Send + Sync + 'static) {
        let cb: VoidCb = Arc::new(cb);
        self.shared.listeners.lock().preview.push(cb);
    }

    /// 面板请求退出整个程序（与托盘同一条清理路径，由装配层接）。
    pub fn on_quit(&self, cb: impl Fn() + Send + Sync + 'static) {
        let cb: VoidCb = Arc::new(cb);
        self.shared.listeners.lock().quit.push(cb);
    }

    /// 面板请求关闭自己（**不是**退出程序）。
    pub fn on_close(&self, cb: impl Fn() + Send + Sync + 'static) {
        let cb: VoidCb = Arc::new(cb);
        self.shared.listeners.lock().close.push(cb);
    }

    // ------------------------------------------------------------ 面板动作

    /// 切模型规格（0.6B / 1.7B）。
    ///
    /// 只对**本地**后端有意义；网络后端下会被拒绝，
    /// 拒绝原因由通知流反馈（显示成面板提示语）。
    pub fn switch_model(&self, tag: &str) {
        self.shared.core.switch_model(tag);
    }

    /// 切识别后端（local / minimax）。
    ///
    /// 录音 / 识别中会被拒绝 —— 这一轮的最终位引擎持有旧后端的引用，
    /// 中途换掉会出错或丢结果。拒绝时面板显示那句提示。
    pub fn switch_backend(&self, kind: &str) {
        self.shared.core.switch_backend(kind);
    }

    /// 清掉提示语。
    ///
    /// 提示语是**限时**的（面板上 8 秒后自己淡掉）—— 淡掉这件事是"怎么呈现"，
    /// 归 UI 层；但"淡掉之后别再冒出来"得有人管，所以由 UI 层回调这一下，
    /// 让快照里的提示语真正归零。
    pub fn clear_notice(&self) {
        let s = &self.shared;
        {
            let mut st = s.state.lock();
            if st.closed || st.notice.is_empty() {
                return;
            }
            st.notice.clear();
            st.notice_level = "info".to_string();
        }
        s.push_snapshot();
    }

    /// 换主题：存配置 → 推胶囊 → 推面板。
    ///
    /// 面板和胶囊共用一套主题（`config.theme`），所以面板改了就必须让胶囊也跟着换
    /// —— 胶囊那边怎么推由装配层接（这里只发事件）。
    pub fn set_theme(&self, mode: &str) {
        let s = &self.shared;
        let mut normalized = mode.trim().to_lowercase();
        if !Config::THEME_MODES.contains(&normalized.as_str()) {
            get_logger("apps.panel").info(format!("未知主题档位 '{mode}',按 auto 处理"));
            normalized = "auto".to_string();
        }

        if s.state.lock().closed {
            return;
        }

        if let Some(cfg) = &s.config {
            cfg.set_theme(&normalized);
            cfg.save();
        }

        s.emit_theme(&normalized);
        s.push_snapshot();
    }

    /// 开关录音时的实时预览文字条。
    pub fn set_preview(&self, enabled: bool) {
        let s = &self.shared;
        if s.state.lock().closed {
            return;
        }

        if let Some(cfg) = &s.config {
            cfg.set_show_preview(enabled);
            cfg.save();
        }

        // 胶囊只在启动时读过这个开关：不发信号的话，用户关掉了文字条也不会当场消失。
        s.emit_void(|ls| &ls.preview, "preview");
        s.push_snapshot();
    }

    /// 开关"粘贴后归还原剪贴板内容"。
    ///
    /// 关掉之后：识别文本**一直留在剪贴板里**（随时能复制走），而且不再有
    /// "还原那一次写入" —— 那次写入带着我们的 owner 窗口，剪贴板管理器会把
    /// "原内容"这条记录的来源标成我们，原本的来源就被冲掉了。
    pub fn set_restore_clipboard(&self, enabled: bool) {
        let s = &self.shared;
        if s.state.lock().closed {
            return;
        }

        if let Some(cfg) = &s.config {
            cfg.set_restore_clipboard(enabled);
            cfg.save();
        }

        s.push_snapshot();
    }

    /// 切换界面形态：存配置 → 推胶囊（当场生效）→ 推面板。
    ///
    /// 胶囊那侧必须当场收到：只写 config 的话，球还挂在屏幕上，
    /// 用户会觉得"切了没反应"。
    ///
    /// on_demand 存的是**意图**（config 保存原值，运行期按无球形态执行）；
    /// headless 到不了这里（面板上那一档是 disabled）—— 防御性忽略。
    pub fn set_ui_mode(&self, mode: &str) {
        let s = &self.shared;
        let normalized = mode.trim().to_lowercase();
        if !Config::UI_MODES.contains(&normalized.as_str()) || normalized == "headless" {
            get_logger("apps.panel").info(format!("忽略非法的界面形态 '{mode}'"));
            return;
        }

        if s.state.lock().closed {
            return;
        }

        if let Some(cfg) = &s.config {
            cfg.set_ui_mode(&normalized);
            cfg.save();
        }

        s.emit_ui_mode(&normalized);
        s.push_snapshot();
    }

    /// 关闭面板（**不是**退出程序）。
    pub fn close_panel(&self) {
        self.shared.emit_void(|ls| &ls.close, "close");
    }

    /// 退出整个程序（与托盘**同一条**清理路径，由装配层接）。
    pub fn quit_app(&self) {
        self.shared.emit_void(|ls| &ls.quit, "quit");
    }
}

impl Drop for PanelPresenter {
    fn drop(&mut self) {
        self.shutdown();
    }
}

impl PanelShared {
    fn on_core_state(&self, state: AppState) {
        {
            let mut st = self.state.lock();
            if st.closed {
                return;
            }
            st.core_state = state;
        }

        if self.state.lock().installed {
            self.push_snapshot();
        }
    }

    fn on_notification(&self, note: &Notification) {
        if !NOTICE_KINDS.contains(&note.kind.as_str()) {
            return;
        }

        {
            let mut st = self.state.lock();
            if st.closed {
                return;
            }
            st.notice = note.message.clone();
            st.notice_level = note.level.clone();
        }

        if self.state.lock().installed {
            self.push_snapshot();
        }
    }

    /// 把当前已知的全部事实推一遍（core 快照 + 配置 + 提示语）。
    fn push_snapshot(&self) {
        let snapshot = self.build_snapshot();

        {
            let mut st = self.state.lock();
            if st.closed {
                return;
            }

            // 同值不重复推（跟 Python 的去重账本一个意思：空推会白刷前端）。
            if st.pushed.as_ref() == Some(&snapshot) {
                return;
            }
            st.pushed = Some(snapshot.clone());
        }

        let targets: Vec<SnapshotCb> = self.listeners.lock().snapshot.clone();
        for cb in targets {
            guarded("snapshot", || cb(&snapshot));
        }
    }

    /// 算一份当前快照。
    ///
    /// 配置在**状态锁之外**读：配置自己有锁，两个锁嵌套着拿（这里 state → config，
    /// 动作那边 config → state）迟早互等。
    fn build_snapshot(&self) -> PanelSnapshot {
        let (theme, ui_mode, preview_enabled, restore_clipboard_enabled, hotkey) = match &self.config {
            Some(cfg) => (
                normalize_theme(&cfg.theme()),
                normalize_ui_mode(&cfg.ui_mode()),
                cfg.show_preview(),
                cfg.restore_clipboard(),
                cfg.hotkey(),
            ),
            None => ("auto".to_string(), "orb".to_string(), true, true, String::new()),
        };

        let st = self.state.lock();
        let state = &st.core_state;
        let is_network = state.backend == BACKEND_NETWORK;

        PanelSnapshot {
            state: state.state.clone(),
            backend: state.backend.clone(),
            model: state.model.clone(),
            network_model: if is_network { state.model.clone() } else { String::new() },
            health_status: state.backend_health.status.clone(),
            health_reason: state.backend_health.reason.clone(),
            theme,
            ui_mode,
            preview_enabled,
            restore_clipboard_enabled,
            hotkey,
            notice: st.notice.clone(),
            notice_level: st.notice_level.clone(),
        }
    }

    fn emit_theme(&self, theme: &str) {
        let targets: Vec<TextCb> = self.listeners.lock().theme.clone();
        for cb in targets {
            guarded("theme", || cb(theme));
        }
    }

    fn emit_ui_mode(&self, mode: &str) {
        let targets: Vec<TextCb> = self.listeners.lock().ui_mode.clone();
        for cb in targets {
            guarded("ui_mode", || cb(mode));
        }
    }

    fn emit_void(&self, pick: impl Fn(&PanelListeners) -> &Vec<VoidCb>, what: &str) {
        let targets: Vec<VoidCb> = pick(&self.listeners.lock()).clone();
        for cb in targets {
            guarded(what, || cb());
        }
    }
}

/// 当前主题档位（认不出来按 auto）。
fn normalize_theme(raw: &str) -> String {
    let mode = raw.trim().to_lowercase();
    if Config::THEME_MODES.contains(&mode.as_str()) {
        mode
    } else {
        "auto".to_string()
    }
}

/// 当前界面形态（四档之一，读不到 / 不认识按 orb）。
fn normalize_ui_mode(raw: &str) -> String {
    let mode = raw.trim().to_lowercase();
    if Config::UI_MODES.contains(&mode.as_str()) {
        mode
    } else {
        "orb".to_string()
    }
}

/// 一个订阅者炸了不该带垮触发它的那条后台线程（对齐 notify.rs / levels.rs）。
fn guarded(what: &str, f: impl FnOnce()) {
    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).is_err() {
        get_logger("apps.panel").error(format!("订阅者回调 panic（{what}），已拦下"));
    }
}

// ---------------------------------------------------------------- 测试

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::BackendHealth;
    use std::collections::HashMap;

    struct FakeCore {
        state: Mutex<AppState>,
        state_subs: Mutex<Vec<Box<dyn Fn(&AppState) + Send + Sync>>>,
        switched: Mutex<Vec<String>>,
    }

    impl FakeCore {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                state: Mutex::new(AppState::default()),
                state_subs: Mutex::new(Vec::new()),
                switched: Mutex::new(Vec::new()),
            })
        }

        fn notify_state(&self, snapshot: AppState) {
            *self.state.lock() = snapshot;
            let snapshot = self.state.lock().clone();
            let subs = self.state_subs.lock();
            for cb in subs.iter() {
                cb(&snapshot);
            }
        }
    }

    impl PanelCore for FakeCore {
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

        fn switch_model(&self, model_tag: &str) {
            self.switched.lock().push(format!("model:{model_tag}"));
        }

        fn switch_backend(&self, kind: &str) {
            self.switched.lock().push(format!("backend:{kind}"));
        }
    }

    /// 假配置：只记"改了什么 / 有没有存过"，不碰磁盘。
    #[derive(Default)]
    struct FakeConfig {
        inner: Mutex<FakeConfigInner>,
    }

    #[derive(Default)]
    struct FakeConfigInner {
        theme: String,
        ui_mode: String,
        show_preview: bool,
        restore_clipboard: bool,
        hotkey: String,
        saves: usize,
    }

    impl PanelConfig for FakeConfig {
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
            self.inner.lock().saves += 1;
        }
    }

    fn make() -> (PanelPresenter, Arc<FakeCore>, Arc<FakeConfig>) {
        let core = FakeCore::new();
        let config = Arc::new(FakeConfig::default());
        {
            let mut inner = config.inner.lock();
            inner.theme = "auto".to_string();
            inner.ui_mode = "orb".to_string();
            inner.show_preview = true;
            inner.restore_clipboard = true;
            inner.hotkey = "ctrl+alt+v".to_string();
        }
        let presenter = PanelPresenter::new(
            Arc::clone(&core) as Arc<dyn PanelCore>,
            Some(Arc::clone(&config) as Arc<dyn PanelConfig>),
            NotificationHub::new(None),
        );
        (presenter, core, config)
    }

    #[test]
    fn 订阅即投递当前快照() {
        let (presenter, _core, _cfg) = make();
        presenter.install();

        let seen = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&seen);
        presenter.on_snapshot(move |s| sink.lock().push(s.clone()));

        assert_eq!(seen.lock().len(), 1, "新订阅者立刻收到一次");
        assert_eq!(seen.lock()[0].hotkey, "ctrl+alt+v");
        assert_eq!(seen.lock()[0].state, AppStates::STARTING);
    }

    #[test]
    fn 切后端切模型不返回结果只记账() {
        let (presenter, core, _cfg) = make();
        presenter.install();

        presenter.switch_model("1.7B");
        presenter.switch_backend("minimax");
        assert_eq!(core.switched.lock().as_slice(), ["model:1.7B", "backend:minimax"]);
    }

    #[test]
    fn 面板操作的通知变成提示语() {
        let (presenter, _core, _cfg) = make();
        presenter.install();

        let note = Notification {
            level: "error".to_string(),
            kind: kinds::BACKEND_SWITCH_FAILED.to_string(),
            message: "切换失败".to_string(),
            fields: HashMap::new(),
            timestamp: std::time::SystemTime::now(),
        };
        presenter.shared.on_notification(&note);

        let snapshot = presenter.snapshot();
        assert_eq!(snapshot.notice, "切换失败");
        assert_eq!(snapshot.notice_level, "error");

        // 别的 kind 不进面板（归胶囊）。
        let other = Notification { kind: kinds::ASR_FAILED.to_string(), ..note };
        presenter.shared.on_notification(&other);
        assert_eq!(presenter.snapshot().notice, "切换失败");

        presenter.clear_notice();
        assert!(presenter.snapshot().notice.is_empty());
        assert_eq!(presenter.snapshot().notice_level, "info");
    }

    #[test]
    fn 网络后端下模型名走远端那一栏() {
        let (presenter, core, _cfg) = make();
        presenter.install();

        core.notify_state(AppState {
            state: AppStates::IDLE.to_string(),
            backend: "minimax".to_string(),
            backend_health: BackendHealth::ready(),
            model: "asr-1.0".to_string(),
            preview_text: String::new(),
        });

        let snapshot = presenter.snapshot();
        assert_eq!(snapshot.network_model, "asr-1.0");
        assert_eq!(snapshot.health_status, HealthStatuses::READY);
    }

    #[test]
    fn 改主题与界面形态要存配置并发事件() {
        let (presenter, _core, cfg) = make();
        presenter.install();

        let themes = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&themes);
        presenter.on_theme(move |t| sink.lock().push(t.to_string()));

        let modes = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&modes);
        presenter.on_ui_mode(move |m| sink.lock().push(m.to_string()));

        presenter.set_theme(" Dark ");
        presenter.set_ui_mode("resident");
        presenter.set_ui_mode("headless");

        assert_eq!(themes.lock().as_slice(), ["dark"]);
        assert_eq!(modes.lock().as_slice(), ["resident"], "headless 防御性忽略");
        assert_eq!(cfg.inner.lock().ui_mode, "resident");
        assert_eq!(cfg.inner.lock().saves, 2);
        assert_eq!(presenter.snapshot().theme, "dark");
    }

    #[test]
    fn 同值不重复推() {
        let (presenter, _core, _cfg) = make();
        presenter.install();

        let count = Arc::new(Mutex::new(0usize));
        let sink = Arc::clone(&count);
        presenter.on_snapshot(move |_s| *sink.lock() += 1);

        presenter.set_preview(true);
        assert_eq!(*count.lock(), 1, "订阅那一次");
        presenter.set_preview(true);
        assert_eq!(*count.lock(), 1, "值没变不该再推");

        presenter.set_preview(false);
        assert_eq!(*count.lock(), 2);
    }
}
