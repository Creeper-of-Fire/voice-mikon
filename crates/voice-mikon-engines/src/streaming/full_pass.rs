//! 整段引擎：`feed` 只攒 chunk，`close()` 时一次性全量识别。
//!
//! 翻译自 `VoiceMikonCSharp.Engines/Streaming/FullPassEngine.cs`。
//!
//! **最终位用的就是它**（`voice-mikon-core` 里内置了一颗同名的、不带 partial 的）——
//! 所以最终注入的文字和"直接调 transcribe"完全等价，一个字都不会因为预览层改了而变。
//!
//! 插在**预览位**时（旧行为的回退）会周期性地把累积音频整体重识别一次并回调 partial：
//! 因为预览位要的是"过程中的文字"，而整段引擎只会在 `close()` 时给最终结果 ——
//! 那时预览早就结束了。给不给 partial 回调就是这两种用法的区别：
//!
//! * 不给（最终位）：只在 `close()` 识别一次
//! * 给（预览位）：按节奏重识别并回调

use std::sync::{Arc, OnceLock};
use std::time::Instant;

use voice_mikon_core::controller::StreamingEngine;
use voice_mikon_core::traits::{AsrBackend, AsrError, TranscribeRequest};
use voice_mikon_utils::get_logger;

use super::{push_partial, PartialFn};
use crate::dsp::to_mono;

/// 整段引擎插在预览位时的重识别节奏（秒，墙钟）。
pub const REFRESH_SECONDS: f64 = 1.5;

/// 自适应系数：实际间隔 = max(节奏, 上次推理耗时 × 系数) ——
/// 推理越慢间隔越长，避免请求越积越多（重喂全量音频的开销随长度线性涨）。
pub const REFRESH_FACTOR: f64 = 1.2;

/// 预览位整段重识别之前至少要有的音频长度（秒）：太短的片段识别不出东西。
pub const MIN_AUDIO_SECONDS: f64 = 0.5;

/// 单调时钟（秒）；测试可注入假时钟。
pub type ClockFn = Arc<dyn Fn() -> f64 + Send + Sync>;

/// 整段引擎。
pub struct FullPassEngine {
    backend: Arc<dyn AsrBackend>,
    sample_rate: u32,
    language: Option<String>,
    context: Vec<String>,
    partial: Option<PartialFn>,
    refresh_seconds: f64,
    refresh_factor: f64,
    min_samples: usize,
    clock: ClockFn,
    parts: Vec<Vec<i16>>,
    total_samples: usize,
    last_refresh: f64,
    last_cost: f64,
    closed: bool,
    /// `close` 的结果（幂等缓存）；`Some("")` 也算"已经 close 过"。
    final_text: Option<String>,
}

impl FullPassEngine {
    /// `partial` 给 `None` = 最终位（只在 `close()` 识别一次）；
    /// 给回调 = 预览位（按节奏重识别并回调）。
    pub fn new(
        backend: Arc<dyn AsrBackend>,
        sample_rate: u32,
        language: Option<String>,
        context: Vec<String>,
        partial: Option<PartialFn>,
    ) -> Self {
        // 0 是"录音器没报采样率"的兜底：C# 版用 16000，这里同样不信任 0。
        let sample_rate = if sample_rate == 0 { 16000 } else { sample_rate };

        Self {
            backend,
            sample_rate,
            language,
            context,
            partial,
            refresh_seconds: REFRESH_SECONDS,
            refresh_factor: REFRESH_FACTOR,
            min_samples: ((MIN_AUDIO_SECONDS * sample_rate as f64) as usize).max(1),
            clock: default_clock(),
            parts: Vec::new(),
            total_samples: 0,
            // 从 0 起算（配合进程级时钟）：第一段够长的音频立刻就能刷新一次，
            // 不然预览位要白等一个完整间隔才出第一个字。
            last_refresh: 0.0,
            last_cost: 0.0,
            closed: false,
            final_text: None,
        }
    }

    /// 改刷新节奏（调试 / 测试用）。
    pub fn with_refresh(
        mut self,
        refresh_seconds: f64,
        refresh_factor: f64,
        min_audio_seconds: f64,
    ) -> Self {
        self.refresh_seconds = refresh_seconds;
        self.refresh_factor = refresh_factor;
        self.min_samples = ((min_audio_seconds * self.sample_rate as f64) as usize).max(1);
        self
    }

    /// 换时钟（测试注入假时钟）。
    pub fn with_clock(mut self, clock: ClockFn) -> Self {
        self.clock = clock;
        self
    }

    /// 累计的样本数（诊断用）。
    pub fn total_samples(&self) -> usize {
        self.total_samples
    }

    /// 多声道（交错排列）块：先混成单声道再喂（饱和 clamp，不回绕）。
    pub fn feed_multichannel(&mut self, chunk: &[i16], channels: usize) -> Result<(), AsrError> {
        match to_mono(chunk, channels) {
            Some(mono) => self.feed(&mono),
            None => Ok(()),
        }
    }

    /// 把累积音频整体重识别一次，并回调 partial（旧行为）。
    ///
    /// 只在给了 partial 回调时才有意义 —— 最终位不给回调，它只在 `close()` 时识别一次。
    fn refresh_if_due(&mut self) {
        if self.partial.is_none() || self.refresh_seconds <= 0.0 {
            return;
        }

        if self.total_samples < self.min_samples {
            // 音频还太短：识别不出东西，白跑一次推理。
            return;
        }

        let now = (self.clock)();
        // 间隔自适应：推理越慢，间隔拉得越长，避免越积越多。
        let interval = self.refresh_seconds.max(self.last_cost * self.refresh_factor);
        if now - self.last_refresh < interval {
            return;
        }

        let audio = concat(&self.parts);
        let started = (self.clock)();
        let text = match self.backend.transcribe(&self.request(audio)) {
            Ok(text) => text,
            Err(err) => {
                // 识别失败（引擎异常 / 切换模型时旧模型被换掉）只跳过这一轮。
                // 保持 debug：这是**旧回退路径**（默认走分句引擎），而且每 1.5 秒
                // 就会失败一次 —— 升到 WARNING 只会刷屏，分句路径的日志才有用。
                get_logger("asr.stream").debug(format!("整段预览识别失败: {err}"));
                return;
            }
        };

        self.last_cost = (self.clock)() - started;
        self.last_refresh = (self.clock)();

        if text.trim().is_empty() {
            return;
        }

        if let Err(message) = push_partial(self.partial.as_ref(), &text) {
            // 回调炸了 = 预览文字推不出去，这是"预览零出字"的第二种可能原因，
            // 必须看得见（分句引擎那边同一条已经是 WARNING）。整段引擎的刷新节奏是
            // 1.5 秒一条，不算高频，不需要再限流。
            get_logger("asr.stream").warning(format!("partial 回调异常: {message}"));
        }
    }

    fn request(&self, samples: Vec<i16>) -> TranscribeRequest {
        TranscribeRequest {
            samples,
            sample_rate: self.sample_rate,
            language: self.language.clone(),
            context: self.context.clone(),
        }
    }
}

impl StreamingEngine for FullPassEngine {
    fn feed(&mut self, chunk: &[i16]) -> Result<(), AsrError> {
        if self.closed || chunk.is_empty() {
            // close 之后再喂进来的音频直接丢：那一轮已经定稿了。
            return Ok(());
        }

        self.parts.push(chunk.to_vec());
        self.total_samples += chunk.len();
        self.refresh_if_due();
        Ok(())
    }

    fn close(&mut self) -> Result<String, AsrError> {
        if let Some(text) = &self.final_text {
            return Ok(text.clone());
        }

        self.closed = true;

        if self.parts.is_empty() {
            // 一帧都没喂进来：空音频不该去跑一次推理。
            self.final_text = Some(String::new());
            return Ok(String::new());
        }

        let audio = concat(&self.parts);
        self.parts.clear();

        match self.backend.transcribe(&self.request(audio)) {
            Ok(text) => {
                self.final_text = Some(text.clone());
                Ok(text)
            }
            Err(err) => {
                // 失败也要把状态定死，免得 close 被重试一次再跑一遍推理。
                self.final_text = Some(String::new());
                Err(err)
            }
        }
    }
}

/// 拼接多个音频块。
fn concat(parts: &[Vec<i16>]) -> Vec<i16> {
    let total: usize = parts.iter().map(Vec::len).sum();
    let mut audio = Vec::with_capacity(total);
    for part in parts {
        audio.extend_from_slice(part);
    }
    audio
}

/// 默认时钟：进程级单调时钟（秒）。
///
/// 起点必须是**进程级**的而不是引擎创建时刻：`last_refresh` 从 0 起算，
/// 用引擎自己的时钟会让首轮刷新白等一个完整间隔（C# 版用 `Stopwatch`，
/// 起点是进程启动，行为一致）。
fn default_clock() -> ClockFn {
    static START: OnceLock<Instant> = OnceLock::new();
    Arc::new(|| START.get_or_init(Instant::now).elapsed().as_secs_f64())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    const RATE: u32 = 16000;

    struct FakeBackend {
        calls: Mutex<Vec<usize>>,
        fail: bool,
    }

    impl FakeBackend {
        fn new(fail: bool) -> Arc<Self> {
            Arc::new(Self { calls: Mutex::new(Vec::new()), fail })
        }

        fn call_count(&self) -> usize {
            self.calls.lock().unwrap().len()
        }
    }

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

        fn transcribe(&self, req: &TranscribeRequest) -> Result<String, AsrError> {
            self.calls.lock().unwrap().push(req.samples.len());
            if self.fail {
                return Err(AsrError::Request("boom".to_string()));
            }
            Ok(format!("[{}]", req.samples.len()))
        }
    }

    /// 假时钟：测试里手动拨。
    fn fake_clock() -> (ClockFn, Arc<Mutex<f64>>) {
        let now = Arc::new(Mutex::new(0.0f64));
        let handle = Arc::clone(&now);
        let clock: ClockFn = Arc::new(move || *handle.lock().unwrap());
        (clock, now)
    }

    #[test]
    fn 最终位_只在_close_识别一次() {
        let backend = FakeBackend::new(false);
        let mut engine = FullPassEngine::new(
            Arc::clone(&backend) as Arc<dyn AsrBackend>,
            RATE,
            None,
            Vec::new(),
            None,
        );

        engine.feed(&vec![1i16; 8000]).unwrap();
        engine.feed(&vec![2i16; 8000]).unwrap();
        assert_eq!(backend.call_count(), 0);

        let text = engine.close().unwrap();

        assert_eq!(backend.call_count(), 1);
        assert_eq!(text, "[16000]");
    }

    #[test]
    fn close_幂等_不重复识别() {
        let backend = FakeBackend::new(false);
        let mut engine = FullPassEngine::new(
            Arc::clone(&backend) as Arc<dyn AsrBackend>,
            RATE,
            None,
            Vec::new(),
            None,
        );

        engine.feed(&vec![1i16; 8000]).unwrap();

        let first = engine.close().unwrap();
        let second = engine.close().unwrap();

        assert_eq!(first, second);
        assert_eq!(backend.call_count(), 1);
    }

    #[test]
    fn close_失败也把状态定死() {
        let backend = FakeBackend::new(true);
        let mut engine = FullPassEngine::new(
            Arc::clone(&backend) as Arc<dyn AsrBackend>,
            RATE,
            None,
            Vec::new(),
            None,
        );

        engine.feed(&vec![1i16; 8000]).unwrap();

        assert!(engine.close().is_err());
        // 第二次 close 不再跑推理（状态已定死），返回空串。
        assert_eq!(engine.close().unwrap(), "");
        assert_eq!(backend.call_count(), 1);
    }

    #[test]
    fn 空音频不跑推理() {
        let backend = FakeBackend::new(false);
        let mut engine = FullPassEngine::new(
            Arc::clone(&backend) as Arc<dyn AsrBackend>,
            RATE,
            None,
            Vec::new(),
            None,
        );

        assert_eq!(engine.close().unwrap(), "");
        assert_eq!(backend.call_count(), 0);
    }

    #[test]
    fn 预览位_按节奏重识别并回调() {
        let backend = FakeBackend::new(false);
        let (clock, now) = fake_clock();
        let partials = Arc::new(Mutex::new(Vec::<String>::new()));
        let sink = Arc::clone(&partials);

        let mut engine = FullPassEngine::new(
            Arc::clone(&backend) as Arc<dyn AsrBackend>,
            RATE,
            None,
            Vec::new(),
            Some(Arc::new(move |text: &str| sink.lock().unwrap().push(text.to_string()))),
        )
        .with_clock(clock);

        // 时钟拨到 10s：离上次刷新（0）已经超过 1.5s 节奏 → 喂够 0.5s 就该刷新。
        *now.lock().unwrap() = 10.0;
        engine.feed(&vec![1i16; 9600]).unwrap();
        assert_eq!(backend.call_count(), 1);

        // 没到下一个节奏点：不刷新。
        engine.feed(&vec![1i16; 1600]).unwrap();
        assert_eq!(backend.call_count(), 1);

        // 再拨 2s：又该刷新了，而且喂的是**全量**累积音频。
        *now.lock().unwrap() = 12.0;
        engine.feed(&vec![1i16; 1600]).unwrap();
        assert_eq!(backend.call_count(), 2);

        let seen = partials.lock().unwrap().clone();
        assert_eq!(seen, vec!["[9600]".to_string(), "[12800]".to_string()]);
    }

    #[test]
    fn 音频太短不刷新() {
        let backend = FakeBackend::new(false);
        let (clock, now) = fake_clock();

        let mut engine = FullPassEngine::new(
            Arc::clone(&backend) as Arc<dyn AsrBackend>,
            RATE,
            None,
            Vec::new(),
            Some(Arc::new(|_: &str| {})),
        )
        .with_clock(clock);

        *now.lock().unwrap() = 100.0;
        engine.feed(&vec![1i16; 1600]).unwrap(); // 0.1s < 0.5s

        assert_eq!(backend.call_count(), 0);
    }

    #[test]
    fn 预览位识别失败只跳过这一轮() {
        let backend = FakeBackend::new(true);
        let (clock, now) = fake_clock();

        let mut engine = FullPassEngine::new(
            Arc::clone(&backend) as Arc<dyn AsrBackend>,
            RATE,
            None,
            Vec::new(),
            Some(Arc::new(|_: &str| {})),
        )
        .with_clock(clock);

        *now.lock().unwrap() = 10.0;
        engine.feed(&vec![1i16; 9600]).unwrap();

        // 失败不抛、不算已刷新 —— 下一个节奏点还会再试。
        assert_eq!(backend.call_count(), 1);
        *now.lock().unwrap() = 12.0;
        engine.feed(&vec![1i16; 1600]).unwrap();
        assert_eq!(backend.call_count(), 2);
    }
}