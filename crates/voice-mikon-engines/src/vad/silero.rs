//! Silero VAD 判定器：神经网络版的"这一帧是不是人声"。
//!
//! 翻译自 `VoiceMikonCSharp.Engines/Vad/SileroVad.cs`。
//!
//! **模型文件随包走、离线优先**：`silero_vad.onnx` 放在 `crates/voice-mikon-engines/models/`
//! （随程序分发），运行时**不联网**下载。上游 snakers4/silero-vad，MIT 许可，允许再分发。
//!
//! **为什么是神经网络**：能量法只看 RMS 高低，分不清"人在小声说话"和"环境突然吵了"。
//! 真机实测里换环境后底噪抬升，能量门限整轮失效，预览基本不出字。
//!
//! **采样率**：官方 README 只写了 8000 / 16000 Hz，但模型自己还认 16000 的整数倍
//! （内部按 `step = sr // 16000` 抽取到 16k 再算）。支持的组合全是 **32ms** 的窗：
//! 8000→256、16000→512、32000→1024、48000→1536 样本。44100 这类"不是 16k 整数倍"
//! 的率跑不了，那种设备自动降级到能量法并发通知。
//!
//! **本项目按设备原生率采集**（常见 48k），支持的率直接按窗长喂，不做重采样 ——
//! 重采样会引入混叠失真，而原生率喂进去模型自己会抽。
//!
//! **ONNX 图的调用协议**（照上游 `src/silero_vad/utils_vad.py` 的 `OnnxWrapper`，不是自己猜的）：
//!
//! * 输入 `input`：float32[1, N]，N = 上一窗尾巴 + 当前窗
//! * 输入 `state`：float32[2, 1, 128]，LSTM 的 h/c
//! * 输入 `sr`：int64 标量（16k 或 8k）
//! * 输出 `output`：float32[1, 1]，语音概率
//! * 输出 `stateN`：float32[2, 1, 128]，新的 LSTM 状态
//!
//! 关键两点：
//!
//! 1. **模型只认 16k / 8k 两档**，48k/32k 必须先抽稀（`step = sr // 16000`）再喂 ——
//!    直接喂 1536 样本的原生窗，ONNX 图会在 LSTM 上直接报形状错。
//! 2. **必须拼上"上一窗尾巴"**（context prepending）：16k 拼 64 样本（64+512=576），
//!    8k 拼 32 样本（32+256=288）。模型是在带 context 的形态下训练的 ——
//!    实测不拼 context，概率会直接塌到 0.0006 上下（全是静音），判定彻底失灵。

use std::collections::HashMap;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use ort::environment::Environment;
use ort::session::Session;
use ort::value::Tensor;

use super::{panic_message, SileroUnavailable, VadError, VoiceDetector};

/// 模型文件（随程序分发）。
pub const MODEL_FILE_NAME: &str = "silero_vad.onnx";

/// 进入语音的阈值：概率 ≥ 这个值算"开始说话"。
///
/// 取官方推荐值 0.5（"lazy 0.5 is pretty good for most datasets"）。
/// 项目原则是"宁可把底噪包进句子，不吞轻声开头" —— 偏向召回，所以开门不往上调。
pub const SPEECH_ON_THRESHOLD: f64 = 0.5;

/// 退出语音的阈值：概率 < 这个值算"停止说话"。
///
/// 官方 `get_speech_timestamps` 的负阈值默认是 `threshold - 0.15`（= 0.35）。
/// 比开门低，中间留一条滞回带 —— 和能量法的双门同构：只有一个门的话，
/// 概率在门附近抖一下就会翻转，连续静音永远攒不满，该切的时候切不出来。
pub const SPEECH_OFF_THRESHOLD: f64 = 0.35;

/// LSTM 状态长度：2 = [h; c] 拼在一起（batch=1, hidden=128）。
const STATE_LEN: usize = 2 * 1 * 128;

/// 一个采样率的推理计划。
///
/// 这几个常量全部来自上游 `utils_vad.py` 的 `OnnxWrapper`：
/// 抽稀步长 `step = sr // 16000`（只对 16k 的整数倍生效）、
/// 模型窗长 `num_samples = 512 if sr == 16000 else 256`、
/// context 长度 `context_size = 64 if sr == 16000 else 32`。
///
/// 8k 那一档**不抽稀**：8000 不是 16000 的整数倍，上游让它走模型里专门的 8k 分支
/// （ONNX 图里对应按 `sr` 走的 If 分支）。
#[derive(Clone, Copy)]
struct Plan {
    /// 喂给模型的 `sr`（16k 或 8k）。
    model_rate: i64,
    /// 抽稀步长（原生率 → 模型内部率）。
    step: usize,
    /// 抽稀后的窗长。
    inner_window: usize,
    /// 拼在当前窗前面的"上一窗尾巴"长度。
    context_samples: usize,
}

/// 采样率 → (判定层喂进去的原生率窗长, 推理计划)。
///
/// 实测：48000/1536、32000/1024、16000/512、8000/256 全部 OK；
/// 44100/24000 直接不支持（降级能量法）。
fn plan_for(sample_rate: u32) -> Option<(usize, Plan)> {
    match sample_rate {
        8000 => Some((256, Plan { model_rate: 8000, step: 1, inner_window: 256, context_samples: 32 })),
        16000 => Some((512, Plan { model_rate: 16000, step: 1, inner_window: 512, context_samples: 64 })),
        32000 => Some((1024, Plan { model_rate: 16000, step: 2, inner_window: 512, context_samples: 64 })),
        48000 => Some((1536, Plan { model_rate: 16000, step: 3, inner_window: 512, context_samples: 64 })),
        _ => None,
    }
}

/// Silero VAD 判定器。
pub struct SileroVadDetector {
    sample_rate: u32,
    window_samples: usize,
    plan: Plan,
    /// 进程级共享的 session（外面那把锁见 [`load_session`] 的说明）。
    session: Arc<Mutex<Session>>,
    in_speech: bool,
    state: Vec<f32>,
    context: Vec<f32>,
}

impl SileroVadDetector {
    /// 造一颗判定器；`model_path` 缺省走 [`resolve_model_path`]。
    ///
    /// 失败（模型缺失 / 加载失败 / 采样率不支持 / ONNX Runtime 动态库没装）返回
    /// [`SileroUnavailable`]，由 [`super::make_detector`] 降级成能量判定 ——
    /// **判定层挂了不该让整个录音流程起不来**。
    pub fn new(sample_rate: u32, model_path: Option<PathBuf>) -> Result<Self, SileroUnavailable> {
        let Some((window_samples, plan)) = plan_for(sample_rate) else {
            return Err(SileroUnavailable {
                reason: "unsupported_sample_rate",
                message: format!(
                    "采样率 {sample_rate} Hz 不受支持（支持 8000/16000/32000/48000 Hz）"
                ),
            });
        };

        let session = load_session(&model_path.unwrap_or_else(resolve_model_path))?;

        let mut detector = Self {
            sample_rate,
            window_samples,
            plan,
            session,
            in_speech: false,
            state: Vec::new(),
            context: Vec::new(),
        };
        // 模型是 LSTM，带着上一轮的状态会判歪 —— 每轮先重置。
        detector.reset();
        Ok(detector)
    }

    /// 跑一次推理，返回语音概率。
    ///
    /// 归一化到 [-1, 1] 再喂 —— 模型是这么训练的。
    ///
    /// 三步走（和上游 `OnnxWrapper` 同序）：抽稀到模型内部率 → 拼上上一窗尾巴
    /// （context）→ 推理，把新 state 和新 context 收下。
    pub fn probability(&mut self, frame: &[i16]) -> Result<f64, VadError> {
        if frame.len() != self.window_samples {
            // TorchScript 版是模型自己抛 ValueError；ONNX 图的输入长度是动态的，
            // 喂错了不一定报错，只会算出一个看着像回事但其实不对的值 ——
            // 所以这里自己把住这道门，错要错得明白。
            return Err(VadError::WrongWindow {
                expected: self.window_samples,
                actual: frame.len(),
                sample_rate: self.sample_rate,
            });
        }

        // int16 → [-1, 1]，与 C# 版同口径（除 32768.0f，不是 32767）。
        let mut buf: Vec<f32> = frame.iter().map(|&s| s as f32 / 32768.0f32).collect();

        // 抽稀到模型内部率（48k → 16k 每 3 个取 1 个）。
        if self.plan.step > 1 {
            buf = buf.iter().step_by(self.plan.step).copied().collect();
        }

        if buf.len() != self.plan.inner_window {
            // ONNX 图只吃 512（16k）/ 256（8k）两种窗长，喂别的长度会在 LSTM 上
            // 报一串看不懂的形状错 —— 自己先把话说明白。
            return Err(VadError::DecimatedWindow {
                expected: self.plan.inner_window,
                actual: buf.len(),
                sample_rate: self.sample_rate,
            });
        }

        // 拼上"上一窗尾巴"。模型是在带 context 的形态下训练的 —— 少这一段，
        // 概率会塌到 0.0006 上下，判定彻底失灵。
        let total = self.plan.context_samples + buf.len();
        let mut xin = Vec::with_capacity(total);
        xin.extend_from_slice(&self.context);
        xin.extend_from_slice(&buf);

        // 新 context = 本次输入（context + 当前窗）的最后 context_samples 个样本。
        // 必须在把 xin 交给张量**之前**取 —— 张量拿走所有权。
        let new_context = xin[total - self.plan.context_samples..].to_vec();

        let input = Tensor::from_array(([1usize, total], xin))
            .map_err(|err| VadError::Inference(err.to_string()))?;
        let state = Tensor::from_array(([2usize, 1, 128], self.state.clone()))
            .map_err(|err| VadError::Inference(err.to_string()))?;
        let sr = Tensor::from_array(((), vec![self.plan.model_rate]))
            .map_err(|err| VadError::Inference(err.to_string()))?;

        let (prob, new_state) = {
            // `run` 要 `&mut session`（ort rc.15 明确说并发推理会崩），所以这里上锁；
            // 状态在入参/出参里，不在 session 里，所以一颗 session 能服务多颗判定器。
            let mut session = self.session.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            let outputs = session
                .run(ort::inputs![
                    "input" => input,
                    "state" => state,
                    "sr" => sr,
                ])
                .map_err(|err| VadError::Inference(err.to_string()))?;

            let prob = outputs
                .get("output")
                .ok_or_else(|| VadError::Inference("模型输出里没有 output".to_string()))?
                .try_extract_tensor::<f32>()
                .map_err(|err| VadError::Inference(err.to_string()))?
                .1
                .first()
                .copied()
                .ok_or_else(|| VadError::Inference("output 张量是空的".to_string()))?;

            let new_state = outputs
                .get("stateN")
                .ok_or_else(|| VadError::Inference("模型输出里没有 stateN".to_string()))?
                .try_extract_tensor::<f32>()
                .map_err(|err| VadError::Inference(err.to_string()))?
                .1
                .to_vec();

            (prob, new_state)
        };

        self.state = new_state;
        self.context = new_context;

        Ok(prob as f64)
    }
}

impl VoiceDetector for SileroVadDetector {
    fn frame_samples(&self) -> usize {
        self.window_samples
    }

    /// Silero 只吃**精确**窗长（窗长不对，ONNX 图会直接报形状错），
    /// 所以引擎必须跨块拼帧，不足一窗的留到下一块。
    fn requires_exact_frames(&self) -> bool {
        true
    }

    /// 重置滞回状态 + 模型状态（LSTM 的 h/c + context）。
    ///
    /// ONNX 的状态是显式的两份：`state`（LSTM 的 h/c）由推理返回、调用方自己留，
    /// `context`（上一窗尾巴）也是调用方自己留的。两份一起清零 = 每轮录音从干净状态
    /// 开始，等价于 TorchScript 版的 `reset_states()`。
    fn reset(&mut self) {
        self.in_speech = false;
        self.state = vec![0.0f32; STATE_LEN];
        self.context = vec![0.0f32; self.plan.context_samples];
    }

    /// 判定这一帧是不是人声（带滞回）。
    ///
    /// 迟滞方向和能量法一致：不在说话态时用开门阈值，说话态中用关门阈值。
    fn is_speech(&mut self, frame: &[i16]) -> Result<bool, VadError> {
        let prob = self.probability(frame)?;
        if self.in_speech {
            if prob < SPEECH_OFF_THRESHOLD {
                self.in_speech = false;
            }
        } else if prob >= SPEECH_ON_THRESHOLD {
            self.in_speech = true;
        }

        Ok(self.in_speech)
    }

    fn in_speech(&self) -> bool {
        self.in_speech
    }
}

/// 找模型文件。
///
/// 顺序：环境变量覆盖 → exe 旁边的 `models/` → exe 旁边 → 往上找源码目录
/// `crates/voice-mikon-engines/models/` → 编译期源码目录。
///
/// 找不到就返回"最像的那个"，让上层报"模型文件不存在"的准确原因。
pub fn resolve_model_path() -> PathBuf {
    let mut candidates: Vec<PathBuf> = Vec::new();

    // 环境变量覆盖（测试 / 打包形态想指到别处时用）。刻意不做成配置项 ——
    // 配置文件会被用户手工编辑、截图、分享，模型路径跟着代码走才可复现。
    if let Ok(raw) = std::env::var("VOICE_MIKON_VAD_MODEL") {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            candidates.push(PathBuf::from(trimmed));
        }
    }

    if let Some(base) = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf))
    {
        // 发布形态：模型跟着 exe 走。
        candidates.push(base.join("models").join(MODEL_FILE_NAME));
        candidates.push(base.join(MODEL_FILE_NAME));

        // 开发形态：exe 在 target/debug 下，往上找源码目录里的那份。
        let mut dir = Some(base.as_path());
        for _ in 0..6 {
            let Some(current) = dir else { break };
            candidates.push(
                current
                    .join("crates")
                    .join("voice-mikon-engines")
                    .join("models")
                    .join(MODEL_FILE_NAME),
            );
            dir = current.parent();
        }
    }

    // 编译期源码目录兜底，排在最后：发布后的 exe 不在源码目录里。
    candidates.push(Path::new(env!("CARGO_MANIFEST_DIR")).join("models").join(MODEL_FILE_NAME));

    for candidate in &candidates {
        if candidate.is_file() {
            return candidate.clone();
        }
    }

    candidates
        .into_iter()
        .next()
        .unwrap_or_else(|| PathBuf::from(MODEL_FILE_NAME))
}

/// 进程级共享的 session 缓存。
static SESSIONS: OnceLock<Mutex<HashMap<PathBuf, Arc<Mutex<Session>>>>> = OnceLock::new();

/// 进程级的 ONNX Runtime 环境。
///
/// ort 只允许**一个进程一个环境**（`build()` 第二次会直接报错），所以必须留在静态里
/// 复用 —— 判定器是"每轮现造"的，每轮都去建环境的话第二轮就废了。
static ENVIRONMENT: OnceLock<Mutex<Option<Environment>>> = OnceLock::new();

/// 拿（必要时建）进程级环境。
fn environment() -> Result<Environment, SileroUnavailable> {
    let slot = ENVIRONMENT.get_or_init(|| Mutex::new(None));
    let mut guard = slot.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(env) = guard.as_ref() {
        return Ok(env.clone());
    }

    // ⚠ ort 在 `load-dynamic` 下找不到 ONNX Runtime 动态库时是**直接 panic**
    // （`Failed to load ONNX Runtime dylib`），不是老实返回 Err。
    // 判定层挂了不该让整个录音流程起不来 —— 连 panic 一起兜住，翻译成可降级的错误。
    let built = catch_unwind(AssertUnwindSafe(|| {
        // 关掉遥测：本地桌面工具不该往回发数据（pyke 的预编译包本来也不发）。
        ort::init().with_telemetry(false).build()
    }));

    match built {
        Ok(Ok(env)) => {
            *guard = Some(env.clone());
            Ok(env)
        }
        Ok(Err(err)) => Err(SileroUnavailable {
            reason: "model_load_failed",
            message: format!("ONNX Runtime 环境初始化失败: {err}"),
        }),
        Err(payload) => Err(SileroUnavailable {
            reason: "onnxruntime_missing",
            message: format!(
                "ONNX Runtime 动态库加载失败(ort load-dynamic，可用 ORT_DYLIB_PATH 指路): {}",
                panic_message(payload)
            ),
        }),
    }
}

/// 拿一个进程级共享的 session。
///
/// **为什么能共享**：ONNX 图的 LSTM 状态是**显式**的 —— state 从入参进、stateN 从出参出，
/// 谁调用谁拿着，所以同一个 session 能同时服务多颗判定器，天然不会串味。
///
/// **为什么要上锁**：ort rc.15 的 `run` 要 `&mut self`，文档明说旧版本放开并发推理后
/// 出现过崩溃和内存踩踏。C# 版靠 ORT 的 `InferenceSession.Run()` 线程安全直接并发，
/// 这里改成串行 —— 一窗才 32ms，判定层本来就不该抢线程。
fn load_session(model_path: &Path) -> Result<Arc<Mutex<Session>>, SileroUnavailable> {
    if !model_path.is_file() {
        return Err(SileroUnavailable {
            reason: "model_missing",
            message: format!("模型文件不存在: {}", model_path.display()),
        });
    }

    let cache = SESSIONS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = cache.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(session) = guard.get(model_path) {
        return Ok(Arc::clone(session));
    }

    let env = environment()?;
    let built = catch_unwind(AssertUnwindSafe(|| {
        // 单线程：一窗才 32ms，线程调度开销比推理本身还大；上游 OnnxWrapper 也是这么配的。
        // CPU EP 是默认执行提供者 —— VAD 这点算力不值得去抢 GPU，
        // 而且网络后端模式下 GPU 可能压根没启用。
        let mut builder = Session::builder(&env)?
            .with_intra_threads(1)?
            .with_inter_threads(1)?;
        builder.commit_from_file(model_path)
    }));

    let session = match built {
        Ok(Ok(session)) => session,
        Ok(Err(err)) => {
            return Err(SileroUnavailable {
                reason: "model_load_failed",
                message: format!("模型加载失败({}): {err}", model_path.display()),
            })
        }
        Err(payload) => {
            return Err(SileroUnavailable {
                reason: "onnxruntime_missing",
                message: format!(
                    "ONNX Runtime 动态库加载失败(ort load-dynamic)，模型 {} 不可用: {}",
                    model_path.display(),
                    panic_message(payload)
                ),
            })
        }
    };

    let session = Arc::new(Mutex::new(session));
    guard.insert(model_path.to_path_buf(), Arc::clone(&session));
    Ok(session)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 造一颗判定器；本机没有可用的 ONNX Runtime 动态库 / 模型时返回 `None`。
    ///
    /// 只服务显式 `--ignored` 跑的用例：缺 ORT 的机器上直接退出。**默认 `cargo test`
    /// 不经过它** —— 静默跳过会让用例报告"通过"却零验证，所以需要 ORT 的用例一律标
    /// `#[ignore]`；本机 ORT 版本不够（ort 2.0.0-rc.15 要 ≥1.31）时它们不算通过。
    fn detector_or_skip(sample_rate: u32) -> Option<SileroVadDetector> {
        match SileroVadDetector::new(sample_rate, None) {
            Ok(detector) => Some(detector),
            Err(unavailable) => {
                println!("跳过（{}）: {}", unavailable.reason, unavailable.message);
                None
            }
        }
    }

    /// 一帧"像语音"的谐波信号（120Hz 基频 + 谐波）。
    fn harmonic_frame(samples: usize, rate: u32) -> Vec<i16> {
        let mut frame = Vec::with_capacity(samples);
        for i in 0..samples {
            let mut v = 0.0f64;
            for k in 1..=8 {
                v += (2.0 * std::f64::consts::PI * 120.0 * k as f64 * i as f64 / rate as f64 + k as f64)
                    .sin()
                    / k as f64;
            }
            frame.push((0.4 * v * 32767.0 / 2.0).round() as i16);
        }
        frame
    }

    /// 只锁"滞回带存在、两个阈值都在概率区间内"这个需求，不锁具体数值。
    ///
    /// 0.5 / 0.35 是官方推荐值，属实现选择：把被测代码自己的常量抄进断言，实现调阈值时
    /// 断言只会跟着改，抓不到任何东西。"开门高于关门"才是"概率在门附近抖动时不翻转"的前提。
    #[test]
    fn 滞回_开门与关门阈值不同() {
        assert!(
            SPEECH_ON_THRESHOLD > SPEECH_OFF_THRESHOLD,
            "开门阈值 {SPEECH_ON_THRESHOLD} 必须高于关门阈值 {SPEECH_OFF_THRESHOLD}，否则没有滞回带"
        );
        assert!((0.0..1.0).contains(&SPEECH_ON_THRESHOLD));
        assert!((0.0..1.0).contains(&SPEECH_OFF_THRESHOLD));
    }

    #[test]
    fn 采样率不支持时抛_silero_unavailable() {
        let err = match SileroVadDetector::new(44100, None) {
            Ok(_) => panic!("44100 Hz 不该被支持"),
            Err(err) => err,
        };
        assert_eq!(err.reason, "unsupported_sample_rate");
        assert!(err.message.contains("44100"));
    }

    #[test]
    #[ignore = "需要 ONNX Runtime ≥1.31（本机是 1.10.0）"]
    fn 窗口长度不对时明确报错() {
        let Some(mut detector) = detector_or_skip(16000) else { return };
        let err = detector.probability(&[0i16; 100]).unwrap_err();
        assert!(err.to_string().contains("窗口样本数不对"), "{err}");
    }

    #[test]
    #[ignore = "需要 ONNX Runtime ≥1.31（本机是 1.10.0）"]
    fn 要求精确帧长() {
        let Some(detector) = detector_or_skip(16000) else { return };
        assert_eq!(detector.frame_samples(), 512);
        assert!(detector.requires_exact_frames());
    }

    #[test]
    #[ignore = "需要 ONNX Runtime ≥1.31（本机是 1.10.0）"]
    fn 静音段概率低于_0_5() {
        let Some(mut detector) = detector_or_skip(16000) else { return };
        let prob = detector.probability(&[0i16; 512]).unwrap();
        assert!(prob < 0.5, "静音段概率 {prob} 不该高于 0.5");
        assert!(prob >= 0.0);
    }

    #[test]
    #[ignore = "需要 ONNX Runtime ≥1.31（本机是 1.10.0）"]
    fn 原生率_48k_抽稀后照样能判() {
        let Some(mut detector) = detector_or_skip(48000) else { return };
        // 原生率窗长 1536，抽稀（step = 3）后正好 512 —— 这条覆盖抽稀那条路。
        assert_eq!(detector.frame_samples(), 1536);

        let prob = detector.probability(&vec![0i16; 1536]).unwrap();
        assert!(prob < 0.5, "48k 静音段概率 {prob} 不该高于 0.5");
    }

    #[test]
    #[ignore = "需要 ONNX Runtime ≥1.31（本机是 1.10.0）"]
    fn 有声段概率明显高于静音段() {
        let Some(mut detector) = detector_or_skip(16000) else { return };

        let silence = detector.probability(&[0i16; 512]).unwrap();
        detector.reset();
        let speech = detector.probability(&harmonic_frame(512, 16000)).unwrap();
        detector.reset();

        assert!(
            speech > silence * 3.0,
            "有声段概率 {speech} 应明显高于静音段 {silence}"
        );
    }
}