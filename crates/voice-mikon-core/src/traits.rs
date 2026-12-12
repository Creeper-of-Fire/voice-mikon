//! 窄接口：业务核心只认"谁能给我什么"，不认识具体实现。
//!
//! 翻译自 `IAsrBackend` / `IRecorder` / `ILevelSource`，并补上 Rust 侧
//! 为并行开发而倒置的两条（`Clipboard` / `Injector` / `MicProbe`）。
//!
//! 实现方：
//!
//! | trait | 实现 crate |
//! |---|---|
//! | [`AsrBackend`] | `voice-mikon-engines`（本地管道 / MiniMax） |
//! | [`Recorder`] / [`LevelSource`] / [`MicProbe`] | `voice-mikon-audio` |
//! | [`Clipboard`] / [`Injector`] | `voice-mikon-shell` |
//!
//! ⚠ 规矩：**热键 / 托盘 / 覆盖层窗口 / 面板窗口不进这里**。
//! 它们不是业务核心的依赖，由装配层（`voice-mikon-app`）直接驱动。

use std::collections::HashSet;

// ---------------------------------------------------------------- 识别后端

/// 一次识别请求。
#[derive(Clone, Debug)]
pub struct TranscribeRequest {
    /// 单声道 int16 PCM。
    pub samples: Vec<i16>,
    /// **传入音频的实际采样率**（设备原生率，通常是 48 kHz）。
    pub sample_rate: u32,
    /// `None` = 自动检测语种。
    pub language: Option<String>,
    /// 词表数组（**不是**拼好的 context 串 —— 拼接由后端负责，
    /// 因为网络后端没有 context biasing 入口，那一路**不注入**热词）。
    pub context: Vec<String>,
}

/// 模型加载或推理失败。
#[derive(Debug, Clone, thiserror::Error)]
pub enum AsrError {
    /// 单次请求失败，后端**还活着**（典型：某一句识别失败）。
    #[error("{0}")]
    Request(String),
    /// 后端**整体不可用**（典型：`load` 失败 —— 权重缺失 / torch 没装）。
    #[error("{0}")]
    Fatal(String),
}

impl AsrError {
    pub fn message(&self) -> &str {
        match self {
            AsrError::Request(m) | AsrError::Fatal(m) => m,
        }
    }

    pub fn is_fatal(&self) -> bool {
        matches!(self, AsrError::Fatal(_))
    }
}

/// 识别后端的统一接口（本地 / 网络，**互斥**，同一时刻只留一个）。
///
/// **为什么要有 `unload`**：两种后端互斥，切走后必须真的把资源还回去 ——
/// 本地要释放显存 + 结束子进程，不然"切到网络省显存"就是空话。
///
/// **预览不归后端管**：后端**不声明**"自己支不支持流式"—— 那种能力位会把
/// "引擎种类"和"能不能预览"搅在一起，最后长出"网络引擎不支持实时预览"这种分支。
/// 预览有没有**只由用户开关**决定。
pub trait AsrBackend: Send + Sync {
    /// 面板显示用的标识。
    fn model_id(&self) -> String;

    /// 后端是否就绪（可以识别了）。
    fn is_loaded(&self) -> bool;

    /// 加载后端，返回耗时秒数。失败返 `Err(AsrError::Fatal)`。
    fn load(&self) -> Result<f64, AsrError>;

    /// 切换模型规格（重新加载），返回耗时秒数。
    fn switch_model(&self, tag: &str) -> Result<f64, AsrError>;

    /// 卸载后端：本地释放显存 + 结束子进程，网络关闭 HTTP 会话。
    fn unload(&self);

    /// 识别音频，返回文本。
    fn transcribe(&self, req: &TranscribeRequest) -> Result<String, AsrError>;
}

// ---------------------------------------------------------------- 录音

/// 一次录音的结果：int16 单声道样本 + 设备原生采样率。
#[derive(Clone, Debug)]
pub struct RecorderStopResult {
    pub samples: Vec<i16>,
    pub sample_rate: u32,
}

/// 电平数据源（录音器实现它）。
///
/// Core 不认识音频设备 —— 只认"谁能给我电平序列、底噪估计和计时"。
pub trait LevelSource: Send {
    /// 最近的音量电平序列（线性 RMS，0..1 量纲）。
    fn levels(&self) -> Vec<f64>;

    /// 环境底噪估计（线性 RMS）；**样本不足时是 `None`（不是 0）**。
    fn noise_floor(&self) -> Option<f64>;

    /// 已录音时长（秒）。
    fn elapsed(&self) -> f64;
}

/// 录音器抽象 —— **Core 不认识音频设备**。
pub trait Recorder: LevelSource {
    /// 启动录音。失败返回 `Err`（原因写进日志）。
    fn start(&mut self) -> Result<(), String>;

    /// 停止录音并返回**设备原生采样率**的单声道 int16 音频。
    fn stop(&mut self) -> RecorderStopResult;

    /// 当前已录到的音频（原生采样率，int16 单声道）—— **不消费**。
    fn snapshot(&self) -> Vec<i16>;

    /// 设备原生采样率（Hz）。
    fn native_rate(&self) -> u32;
}

/// 支持**增量拉取**的录音器（正式录音器实现它）。
///
/// 只给**新增**的音频，不用每次都把全部音频重新拼一遍。
/// 不支持 `snapshot` 语义的假录音器（测试用）可以只实现 `Recorder`。
pub trait DrainableRecorder: Recorder {
    /// 取走"上次取走之后新录到的音频"（原生采样率，int16 单声道）。
    fn drain_chunks(&mut self) -> Vec<i16>;
}

/// 麦克风探测（装配层接进来；同步做完，探测要 2 秒）。
///
/// 返回 `(端点序号, 描述)`；`None` 序号 = 自动挑选。
pub trait MicProbe: Send + Sync {
    fn probe(&self) -> Result<(Option<i32>, String), String>;
}

// ---------------------------------------------------------------- 剪贴板

/// 一次剪贴板写入的结果。
#[derive(Clone, Debug)]
pub struct ClipboardResult {
    pub ok: bool,
    /// 成功时是空串；失败时是 `open_failed` / `write_failed` / `verify_failed`。
    pub reason: String,
}

impl ClipboardResult {
    pub fn success() -> Self {
        Self { ok: true, reason: String::new() }
    }

    pub fn failed(reason: impl Into<String>) -> Self {
        Self { ok: false, reason: reason.into() }
    }
}

/// 剪贴板读写。
///
/// **三条不能破的规矩**（来自仓库 AGENTS.md + Python 源码的踩坑记录）：
///
/// 1. **写入必须带 owner**（实现方的 message-only 窗口）。
///    `OpenClipboard(NULL)` 写入的话，第三方剪贴板管理器（Ditto 一类）查不到来源，
///    只能把识别文本标注成"用户正聚焦的那个应用" —— 带上我们自己的 owner 窗口，
///    来源标注才归位。别改回 `OpenClipboard(0)`。
///
/// 2. **owner 窗口必须活在长命线程上**。
///    Windows 规矩：owner 窗口被销毁时，系统连带清空剪贴板；而 owner 窗口属于
///    创建它的线程，线程一退出窗口就被系统销毁。生产环境里 owner 窗口固定在
///    **主线程**创建；别的线程只复用、不重建。
///
/// 3. **写入要读回校验**。
///    `SetClipboardData` 返回非零只说明"系统收下了这块内存"，不代表剪贴板里真的有
///    这份内容（被别人占着、写完立刻被覆盖、owner 窗口已失效都会让"写入成功"
///    变成一句空话）。实测症状：程序报"已复制成功"，剪贴板里什么都没有。
pub trait Clipboard: Send + Sync {
    /// 读文本。
    ///
    /// * `Ok(Some(text))` —— 读到了文本
    /// * `Ok(None)` —— 读到了，但里面**没有** `CF_UNICODETEXT` 格式
    /// * `Err(_)` —— **读失败**（锁内存失败 / 打不开）
    ///
    /// "读失败"和"里面没有文本"必须分得清：读失败说明我们**不知道**原内容是什么，
    /// 也就没法归还 —— 那就干脆不还，把识别结果留在剪贴板里。
    fn read_text(&self) -> Result<Option<String>, String>;

    /// 写文本（带 owner + 读回校验）。
    fn write_text(&self, text: &str) -> ClipboardResult;

    /// 当前剪贴板序号（`GetClipboardSequenceNumber`），用于**归属判定**。
    ///
    /// 恢复前比对序号：写入之后的序号被别的进程推进过 = 用户动过 → **放弃恢复**，
    /// 用户的新内容优先。
    fn sequence_number(&self) -> u32;

    /// 退出前把剪贴板所有权转给 NULL，**内容留住**。
    fn release_ownership(&self);
}

// ---------------------------------------------------------------- 注入

/// 一次注入的结果。
#[derive(Clone, Debug)]
pub struct InjectResult {
    pub ok: bool,
    /// 失败原因码：`empty_text` / `clipboard_open_failed` / `clipboard_write_failed`
    /// / `clipboard_verify_failed` / `modifier_timeout` / `keys_not_sent`。
    pub reason: String,
    /// 识别文本现在是不是留在剪贴板里（失败通知要按实况分档，不能说假话）。
    pub text_in_clipboard: bool,
}

/// 文本注入：把识别结果送进当前光标位置。
///
/// 策略：**剪贴板 + 模拟 Ctrl+V**。
/// * 不依赖目标应用的输入法状态，中文绝不出错
/// * 一次粘贴，不存在逐字输入的丢字/乱序问题
///
/// 关于"占用剪贴板"的处理：剪贴板只有一份，借来用完必须还回去。
/// 但**无脑还回去会吃掉用户刚复制的新内容** —— 所以恢复前先做归属判定。
///
/// **没送达就不还**（本项目自己的规矩）：只认"事件确实送出去了"这一个信号：
/// * 送出去了 → 归还原内容
/// * 没送出去 → **不还**，把识别结果留在剪贴板里
///
/// 代价是失败时用户原来那份剪贴板内容被顶掉了 —— 宁可丢一份旧的，
/// 也不能丢刚说出口的。
pub trait Injector: Send + Sync {
    /// 把 `text` 粘贴到 `hwnd` 窗口的光标处。
    ///
    /// `hwnd` 为 0 表示不恢复焦点（粘贴到当前前台窗口）。
    ///
    /// 临时故障（修饰键未松开 / 剪贴板被占 / 事件没投出去）会整体重试；
    /// **粘贴已触发就绝不重试** —— 那会造成重复文本，比失败更糟。
    ///
    /// `restore` = `false` 时**不备份也不还原**（对应配置 `restore_clipboard`）：
    /// 识别文本一直留在剪贴板里，而且不再有"还原"那一次写入。
    fn paste_text(&self, text: &str, hwnd: isize, restore: bool, trailing_space: bool) -> InjectResult;

    /// 当前前台窗口句柄（**注入落点 = 识别完成时**的那个，不是开始录音时那个）。
    fn foreground_window(&self) -> isize;

    /// 把焦点还给指定窗口。
    ///
    /// `AttachThreadInput` 是关键：不挂线程的话 `SetForegroundWindow` 在后台线程
    /// 调用时经常失败（Windows 的前台锁策略）。必须成对解绑。
    fn restore_foreground(&self, hwnd: isize) -> bool;

    /// 此刻正按着的修饰键集合（`"ctrl"` / `"alt"` / `"shift"` / `"win"`）。
    ///
    /// 注入的"等松键"策略需要知道**具体是谁**按着：只剩 Ctrl 时可以顺势只补一个 V
    /// （用户的 Ctrl + 我们的 V = 粘贴），Alt/Shift 按着时发什么都不是普通粘贴。
    fn held_modifiers(&self) -> HashSet<String>;
}
