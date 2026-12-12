//! 装配依赖：控制器要的"谁能给我什么"，全部以工厂闭包 + 共享资源的形式注入。
//!
//! 目标是 `voice-mikon-core` **不依赖** `voice-mikon-shell` / `voice-mikon-engines` / `voice-mikon-audio` 的任何具体类型：
//! 控制器只认 `traits.rs` 里的窄接口 + 这里的工厂签名，实现由 `voice-mikon-app` 装配。
//!
//! 工厂而不是实例，是因为"每轮现造"这条规矩：录音器 / 预览引擎 / 最终引擎
//! 都活不过一轮录音，长期持有一个实例等于把上一轮的设备句柄、
//! LSTM 状态、显存碎片带到下一轮 —— 表现是"第二轮开始预览不出字"，
//! 而这种错只在真机上出现。

use std::path::PathBuf;
use std::sync::Arc;

use parking_lot::Mutex;

use crate::config::Config;
use crate::notify::NotificationHub;
use crate::traits::{
    AsrBackend, Clipboard, DrainableRecorder, Injector, LevelSource, MicProbe, Recorder,
    RecorderStopResult,
};

use super::engine::StreamingEngine;

/// 预览引擎的装配规格（控制器 → 预览引擎工厂）。
///
/// 控制器把"这一轮预览需要知道的一切"打包传过去，工厂照着造引擎。
/// 为什么不直接传录音器：**预览引擎不该依赖录音器**，它依赖的是
/// "谁来供数"这个窄接口 —— 测试里给个固定底噪的闭包，行为就完全可复现。
pub struct PreviewEngineSpec {
    /// 这一轮的后端（预览位和最终位共用同一个后端实例）。
    pub backend: Arc<dyn AsrBackend>,
    /// 音频的**实际**采样率（设备原生率）。重采样由后端内部做。
    pub sample_rate: u32,
    /// `None` = 自动检测语种。
    pub language: Option<String>,
    /// 词表数组（拼接成 context 串是后端的事）。
    pub context: Vec<String>,
    /// 配置里的 `preview_vad`（`silero` / `energy`）。
    ///
    /// **只影响预览的断句**：最终识别永远是把整段音频直送后端，不加任何本地预判。
    pub vad_kind: String,
    /// 预览文字回调 —— 给的是**已识别句子的拼接**，调用方按"整体替换"处理。
    ///
    /// 跑在预览线程里；控制器在回调里做过期检查，作废的一轮一个字都不推。
    pub partial: Arc<dyn Fn(&str) + Send + Sync>,
    /// 底噪估计的供给口：每帧问一次当前底噪，`None` = 估计还没收敛。
    ///
    /// 只有能量法判定器用它（Silero 不看底噪）。门限随底噪走而不是固定值 ——
    /// 固定门被环境变化整个穿过，实测切句判定整轮失效。
    pub noise_floor: Arc<dyn Fn() -> Option<f64> + Send + Sync>,
    /// VAD 降级回调 `(reason, message)`：Silero 不可用 → 降级为能量判定。
    ///
    /// 降级永远不抛异常 —— 判定层挂了不该让整个录音流程起不来。
    pub on_vad_fallback: Arc<dyn Fn(&str, &str) + Send + Sync>,
}

/// 录音器工厂的返回值：告诉控制器这颗录音器能不能**增量拉取**。
///
/// 正式录音器实现 `DrainableRecorder`（只给新增音频，不用每次把全量重拼一遍）；
/// 只有 `snapshot` 语义的假录音器（测试用）退回差量拉取。
pub enum RecorderHandle {
    Drainable(Box<dyn DrainableRecorder>),
    Snapshot(Box<dyn Recorder>),
}

/// 控制器内部的录音器槽位：两种形态统一成一套调用。
///
/// 不用 trait upcast 是为了少踩一个编译器版本的坑 —— 两条分支各自转发，
/// 行为一模一样。
pub(crate) enum RecorderSlot {
    Drainable(Box<dyn DrainableRecorder>),
    Snapshot(Box<dyn Recorder>),
}

impl From<RecorderHandle> for RecorderSlot {
    fn from(handle: RecorderHandle) -> Self {
        match handle {
            RecorderHandle::Drainable(r) => RecorderSlot::Drainable(r),
            RecorderHandle::Snapshot(r) => RecorderSlot::Snapshot(r),
        }
    }
}

impl RecorderSlot {
    pub(crate) fn start(&mut self) -> Result<(), String> {
        match self {
            RecorderSlot::Drainable(r) => r.start(),
            RecorderSlot::Snapshot(r) => r.start(),
        }
    }

    pub(crate) fn stop(&mut self) -> RecorderStopResult {
        match self {
            RecorderSlot::Drainable(r) => r.stop(),
            RecorderSlot::Snapshot(r) => r.stop(),
        }
    }

    pub(crate) fn snapshot(&self) -> Vec<i16> {
        match self {
            RecorderSlot::Drainable(r) => r.snapshot(),
            RecorderSlot::Snapshot(r) => r.snapshot(),
        }
    }

    pub(crate) fn native_rate(&self) -> u32 {
        match self {
            RecorderSlot::Drainable(r) => r.native_rate(),
            RecorderSlot::Snapshot(r) => r.native_rate(),
        }
    }

    /// 取走新增音频；不支持增量拉取的录音器返回 `None`。
    pub(crate) fn drain(&mut self) -> Option<Vec<i16>> {
        match self {
            RecorderSlot::Drainable(r) => Some(r.drain_chunks()),
            RecorderSlot::Snapshot(_) => None,
        }
    }

    pub(crate) fn levels(&self) -> Vec<f64> {
        match self {
            RecorderSlot::Drainable(r) => r.levels(),
            RecorderSlot::Snapshot(r) => r.levels(),
        }
    }

    pub(crate) fn noise_floor(&self) -> Option<f64> {
        match self {
            RecorderSlot::Drainable(r) => r.noise_floor(),
            RecorderSlot::Snapshot(r) => r.noise_floor(),
        }
    }

    pub(crate) fn elapsed(&self) -> f64 {
        match self {
            RecorderSlot::Drainable(r) => r.elapsed(),
            RecorderSlot::Snapshot(r) => r.elapsed(),
        }
    }
}

/// 电平泵的数据源适配器：把"锁里的录音器"包成 `LevelSource`。
///
/// 电平泵每 1/30 秒锁一次录音器 —— 所以**停泵时绝不能持有录音器锁**，
/// 否则泵线程在等锁、调用方在等泵退出，直接死锁。
pub(crate) struct RecorderLevelSource {
    pub(crate) slot: Arc<Mutex<RecorderSlot>>,
}

impl LevelSource for RecorderLevelSource {
    fn levels(&self) -> Vec<f64> {
        self.slot.lock().levels()
    }

    fn noise_floor(&self) -> Option<f64> {
        self.slot.lock().noise_floor()
    }

    fn elapsed(&self) -> f64 {
        self.slot.lock().elapsed()
    }
}

/// 后端工厂：按 kind（`local` / `minimax`）造一颗**未加载**的后端。
///
/// 加载由控制器做（切换时的顺序是"造新的 → 加载新的 → 卸旧的"）。
pub type BackendFactory = Box<dyn Fn(&str) -> Arc<dyn AsrBackend> + Send + Sync>;

/// 录音器工厂：参数是探测出来的输入设备号（`None` = 自动挑选）。
pub type RecorderFactory = Box<dyn Fn(Option<i32>) -> RecorderHandle + Send + Sync>;

/// 预览引擎工厂：按规格造一颗分句预览引擎。
///
/// `None`（不装配）= 这台机器不做预览。预览有没有**只由用户开关**决定，
/// 但工厂没给的话连引擎都造不出来，控制器不假装有。
pub type PreviewEngineFactory = Box<dyn Fn(PreviewEngineSpec) -> Box<dyn StreamingEngine> + Send + Sync>;

/// 录音留存：把原始音频存成 WAV（调试用），返回**落盘路径**。
///
/// 调试期需要**同一段真实录音**反复回放才能定位"预览零出字"这类问题
/// （日志分不清是没喂进去还是没识别出来）。存盘失败绝不影响主流程。
///
/// 返回路径是为了让识别结果留档（`crate::transcript`）能记下配对的音频文件 ——
/// 复盘时"音频 + 文本"按这个键一一对应，不靠两边时间戳碰运气对齐。
/// `None` = 这一轮没存成（音频为空 / 存盘失败）。
pub type RecordingSaver = Box<dyn Fn(&[i16], u32) -> Option<PathBuf> + Send + Sync>;

/// 控制器的全部装配依赖。
///
/// 必填：配置 / 通知中心 / 后端工厂 / 录音器工厂 / 注入器。
/// 选填：剪贴板 / 麦克风探测 / 预览引擎工厂 / 录音留存。
pub struct ControllerDeps {
    /// 配置 —— **与 presenter / 面板共用同一份**（共享句柄，不是副本）。
    ///
    /// 以前这里要一份 owned 副本，于是有两份真相：面板上关掉「归还」或改了最大录音时长，
    /// 控制器照样按旧值干活（用户关了归还，剪贴板还是被还回去）。
    /// 控制器每一轮录音本来就是**现读**配置，换成共享句柄就够了 ——
    /// 不需要第三份副本，也不需要面板改完再显式通知控制器重新加载。
    pub config: Arc<Mutex<Config>>,
    pub notifier: NotificationHub,
    pub backend_factory: BackendFactory,
    pub recorder_factory: RecorderFactory,
    pub injector: Arc<dyn Injector>,
    /// 剪贴板服务（owner 窗口在**创建它的线程**）。
    ///
    /// 控制器自己不碰剪贴板（注入器内部会碰），留着它是为了让装配层
    /// 退出时能拿到同一个实例做 `release_ownership` —— 归还所有权必须和
    /// 写入是同一个 owner 窗口。
    pub clipboard: Option<Arc<dyn Clipboard>>,
    /// 麦克风探测（同步做完，探测要 2 秒）。`None` = 不探测。
    pub mic_probe: Option<Arc<dyn MicProbe>>,
    pub preview_engine_factory: Option<PreviewEngineFactory>,
    pub recording_saver: Option<RecordingSaver>,
    /// 识别结果留档的落盘路径（**高隐私**，见 `crate::transcript`）。
    ///
    /// 装配层不改它就是 `data/transcripts/transcripts.jsonl`；测试指到临时目录，
    /// 不往仓库的 `data/` 里写东西。
    pub transcript_log: PathBuf,
}

impl ControllerDeps {
    /// 必填项 + 通知中心默认（`data/notify.log`）。
    pub fn new(
        config: Arc<Mutex<Config>>,
        backend_factory: BackendFactory,
        recorder_factory: RecorderFactory,
        injector: Arc<dyn Injector>,
    ) -> Self {
        Self {
            config,
            notifier: NotificationHub::default(),
            backend_factory,
            recorder_factory,
            injector,
            clipboard: None,
            mic_probe: None,
            preview_engine_factory: None,
            recording_saver: None,
            transcript_log: voice_mikon_utils::Paths::transcripts_path(),
        }
    }

    /// 换掉识别结果留档的落盘路径（测试 / 特殊装配用）。
    pub fn with_transcript_log(mut self, path: impl Into<PathBuf>) -> Self {
        self.transcript_log = path.into();
        self
    }

    pub fn with_notifier(mut self, notifier: NotificationHub) -> Self {
        self.notifier = notifier;
        self
    }

    pub fn with_clipboard(mut self, clipboard: Arc<dyn Clipboard>) -> Self {
        self.clipboard = Some(clipboard);
        self
    }

    pub fn with_mic_probe(mut self, probe: Arc<dyn MicProbe>) -> Self {
        self.mic_probe = Some(probe);
        self
    }

    pub fn with_preview_engine_factory(mut self, factory: PreviewEngineFactory) -> Self {
        self.preview_engine_factory = Some(factory);
        self
    }

    pub fn with_recording_saver(mut self, saver: RecordingSaver) -> Self {
        self.recording_saver = Some(saver);
        self
    }
}
