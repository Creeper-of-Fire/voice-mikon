//! 语音/静音判定层（VAD）：只回答"这一帧是不是人声"，不管切句。
//!
//! 翻译自 `VoiceMikonCSharp.Engines/Vad/VoiceDetector.cs`。
//!
//! **这个模块的边界很重要**：它只做**判定**，不做**切句**。
//! 切句状态机（连续静音多久断句、单句上限、最短句长）在
//! [`crate::streaming::SentencePreviewEngine`]，那里一行都没动 ——
//! 这里换掉的只是"这一帧是不是人声"的答案从哪来。
//!
//! **VAD 只用于预览断句，不是判定用**：它只影响实时预览的出字节奏，
//! 最终结果永远来自整段识别（`voice-mikon-core` 的硬规矩）。所以这一层可以放心降级：
//! 神经网络加载不了、采样率不支持，都不该让整个录音流程起不来。
//!
//! 两种实现，同一个接口：
//!
//! * [`EnergyVadDetector`] —— 能量域判定：底噪估计 + 滞回双门（降级路径）
//! * [`SileroVadDetector`] —— Silero VAD 神经网络判定（默认）
//!
//! **为什么要有这一层**：能量法只看 RMS 高低，分不清"有人小声说话"和
//! "环境噪声大一点" —— 换环境/换麦之后底噪抬升，固定门限就被穿透过，
//! "连续静音 0.3s"的判定永不触发。Silero 是训练出来的神经网络判定，
//! 分得清人声和噪声。但神经网络会加载失败、会有不支持的采样率，
//! 所以能量法**保留**作为降级路径，而不是删掉。

mod energy;
mod silero;

pub use energy::{
    EnergyVadDetector, FRAME_MS, GATE_CLOSE_FACTOR, GATE_MIN, GATE_OPEN_FACTOR,
};
pub use silero::{
    resolve_model_path, SileroVadDetector, MODEL_FILE_NAME, SPEECH_OFF_THRESHOLD,
    SPEECH_ON_THRESHOLD,
};

use std::collections::HashSet;
use std::fmt;
use std::sync::{Arc, Mutex, OnceLock};

use voice_mikon_utils::get_logger;

/// 底噪估计的供给口：每帧问一次当前底噪（`None` = 估计还没收敛）。
///
/// 用 `Arc` 而不是泛型：判定器要被塞进 `Box<dyn VoiceDetector>`，
/// 泛型会把类型一路漏到引擎和工厂签名上；Arc 让"谁来供数"保持成一个窄接口，
/// 测试里给个固定值的闭包，行为就完全可复现。
pub type NoiseFloorFn = Arc<dyn Fn() -> Option<f64> + Send + Sync>;

/// 判定失败。
///
/// 判定层内部自己做**滞回**（能量法的双门 / Silero 的双阈值），
/// 所以切句层拿到的是一个稳定的状态，而不是每帧抖动的原始值；
/// 真正会失败的只有"喂错了窗长"和"推理本身炸了"两种。
#[derive(Debug, Clone)]
pub enum VadError {
    /// 喂进来的窗长不对（Silero 只吃精确窗长）。
    WrongWindow {
        expected: usize,
        actual: usize,
        sample_rate: u32,
    },
    /// 抽稀之后的窗长不对（ONNX 图只吃 512 / 256 两种）。
    DecimatedWindow {
        expected: usize,
        actual: usize,
        sample_rate: u32,
    },
    /// 推理本身失败（ONNX Runtime 报错）。
    Inference(String),
}

impl fmt::Display for VadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            // 文案与 C# 版逐字对齐：真机日志里要能直接搜到"窗口样本数不对"。
            VadError::WrongWindow { expected, actual, sample_rate } => write!(
                f,
                "窗口样本数不对: 期望 {expected},实际 {actual}(采样率 {sample_rate} Hz)"
            ),
            VadError::DecimatedWindow { expected, actual, sample_rate } => write!(
                f,
                "抽稀后窗口样本数不对: 期望 {expected},实际 {actual}(采样率 {sample_rate} Hz)"
            ),
            VadError::Inference(detail) => write!(f, "VAD 推理失败: {detail}"),
        }
    }
}

impl std::error::Error for VadError {}

/// Silero VAD 用不了（模型缺失 / 加载失败 / 采样率不支持 / ONNX Runtime 缺失）。
///
/// 带 `reason` 是为了通知里说清楚**为什么**降级 —— 四条路径的排查方向完全不同。
#[derive(Debug, Clone)]
pub struct SileroUnavailable {
    /// 降级原因标识：
    /// `model_missing` / `model_load_failed` / `unsupported_sample_rate` / `onnxruntime_missing`。
    pub reason: &'static str,
    pub message: String,
}

impl fmt::Display for SileroUnavailable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for SileroUnavailable {}

/// 判定层接口。
///
/// **帧长是判定层的属性**，不是切句层的：Silero 要求固定 32ms 窗，
/// 能量法用 20ms。切句阈值一律按**样本数**算，两者互不影响。
pub trait VoiceDetector: Send {
    /// 本判定器的一帧多少样本。
    fn frame_samples(&self) -> usize;

    /// 是否要求每帧长度**精确**等于 [`VoiceDetector::frame_samples`]。
    ///
    /// `true` = 判定器只吃固定长度的窗（Silero），引擎必须跨块拼帧，
    /// 不足一窗的尾巴留到下一块。
    /// `false` = 允许短尾帧（能量法），按块切，块尾剩多少算多少。
    fn requires_exact_frames(&self) -> bool {
        false
    }

    /// 每轮录音开始时重置内部状态。
    ///
    /// Silero 背后是 LSTM，带着上一轮的状态开会判歪 —— 必须重置。
    /// 能量法的滞回状态同理（上一轮结束时正在说话，不该影响下一轮）。
    fn reset(&mut self);

    /// 这一帧是不是人声。
    fn is_speech(&mut self, frame: &[i16]) -> Result<bool, VadError>;

    /// 当前滞回状态（诊断用）。
    fn in_speech(&self) -> bool;
}

/// 把 panic 载荷翻译成人话（放进日志 / 降级通知里要能看懂）。
///
/// 判定层的"加载不了"多半来自 ort 的 panic（`load-dynamic` 下找不到动态库、
/// 或者版本不兼容），只说"加载失败"等于没说 —— 把原文带上，排查方向才明确。
pub(crate) fn panic_message(payload: Box<dyn std::any::Any + Send>) -> String {
    if let Some(message) = payload.downcast_ref::<&str>() {
        (*message).to_string()
    } else if let Some(message) = payload.downcast_ref::<String>() {
        message.clone()
    } else {
        "未知 panic".to_string()
    }
}

/// 归一化 RMS（0..1）。
///
/// 翻译自 `FrameRms.Compute`。用帧**自己**算 —— 便宜，也不依赖录音器的
/// 电平通道（那条通道给界面画波形用，不该被识别链路依赖）。
pub fn frame_rms(audio: &[i16]) -> f64 {
    if audio.is_empty() {
        return 0.0;
    }

    let mut sum = 0.0f64;
    for &s in audio {
        let v = s as f64 / 32768.0;
        sum += v * v;
    }

    (sum / audio.len() as f64).sqrt()
}

/// 判定层可选值（与 config.json 的 `preview_vad` 一致）。
pub const VAD_MODES: [&str; 2] = ["silero", "energy"];

/// 已经通知过哪些降级原因（进程级）。
///
/// **为什么要有它**：判定器是"每轮现造"的（`voice-mikon-core` 的硬规矩 —— 长期持有一个
/// 实例等于把上一轮的 LSTM 状态带到下一轮），所以同一个降级原因会**每轮**出现一次。
/// 而 `vad_fallback` 通知的契约是"同一原因只通知一次"，不去重的话每轮录音都会弹一条。
static NOTIFIED_REASONS: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();

/// 降级日志的去重状态（进程级）。
///
/// 判定器是"每轮现造"的（见 [`NOTIFIED_REASONS`] 的说明），所以同一个降级原因会**每轮**
/// 出现一次。逐轮刷同一条 WARNING 会把别的真问题淹掉，而"每轮都在降级"这件事本身
/// 只需要在**首次**和**状态变化**时说清楚。
#[derive(Default)]
struct FallbackLogState {
    /// 上一轮降级的原因标识；`None` = 上一轮没有降级。
    reason: Option<String>,
    /// 同一个原因已经连续出现了多少轮。
    rounds: u64,
}

/// 降级日志的去重状态（进程级）。
static FALLBACK_LOG_STATE: OnceLock<Mutex<FallbackLogState>> = OnceLock::new();

/// 降级后实际生效的判定方式（写进日志，让人一眼看出系统在用什么）。
const ENERGY_FALLBACK_EFFECTIVE: &str =
    "预览断句已降级为能量判定(EnergyVadDetector: 底噪估计 + 滞回双门, 20ms 帧)";

/// 造一颗判定器（带降级）。
///
/// 翻译自 `VadFactory.Make`。
///
/// **降级策略**（每条路径都会回调 `on_fallback`，原因标识与 C# 版一致）：
/// 模型文件缺失 / 模型加载失败 / 采样率不支持 / ONNX Runtime 动态库缺失，
/// 一律降级成能量判定。
///
/// 显式配 `energy` **不通知** —— 那是用户自己主动选的，不是故障。
/// 降级永远不失败：判定层挂了不该让整个录音流程起不来。
///
/// `on_fallback` 收 `(reason, message)`；同一个 `reason` 只会回调一次
/// （见 [`NOTIFIED_REASONS`]）。日志只在首次降级、原因变化、恢复正常时写
/// WARNING / INFO，同一原因反复出现降到 DEBUG（见 [`record_fallback`]）。
pub fn make_detector(
    vad_kind: &str,
    sample_rate: u32,
    noise_floor: Option<NoiseFloorFn>,
    on_fallback: Option<&dyn Fn(&str, &str)>,
) -> Box<dyn VoiceDetector> {
    let kind = vad_kind.trim().to_ascii_lowercase();

    if kind == "energy" {
        // 用户主动选的，不通知。
        return Box::new(EnergyVadDetector::new(sample_rate, noise_floor, FRAME_MS));
    }

    if !VAD_MODES.contains(&kind.as_str()) {
        let detail = format!("preview_vad 取值 '{kind}' 不认识");
        record_fallback("invalid_config", "preview_vad 配置无效", &detail, sample_rate);
        notify_fallback_once(
            "invalid_config",
            &format!("{detail}，预览断句已降级为能量判定"),
            on_fallback,
        );
        return Box::new(EnergyVadDetector::new(sample_rate, noise_floor, FRAME_MS));
    }

    match SileroVadDetector::new(sample_rate, None) {
        Ok(detector) => {
            record_healthy();
            Box::new(detector)
        }
        Err(unavailable) => {
            record_fallback(
                unavailable.reason,
                "Silero 不可用",
                &unavailable.message,
                sample_rate,
            );
            let message = format!(
                "Silero VAD 不可用({})，预览断句已降级为能量判定",
                unavailable.message
            );
            // 通知只发一次；日志的首次 / 变化 / 恢复由 `record_fallback` 与 `record_healthy` 管。
            notify_fallback_once(unavailable.reason, &message, on_fallback);
            Box::new(EnergyVadDetector::new(sample_rate, noise_floor, FRAME_MS))
        }
    }
}

/// 同一个降级原因只回调一次。
fn notify_fallback_once(reason: &str, message: &str, on_fallback: Option<&dyn Fn(&str, &str)>) {
    let Some(callback) = on_fallback else {
        return;
    };

    let seen = NOTIFIED_REASONS.get_or_init(|| Mutex::new(HashSet::new()));
    let first = seen
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .insert(reason.to_string());
    if first {
        callback(reason, message);
    }
}

/// 记一次降级。
///
/// **首次**降级与**原因变化**时写 WARNING（带"当前实际生效的是什么"和排查出路）；
/// 同一原因反复出现时降到 DEBUG —— 降级始终留在日志里，只是不刷屏。
///
/// `subject` 是这条降级的由头（`Silero 不可用` / `preview_vad 配置无效`），`detail` 是
/// 具体原因原文（里面可能带着用户能照着做的出路，原样保留）。
fn record_fallback(reason: &str, subject: &str, detail: &str, sample_rate: u32) {
    let state = FALLBACK_LOG_STATE.get_or_init(|| Mutex::new(FallbackLogState::default()));
    let mut guard = state.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let log = get_logger("asr.vad");

    if guard.reason.as_deref() == Some(reason) {
        guard.rounds += 1;
        log.debug(format!(
            "{subject}: {detail} | 原因标识={reason} 采样率={sample_rate}Hz | 当前实际生效: {ENERGY_FALLBACK_EFFECTIVE} | 同一原因连续第 {} 轮(状态没变,不再重复 WARNING)",
            guard.rounds
        ));
        return;
    }

    let transition = match guard.reason.as_deref() {
        Some(previous) => format!("降级原因变化(此前 {previous} 连续 {} 轮)", guard.rounds),
        None => "首次降级".to_string(),
    };
    guard.reason = Some(reason.to_string());
    guard.rounds = 1;

    log.warning(format!(
        "{subject}: {detail} | 原因标识={reason} 采样率={sample_rate}Hz | 当前实际生效: {ENERGY_FALLBACK_EFFECTIVE} | {transition};判定器每轮现造,每轮录音都会重新尝试加载,同一原因只在首次与变化时记 WARNING"
    ));
}

/// 记一次"判定器正常"。
///
/// 只有**从降级恢复**时才写一行：正常状态不该每轮刷日志。
fn record_healthy() {
    let state = FALLBACK_LOG_STATE.get_or_init(|| Mutex::new(FallbackLogState::default()));
    let mut guard = state.lock().unwrap_or_else(|poisoned| poisoned.into_inner());

    let Some(previous) = guard.reason.take() else {
        return;
    };
    let rounds = guard.rounds;
    guard.rounds = 0;

    get_logger("asr.vad").info(format!(
        "预览断句已恢复: Silero 神经网络判定可用(此前因 {previous} 降级连续 {rounds} 轮)"
    ));
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 动全局"已通知原因"表的用例必须串行：去重表是进程级的，
    /// 并行跑时一个用例 `clear` 掉另一个用例刚记下的原因，计数就对不上了。
    static NOTIFY_LOCK: Mutex<()> = Mutex::new(());

    fn notify_guard() -> std::sync::MutexGuard<'static, ()> {
        NOTIFY_LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn clear_notified() {
        NOTIFIED_REASONS
            .get_or_init(|| Mutex::new(HashSet::new()))
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
    }

    fn fallback_log_state() -> (Option<String>, u64) {
        let state = FALLBACK_LOG_STATE.get_or_init(|| Mutex::new(FallbackLogState::default()));
        let guard = state.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        (guard.reason.clone(), guard.rounds)
    }

    fn clear_fallback_log_state() {
        let state = FALLBACK_LOG_STATE.get_or_init(|| Mutex::new(FallbackLogState::default()));
        let mut guard = state.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.reason = None;
        guard.rounds = 0;
    }

    #[test]
    fn 归一化_rms_按_int16_刻度算() {
        // 全幅 int16（32767）→ 归一化后 ≈ 1.0
        let frame = [i16::MAX; 320];
        let rms = frame_rms(&frame);
        assert!(rms > 0.999 && rms < 1.0, "rms = {rms}");
        assert_eq!(frame_rms(&[]), 0.0);
    }

    #[test]
    fn 显式配_energy_不通知() {
        let _guard = notify_guard();
        clear_notified();
        let notified = std::cell::RefCell::new(Vec::new());
        let _detector = make_detector(
            "energy",
            16000,
            None,
            Some(&|reason, message| {
                notified.borrow_mut().push((reason.to_string(), message.to_string()))
            }),
        );
        assert!(notified.borrow().is_empty());
    }

    #[test]
    fn 不认识的取值降级并通知一次() {
        let _guard = notify_guard();
        clear_notified();
        let count = std::cell::Cell::new(0usize);
        for _ in 0..3 {
            let _detector = make_detector(
                "whisper",
                16000,
                None,
                Some(&|_, _| count.set(count.get() + 1)),
            );
        }
        // 三轮录音、同一原因 —— 只该通知一次。
        assert_eq!(count.get(), 1);
    }

    #[test]
    fn 同一降级原因连续多轮_只累计轮数() {
        let _guard = notify_guard();
        clear_notified();
        clear_fallback_log_state();

        // 44100 不受支持：判定器在碰 ONNX Runtime 之前就降级，任何机器上结果都一样。
        let _first = make_detector("silero", 44100, None, None);
        assert_eq!(
            fallback_log_state(),
            (Some("unsupported_sample_rate".to_string()), 1)
        );

        let _second = make_detector("silero", 44100, None, None);
        assert_eq!(
            fallback_log_state(),
            (Some("unsupported_sample_rate".to_string()), 2)
        );
    }

    #[test]
    fn 降级原因变化_轮数重新起算() {
        let _guard = notify_guard();
        clear_notified();
        clear_fallback_log_state();

        let _first = make_detector("silero", 44100, None, None);
        let _second = make_detector("whisper", 16000, None, None);

        assert_eq!(fallback_log_state(), (Some("invalid_config".to_string()), 1));
    }

    #[test]
    fn 从降级恢复_状态清零() {
        let _guard = notify_guard();
        clear_notified();
        clear_fallback_log_state();

        let _degraded = make_detector("silero", 44100, None, None);
        record_healthy();

        assert_eq!(fallback_log_state(), (None, 0));
    }

    #[test]
    fn 采样率不支持时降级且原因说清楚() {
        let _guard = notify_guard();
        clear_notified();
        let reasons = std::cell::RefCell::new(Vec::new());
        let _detector = make_detector(
            "silero",
            44100,
            None,
            Some(&|reason, _| reasons.borrow_mut().push(reason.to_string())),
        );
        assert_eq!(reasons.borrow().as_slice(), ["unsupported_sample_rate"]);
    }
}