//! 分句预览引擎：边说边切句，切一句认一句。
//!
//! 翻译自 `VoiceMikonCSharp.Engines/Streaming/SentencePreviewEngine.cs`。
//!
//! 做法：
//!
//! 1. `feed` 收到音频块，自己按固定帧长切帧
//! 2. 每帧交给**判定层**（"这是不是人声"）—— 能量法或 Silero VAD，切句逻辑不关心是哪一个
//! 3. 连续静音约 300ms → 断句；单句超过 20s → 强切
//!    （一直说不停也得切，否则预览会一直干等）
//! 4. 断句后立刻识别这一句，把结果拼到已识别文本后面，通过 partial 回调吐出去 ——
//!    回调给的是**已识别句子的拼接**，调用方按"整体替换"处理即可
//! 5. `close` 把最后一句也认掉，返回全部句子的拼接
//!
//! 拼接就是直接 join，不做任何跨句去重：句子是按静音切出来的，本来就不重叠，
//! 硬做去重反而会把正常内容吃掉。真出现重复了再说。
//!
//! **切句状态机与判定层是分开的**：静音时长（0.3s）、强切（20s）、最短句长（0.2s）
//! 这些参数一个都没改，换的只是"这一帧是不是人声"的答案从哪来。

use std::sync::Arc;

use voice_mikon_core::controller::StreamingEngine;
use voice_mikon_core::traits::{AsrBackend, AsrError, TranscribeRequest};
use voice_mikon_utils::get_logger;

use super::{push_partial, PartialFn};
use crate::dsp::to_mono;
use crate::vad::VoiceDetector;

/// 连续静音多久算断句（秒）。
pub const SILENCE_SECONDS: f64 = 0.3;

/// 单句上限（秒）：一直说不停也得切，否则预览会一直干等。
pub const MAX_SECONDS: f64 = 20.0;

/// 单句下限（秒）：太短的片段识别不出东西，丢掉。
pub const MIN_SECONDS: f64 = 0.2;

/// 分句预览引擎。
pub struct SentencePreviewEngine {
    backend: Arc<dyn AsrBackend>,
    sample_rate: u32,
    language: Option<String>,
    context: Vec<String>,
    partial: Option<PartialFn>,
    /// 判定层："这一帧是不是人声"。默认能量法，传别的进来就换实现（比如 Silero）。
    detector: Box<dyn VoiceDetector>,
    /// 判定帧长由判定层决定（Silero 要 32ms 整窗，能量法 20ms）。
    /// 切句阈值全按样本数算，所以帧长变了也不影响切句行为。
    frame_samples: usize,
    silence_samples: usize,
    max_samples: usize,
    min_samples: usize,
    /// 判定器要求精确帧长时（Silero）跨块攒窗 —— 不足一窗的尾巴留到下一块。
    /// 录音器的块（1024 样本）通常切不进一个 32ms 窗。`None` = 允许短尾帧（能量法）。
    carry: Option<Vec<i16>>,
    /// 当前句的音频（C# 版是 `List<short[]>` 拼起来，这里直接攒成一条）。
    audio: Vec<i16>,
    frame_count: usize,
    speech_samples: usize,
    silence_run: usize,
    trailing_silence: usize,
    sentences: Vec<String>,
    closed: bool,
    /// `close` 的结果（幂等缓存）；`Some("")` 也算"已经 close 过"。
    final_text: Option<String>,
}

impl SentencePreviewEngine {
    /// `sample_rate` 必须是**音频的实际采样率**（设备原生率），重采样由后端内部做。
    pub fn new(
        backend: Arc<dyn AsrBackend>,
        sample_rate: u32,
        language: Option<String>,
        context: Vec<String>,
        partial: Option<PartialFn>,
        detector: Box<dyn VoiceDetector>,
    ) -> Self {
        // 0 是"录音器没报采样率"的兜底：C# 版用 16000，这里同样不信任 0。
        let sample_rate = if sample_rate == 0 { 16000 } else { sample_rate };
        let frame_samples = detector.frame_samples().max(1);
        let carry = if detector.requires_exact_frames() {
            Some(Vec::new())
        } else {
            None
        };

        Self {
            backend,
            sample_rate,
            language,
            context,
            partial,
            detector,
            frame_samples,
            silence_samples: seconds_to_samples(SILENCE_SECONDS, sample_rate),
            max_samples: seconds_to_samples(MAX_SECONDS, sample_rate),
            min_samples: seconds_to_samples(MIN_SECONDS, sample_rate),
            carry,
            audio: Vec::new(),
            frame_count: 0,
            speech_samples: 0,
            silence_run: 0,
            trailing_silence: 0,
            sentences: Vec::new(),
            closed: false,
            final_text: None,
        }
    }

    /// 改切句节奏（回放工具 / 调试用；默认值见上面的常量）。
    pub fn with_timing(mut self, silence_seconds: f64, max_seconds: f64, min_seconds: f64) -> Self {
        self.silence_samples = seconds_to_samples(silence_seconds, self.sample_rate);
        self.max_samples = seconds_to_samples(max_seconds, self.sample_rate);
        self.min_samples = seconds_to_samples(min_seconds, self.sample_rate);
        self
    }

    /// 已识别出的句子（调试/测试用）。
    pub fn sentences(&self) -> &[String] {
        &self.sentences
    }

    /// 判定层当前的滞回状态（诊断用：回放工具要逐帧打印判定结果）。
    pub fn in_speech(&self) -> bool {
        self.detector.in_speech()
    }

    /// 多声道（交错排列）块：先混成单声道再喂。
    ///
    /// 混音在 [`crate::dsp::to_mono`] —— **饱和 clamp，不回绕**（回绕会让全幅正样本
    /// 混出一个负尖峰）。`voice-mikon-core` 的引擎接口只吃单声道，所以多声道得先过这一道。
    pub fn feed_multichannel(&mut self, chunk: &[i16], channels: usize) -> Result<(), AsrError> {
        match to_mono(chunk, channels) {
            Some(mono) => self.feed(&mono),
            None => Ok(()),
        }
    }

    /// 把音频块切成固定长度的分析帧，逐帧处理。
    ///
    /// 必须切：识别期间攒下的一大块音频，如果不切就整块算 RMS，
    /// 里面的静音/有声边界会被抹平，句子永远断不出来。
    ///
    /// 切法分两种：
    ///
    /// * 判定器不要求精确帧长（能量法）：按老规矩切，块尾不足一帧的零头也照样成帧 ——
    ///   **保持旧行为不变**。
    /// * 判定器要求精确帧长（Silero）：模型只吃固定长度的窗（喂错长度直接报错），
    ///   所以跨块攒够一整窗才成帧，零头留到下一块。
    fn split_and_process(&mut self, data: &[i16]) {
        let step = self.frame_samples;

        match self.carry.take() {
            None => {
                let mut start = 0;
                while start < data.len() {
                    let end = (start + step).min(data.len());
                    self.process_frame(&data[start..end]);
                    start = end;
                }
            }
            Some(mut carry) => {
                carry.extend_from_slice(data);
                let usable = carry.len() - (carry.len() % step);
                for frame in carry[..usable].chunks_exact(step) {
                    self.process_frame(frame);
                }
                carry.drain(..usable);
                self.carry = Some(carry);
            }
        }
    }

    /// 处理一个分析帧：更新判定状态，必要时断句。
    ///
    /// "这是不是人声"由**判定层**回答（能量法的滞后双门 / Silero 的双阈值），
    /// 这里只把答案拿来喂切句状态机 —— 状态机本身一行没改。
    fn process_frame(&mut self, frame: &[i16]) {
        let speech = match self.detector.is_speech(frame) {
            Ok(speech) => speech,
            Err(err) => {
                // 判定器报错（只可能是窗长不对 / 推理炸了）—— 引擎保证喂的是整窗，
                // 理论上走不到这里。真走到了按"有声"处理：宁可句子拖到 20s 强切，
                // 也不能把这段音频当静音丢掉（预览丢字比拖一会儿糟得多）。
                get_logger("asr.stream").warning(format!("VAD 判定失败(按有声处理): {err}"));
                true
            }
        };
        let silent = !speech;

        if !silent && self.speech_samples == 0 {
            // 有声来了，但这一句前面还挂着静音（断句后残留的那点尾巴）——
            // 把它扔掉：句子从头开始，别让静音混进识别。
            self.reset_sentence();
        }

        self.audio.extend_from_slice(frame);
        self.frame_count += frame.len();
        if silent {
            self.silence_run += frame.len();
            self.trailing_silence += frame.len();
        } else {
            self.silence_run = 0;
            self.trailing_silence = 0;
            self.speech_samples += frame.len();
        }

        if self.frame_count >= self.max_samples {
            // 强切：一直说不停也得切。
            self.flush(true);
            return;
        }

        if self.silence_run < self.silence_samples {
            return;
        }

        if self.speech_samples > 0 {
            self.flush(true);
        } else {
            // 全是静音，不是一句话 —— 丢掉。留着会把后面那句的音频前面塞一大段静音，
            // 识别时容易冒出幻觉文字。
            self.reset_sentence();
        }
    }

    /// 把当前句切出去：识别 + 回调。
    fn flush(&mut self, notify: bool) {
        // ⚠ 先把当前句整个取走再清空：C# 版在这里踩过 `List.Clear()` 的别名坑
        // （Python 那边 `Reset()` 是重新赋值，旧列表仍持有内容）。
        let mut audio = std::mem::take(&mut self.audio);
        let total = self.frame_count;
        let speech = self.speech_samples;
        let trailing = self.trailing_silence;
        self.reset_sentence();

        if audio.is_empty() || total == 0 || speech == 0 {
            return;
        }

        if trailing > 0 {
            // 裁掉句尾的静音：它不属于这句话，留着只会拖慢识别。
            let keep = audio.len().saturating_sub(trailing);
            audio.truncate(keep);
        }

        if audio.len() < self.min_samples {
            // 太短，识别不出东西 —— 丢掉，别往预览里塞垃圾。
            return;
        }

        let text = self.recognize(&audio);
        if text.is_empty() {
            return;
        }

        // INFO 级：真机日志里要能直接看到"分句在出字"。
        // 之前这条链路上只有 debug，一旦预览零出字，日志一片空白，
        // 分不清是"没识别"还是"识别了没显示"—— 这两种的修法完全不同。
        // 一句一条，不会刷屏。
        get_logger("asr.stream").info(format!(
            "预览句 {:.1}s: {text}",
            audio.len() as f64 / self.sample_rate as f64
        ));

        self.sentences.push(text);
        if notify {
            let joined = self.sentences.concat();
            if let Err(message) = push_partial(self.partial.as_ref(), &joined) {
                get_logger("asr.stream").warning(format!("partial 回调异常: {message}"));
            }
        }
    }

    /// 清空当前句的状态。
    fn reset_sentence(&mut self) {
        self.audio.clear();
        self.frame_count = 0;
        self.speech_samples = 0;
        self.silence_run = 0;
        self.trailing_silence = 0;
    }

    /// 收尾：把攒着的半窗补零凑满，判掉。
    fn flush_carry(&mut self) {
        if self.carry.as_ref().map_or(true, Vec::is_empty) {
            return;
        }

        // 判定器要求精确帧长时（Silero），最后可能还剩半窗没判过 ——
        // 补零凑满一窗判掉，否则这截音频永远进不了句子。
        // 补出来的零就是尾部静音，会被 flush 的句尾裁剪去掉。
        let mut tail = self.carry.take().unwrap_or_default();
        tail.resize(self.frame_samples, 0);
        self.carry = Some(Vec::new());
        self.process_frame(&tail);
    }

    /// 识别一句。失败只丢这一句，引擎不能死。
    fn recognize(&self, audio: &[i16]) -> String {
        let request = TranscribeRequest {
            samples: audio.to_vec(),
            sample_rate: self.sample_rate,
            language: self.language.clone(),
            context: self.context.clone(),
        };

        match self.backend.transcribe(&request) {
            Ok(text) => text.trim().to_string(),
            Err(err) => {
                // 模型没加载 / 切模型时旧模型被换掉 —— 只跳过这一句。
                // WARNING 级（而不是 debug）：这正是"预览零出字"的**第一种**可能原因，
                // 必须肉眼可见；而且只在真出错时才出现，不会刷屏。
                get_logger("asr.stream").warning(format!("分句识别失败: {err}"));
                String::new()
            }
        }
    }
}

impl StreamingEngine for SentencePreviewEngine {
    fn feed(&mut self, chunk: &[i16]) -> Result<(), AsrError> {
        if self.closed || chunk.is_empty() {
            // close 之后再喂进来的音频直接丢：那一轮已经定稿了。
            return Ok(());
        }

        self.split_and_process(chunk);
        Ok(())
    }

    fn close(&mut self) -> Result<String, AsrError> {
        if let Some(text) = &self.final_text {
            return Ok(text.clone());
        }

        self.closed = true;
        self.flush_carry();

        // 最后一句也要认掉 —— close() 的语义就是"给我最终文本"。
        // 但**不再回调 partial**：停止录音时预览条马上就要被最终结果接管，
        // 再推一次只会闪一下。
        self.flush(false);

        let text = self.sentences.concat();
        self.final_text = Some(text.clone());
        Ok(text)
    }
}

/// 秒 → 样本数（至少 1，免得阈值算成 0 之后永不触发）。
fn seconds_to_samples(seconds: f64, sample_rate: u32) -> usize {
    ((seconds * sample_rate as f64) as usize).max(1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vad::VadError;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;

    const RATE: u32 = 16000;
    /// 20ms @ 16k（能量法的帧长）。
    const FRAME: usize = 320;

    /// 假后端：记录每次识别收到的音频，按长度造文本。
    struct FakeBackend {
        calls: Mutex<Vec<Vec<i16>>>,
        text: Box<dyn Fn(usize) -> String + Send + Sync>,
        fail: bool,
    }

    impl FakeBackend {
        fn new(text: impl Fn(usize) -> String + Send + Sync + 'static) -> Arc<Self> {
            Arc::new(Self {
                calls: Mutex::new(Vec::new()),
                text: Box::new(text),
                fail: false,
            })
        }

        fn call_count(&self) -> usize {
            self.calls.lock().unwrap().len()
        }

        fn call_lengths(&self) -> Vec<usize> {
            self.calls.lock().unwrap().iter().map(Vec::len).collect()
        }

        fn first_call(&self) -> Vec<i16> {
            self.calls.lock().unwrap().first().cloned().unwrap_or_default()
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
            self.calls.lock().unwrap().push(req.samples.clone());
            if self.fail {
                return Err(AsrError::Request("boom".to_string()));
            }
            Ok((self.text)(req.samples.len()))
        }
    }

    /// 假判定层：按帧序号给答案。
    ///
    /// 判过多少帧记在共享计数器里 —— 引擎只拿到 trait 对象，测试要读帧序号只能走这一道。
    struct FakeDetector {
        frame: usize,
        exact: bool,
        speech: Box<dyn Fn(usize) -> bool + Send>,
        index: Arc<AtomicUsize>,
        in_speech: bool,
    }

    impl FakeDetector {
        fn new(
            frame: usize,
            speech: impl Fn(usize) -> bool + Send + 'static,
            exact: bool,
        ) -> Box<Self> {
            Self::with_counter(frame, speech, exact).0
        }

        fn with_counter(
            frame: usize,
            speech: impl Fn(usize) -> bool + Send + 'static,
            exact: bool,
        ) -> (Box<Self>, Arc<AtomicUsize>) {
            let index = Arc::new(AtomicUsize::new(0));
            (
                Box::new(Self {
                    frame,
                    exact,
                    speech: Box::new(speech),
                    index: Arc::clone(&index),
                    in_speech: false,
                }),
                index,
            )
        }
    }

    impl VoiceDetector for FakeDetector {
        fn frame_samples(&self) -> usize {
            self.frame
        }

        fn requires_exact_frames(&self) -> bool {
            self.exact
        }

        fn reset(&mut self) {
            self.index.store(0, Ordering::SeqCst);
            self.in_speech = false;
        }

        fn is_speech(&mut self, _frame: &[i16]) -> Result<bool, VadError> {
            let speech = (self.speech)(self.index.load(Ordering::SeqCst));
            self.index.fetch_add(1, Ordering::SeqCst);
            self.in_speech = speech;
            Ok(speech)
        }

        fn in_speech(&self) -> bool {
            self.in_speech
        }
    }

    fn engine(
        backend: &Arc<FakeBackend>,
        detector: Box<dyn VoiceDetector>,
    ) -> SentencePreviewEngine {
        SentencePreviewEngine::new(
            Arc::clone(backend) as Arc<dyn AsrBackend>,
            RATE,
            None,
            Vec::new(),
            None,
            detector,
        )
    }

    fn samples(len: usize) -> Vec<i16> {
        vec![1000; len]
    }

    #[test]
    fn 连续静音_0_3秒后断句_句尾静音被裁掉() {
        let backend = FakeBackend::new(|_| "第一句".to_string());
        // 前 25 帧（0.5s）有声
        let detector = FakeDetector::new(FRAME, |idx| idx < 25, false);
        let mut engine = engine(&backend, detector);

        engine.feed(&samples(8000 + 6400)).unwrap();

        assert_eq!(backend.call_count(), 1);
        // 句子 = 0.5s 有声（尾部 0.3s 静音被裁掉）
        assert_eq!(backend.call_lengths()[0], 8000);
        assert_eq!(engine.sentences(), ["第一句".to_string()]);
    }

    #[test]
    fn 静音不足_0_3秒不断句() {
        let backend = FakeBackend::new(|_| "句子".to_string());
        let detector = FakeDetector::new(FRAME, |idx| idx < 25, false);
        let mut engine = engine(&backend, detector);

        // 0.28s 静音（14 帧 = 4480 样本 < 4800）
        engine.feed(&samples(8000 + 4480)).unwrap();

        assert_eq!(backend.call_count(), 0);
        assert!(engine.sentences().is_empty());
    }

    #[test]
    fn 静音刚到_0_3秒就断句() {
        let backend = FakeBackend::new(|_| "句子".to_string());
        let detector = FakeDetector::new(FRAME, |idx| idx < 25, false);
        let mut engine = engine(&backend, detector);

        // 0.3s 静音（15 帧 = 4800 样本 = 阈值）
        engine.feed(&samples(8000 + 4800)).unwrap();

        assert_eq!(backend.call_count(), 1);
    }

    #[test]
    fn 一直说话不停_20秒强切() {
        let backend = FakeBackend::new(|_| "句子".to_string());
        // 全程有声
        let detector = FakeDetector::new(FRAME, |_| true, false);
        let mut engine = engine(&backend, detector);

        engine.feed(&samples(320_000)).unwrap();

        assert_eq!(backend.call_count(), 1);
        assert_eq!(backend.call_lengths()[0], 320_000); // 20s @ 16k
    }

    #[test]
    fn 短于_0_2秒的片段被丢弃() {
        let backend = FakeBackend::new(|_| "句子".to_string());
        // 只有 0.1s 有声
        let detector = FakeDetector::new(FRAME, |idx| idx < 5, false);
        let mut engine = engine(&backend, detector);

        engine.feed(&samples(1600 + 6400)).unwrap();

        assert_eq!(backend.call_count(), 0);
        assert!(engine.sentences().is_empty());
    }

    #[test]
    fn 全静音段被丢弃_不产生幻觉句子() {
        let backend = FakeBackend::new(|_| "句子".to_string());
        let detector = FakeDetector::new(FRAME, |_| false, false);
        let mut engine = engine(&backend, detector);

        engine.feed(&samples(16_000)).unwrap();

        assert_eq!(backend.call_count(), 0);
        assert!(engine.sentences().is_empty());
    }

    #[test]
    fn close_认掉最后一句_并返回拼接文本() {
        let backend = FakeBackend::new(|len| format!("[{len}]"));
        let detector = FakeDetector::new(FRAME, |_| true, false);
        let mut engine = engine(&backend, detector);

        // 没有静音 → 不断句
        engine.feed(&samples(8000)).unwrap();
        assert_eq!(backend.call_count(), 0);

        let text = engine.close().unwrap();

        assert_eq!(backend.call_count(), 1);
        assert_eq!(text, "[8000]");
    }

    #[test]
    fn close_幂等_不重复识别() {
        let backend = FakeBackend::new(|_| "句子".to_string());
        let detector = FakeDetector::new(FRAME, |idx| idx < 25, false);
        let mut engine = engine(&backend, detector);

        engine.feed(&samples(8000 + 6400)).unwrap();

        let first = engine.close().unwrap();
        let second = engine.close().unwrap();

        assert_eq!(first, second);
        assert_eq!(backend.call_count(), 1);
    }

    #[test]
    fn 多句拼接_按顺序返回() {
        let backend = FakeBackend::new(|len| format!("<{len}>"));
        // 前 25 帧有声 → 第 2 段（第 40 帧起）有声
        let detector = FakeDetector::new(FRAME, |idx| (idx < 25) || (40..65).contains(&idx), false);
        let mut engine = engine(&backend, detector);

        engine.feed(&samples(8000 + 4800 + 8000 + 4800)).unwrap();

        let text = engine.close().unwrap();

        assert_eq!(backend.call_count(), 2);
        assert_eq!(text, "<8000><8000>");
    }

    #[test]
    fn close_不再回调_partial() {
        let backend = FakeBackend::new(|_| "句子".to_string());
        let detector = FakeDetector::new(FRAME, |idx| idx < 25, false);
        let partials = Arc::new(Mutex::new(Vec::<String>::new()));
        let sink = Arc::clone(&partials);

        let mut engine = SentencePreviewEngine::new(
            Arc::clone(&backend) as Arc<dyn AsrBackend>,
            RATE,
            None,
            Vec::new(),
            Some(Arc::new(move |text: &str| sink.lock().unwrap().push(text.to_string()))),
            detector,
        );

        engine.feed(&samples(8000 + 6400)).unwrap();
        assert_eq!(partials.lock().unwrap().len(), 1); // 断句时回调过一次

        engine.close().unwrap();

        assert_eq!(partials.lock().unwrap().len(), 1); // close 不再推一次
    }

    #[test]
    fn 要求精确帧长的判定器_跨块拼窗() {
        let backend = FakeBackend::new(|_| "句子".to_string());
        // Silero 型：512 样本一窗，且必须精确
        let (detector, index) = FakeDetector::with_counter(512, |_| true, true);
        let mut engine = engine(&backend, detector);

        engine.feed(&samples(1024 + 100)).unwrap(); // 1024 整窗 + 100 的尾巴

        assert_eq!(index.load(Ordering::SeqCst), 2); // 尾巴留到下一块
    }

    #[test]
    fn 要求精确帧长的判定器_close_时补零判掉半窗() {
        let backend = FakeBackend::new(|_| "句子".to_string());
        let (detector, index) = FakeDetector::with_counter(512, |_| true, true);
        let mut engine = engine(&backend, detector);

        engine.feed(&samples(300)).unwrap(); // 不足一窗
        assert_eq!(index.load(Ordering::SeqCst), 0);

        engine.close().unwrap();

        assert_eq!(index.load(Ordering::SeqCst), 1); // 补零凑满一窗判掉
    }

    #[test]
    fn 多声道_混成单声道_整数刻度不毁掉() {
        let backend = FakeBackend::new(|_| "句子".to_string());

        // 前 10 帧（0.2s）有声
        let detector = FakeDetector::new(FRAME, |idx| idx < 10, false);
        let mut engine = engine(&backend, detector);

        // 交错双声道：左右都是 10000
        const FRAMES: usize = 3200;
        let mut stereo = Vec::with_capacity(FRAMES * 2);
        for _ in 0..FRAMES {
            stereo.push(10_000i16);
            stereo.push(10_000i16);
        }

        engine.feed_multichannel(&stereo, 2).unwrap();
        engine.feed(&samples(6400)).unwrap();

        assert_eq!(backend.call_count(), 1);
        assert_eq!(backend.call_lengths()[0], FRAMES);

        // 混音值必须还是 10000（不是 ±1 的浮点刻度，也不是 0）
        let received = backend.first_call();
        assert_eq!(received.len(), FRAMES);
        assert!(received.iter().all(|&s| s == 10_000), "混音把整数刻度毁了");
    }
}