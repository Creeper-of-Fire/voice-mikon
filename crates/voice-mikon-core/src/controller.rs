//! 核心控制器：语音输入的业务核心。
//!
//! 翻译自 `VoiceMikonCSharp.Core/Controller/CoreController*.cs`。
//!
//! UI（面板 / 托盘 / 胶囊）和热键都只跟这一层打交道，彼此不直接依赖。
//!
//! ## 状态机
//!
//! ```text
//!     IDLE ──try_start_recording()──> RECORDING ──try_stop_recording()──> PROCESSING
//!       ^                                                                      │
//!       └────────────────────── 识别完成 / 失败 ────────────────────────────────┘
//! ```
//!
//! 用户随时可以 `try_cancel_recording()` 放弃当前这一轮：录音中就丢掉音频，
//! 识别中就作废结果 —— 两种情况都不识别、不注入，回到 IDLE。
//!
//! ## 「录音中」是承诺，不是音频流状态
//!
//! 对外状态 `RECORDING` 的含义是**用户已发起这一轮且尚未取消**，点击那一刻就成立，
//! 不等音频流真正 play 起来。音频流就绪是它的一个**子阶段**（见 [`RecorderPhase`]），
//! 由独立线程去完成：
//!
//! * 音频流起不来 → 发 `recording_failed` 通知，状态退回 idle（**不静默回落**）；
//! * 音频流就绪 → 挂上录音器、起电平泵 / 预览线程；
//! * 还没就绪时用户点「停止」/「取消」→ 这一次启动当场作废：不识别、不注入，
//!   也不发「没在录音」这种误导通知（用户明明刚点过开始）。
//!
//! 为什么拆开：打开音频端点要等设备（首次枚举、后台探测让路、蓝牙从占用里退出来），
//! 都是以秒计的。让界面等它，用户看到的就是「点了没反应」—— 而录音其实已经在路上了。
//! 拆分之后界面在点击那一刻就展开，物理上"还没采到音"由失败回退如实交代。
//!
//! ## 几条不许改的规矩（每轮开工先读 `docs/core-api.md`）
//!
//! * **识别前不加本地预判**：录到的音频整段丢给模型，没有静音门 / 时长门 / 音量门。
//! * **预览层 VAD 只用于断句**，最终结果永远来自整段识别。
//! * **注入落点 = 识别完成时的前台窗口**，不是开始录音时那个。
//! * **退出先停推送、再注销热键**（热键是全局资源）。
//! * **不静默回落**：本地权重缺失就明确报错指路，不偷偷换后端。
//! * **ERROR 不对外**：出错走 `backend_health` + 通知流，状态回到 idle。
//!
//! ## 线程模型
//!
//! 状态快照 / 通知 / 电平都在**触发它的那条线程**上发出；
//! 调用方自己负责跨线程派发。不要在事件回调里同步等控制器。

use std::collections::{HashMap, HashSet};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Weak};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use parking_lot::Mutex;

use voice_mikon_utils::get_logger;

use crate::config::Config;
use crate::levels::{LevelFrame, LevelPump};
use crate::notify::{NotificationHub, FIELD_REASON, FIELD_TEXT};
use crate::transcript::{self, TranscriptRecord};
use crate::state::{AppState, AppStates, BackendHealth, CommandResult};
use crate::traits::{AsrBackend, InjectResult, RecorderStopResult};

mod deps;
mod engine;
pub mod kinds;

pub use deps::{
    BackendFactory, ControllerDeps, PreviewEngineFactory, PreviewEngineSpec, RecorderFactory,
    RecorderHandle, RecordingSaver,
};
pub use engine::{FullPassEngine, StreamingEngine};

use self::deps::{RecorderLevelSource, RecorderSlot};

// ---------------------------------------------------------------- 常量

/// 识别后端：本地 Qwen3-ASR。
pub const BACKEND_LOCAL: &str = "local";
/// 识别后端：MiniMax 平台网络接口（asr-1.0）。
pub const BACKEND_MINIMAX: &str = "minimax";

// 命令被拒的原因码（presenter 只看 ok，原因码给日志和将来可能的 UI 用）。

pub const REASON_MODEL_NOT_READY: &str = "model_not_ready";
pub const REASON_ALREADY_RECORDING: &str = "already_recording";
pub const REASON_PROCESSING: &str = "processing";
pub const REASON_NOT_RECORDING: &str = "not_recording";
pub const REASON_RECORDER_START_FAILED: &str = "recorder_start_failed";

/// 注入失败原因码：修饰键一直没松开（与剪贴板无关）。
///
/// 文案必须按**实况**分档 —— 以前 modifier 类失败（根本没碰剪贴板）也报
/// "复制到剪贴板失败"，把用户的排查方向带偏了。
pub const INJECT_REASON_MODIFIER_TIMEOUT: &str = "modifier_timeout";

/// 预览线程最多等它退出多久（秒）。
///
/// 线程可能正卡在一次推理里，不能让它把 `try_stop_recording()` 堵住；
/// 超时就放弃，让它自己退出。
pub const PREVIEW_STOP_TIMEOUT_SECONDS: f64 = 2.0;

/// 预览线程没有新音频时的休眠步长（毫秒）。
const PREVIEW_IDLE_MS: u64 = 50;

/// 后台线程名（看日志 / 抓栈时能一眼认出来是谁）。
const THREAD_MODEL_LOAD: &str = "model-load";
const THREAD_MIC_WARMUP: &str = "mic-warmup";
const THREAD_PREVIEW: &str = "asr-preview";
const THREAD_ASR_RUN: &str = "asr-run";
const THREAD_BACKEND_SWITCH: &str = "backend-switch";
const THREAD_MODEL_SWITCH: &str = "model-switch";
const THREAD_MAX_DURATION: &str = "max-duration";
const THREAD_RECORDER_START: &str = "recorder-start";

// ---------------------------------------------------------------- 内部状态机

/// 控制器**内部**状态机。
///
/// ⚠ `Error` **没有对外状态**：对外只有 starting / idle / recording / processing 四个。
/// 出错信息不靠状态走 —— 走 `backend_health`（failed + reason）和通知流，
/// 状态本身回到 idle，好让用户能直接再来一轮。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ControllerState {
    /// 启动中（模型还在加载）。
    Starting,
    /// 待机。
    Idle,
    /// 录音中。
    Recording,
    /// 识别中。
    Processing,
    /// 出错（对外映射成 idle）。
    Error,
}

type StateCallback = Arc<dyn Fn(&AppState) + Send + Sync>;
type LevelCallback = Arc<dyn Fn(&LevelFrame) + Send + Sync>;

/// 快照 + 订阅者放同一把锁里。
///
/// 订阅要"加回调"和"取当前快照"**原子**完成 —— 否则新订阅者可能刚好漏掉
/// 一次状态变化，得一直等到下一次变化才知道自己身处什么状态。
struct StateSlot {
    snapshot: AppState,
    listeners: Vec<StateCallback>,
}

/// 当前生效的后端（两种后端互斥，同一时刻只留一个）。
struct BackendSlot {
    kind: String,
    engine: Arc<dyn AsrBackend>,
}

/// 一轮预览线程的句柄。
struct PreviewHandle {
    stop: Arc<AtomicBool>,
    thread: JoinHandle<()>,
}

/// 单次录音上限定时器的取消口。
///
/// 只留 sender 不留 `JoinHandle`：定时器线程到点会自己去调 `stop_recording()`，
/// 退出路径要是 join 它，就是"调用方等定时器、定时器等调用方"的死锁。
/// drop sender 会让 `recv_timeout` 立刻返回，线程自己退出。
struct TimerHandle {
    _cancel: mpsc::Sender<()>,
}

/// 这一轮录音器所处的阶段 —— 业务状态「录音中」的**子阶段**。
///
/// 「录音中」是用户发起且未取消的**承诺**；音频流就绪只是它的一个阶段（见模块文档）。
///
/// 阶段只在这一把锁里流转：启动线程的「判定作废 + 挂载」与停止 / 取消的「取走」
/// 都在锁内完成 —— 交错起来不会把录音器挂到一个已经收尾的轮次上（那样就没人再停它）。
enum RecorderPhase {
    /// 没有进行中的录音（待机 / 识别中 / 这一轮已收尾）。
    Idle,
    /// 已承诺录音，音频流还在启动（启动线程在跑）。
    Starting,
    /// 音频流已就绪。
    Ready(Arc<Mutex<RecorderSlot>>),
}

// ---------------------------------------------------------------- 控制器

/// 核心控制器：状态机 + 录音 / 识别 / 注入编排。
///
/// 所有对外方法都是 `&self`：内部全是锁 + 原子量，克隆一份 `Arc` 就能
/// 丢给后台线程（模型加载 / 识别 / 预览 / 定时器都用得到）。
pub struct CoreController {
    inner: Arc<Inner>,
}

impl CoreController {
    /// 装配：注入后端工厂、录音器工厂、注入器、剪贴板、麦克风探测、配置、通知中心。
    ///
    /// 构造时就会造出**未加载**的初始后端（加载在 `start()` 的后台线程里做）。
    pub fn new(deps: ControllerDeps) -> Self {
        // 配置锁只在取这两个值时短暂持有：后端工厂自己也要读配置（模型根目录 / key 来源），
        // 带着锁去调工厂就是自己等自己（parking_lot 的锁不可重入）。
        let (configured_backend, configured_model) = {
            let cfg = deps.config.lock();
            (cfg.backend.clone(), cfg.model.clone())
        };

        let kind = normalize_backend(&configured_backend);
        let engine = (deps.backend_factory)(&kind);

        let model = if kind == BACKEND_MINIMAX {
            engine.model_id()
        } else {
            configured_model
        };

        let snapshot = AppState {
            state: AppStates::STARTING.to_string(),
            backend: kind.clone(),
            backend_health: BackendHealth::default(),
            model,
            preview_text: String::new(),
        };

        let inner = Arc::new_cyclic(|weak| Inner {
            self_weak: weak.clone(),
            config: deps.config,
            notifier: deps.notifier,
            backend_factory: deps.backend_factory,
            recorder_factory: deps.recorder_factory,
            injector: deps.injector,
            clipboard: deps.clipboard,
            mic_probe: deps.mic_probe,
            preview_engine_factory: deps.preview_engine_factory,
            recording_saver: deps.recording_saver,
            transcript_log: deps.transcript_log,
            state: Mutex::new(StateSlot { snapshot, listeners: Vec::new() }),
            level_listeners: Mutex::new(Vec::new()),
            machine: Mutex::new(ControllerState::Starting),
            backend: Mutex::new(BackendSlot { kind, engine }),
            recorder: Mutex::new(RecorderPhase::Idle),
            preview: Mutex::new(None),
            final_engine: Mutex::new(None),
            level_pump: Mutex::new(None),
            timer: Mutex::new(None),
            session: AtomicU64::new(0),
            cancelled: AtomicBool::new(false),
            hotkey_stop: Mutex::new(None),
            input_device: Mutex::new(None),
            last_text: Mutex::new(String::new()),
            last_error: Mutex::new(String::new()),
            notified_vad_reasons: Mutex::new(HashSet::new()),
        });

        Self { inner }
    }

    /// 后台初始化：加载模型 + 探测麦克风（两条独立线程）。
    ///
    /// 两条线程各干各的：模型加载要几十秒，麦克风探测要 2 秒，
    /// 串起来的话麦克风那条通知会被模型加载堵在后面。
    pub fn start(&self) {
        let log = get_logger("core");

        let weak = Arc::downgrade(&self.inner);
        let model = thread::Builder::new().name(THREAD_MODEL_LOAD.into()).spawn(move || {
            if let Some(inner) = weak.upgrade() {
                inner.init_model();
            }
        });
        if let Err(ex) = model {
            log.error(format!("起模型加载线程失败: {ex}"));
        }

        let weak = Arc::downgrade(&self.inner);
        let mic = thread::Builder::new().name(THREAD_MIC_WARMUP.into()).spawn(move || {
            if let Some(inner) = weak.upgrade() {
                inner.init_mic();
            }
        });
        if let Err(ex) = mic {
            log.error(format!("起麦克风探测线程失败: {ex}"));
        }
    }

    /// 状态快照（只读）。
    pub fn state_snapshot(&self) -> AppState {
        self.inner.state.lock().snapshot.clone()
    }

    /// 订阅状态快照（**订阅即投递**：新订阅者立刻收到当前快照一次）。
    ///
    /// 订阅发生在"装配"阶段，那时状态可能已经不是初始值了（引擎甚至已经就绪），
    /// 漏掉这一次的话，订阅者得一直等到下一次变化才知道自己身处什么状态。
    pub fn subscribe_state(&self, cb: impl Fn(&AppState) + Send + Sync + 'static) {
        let callback: StateCallback = Arc::new(cb);
        let snapshot = {
            let mut slot = self.inner.state.lock();
            slot.listeners.push(Arc::clone(&callback));
            slot.snapshot.clone()
        };

        call_state_listener(&callback, &snapshot);
    }

    /// 订阅电平（30fps，正规入口；控制器转发给当前这一轮的 pump）。
    ///
    /// `LevelPump` 实例每轮录音**现造**（数据源是那一轮的录音器），所以 UI 不该
    /// 去订阅某个 pump 实例 —— 订阅这里才是稳定的入口。
    pub fn subscribe_levels(&self, cb: impl Fn(&LevelFrame) + Send + Sync + 'static) {
        let callback: LevelCallback = Arc::new(cb);
        self.inner.level_listeners.lock().push(callback);
    }

    /// 开始录音。
    pub fn try_start_recording(&self) -> CommandResult {
        self.inner.start_recording()
    }

    /// 停止录音：关流 → 后台线程跑最终识别 → 注入。
    pub fn try_stop_recording(&self) {
        self.inner.stop_recording();
    }

    /// 放弃当前这一轮：不识别、不注入。
    ///
    /// 返回 `CommandResult`（C# 原版行为）：录音中 / 识别中作废成功，
    /// 其余情况返回 `not_recording`（**不发通知** —— 连按两下取消不该弹错误）。
    /// 调用方按语句式调用（忽略返回值）照样成立。
    pub fn try_cancel_recording(&self) -> CommandResult {
        self.inner.cancel_recording()
    }

    /// 热键 / 按钮的统一入口：录音中就停，待机就开，其余情况给用户一句提示。
    ///
    /// V1 在这里只是静默忽略；现在补一条通知 —— 用户按了热键什么反应都没有，
    /// 只会以为程序死了。
    pub fn toggle_recording(&self) {
        let state = *self.inner.machine.lock();
        match state {
            ControllerState::Recording => self.inner.stop_recording(),
            ControllerState::Idle | ControllerState::Error => {
                let _ = self.inner.start_recording();
            }
            ControllerState::Processing => {
                self.inner.reject(
                    kinds::RECORDING_REJECTED,
                    REASON_PROCESSING,
                    "识别中,暂不开始新的录音",
                );
            }
            ControllerState::Starting => {
                self.inner.reject(
                    kinds::RECORDING_REJECTED,
                    REASON_MODEL_NOT_READY,
                    "模型还在加载,暂不能开始录音",
                );
            }
        }
    }

    /// 后台切换识别后端（本地 ↔ 网络）。
    pub fn switch_backend(&self, kind: &str) {
        self.inner.switch_backend(kind);
    }

    /// 后台切换模型规格（只对**本地**后端有意义）。
    pub fn switch_model(&self, tag: &str) {
        self.inner.switch_model(tag);
    }

    /// 重新探测麦克风（托盘「重新探测麦克风」那条路）。
    ///
    /// 探测要 2 秒，不能放在热键路径上（会把用户说话的开头吃掉）——
    /// 所以这里同步做完再返回。
    pub fn reload_mic(&self) {
        self.inner.reload_mic();
    }

    /// 把全局热键的停止动作挂上来（退出时 `shutdown` 负责停它）。
    ///
    /// 为什么不让入口自己管：退出有三条路（托盘菜单 / 面板按钮 / Ctrl+C），
    /// 每条都得停热键。挂在控制器上，`shutdown` 一处收口，就不会漏。
    pub fn attach_hotkey_stop(&self, stop: Box<dyn FnOnce() + Send>) {
        *self.inner.hotkey_stop.lock() = Some(stop);
    }

    /// 退出收尾：热键第一个停 → 预览线程 / 电平泵 / 计时器 → 录音器 → 卸载后端。
    ///
    /// 顺序不能换：热键是全局资源，占着不放的话，用户"退出后马上重启"会因为
    /// 注册冲突而失败（注销要等进程真正退出）。也不能排在模型卸载后面 ——
    /// 那一步要好几秒。
    pub fn shutdown(&self) {
        self.inner.shutdown();
    }

    /// 最近一次识别出来的文本（注入失败时也留着，用户能复制走）。
    pub fn last_text(&self) -> String {
        self.inner.last_text.lock().clone()
    }

    /// 最近一次错误文案。
    pub fn last_error(&self) -> String {
        self.inner.last_error.lock().clone()
    }

    /// 探测出来的输入设备号（`None` = 自动挑选）。
    pub fn input_device(&self) -> Option<i32> {
        *self.inner.input_device.lock()
    }

    /// 装配时注入的剪贴板服务（退出前装配层要 `release_ownership`）。
    pub fn clipboard(&self) -> Option<Arc<dyn crate::traits::Clipboard>> {
        self.inner.clipboard.clone()
    }
}

// ---------------------------------------------------------------- 内部实现

struct Inner {
    /// 自己的弱引用：后台线程 / 回调要拿控制器，但不能造成循环引用
    ///（电平泵的订阅回调持有控制器，控制器又持有电平泵）。
    self_weak: Weak<Inner>,

    /// 配置（与 presenter / 面板共用的那一份，见 `ControllerDeps::config`）。
    ///
    /// 读它的都是"这一轮要用"的时刻（起预览、造最终位引擎、起单次录音上限定时器、
    /// 注入前取归还开关），所以面板改完下一轮自然就是新值。
    config: Arc<Mutex<Config>>,
    notifier: NotificationHub,
    backend_factory: BackendFactory,
    recorder_factory: RecorderFactory,
    injector: Arc<dyn crate::traits::Injector>,
    clipboard: Option<Arc<dyn crate::traits::Clipboard>>,
    mic_probe: Option<Arc<dyn crate::traits::MicProbe>>,
    preview_engine_factory: Option<PreviewEngineFactory>,
    recording_saver: Option<RecordingSaver>,
    /// 识别结果留档的落盘路径（高隐私，见 `crate::transcript`）。
    transcript_log: PathBuf,

    state: Mutex<StateSlot>,
    level_listeners: Mutex<Vec<LevelCallback>>,
    machine: Mutex<ControllerState>,

    /// 后端换装是"整体动作"（建新的 → 加载 → 卸旧的 → 换引用），
    /// 拿这一把锁串起来：启动加载和切换不会交叉。
    backend: Mutex<BackendSlot>,

    /// 这一轮录音器的阶段（业务「录音中」的一个子阶段，见 [`RecorderPhase`]）。
    recorder: Mutex<RecorderPhase>,
    preview: Mutex<Option<PreviewHandle>>,
    final_engine: Mutex<Option<Box<dyn StreamingEngine>>>,
    level_pump: Mutex<Option<LevelPump>>,
    timer: Mutex<Option<TimerHandle>>,

    /// 会话代号：每开始一轮录音 +1。
    ///
    /// 识别线程（阻塞推理，停不下来）靠它判断"我还是当前这一轮吗" ——
    /// 取消或开了新一轮都会让它过期，过期线程醒来后直接丢弃结果，绝不注入文字。
    ///
    /// **"绝不注入作废文本"的主防线是这个代号**，`cancelled` 只是补充
    ///（先查代号再注入，竞态窗口里迟到的取消靠代号递增兜住）。
    session: AtomicU64,
    cancelled: AtomicBool,

    hotkey_stop: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    input_device: Mutex<Option<i32>>,
    last_text: Mutex<String>,
    last_error: Mutex<String>,

    /// 同一原因只通知一次（降级是**持续状态**：模型文件缺失就一直缺，
    /// 每轮录音都弹一次通知会把用户淹掉）。重复发生只记日志。
    notified_vad_reasons: Mutex<HashSet<String>>,
}

impl Inner {
    // ------------------------------------------------------------ 快照 / 通知

    /// 改快照并推给订阅者（没变化就不推 —— 免得空推刷前端）。
    ///
    /// 回调在**锁外**触发：回调里再调控制器不会自锁。
    /// 闭包里只做字段替换、不碰别的锁 —— 这把锁不可重入。
    fn update_state(&self, change: impl FnOnce(&AppState) -> AppState) -> AppState {
        let (updated, targets) = {
            let mut slot = self.state.lock();
            let next = change(&slot.snapshot);
            if next == slot.snapshot {
                return slot.snapshot.clone();
            }

            slot.snapshot = next.clone();
            (next, slot.listeners.clone())
        };

        for cb in targets.iter() {
            call_state_listener(cb, &updated);
        }

        updated
    }

    /// 内部状态机推进，并把对外快照跟上。
    fn set_state(&self, next: ControllerState) {
        {
            let mut machine = self.machine.lock();
            if *machine == next {
                return;
            }
            *machine = next;
        }

        let external = match next {
            ControllerState::Starting => AppStates::STARTING,
            ControllerState::Idle => AppStates::IDLE,
            ControllerState::Recording => AppStates::RECORDING,
            ControllerState::Processing => AppStates::PROCESSING,
            // ⚠ ERROR **没有**对外状态：状态本身回到 idle，好让用户能直接再来一轮。
            ControllerState::Error => AppStates::IDLE,
        };

        self.update_state(|s| AppState { state: external.to_string(), ..s.clone() });
    }

    /// 发通知（失败不许拖垮调用方）。
    fn notify(&self, level: &str, kind: &str, message: &str, fields: &[(&str, &str)]) {
        let mut map = HashMap::new();
        for (key, value) in fields {
            map.insert((*key).to_string(), (*value).to_string());
        }

        // NotificationHub 内部已经逐个 catch_unwind 订阅者；level / kind 非法才 panic，
        // 而这里发的全是 kinds 里的常量。
        self.notifier.publish(level, kind, message, map);
    }

    /// 命令被拒：记日志 + 发通知 + 返回失败结果。
    ///
    /// 拒绝也要让用户看见 —— 只在日志里写一行的话，用户按了热键什么反应都没有，
    /// 只会以为程序死了。
    fn reject(&self, kind: &str, reason: &str, message: &str) -> CommandResult {
        get_logger("core").info(format!("命令被拒({reason}): {message}"));
        self.notify("error", kind, message, &[(FIELD_REASON, reason)]);
        CommandResult::rejected(reason, message)
    }

    /// VAD 降级回调（同一原因只通知一次）。
    fn on_vad_fallback(&self, reason: &str, message: &str) {
        let first = self.notified_vad_reasons.lock().insert(reason.to_string());
        if first {
            self.notify("warning", kinds::VAD_FALLBACK, message, &[(FIELD_REASON, reason)]);
        } else {
            get_logger("core").warning(message);
        }
    }

    /// 推电平给订阅者（一个炸了不影响其它）。
    fn publish_levels(&self, frame: &LevelFrame) {
        let targets = self.level_listeners.lock().clone();
        for cb in targets.iter() {
            if catch_unwind(AssertUnwindSafe(|| cb(frame))).is_err() {
                get_logger("core").debug("电平订阅者回调异常");
            }
        }
    }

    /// 这一轮是不是已经作废了（被取消，或被新的一轮取代）。
    fn is_stale(&self, session: u64) -> bool {
        self.cancelled.load(Ordering::SeqCst) || session != self.session.load(Ordering::SeqCst)
    }

    /// 当前生效的模型规格（对外快照用）。
    ///
    /// 本地后端给本地模型规格（0.6B / 1.7B）；网络后端给**远端模型名**（asr-1.0）——
    /// 面板上要看得见到底是哪颗远端模型在跑。
    ///
    /// 调用方**已经持有**后端锁（锁不可重入，这里不能再锁一次）。
    fn model_tag_of(&self, slot: &BackendSlot) -> String {
        if slot.kind == BACKEND_MINIMAX {
            slot.engine.model_id()
        } else {
            self.config.lock().model.clone()
        }
    }

    // ------------------------------------------------------------ 启动

    fn init_model(&self) {
        let log = get_logger("core");

        // 后端换装和启动加载共用一把锁：不会交叉。
        let loaded = {
            let slot = self.backend.lock();
            match slot.engine.load() {
                Ok(_) => {
                    log.info("模型就绪");
                    let model = self.model_tag_of(&slot);
                    let kind = slot.kind.clone();
                    self.update_state(|s| AppState {
                        backend_health: BackendHealth::ready(),
                        backend: kind,
                        model,
                        ..s.clone()
                    });
                    true
                }
                Err(err) => {
                    *self.last_error.lock() = err.message().to_string();
                    self.set_state(ControllerState::Error);
                    self.update_state(|s| AppState {
                        backend_health: BackendHealth::failed(err.message()),
                        ..s.clone()
                    });
                    let kind = slot.kind.clone();
                    self.notify(
                        "error",
                        kinds::BACKEND_LOAD_FAILED,
                        &format!("识别引擎加载失败:{}", err.message()),
                        &[("backend", kind.as_str())],
                    );
                    log.error(format!("模型加载失败: {}", err.message()));
                    false
                }
            }
        };

        // 模型好了但麦克风可能还在探测；加载失败时状态已经是 Error（对外 idle），
        // 同样要让用户能直接再来一轮 —— 所以两种情况都只需要在 Starting 时推 idle。
        if loaded {
            let state = *self.machine.lock();
            if state == ControllerState::Starting {
                self.set_state(ControllerState::Idle);
            }
        }
    }

    fn init_mic(&self) {
        let Some(probe) = &self.mic_probe else {
            return;
        };

        let log = get_logger("core");
        match probe_mic(probe) {
            Ok((index, desc)) => {
                *self.input_device.lock() = index;
                log.info(format!("麦克风: {desc}"));
                self.notify("info", kinds::MICROPHONE_READY, &format!("麦克风 {desc}"), &[]);
            }
            Err(msg) => {
                log.error(format!("麦克风探测失败: {msg}"));
                self.notify(
                    "warning",
                    kinds::MICROPHONE_UNAVAILABLE,
                    &format!("麦克风探测失败:{msg}"),
                    &[],
                );
            }
        }
    }

    fn reload_mic(&self) {
        let Some(probe) = &self.mic_probe else {
            return;
        };

        let log = get_logger("core");
        match probe_mic(probe) {
            Ok((index, desc)) => {
                *self.input_device.lock() = index;

                {
                    let mut cfg = self.config.lock();
                    cfg.input_device = index.map(i64::from);
                    if let Err(ex) = cfg.save(None) {
                        log.debug(format!("保存麦克风设置失败: {ex}"));
                    }
                }

                log.info(format!("重新探测麦克风: {desc}"));
                self.notify("info", kinds::MICROPHONE_READY, &format!("麦克风 {desc}"), &[]);
            }
            Err(msg) => {
                log.error(format!("麦克风探测失败: {msg}"));
                self.notify(
                    "warning",
                    kinds::MICROPHONE_UNAVAILABLE,
                    &format!("麦克风探测失败:{msg}"),
                    &[],
                );
            }
        }
    }

    // ------------------------------------------------------------ 后端切换

    /// 后台切换识别后端（本地 ↔ 网络）。
    ///
    /// **互斥**：同一时刻只留一个后端。切换的动作是：造新的 → 加载新的 → 卸旧的 → 换引用。
    ///
    /// 顺序是有讲究的：**先把新的加载好**，失败了才敢卸旧的 —— 网络不可用
    ///（没配 API Key / 端点不通）时用户还能留在本地后端，不至于两头都空。
    ///
    /// **录音 / 识别中拒绝切换**：这一轮的最终位引擎持有旧后端的引用，
    /// 中途换掉会让识别出错或直接丢结果。拒绝时给用户一句提示。
    fn switch_backend(&self, kind: &str) {
        let kind = normalize_backend(kind);

        {
            let slot = self.backend.lock();
            if slot.kind == kind {
                return;
            }
        }

        let state = *self.machine.lock();
        if matches!(state, ControllerState::Recording | ControllerState::Processing) {
            self.notify(
                "warning",
                kinds::BACKEND_SWITCH_FAILED,
                "录音中不能切换识别后端,请先结束这一轮",
                &[],
            );
            return;
        }

        let weak = self.self_weak.clone();
        let spawned = thread::Builder::new().name(THREAD_BACKEND_SWITCH.into()).spawn(move || {
            if let Some(inner) = weak.upgrade() {
                inner.switch_backend_job(&kind);
            }
        });
        if let Err(ex) = spawned {
            get_logger("core").error(format!("起后端切换线程失败: {ex}"));
        }
    }

    /// 切换后端的实际动作（跑在后台线程里，不卡 UI）。
    fn switch_backend_job(&self, kind: &str) {
        let log = get_logger("core");
        let label = backend_label(kind);
        self.notify("info", kinds::BACKEND_SWITCHING, &format!("正在切换到{label}后端 ..."), &[]);

        let outcome: Result<String, String> = {
            let mut slot = self.backend.lock();
            let old = Arc::clone(&slot.engine);

            let built = catch_unwind(AssertUnwindSafe(|| {
                let next = (self.backend_factory)(kind);
                match next.load() {
                    Ok(_) => Ok(next),
                    Err(err) => Err(err.message().to_string()),
                }
            }));

            match built {
                Ok(Ok(next)) => {
                    // 新后端就绪了，再把旧的卸掉（本地后端在这里释放显存）
                    unload_backend(&old);
                    slot.engine = next;
                    slot.kind = kind.to_string();
                    Ok(self.model_tag_of(&slot))
                }
                Ok(Err(msg)) => Err(msg),
                Err(_) => Err("后端工厂异常".to_string()),
            }
        };

        let model = match outcome {
            Ok(model) => model,
            Err(msg) => {
                log.warning(format!("切换后端失败: {msg}"));
                self.update_state(|s| AppState {
                    backend_health: BackendHealth::failed(msg.as_str()),
                    ..s.clone()
                });
                self.notify("error", kinds::BACKEND_SWITCH_FAILED, &format!("切换失败:{msg}"), &[]);
                return;
            }
        };

        {
            let mut cfg = self.config.lock();
            cfg.backend = kind.to_string();
            if let Err(ex) = cfg.save(None) {
                log.debug(format!("保存后端设置失败: {ex}"));
            }
        }

        self.update_state(|s| AppState {
            backend: kind.to_string(),
            backend_health: BackendHealth::ready(),
            model,
            ..s.clone()
        });

        // MiniMax 没有 context biasing 通道 —— **明说**，不静默装支持
        //（用户配了词表却发现不生效，那才叫坑）。
        let mut message = format!("已切换到{label}后端");
        if kind == BACKEND_MINIMAX {
            message.push_str(":MiniMax 暂不支持热词(本地后端的词表在这一路不生效)");
        }
        self.notify("info", kinds::BACKEND_SWITCHED, &message, &[]);

        let state = *self.machine.lock();
        if matches!(state, ControllerState::Starting | ControllerState::Error) {
            self.set_state(ControllerState::Idle);
        }
    }

    fn switch_model(&self, model_tag: &str) {
        let (kind, engine) = {
            let slot = self.backend.lock();
            (slot.kind.clone(), Arc::clone(&slot.engine))
        };

        if kind != BACKEND_LOCAL {
            self.notify(
                "warning",
                kinds::MODEL_SWITCH_FAILED,
                "网络后端不加载本地模型,切回本地后端才能换模型",
                &[],
            );
            return;
        }

        if model_tag == self.config.lock().model && engine.is_loaded() {
            return;
        }

        let tag = model_tag.to_string();
        let weak = self.self_weak.clone();
        let spawned = thread::Builder::new().name(THREAD_MODEL_SWITCH.into()).spawn(move || {
            if let Some(inner) = weak.upgrade() {
                inner.switch_model_job(&tag, engine);
            }
        });
        if let Err(ex) = spawned {
            get_logger("core").error(format!("起模型切换线程失败: {ex}"));
        }
    }

    fn switch_model_job(&self, tag: &str, engine: Arc<dyn AsrBackend>) {
        let log = get_logger("core");
        self.notify("info", kinds::MODEL_SWITCHING, &format!("正在切换到 {tag} ..."), &[]);

        let outcome = catch_unwind(AssertUnwindSafe(|| engine.switch_model(tag)));
        match outcome {
            Ok(Ok(_)) => {
                {
                    let mut cfg = self.config.lock();
                    cfg.model = tag.to_string();
                    if let Err(ex) = cfg.save(None) {
                        log.debug(format!("保存模型设置失败: {ex}"));
                    }
                }

                self.update_state(|s| AppState { model: tag.to_string(), ..s.clone() });
                self.notify("info", kinds::MODEL_SWITCHED, &format!("已切换到 {tag}"), &[]);
            }
            Ok(Err(err)) => {
                self.notify("error", kinds::MODEL_SWITCH_FAILED, err.message(), &[]);
            }
            Err(payload) => {
                log.error(format!("模型切换异常: {}", panic_message(payload)));
                self.notify(
                    "error",
                    kinds::MODEL_SWITCH_FAILED,
                    &format!("模型切换失败: {}", "后端异常"),
                    &[],
                );
            }
        }
    }

    // ------------------------------------------------------------ 录音编排

    fn start_recording(&self) -> CommandResult {
        let log = get_logger("core");

        let state = *self.machine.lock();
        match state {
            ControllerState::Recording => {
                return self.reject(kinds::RECORDING_REJECTED, REASON_ALREADY_RECORDING, "已经在录音了");
            }
            ControllerState::Processing => {
                log.debug("识别中,暂不开始新的录音");
                return self.reject(kinds::RECORDING_REJECTED, REASON_PROCESSING, "识别中,暂不开始新的录音");
            }
            ControllerState::Starting => {
                // 模型还在加载。这一挡是功能级的：放行的话录音能开，
                // 停止时整段识别会直接报"模型尚未加载"。
                log.debug("模型还在加载,暂不能开始录音");
                return self.reject(
                    kinds::RECORDING_REJECTED,
                    REASON_MODEL_NOT_READY,
                    "模型还在加载,暂不能开始录音",
                );
            }
            ControllerState::Idle | ControllerState::Error => {}
        }

        // 新的一轮：会话代号 +1，并清掉上一轮的取消标记。
        // 上一轮遗留的识别线程（如果还在跑）会因此过期，自动丢弃结果。
        let session = self.session.fetch_add(1, Ordering::SeqCst) + 1;
        self.cancelled.store(false, Ordering::SeqCst);

        *self.recorder.lock() = RecorderPhase::Starting;

        // 承诺录音：状态当场进 Recording，不等音频流（见模块文档）。
        self.set_state(ControllerState::Recording);

        // 新一轮录音：先把上一轮残留的预览文字清掉
        self.update_state(|s| AppState { preview_text: String::new(), ..s.clone() });

        // 单次录音上限（config.max_duration）：到点自动停。
        //
        // 从**已承诺录音**这一刻算起，而不是从音频流就绪算起：presenter 的进度条也是
        // 从进录音态开始走的（它不信录音器的 elapsed），两边同一口径才不会一个走满、
        // 另一个还没到点。
        self.start_max_duration_timer();

        // 音频流启动搬去独立线程：调用方（UI 线程 / 热键线程）不该被设备等住。
        let weak = self.self_weak.clone();
        let spawned = thread::Builder::new().name(THREAD_RECORDER_START.into()).spawn(move || {
            if let Some(inner) = weak.upgrade() {
                inner.start_recorder_job(session);
            }
        });
        if let Err(ex) = spawned {
            log.error(format!("起录音器启动线程失败: {ex}"));
            // 启动线程起不来 = 这一轮的承诺兑现不了，按启动失败如实交代。
            self.fail_recorder_start(session);
        }

        CommandResult {
            ok: true,
            reason: String::new(),
            message: "开始录音".to_string(),
            text: String::new(),
        }
    }

    /// 独立线程：造录音器 → 等音频流真正 play 起来 → 挂上这一轮。
    ///
    /// 跑在这里而不是调用方线程上，是因为打开音频端点要等设备：首次枚举、
    /// 后台探测让路、蓝牙从占用里退出来，都是以秒计的。
    fn start_recorder_job(&self, session: u64) {
        let log = get_logger("core");

        let device = *self.input_device.lock();
        let handle = match catch_unwind(AssertUnwindSafe(|| (self.recorder_factory)(device))) {
            Ok(handle) => handle,
            Err(payload) => {
                log.error(format!("录音启动失败: {}", panic_message(payload)));
                self.fail_recorder_start(session);
                return;
            }
        };

        let slot = Arc::new(Mutex::new(RecorderSlot::from(handle)));
        match catch_unwind(AssertUnwindSafe(|| slot.lock().start())) {
            Ok(Ok(())) => {}
            Ok(Err(msg)) => {
                log.error(format!("录音启动失败: {msg}"));
                self.fail_recorder_start(session);
                return;
            }
            Err(payload) => {
                log.error(format!("录音启动失败: {}", panic_message(payload)));
                self.fail_recorder_start(session);
                return;
            }
        }

        // 音频流就绪：挂上这一轮的录音器，并起电平泵 / 最终引擎 / 预览。
        //
        // 「这一轮还作数吗」的判定、挂载、以及就绪后的衔接都在**同一把锁里**做完 ——
        // 否则取消恰好落在判定与挂载之间时，录音器、电平泵、预览线程会被挂到一个
        // 已经收尾的轮次上，再也没人停它们。
        {
            let mut phase = self.recorder.lock();
            if !matches!(*phase, RecorderPhase::Starting) || self.is_stale(session) {
                drop(phase);
                log.debug("音频流就绪时这一轮已作废,把流还回去");
                if catch_unwind(AssertUnwindSafe(|| slot.lock().stop())).is_err() {
                    log.debug("作废的一轮停止录音器失败");
                }
                return;
            }

            *phase = RecorderPhase::Ready(Arc::clone(&slot));

            // 电平泵跟着录音起（30fps 推**已映射**电平）
            self.start_level_pump(Arc::clone(&slot));

            // 最终位的引擎：整段引擎，最终结果只认它。
            // 先造好放在那儿，停止录音时把完整音频喂进去、close 出最终文本。
            let native_rate = self.native_rate_of(&slot);
            *self.final_engine.lock() = Some(self.make_final_engine(native_rate));

            self.start_preview(Arc::clone(&slot), native_rate);
        }
    }

    /// 音频流起不来：把这一轮从「录音中」退回去，并明确告诉用户。
    ///
    /// 顺序是**先通知、后回 idle**：presenter 靠 `recording_failed` 通知进错误态，
    /// 状态回 idle 只是让用户能立刻再来一轮 —— 反过来的话，错误态会被
    /// 「录音中 → idle」那一段当成"这一轮被放弃"盖掉。
    ///
    /// 这一轮已经被用户取消 / 已被新一轮取代时**什么都不发**：用户早就不要这一轮了，
    /// 再弹一条"录音启动失败"只会把取消的语义搅乱。
    fn fail_recorder_start(&self, session: u64) {
        let pending = {
            let mut phase = self.recorder.lock();
            let pending = matches!(*phase, RecorderPhase::Starting) && !self.is_stale(session);
            *phase = RecorderPhase::Idle;
            pending
        };
        if !pending {
            return;
        }

        self.stop_max_duration_timer();
        // 启动线程上没人接这个返回值：结果由通知和状态流交代。
        let _ = self.recorder_start_failed();
        self.set_state(ControllerState::Idle);
    }

    /// 录音器起不来：通知 + 失败结果。
    ///
    /// 通知是唯一出口 —— 用户已经对着麦克风开口了，悄悄吞掉失败等于让用户白说一遍。
    /// 状态怎么退由 [`Self::fail_recorder_start`] 负责（顺序有讲究，见那里的注释）。
    fn recorder_start_failed(&self) -> CommandResult {
        self.notify("error", kinds::RECORDING_FAILED, "录音启动失败,请检查麦克风", &[]);
        CommandResult::rejected(REASON_RECORDER_START_FAILED, "录音启动失败,请检查麦克风")
    }

    /// 录音器的原生采样率（音频就是按这个采样率采的）；报 0 就退回配置值。
    fn native_rate_of(&self, slot: &Arc<Mutex<RecorderSlot>>) -> u32 {
        let native = slot.lock().native_rate();
        if native > 0 {
            native
        } else {
            self.config.lock().sample_rate.max(0) as u32
        }
    }

    fn stop_recording(&self) {
        let log = get_logger("core");

        let state = *self.machine.lock();
        if state != ControllerState::Recording {
            return;
        }

        let phase = std::mem::replace(&mut *self.recorder.lock(), RecorderPhase::Idle);
        let slot = match phase {
            RecorderPhase::Ready(slot) => slot,
            RecorderPhase::Starting => {
                // 音频流还没起来：这一轮压根没有音频可识别 —— 等同于用户放弃这一轮。
                // 不发「没在录音」（用户明明刚点过开始），也不识别不注入。
                self.cancelled.store(true, Ordering::SeqCst);
                self.stop_max_duration_timer();
                self.set_state(ControllerState::Idle);
                self.update_state(|s| AppState { preview_text: String::new(), ..s.clone() });
                return;
            }
            // 这一轮已经收尾过（取消 / 启动失败）：没有录音器可停。
            RecorderPhase::Idle => return,
        };

        // 先停预览线程 —— 它用的是同一个后端，不停掉会和下面的整段识别抢 GPU
        self.stop_preview();

        let native_rate = self.native_rate_of(&slot);
        let result = match catch_unwind(AssertUnwindSafe(|| slot.lock().stop())) {
            Ok(result) => result,
            Err(payload) => {
                log.error(format!("停止录音失败: {}", panic_message(payload)));
                RecorderStopResult { samples: Vec::new(), sample_rate: native_rate }
            }
        };
        // 录音器锁必须在停电平泵**之前**放掉：泵线程可能正等这把锁，
        // 带着锁去 join 它就是死锁。
        drop(slot);

        // 录音器没了，电平也断了 —— 电平泵跟着收。
        self.stop_level_pump();
        self.stop_max_duration_timer();

        let rate = if result.sample_rate > 0 { result.sample_rate } else { native_rate };
        let duration = result.samples.len() as f64 / rate.max(1) as f64;
        log.info(format!("停止录音,时长 {duration:.1}s"));

        // 录音留存：调试基建，存盘失败绝不影响主流程。
        //
        // 落盘路径要带进识别线程：识别结果留档靠它把「这一轮的文本」与
        // 「这一轮的音频」配成一对，复盘时不用靠两边的时间戳去猜。
        let recording = if self.config.lock().save_recordings {
            match &self.recording_saver {
                Some(saver) => match catch_unwind(AssertUnwindSafe(|| saver(&result.samples, rate))) {
                    Ok(path) => path,
                    Err(_) => {
                        log.debug("录音留存失败");
                        None
                    }
                },
                None => None,
            }
        } else {
            None
        };

        // **不做任何前置判定**（时长 / 音量）：录到多少就送多少，整段交给模型。
        // 识别得到就是结果，识别不到就空 —— 该不该听，由模型说，不由本地阈值说。
        //
        // 以前这里有两道门（"录音太短"、"没有检测到声音"），初衷是防呆：
        // 怕用户误按热键白跑一次 GPU 推理。实际代价远大于收益：
        //   - 静音门用的是**整段平均 RMS**，静音占比越高越容易被误杀 ——
        //     说得越久、停顿越多，反而越容易被判成"没说话"；
        //   - 阈值卡在麦克风增益偏低时的语音主体电平附近，说话轻一点就整段丢。
        // 用户宁可自己删掉一句识别错的，也不要自己的话被本地阈值替它拦下。
        self.set_state(ControllerState::Processing);

        let session = self.session.load(Ordering::SeqCst);
        let audio = result.samples;
        let weak = self.self_weak.clone();
        let spawned = thread::Builder::new().name(THREAD_ASR_RUN.into()).spawn(move || {
            if let Some(inner) = weak.upgrade() {
                inner.process(audio, rate, session, recording);
            }
        });
        if let Err(ex) = spawned {
            log.error(format!("起识别线程失败: {ex}"));
            self.set_state(ControllerState::Idle);
        }
    }

    fn cancel_recording(&self) -> CommandResult {
        let log = get_logger("core");

        let state = *self.machine.lock();
        match state {
            ControllerState::Recording => {
                // 先把这轮标成作废，再停预览线程：
                // 预览线程可能正卡在一次识别里，它醒来后的 partial 回调
                // 必须已经知道自己过期了 —— 作废的文字一个字都不许推给界面。
                self.cancelled.store(true, Ordering::SeqCst);

                // 再停预览线程 —— 它用的是同一个后端，不停掉会跟识别抢 GPU
                self.stop_preview();

                let phase = std::mem::replace(&mut *self.recorder.lock(), RecorderPhase::Idle);
                self.stop_level_pump();
                self.stop_max_duration_timer();

                // 音频流还没就绪（Starting）：启动线程醒来后会看到这一轮已作废，
                // 自己把流还回去 —— 这里没有录音器可停。
                if let RecorderPhase::Ready(slot) = phase {
                    if catch_unwind(AssertUnwindSafe(|| slot.lock().stop())).is_err() {
                        log.debug("取消录音时停止录音器失败");
                    }
                }

                self.set_state(ControllerState::Idle);
                self.update_state(|s| AppState { preview_text: String::new(), ..s.clone() });
                cancelled_result()
            }
            ControllerState::Processing => {
                // 识别线程还在跑，停不掉；标记作废 + 立刻回 IDLE，
                // 免得用户被卡在"识别中"按不动热键。
                self.cancelled.store(true, Ordering::SeqCst);
                self.set_state(ControllerState::Idle);
                self.update_state(|s| AppState { preview_text: String::new(), ..s.clone() });
                cancelled_result()
            }
            _ => {
                // C# 版在这里返回 rejected 但**不发通知**（没在录音时按取消，
                // 多半是连按了两下，不该弹错误）。
                log.debug(format!("当前状态 {state:?},没有进行中的录音可取消"));
                CommandResult::rejected(REASON_NOT_RECORDING, "当前没有进行中的录音")
            }
        }
    }

    // ------------------------------------------------------------ 预览

    fn make_final_engine(&self, sample_rate: u32) -> Box<dyn StreamingEngine> {
        let backend = Arc::clone(&self.backend.lock().engine);
        let (language, context) = {
            let cfg = self.config.lock();
            (cfg.language.clone(), cfg.hotwords.clone())
        };

        // **固定整段引擎** —— 最终结果必须永远来自整段识别。
        Box::new(FullPassEngine::new(backend, sample_rate, language, context))
    }

    /// 启动实时预览线程。
    ///
    /// **预览有没有，只由 `config.show_preview` 决定** —— 后端不参与这个决定：
    /// 本地 / 网络都是"能建就建"，开关关着就一个预览线程都不建、一个请求都不发。
    ///
    /// 开关是**下一轮生效**：每轮录音都重走这里，上一轮的开关状态不影响这一轮 ——
    /// 不做广播机制（开关变化没有事件要广播，下一轮重读配置就够）。
    fn start_preview(&self, slot: Arc<Mutex<RecorderSlot>>, native_rate: u32) {
        let log = get_logger("core");

        self.stop_preview();

        let (show_preview, vad_kind, language, context) = {
            let cfg = self.config.lock();
            (cfg.show_preview, cfg.preview_vad.clone(), cfg.language.clone(), cfg.hotwords.clone())
        };

        if !show_preview {
            log.info("预览开关关闭,跳过预览线程");
            return;
        }

        let Some(factory) = &self.preview_engine_factory else {
            log.info("未装配预览引擎工厂,跳过预览线程");
            return;
        };

        let session = self.session.load(Ordering::SeqCst);

        let weak = self.self_weak.clone();
        let partial: Arc<dyn Fn(&str) + Send + Sync> = Arc::new(move |text: &str| {
            let Some(inner) = weak.upgrade() else {
                return;
            };

            // 必须过 session 检查：作废的一轮（被取消，或已被新一轮取代）
            // 的文字**绝不推 UI** —— 和最终结果一个待遇。
            if inner.is_stale(session) {
                get_logger("core").debug("这一轮已作废,丢弃预览文字");
                return;
            }

            if !text.trim().is_empty() {
                inner.update_state(|s| AppState { preview_text: text.to_string(), ..s.clone() });
            }
        });

        let noise_slot = Arc::clone(&slot);
        let noise_floor: Arc<dyn Fn() -> Option<f64> + Send + Sync> = Arc::new(move || {
            // 读失败就当没有 —— 别让一次异常把预览线程带走。
            catch_unwind(AssertUnwindSafe(|| noise_slot.lock().noise_floor())).unwrap_or(None)
        });

        let weak = self.self_weak.clone();
        let on_vad_fallback: Arc<dyn Fn(&str, &str) + Send + Sync> = Arc::new(move |reason, message| {
            if let Some(inner) = weak.upgrade() {
                inner.on_vad_fallback(reason, message);
            }
        });

        let spec = PreviewEngineSpec {
            backend: Arc::clone(&self.backend.lock().engine),
            sample_rate: native_rate,
            language,
            context,
            vad_kind,
            partial,
            noise_floor,
            on_vad_fallback,
        };

        let engine = match catch_unwind(AssertUnwindSafe(|| factory(spec))) {
            Ok(engine) => engine,
            Err(payload) => {
                log.warning(format!("造预览引擎失败,本轮不做预览: {}", panic_message(payload)));
                return;
            }
        };

        let pull = ChunkPuller::new(slot);
        let stop = Arc::new(AtomicBool::new(false));
        let stop_for_thread = Arc::clone(&stop);

        let spawned = thread::Builder::new().name(THREAD_PREVIEW.into()).spawn(move || {
            preview_loop(stop_for_thread, engine, pull);
        });

        match spawned {
            Ok(thread) => {
                *self.preview.lock() = Some(PreviewHandle { stop, thread });
            }
            Err(ex) => {
                log.error(format!("起预览线程失败: {ex}"));
            }
        }
    }

    /// 停掉预览线程。
    ///
    /// 最多等 2 秒 —— 线程可能正卡在一次推理里，不能让它把停止录音堵住。
    /// 超时就放弃，让它自己退出。
    ///
    /// 预览引擎由**预览线程**负责 close（它才是唯一的写者）：线程退出时会把
    /// 最后一句认掉，close 出来的 final 只用于收尾，最终结果不取它。
    /// 线程没退出时控制器不抢着 close —— 那会和正在进行的识别撞车。
    fn stop_preview(&self) {
        let Some(handle) = self.preview.lock().take() else {
            return;
        };

        handle.stop.store(true, Ordering::SeqCst);

        let deadline = Instant::now() + Duration::from_secs_f64(PREVIEW_STOP_TIMEOUT_SECONDS);
        while !handle.thread.is_finished() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }

        if handle.thread.is_finished() {
            let _ = handle.thread.join();
        } else {
            get_logger("core").warning(format!(
                "预览线程未在 {PREVIEW_STOP_TIMEOUT_SECONDS:.0} 秒内退出(可能卡在推理中)"
            ));
            // 不 join：JoinHandle 被 drop 就是 detach，线程自己跑完退出。
        }
    }

    // ------------------------------------------------------------ 电平 / 计时

    fn start_level_pump(&self, slot: Arc<Mutex<RecorderSlot>>) {
        let pump = LevelPump::new();
        pump.set_source(Box::new(RecorderLevelSource { slot }));

        // 只订阅**一个**回调，再由它转发给当前的订阅者列表 ——
        // 这样"电平泵起来之后才订阅"的人也能收到。
        let weak = self.self_weak.clone();
        pump.subscribe(move |frame| {
            if let Some(inner) = weak.upgrade() {
                inner.publish_levels(frame);
            }
        });

        pump.start();
        *self.level_pump.lock() = Some(pump);
    }

    fn stop_level_pump(&self) {
        let pump = self.level_pump.lock().take();
        if let Some(pump) = pump {
            // 停泵会 join 泵线程 —— 调用时**不能**持有录音器锁。
            pump.stop();
        }
    }

    fn start_max_duration_timer(&self) {
        self.stop_max_duration_timer();

        let max_duration = self.config.lock().max_duration;
        if max_duration <= 0.0 {
            return;
        }

        let (cancel, rx) = mpsc::channel::<()>();
        let weak = self.self_weak.clone();

        let spawned = thread::Builder::new().name(THREAD_MAX_DURATION.into()).spawn(move || {
            let wait = Duration::try_from_secs_f64(max_duration).unwrap_or(Duration::from_secs(3600));
            match rx.recv_timeout(wait) {
                // 被取消（收到信号 / sender 被 drop）
                Ok(()) | Err(RecvTimeoutError::Disconnected) => {}
                Err(RecvTimeoutError::Timeout) => {
                    let Some(inner) = weak.upgrade() else {
                        return;
                    };

                    let state = *inner.machine.lock();
                    if state != ControllerState::Recording {
                        return;
                    }

                    get_logger("core").info(format!("达到单次录音上限({max_duration:.0}s),自动停止"));
                    inner.notify(
                        "info",
                        kinds::RECORDING_TIMEOUT,
                        &format!("已达到单次录音上限({max_duration:.0}秒),自动停止"),
                        &[],
                    );
                    inner.stop_recording();
                }
            }
        });

        if let Ok(_handle) = spawned {
            // 线程句柄故意不存：到点后它会反调 stop_recording，
            // 退出路径 join 它会死锁。
            *self.timer.lock() = Some(TimerHandle { _cancel: cancel });
        } else {
            get_logger("core").error("起单次录音上限定时器失败");
        }
    }

    fn stop_max_duration_timer(&self) {
        // drop sender → 定时器线程的 recv_timeout 立刻返回，自己退出。
        let timer = self.timer.lock().take();
        drop(timer);
    }

    // ------------------------------------------------------------ 识别与注入

    /// 识别 + 注入（跑在后台线程里）。
    ///
    /// `recording` 是这一轮音频的留存路径（没留存就是 `None`），只用来给识别结果
    /// 留档配对。
    fn process(&self, audio: Vec<i16>, sample_rate: u32, session: u64, recording: Option<PathBuf>) {
        let log = get_logger("core");

        let mut engine = match self.final_engine.lock().take() {
            Some(engine) => engine,
            // 兜底：没走过 start_recording（比如测试直接摆状态）也能跑
            None => self.make_final_engine(sample_rate),
        };

        let outcome = catch_unwind(AssertUnwindSafe(|| {
            // 最终位：整段引擎。喂完整音频、close 出最终文本 ——
            // 和以前直接调 backend.transcribe 完全等价。
            engine.feed(&audio)?;
            engine.close()
        }));

        let text = match outcome {
            Ok(Ok(text)) => text,
            Ok(Err(err)) => {
                if self.is_stale(session) {
                    return;
                }

                self.set_state(ControllerState::Idle);
                self.notify("error", kinds::ASR_FAILED, err.message(), &[]);
                self.update_state(|s| AppState { preview_text: String::new(), ..s.clone() });
                return;
            }
            Err(payload) => {
                // 引擎炸了都不能让工作线程死掉
                let msg = panic_message(payload);
                log.error(format!("识别异常: {msg}"));
                if self.is_stale(session) {
                    return;
                }

                self.set_state(ControllerState::Idle);
                self.notify("error", kinds::ASR_FAILED, &format!("识别失败: {msg}"), &[]);
                self.update_state(|s| AppState { preview_text: String::new(), ..s.clone() });
                return;
            }
        };

        // 作废的一轮：直接丢弃（不注入、不发结果、不动状态 ——
        // 状态可能已经被新一轮的 RECORDING 接管了）
        if self.is_stale(session) {
            log.debug("这一轮已被取消,丢弃识别结果");
            return;
        }

        *self.last_text.lock() = text.clone();

        // 识别完成的一瞬间就把最终文本亮出来（复用预览通道）：
        // 预览拼接版与整段识别版可能有差异，事实已变，屏幕不能停在过时的预览上 ——
        // 尤其注入前等修饰键的窗口（最长 2.5s）。
        self.update_state(|s| AppState { preview_text: text.clone(), ..s.clone() });

        if text.trim().is_empty() {
            self.set_state(ControllerState::Idle);
            self.notify("warning", kinds::ASR_FAILED, "没听清,请再说一遍", &[]);
            self.update_state(|s| AppState { preview_text: String::new(), ..s.clone() });
            // 没听清也是一轮的结果：留档里要有这一条，复盘时才分得清
            // 「识别成功」与「压根没识别出字」。
            self.record_transcript(session, &text, recording.as_deref(), false, transcript::REASON_EMPTY_TEXT);
            return;
        }

        // 注入目标：**识别完成后、注入之前**取当前前台窗口。
        //
        // 为什么不是"开始录音时"记下的那个：说一两分钟、中途干别的事，
        // 用户早就忘了开始时在哪个窗口 —— 结束录音那一刻看着的窗口才是意图所在。
        //
        // 这一步保护的是"取前台 → 粘贴落地"这几百毫秒：这段里焦点又变了，
        // 注入器会把它还回去。**识别那 1 秒里用户切了窗口，那个窗口就是落点** ——
        // 那正是用户的意思。
        let hwnd = self.injector.foreground_window();

        // 最后一道作废检查：上面到这里的窗口只有几毫秒，
        // 但用户的取消就落在这个窗口里的话，文字一样不该出门。
        if self.is_stale(session) {
            log.debug("注入前发现这一轮已被取消,丢弃");
            return;
        }

        let (restore, trailing_space) = {
            let cfg = self.config.lock();
            (cfg.restore_clipboard, cfg.trailing_space)
        };

        let result = self.injector.paste_text(&text, hwnd, restore, trailing_space);

        self.set_state(ControllerState::Idle);

        if !result.ok {
            self.publish_inject_failure(&text, &result);
        }

        // 识别完成即留档（注入成功 / 失败都记）：用户要复原的是「自己说过的话」，
        // 不是「自己说错的话」。
        self.record_transcript(session, &text, recording.as_deref(), result.ok, &result.reason);

        // 最终结果到了，预览文字就没用了（最终结果始终来自整段识别，不是预览）
        self.update_state(|s| AppState { preview_text: String::new(), ..s.clone() });
    }

    /// 注入失败通知：按**实况**分档，不说假话。
    ///
    /// 失败也要把原文带出去：只报一句"文本注入失败"，用户既看不到自己说了什么，
    /// 也没法把它捞回来 —— 那段话就等于不存在了。
    fn publish_inject_failure(&self, text: &str, result: &InjectResult) {
        let fields = [(FIELD_TEXT, text), (FIELD_REASON, result.reason.as_str())];

        if result.reason == INJECT_REASON_MODIFIER_TIMEOUT {
            // 修饰键一直没松开（与剪贴板无关）
            self.notify(
                "warning",
                kinds::INJECT_FAILED,
                "修饰键还没松开,没能自动粘贴;松开后可直接 Ctrl+V,或点「复制」",
                &fields,
            );
            return;
        }

        if result.text_in_clipboard {
            // 剪贴板里确实有我们的文本 → 只是没送出去，Ctrl+V 就能拿到
            self.notify(
                "warning",
                kinds::INJECT_FAILED,
                "文字已复制到剪贴板,但没能自动粘贴出去,按 Ctrl+V 即可",
                &fields,
            );
            return;
        }

        // 剪贴板里没有 → 复制这一步就失败了，得手动重来
        self.notify("error", kinds::INJECT_FAILED, "复制到剪贴板失败,请在胶囊上点「复制」重试", &fields);
    }

    /// 把这一轮的识别结果留档到 `data/transcripts/`（**高隐私**，见 [`crate::transcript`]）。
    ///
    /// 通知日志不记原文（`notify::LOG_PRIVATE_FIELDS`），原文只走这一条路径。
    /// 写失败只记日志：留档是副产品，不该让这一轮的结果出不去。
    fn record_transcript(
        &self,
        session: u64,
        text: &str,
        audio: Option<&Path>,
        injected: bool,
        reason: &str,
    ) {
        let (backend, model) = {
            let snapshot = self.state.lock().snapshot.clone();
            (snapshot.backend, snapshot.model)
        };

        let record = TranscriptRecord {
            time: transcript::now_stamp(),
            session,
            backend,
            model,
            // 只记文件名：项目目录会挪位置，绝对路径存下来就废了。
            audio: audio
                .and_then(Path::file_name)
                .map(|name| name.to_string_lossy().to_string()),
            text: text.to_string(),
            injected,
            reason: reason.to_string(),
        };

        if let Err(err) = transcript::append(&self.transcript_log, &record) {
            get_logger("core").debug(format!("识别结果留档失败: {err}"));
        }
    }

    // ------------------------------------------------------------ 退出

    fn shutdown(&self) {
        let log = get_logger("core");

        // 热键第一个停 —— 全局资源，占着不放会让"退出后马上重启"注册失败。
        let hotkey = self.hotkey_stop.lock().take();
        if let Some(stop) = hotkey {
            if catch_unwind(AssertUnwindSafe(|| stop())).is_err() {
                // 热键收尾失败不该挡着后面的清理
                log.debug("热键收尾失败");
            }
        }

        // 退出后不该再有录音器被挂上来：还在等音频流的启动线程据此作废。
        self.cancelled.store(true, Ordering::SeqCst);

        self.stop_preview();
        self.stop_level_pump();
        self.stop_max_duration_timer();

        let phase = std::mem::replace(&mut *self.recorder.lock(), RecorderPhase::Idle);
        if let RecorderPhase::Ready(slot) = phase {
            if catch_unwind(AssertUnwindSafe(|| slot.lock().stop())).is_err() {
                // 停止失败不影响收尾
                log.debug("停止录音器失败");
            }
        }

        let slot = self.backend.lock();
        unload_backend(&slot.engine);
    }
}

// ---------------------------------------------------------------- 自由函数

/// 取录音增量的两种形态。
///
/// 优先用 `drain_chunks()`：它只给**新增**的音频，不用每次都把全部音频重新拼一遍。
/// 只有支持快照的录音器（测试里的假录音器）才退回差量拉取：记住已经喂过多少样本，
/// 只把新增的部分切出来。效果一样，只是每次仍然要拼一次全量（那是旧录音器的固有成本）。
enum ChunkPuller {
    Drain { slot: Arc<Mutex<RecorderSlot>> },
    Snapshot { slot: Arc<Mutex<RecorderSlot>>, fed: usize },
}

impl ChunkPuller {
    fn new(slot: Arc<Mutex<RecorderSlot>>) -> Self {
        let drainable = matches!(&*slot.lock(), RecorderSlot::Drainable(_));
        if drainable {
            ChunkPuller::Drain { slot }
        } else {
            ChunkPuller::Snapshot { slot, fed: 0 }
        }
    }

    fn pull(&mut self) -> Option<Vec<i16>> {
        match self {
            ChunkPuller::Drain { slot } => {
                let chunk = slot.lock().drain().unwrap_or_default();
                if chunk.is_empty() {
                    None
                } else {
                    Some(chunk)
                }
            }
            ChunkPuller::Snapshot { slot, fed } => {
                let audio = slot.lock().snapshot();
                if audio.is_empty() || audio.len() <= *fed {
                    return None;
                }

                let chunk = audio[*fed..].to_vec();
                *fed = audio.len();
                Some(chunk)
            }
        }
    }
}

/// 后台线程：把录音增量喂给预览位的引擎。
///
/// 绝不能把这个循环放到录音回调线程或 UI 线程里 —— 识别是阻塞的，
/// 会卡住录音或界面。
///
/// 切句识别是在 `feed` 内部同步做的：断句间隔天然大于 300ms，单句识别几百毫秒，
/// 不会积压。识别期间攒下的音频会在下一次拉取时一次性喂进来
///（引擎内部按固定帧长切分，句边界不会丢）。
fn preview_loop(stop: Arc<AtomicBool>, mut engine: Box<dyn StreamingEngine>, mut pull: ChunkPuller) {
    let log = get_logger("core");

    while !stop.load(Ordering::SeqCst) {
        let chunk = match catch_unwind(AssertUnwindSafe(|| pull.pull())) {
            Ok(chunk) => chunk,
            Err(_) => {
                log.debug("取录音增量失败");
                None
            }
        };

        let Some(chunk) = chunk.filter(|c| !c.is_empty()) else {
            // 暂时没有新音频（刚开始录音 / 已经停了）
            thread::sleep(Duration::from_millis(PREVIEW_IDLE_MS));
            continue;
        };

        match catch_unwind(AssertUnwindSafe(|| engine.feed(&chunk))) {
            Ok(Ok(())) => {}
            // 喂音频失败（引擎异常）只跳过这一块，线程绝对不能死
            Ok(Err(err)) => log.debug(format!("预览喂音频失败: {}", err.message())),
            Err(_) => log.debug("预览喂音频失败: 引擎异常"),
        }
    }

    // 预览引擎归这条线程所有：退出前 close 掉它
    match catch_unwind(AssertUnwindSafe(|| engine.close())) {
        Ok(Ok(_)) => {}
        Ok(Err(err)) => log.debug(format!("关闭预览引擎失败: {}", err.message())),
        Err(_) => log.debug("关闭预览引擎失败: 引擎异常"),
    }
}

/// 把一个后端卸掉（本地释放显存 / 网络关会话）。
fn unload_backend(backend: &Arc<dyn AsrBackend>) {
    if catch_unwind(AssertUnwindSafe(|| backend.unload())).is_err() {
        get_logger("core").debug("卸载后端失败");
    }
}

/// 麦克风探测（探测过程炸了也只算"探测失败"，不该把启动流程带走）。
fn probe_mic(probe: &Arc<dyn crate::traits::MicProbe>) -> Result<(Option<i32>, String), String> {
    match catch_unwind(AssertUnwindSafe(|| probe.probe())) {
        Ok(result) => result,
        Err(payload) => Err(panic_message(payload)),
    }
}

/// 取消成功的结果（两种情况共用：录音中丢音频、识别中作废结果）。
fn cancelled_result() -> CommandResult {
    CommandResult {
        ok: true,
        reason: String::new(),
        message: "已取消".to_string(),
        text: String::new(),
    }
}

/// 状态订阅者回调（一个炸了不影响其它）。
fn call_state_listener(cb: &StateCallback, snapshot: &AppState) {
    if catch_unwind(AssertUnwindSafe(|| cb(snapshot))).is_err() {
        get_logger("core").debug("状态订阅者回调异常");
    }
}

/// 把 panic 载荷还原成一句话（写日志 / 通知用）。
fn panic_message(payload: Box<dyn std::any::Any + Send>) -> String {
    if let Some(text) = payload.downcast_ref::<&str>() {
        return (*text).to_string();
    }
    if let Some(text) = payload.downcast_ref::<String>() {
        return text.clone();
    }
    "未知异常".to_string()
}

/// 把后端名字规整成合法值（认不出来就当本地）。
///
/// 认不出来时**留一条日志**：静默回退的话，用户点了切后端却什么都没发生，
/// 只会以为程序坏了。
pub fn normalize_backend(kind: &str) -> String {
    let name = kind.trim().to_ascii_lowercase();
    if Config::ASR_BACKENDS.contains(&name.as_str()) {
        return name;
    }

    if !name.is_empty() {
        get_logger("core").warning(format!("不认识的后端 {name},按 {BACKEND_LOCAL} 处理"));
    }

    BACKEND_LOCAL.to_string()
}

/// 后端的显示名：按后端**查表**，不写死在各个分支里 ——
/// 加一个后端时，这里加一行就够了，不用满代码库找"网络"这两个字。
fn backend_label(kind: &str) -> String {
    match kind {
        BACKEND_MINIMAX => "MiniMax".to_string(),
        _ => "本地".to_string(),
    }
}

/// 编译期断言：控制器必须能跨线程共享（后台线程 / 回调都拿着它）。
#[allow(dead_code)]
fn _assert_send_sync() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<CoreController>();
    assert_send_sync::<ControllerDeps>();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::traits::{AsrError, Injector, LevelSource, Recorder, TranscribeRequest};
    use parking_lot::Condvar;

    /// 假后端：`load` 立刻就绪，`transcribe` 固定出一句话。
    /// 测试只关心"控制器这一轮读到的配置值"，不关心识别内容。
    struct FakeBackend;

    impl AsrBackend for FakeBackend {
        fn model_id(&self) -> String {
            "fake".to_string()
        }
        fn is_loaded(&self) -> bool {
            true
        }
        fn load(&self) -> Result<f64, AsrError> {
            Ok(0.0)
        }
        fn switch_model(&self, _tag: &str) -> Result<f64, AsrError> {
            Ok(0.0)
        }
        fn unload(&self) {}
        fn transcribe(&self, _req: &TranscribeRequest) -> Result<String, AsrError> {
            Ok("测试文本".to_string())
        }
    }

    /// 假录音器：一启动就有音频可取。
    struct FakeRecorder;

    impl LevelSource for FakeRecorder {
        fn levels(&self) -> Vec<f64> {
            vec![0.1]
        }
        fn noise_floor(&self) -> Option<f64> {
            Some(0.001)
        }
        fn elapsed(&self) -> f64 {
            0.0
        }
    }

    impl Recorder for FakeRecorder {
        fn start(&mut self) -> Result<(), String> {
            Ok(())
        }
        fn stop(&mut self) -> RecorderStopResult {
            RecorderStopResult { samples: vec![1; 1600], sample_rate: 16000 }
        }
        fn snapshot(&self) -> Vec<i16> {
            vec![1; 1600]
        }
        fn native_rate(&self) -> u32 {
            16000
        }
    }

    /// 假注入器：把每一轮收到的 `(restore, trailing_space)` 记下来 ——
    /// 那就是控制器这一轮**实际读到**的配置（注入前现读）。
    #[derive(Clone, Default)]
    struct RecordingInjector {
        calls: Arc<Mutex<Vec<(bool, bool)>>>,
    }

    impl Injector for RecordingInjector {
        fn paste_text(&self, _text: &str, _hwnd: isize, restore: bool, trailing_space: bool) -> InjectResult {
            self.calls.lock().push((restore, trailing_space));
            InjectResult { ok: true, reason: String::new(), text_in_clipboard: false }
        }
        fn foreground_window(&self) -> isize {
            0
        }
        fn restore_foreground(&self, _hwnd: isize) -> bool {
            true
        }
        fn held_modifiers(&self) -> HashSet<String> {
            HashSet::new()
        }
    }

    /// 假注入器：按键没送出去（文本留在剪贴板里）。
    struct FailingInjector;

    impl Injector for FailingInjector {
        fn paste_text(&self, _text: &str, _hwnd: isize, _restore: bool, _trailing_space: bool) -> InjectResult {
            InjectResult { ok: false, reason: "keys_not_sent".to_string(), text_in_clipboard: true }
        }
        fn foreground_window(&self) -> isize {
            0
        }
        fn restore_foreground(&self, _hwnd: isize) -> bool {
            true
        }
        fn held_modifiers(&self) -> HashSet<String> {
            HashSet::new()
        }
    }

    /// 通知日志 / 识别结果留档都指到临时目录：单测不该往仓库的 `data/` 里写东西。
    ///
    /// `name` 让每个用例各写各的文件 —— 测试是并行跑的，共用一个文件会互相截胡。
    fn test_notify_log(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("voice-mikon-core-controller-test-{name}-notify.log"))
    }

    fn test_transcript_log(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("voice-mikon-core-controller-test-{name}-transcripts.jsonl"))
    }

    /// 装配跑一轮录音所需的最小依赖（不探测麦克风、不做预览、不留存录音），
    /// 录音器工厂由调用方给 —— 要测启动时序就得换一颗能卡住的录音器。
    fn make_controller_with_recorder_factory(
        config: Arc<Mutex<Config>>,
        injector: Arc<dyn Injector>,
        recorder_factory: RecorderFactory,
        name: &str,
    ) -> CoreController {
        let notifier = NotificationHub::new(Some(test_notify_log(name)));

        let deps = ControllerDeps::new(
            config,
            Box::new(|_kind: &str| Arc::new(FakeBackend) as Arc<dyn AsrBackend>),
            recorder_factory,
            injector,
        )
        .with_notifier(notifier)
        .with_transcript_log(test_transcript_log(name));

        CoreController::new(deps)
    }

    fn make_controller_with(
        config: Arc<Mutex<Config>>,
        injector: Arc<dyn Injector>,
        name: &str,
    ) -> CoreController {
        make_controller_with_recorder_factory(
            config,
            injector,
            Box::new(|_device: Option<i32>| RecorderHandle::Snapshot(Box::new(FakeRecorder))),
            name,
        )
    }

    /// 等这一轮的音频流就绪。
    ///
    /// 「录音中」是点击那一刻就承诺的（见模块文档），所以停 / 取消之前得先确认音频流
    /// 真的起来了 —— 否则那一下会被当成"取消这次启动"。电平泵是就绪之后才起的，
    /// 收到第一帧就说明就绪了。
    fn wait_until_recorder_ready(controller: &CoreController) {
        let seen = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&seen);
        controller.subscribe_levels(move |_frame| flag.store(true, Ordering::SeqCst));
        wait_for("音频流就绪", || seen.load(Ordering::SeqCst));
    }

    fn make_controller(config: Arc<Mutex<Config>>) -> (CoreController, RecordingInjector) {
        let injector = RecordingInjector::default();
        let controller = make_controller_with(config, Arc::new(injector.clone()), "shared");
        (controller, injector)
    }

    /// 轮询到条件成立（识别在后台线程里跑，不能靠 sleep 撞运气）。
    fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            if done() {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("等「{what}」超时");
    }

    /// 配置只有一份真相：面板改完，控制器**下一轮**就按新值干活。
    ///
    /// 回归的是"控制器拿 owned 副本"那个缺陷 —— 用户在面板关掉「归还」，
    /// 控制器照样归还剪贴板。面板写的就是 `ControllerDeps::config` 那个句柄，
    /// 所以这里直接改句柄等同于面板改设置。
    #[test]
    fn 面板改归还开关后控制器下一轮按新值注入() {
        let config = Arc::new(Mutex::new(Config::defaults()));
        let (controller, injector) = make_controller(Arc::clone(&config));
        controller.start();
        wait_for("引擎就绪", || controller.state_snapshot().state == AppStates::IDLE);

        // 第一轮：默认配置（归还开、尾随空格开）。
        controller.try_start_recording();
        wait_until_recorder_ready(&controller);
        controller.try_stop_recording();
        wait_for("第一轮注入", || !injector.calls.lock().is_empty());
        assert_eq!(injector.calls.lock()[0], (true, true));

        config.lock().restore_clipboard = false;
        config.lock().trailing_space = false;
        wait_for("回到待机", || controller.state_snapshot().state == AppStates::IDLE);

        // 第二轮：注入前现读配置 —— 不需要任何"通知控制器重新加载"。
        controller.try_start_recording();
        wait_until_recorder_ready(&controller);
        controller.try_stop_recording();
        wait_for("第二轮注入", || injector.calls.lock().len() >= 2);
        assert_eq!(injector.calls.lock()[1], (false, false));
    }

    /// 隐私分级：识别原文只进高隐私留档，通知日志里一个字都不许有。
    ///
    /// 注入失败的通知**对象**必须带原文（胶囊的文案分档、错误态的「复制」都要用），
    /// 落盘那一刻才拦掉 —— 这里两头一起验。
    #[test]
    fn 注入失败时原文进留档不进通知日志() {
        let _ = std::fs::remove_file(test_notify_log("privacy"));
        let _ = std::fs::remove_file(test_transcript_log("privacy"));

        let config = Arc::new(Mutex::new(Config::defaults()));
        let controller = make_controller_with(Arc::clone(&config), Arc::new(FailingInjector), "privacy");
        controller.start();
        wait_for("引擎就绪", || controller.state_snapshot().state == AppStates::IDLE);

        controller.try_start_recording();
        wait_until_recorder_ready(&controller);
        controller.try_stop_recording();
        wait_for("识别结果留档落盘", || {
            std::fs::read_to_string(test_transcript_log("privacy"))
                .map(|body| body.contains("测试文本"))
                .unwrap_or(false)
        });

        // 通知日志：系统事件照常记，原文被拦掉。
        let notify = std::fs::read_to_string(test_notify_log("privacy")).unwrap_or_default();
        assert!(notify.contains(kinds::INJECT_FAILED), "注入失败要进通知日志: {notify}");
        assert!(!notify.contains("测试文本"), "识别原文不该进通知日志: {notify}");

        // 留档：原文在这里，并如实记下没送达。
        let body = std::fs::read_to_string(test_transcript_log("privacy")).unwrap();
        let record: serde_json::Value = serde_json::from_str(body.lines().last().unwrap()).unwrap();
        assert_eq!(record["text"], "测试文本");
        assert_eq!(record["injected"], false);
        assert_eq!(record["reason"], "keys_not_sent");
        assert_eq!(record["backend"], config.lock().backend.as_str(), "留档记的是这一轮实际用的后端");
    }

    /// 单次录音上限同理：起定时器时现读配置，改完下一轮就到点自动停。
    #[test]
    fn 面板改最大录音时长后下一轮按新值自动停() {
        let config = Arc::new(Mutex::new(Config::defaults()));
        let (controller, _injector) = make_controller(Arc::clone(&config));
        controller.start();
        wait_for("引擎就绪", || controller.state_snapshot().state == AppStates::IDLE);

        // 默认 120 秒 —— 这一轮不会自己停；改成 0.2 秒再起这一轮。
        config.lock().max_duration = 0.2;

        controller.try_start_recording();
        assert_eq!(controller.state_snapshot().state, AppStates::RECORDING);
        wait_until_recorder_ready(&controller);
        wait_for("到点自动停止", || controller.state_snapshot().state != AppStates::RECORDING);
    }

    // ------------------------------------------------------------ 启动时序

    /// 启动闸门：慢启动录音器的 `start()` 一直等到它打开。
    #[derive(Default)]
    struct StartGate {
        open: Mutex<bool>,
        cv: Condvar,
    }

    impl StartGate {
        fn wait(&self) {
            let mut open = self.open.lock();
            while !*open {
                self.cv.wait(&mut open);
            }
        }

        fn open(&self) {
            *self.open.lock() = true;
            self.cv.notify_all();
        }
    }

    /// 慢启动录音器：`start()` 卡在闸门上，直到测试放行。
    ///
    /// 闸门关着的时候音频流必然没就绪 —— 那正是"点击那一刻就该进录音态"要锁的一段。
    struct GatedRecorder {
        gate: Arc<StartGate>,
        returned: Arc<AtomicBool>,
        stopped: Arc<AtomicBool>,
    }

    impl LevelSource for GatedRecorder {
        fn levels(&self) -> Vec<f64> {
            vec![0.1]
        }

        fn noise_floor(&self) -> Option<f64> {
            Some(0.001)
        }

        fn elapsed(&self) -> f64 {
            0.0
        }
    }

    impl Recorder for GatedRecorder {
        fn start(&mut self) -> Result<(), String> {
            self.gate.wait();
            self.returned.store(true, Ordering::SeqCst);
            Ok(())
        }

        fn stop(&mut self) -> RecorderStopResult {
            self.stopped.store(true, Ordering::SeqCst);
            RecorderStopResult { samples: vec![1; 1600], sample_rate: 16000 }
        }

        fn snapshot(&self) -> Vec<i16> {
            vec![1; 1600]
        }

        fn native_rate(&self) -> u32 {
            16000
        }
    }

    /// 起不来的录音器：`start()` 直接失败。
    struct FailingRecorder;

    impl LevelSource for FailingRecorder {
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

    impl Recorder for FailingRecorder {
        fn start(&mut self) -> Result<(), String> {
            Err("设备被占用".to_string())
        }

        fn stop(&mut self) -> RecorderStopResult {
            RecorderStopResult { samples: Vec::new(), sample_rate: 16000 }
        }

        fn snapshot(&self) -> Vec<i16> {
            Vec::new()
        }

        fn native_rate(&self) -> u32 {
            16000
        }
    }

    /// 装配一个用慢启动录音器的控制器，闸门与标志交给调用方。
    fn gated_controller(
        name: &str,
    ) -> (CoreController, RecordingInjector, Arc<StartGate>, Arc<AtomicBool>, Arc<AtomicBool>) {
        let gate = Arc::new(StartGate::default());
        let returned = Arc::new(AtomicBool::new(false));
        let stopped = Arc::new(AtomicBool::new(false));

        let factory: RecorderFactory = {
            let gate = Arc::clone(&gate);
            let returned = Arc::clone(&returned);
            let stopped = Arc::clone(&stopped);
            Box::new(move |_device: Option<i32>| {
                RecorderHandle::Snapshot(Box::new(GatedRecorder {
                    gate: Arc::clone(&gate),
                    returned: Arc::clone(&returned),
                    stopped: Arc::clone(&stopped),
                }))
            })
        };

        let injector = RecordingInjector::default();
        let controller = make_controller_with_recorder_factory(
            Arc::new(Mutex::new(Config::defaults())),
            Arc::new(injector.clone()),
            factory,
            name,
        );

        (controller, injector, gate, returned, stopped)
    }

    /// 点击那一刻就进录音态 —— 音频流还没 play 起来，界面也不该等它。
    ///
    /// 锁的是实测缺陷：重启后第一次点击，录音已经在路上了，覆盖层却要等一段才切到录音态。
    /// 断言不靠计时：看的是「推到录音态那一刻，音频流就绪了没有」。
    #[test]
    fn 点击那一刻就进录音态_不等音频流就绪() {
        let (controller, _injector, gate, returned, stopped) = gated_controller("start-latency");
        controller.start();
        wait_for("引擎就绪", || controller.state_snapshot().state == AppStates::IDLE);

        // 看门狗：闸门最终一定会开。实现若退化成"同步等音频流"，这条用例会卡死；
        // 有了看门狗，它只是断言失败。
        let (done, done_rx) = mpsc::channel::<()>();
        let watchdog = {
            let gate = Arc::clone(&gate);
            thread::spawn(move || {
                if done_rx.recv_timeout(Duration::from_secs(5)).is_err() {
                    gate.open();
                }
            })
        };

        let ready_when_pushed = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&ready_when_pushed);
        let returned_flag = Arc::clone(&returned);
        controller.subscribe_state(move |state| {
            if state.state == AppStates::RECORDING {
                sink.lock().push(returned_flag.load(Ordering::SeqCst));
            }
        });

        controller.try_start_recording();

        assert_eq!(
            ready_when_pushed.lock().as_slice(),
            [false],
            "进录音态时音频流必须还没就绪 —— 界面等的就是这一段"
        );

        gate.open();
        let _ = done.send(());
        let _ = watchdog.join();

        controller.try_cancel_recording();
        wait_for("录音器已收尾", || stopped.load(Ordering::SeqCst));
    }

    /// 音频流起不来：从录音态退回，并明确报错（不静默回落）。
    #[test]
    fn 音频流起不来时从录音态退回并报错() {
        let _ = std::fs::remove_file(test_notify_log("start-failed"));

        let controller = make_controller_with_recorder_factory(
            Arc::new(Mutex::new(Config::defaults())),
            Arc::new(RecordingInjector::default()),
            Box::new(|_device: Option<i32>| RecorderHandle::Snapshot(Box::new(FailingRecorder))),
            "start-failed",
        );
        controller.start();
        wait_for("引擎就绪", || controller.state_snapshot().state == AppStates::IDLE);

        controller.try_start_recording();
        wait_for("启动失败后退回待机", || controller.state_snapshot().state == AppStates::IDLE);

        let notify = std::fs::read_to_string(test_notify_log("start-failed")).unwrap_or_default();
        assert!(notify.contains(kinds::RECORDING_FAILED), "启动失败必须明确报错: {notify}");
    }

    /// 音频流还没就绪时点「取消」：这次启动当场作废，不识别、不注入。
    #[test]
    fn 音频流未就绪时取消_不识别不注入() {
        let _ = std::fs::remove_file(test_transcript_log("cancel-before-ready"));

        let (controller, injector, gate, _returned, stopped) = gated_controller("cancel-before-ready");
        controller.start();
        wait_for("引擎就绪", || controller.state_snapshot().state == AppStates::IDLE);

        controller.try_start_recording();
        let result = controller.try_cancel_recording();

        assert!(result.ok, "未就绪时取消要算取消成功,不是「没在录音」");
        assert_eq!(controller.state_snapshot().state, AppStates::IDLE, "取消后立刻回到待机");

        // 放行：启动线程醒来时这一轮已经作废，必须自己把流还回去。
        gate.open();
        wait_for("作废的一轮把流还回去", || stopped.load(Ordering::SeqCst));

        assert!(injector.calls.lock().is_empty(), "取消的一轮不许注入");
        let body = std::fs::read_to_string(test_transcript_log("cancel-before-ready")).unwrap_or_default();
        assert!(body.is_empty(), "取消的一轮不许识别: {body}");
    }
}
