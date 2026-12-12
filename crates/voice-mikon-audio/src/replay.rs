//! **测试 / 调试用**的"文件回放录音器"：拿一个 WAV 文件冒充麦克风（`--replay` 模式）。
//!
//! 翻译自 `VoiceMikonCSharp.Audio/FileReplayRecorder.cs`。
//!
//! 为什么要有它：夜里跑自动化测试要验"文字条按下时临时摘掉 WS_EX_NOACTIVATE 拿前台"，
//! 而文字条只在**有预览文本**时出现，预览文本要靠识别后端对**真实音频**出字 ——
//! 测试时不能占用户的麦克风（人在睡觉，环境里也录不到内容）。回放器把
//! `data/recordings/*.wav` 里现成的录音按**真实时序**喂进 Core，让预览引擎照常出字。
//!
//! ── 关键设计（错了整个测试就白做）──
//!
//! 1. **按实时速率推进**：不把整个文件一下子塞出去，而是用时钟算"从 start 到现在
//!    应该回放到第几个样本"。预览引擎的分句与 VAD 依赖真实时序，加速喂会让出字节奏失真。
//! 2. **块粒度与真录音器一致**：`BLOCK_SIZE` = 1024（D-08）。喂进引擎的音频粒度不同，
//!    分句引擎内部按帧切分的边界也跟着变 —— 所以 `drain_chunks` 只给**完整的块**，
//!    绝不给半块。
//! 3. **播完了继续"假装在录"**：文件播完后继续给静音块，直到 `stop()` 被调用 ——
//!    否则控制器会以为录音异常结束（预览线程 / 电平泵都还在跑）。
//!
//! ── 推进模型：按需补齐（不是后台线程）──
//!
//! 没有采集线程：每次读（snapshot / drain / levels / noise_floor / stop）都先按真实时钟
//! 把"该回放的整块"补齐。好处是时序完全由时钟决定、与调用频率无关（不会因为预览线程
//! 忙就变慢），也没有多余线程要收尾。

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::time::Instant;

use parking_lot::Mutex;

use voice_mikon_core::traits::{
    DrainableRecorder, LevelSource, Recorder as RecorderTrait, RecorderStopResult,
};
use voice_mikon_utils::get_logger;

use crate::capture::BLOCK_SIZE;
use crate::levels::{rms_of, NoiseFloorTracker};

/// 电平窗口的默认帧数（与 `Recorder` 同默认）。
pub const DEFAULT_LEVEL_WINDOW: usize = 48;

struct State {
    frames: Vec<Vec<i16>>,
    levels: VecDeque<f64>,
    running: bool,
    /// 回放起点；`None` = 没在回放。
    start: Option<Instant>,
    /// `drain_chunks` 的帧游标（帧下标）。
    chunk_cursor: usize,
    /// "播完了"只提示一次，不刷屏。
    exhausted_logged: bool,
}

impl State {
    /// 按**真实时钟**把该回放的块补齐（调用方必须已持锁）。
    ///
    /// 目标样本数 = 已过去的秒数 × 采样率，再**向下取整到整块** —— 不到一整块就先不给，
    /// 所以外面永远拿不到半块。回放速率只由时钟决定，与调用频率无关：预览线程忙着
    /// 识别、隔了几百毫秒才来拉一次，攒下的音频会在这次一次性喂出去（引擎内部自己按
    /// 帧切分，句边界不会丢）—— 与真录音器"识别期间攒音频"的行为一致。
    fn pump(&mut self, audio: &[i16], rate: u32, level_window: usize, noise: &NoiseFloorTracker) {
        let Some(start) = self.start else {
            return;
        };
        if !self.running {
            return;
        }

        let elapsed = start.elapsed().as_secs_f64();
        let target_blocks = (elapsed * f64::from(rate)) as usize / BLOCK_SIZE;

        while self.frames.len() < target_blocks {
            self.append_block(audio, level_window, noise);
        }
    }

    /// 产出一块：文件里的内容 / 播完后的静音；顺手算 RMS 喂电平与底噪。
    fn append_block(&mut self, audio: &[i16], level_window: usize, noise: &NoiseFloorTracker) {
        let offset = self.frames.len() * BLOCK_SIZE;
        let mut block = vec![0i16; BLOCK_SIZE];

        if offset < audio.len() {
            let n = BLOCK_SIZE.min(audio.len() - offset);
            // 文件尾巴不足一块时剩下的补 0（vec 默认就是 0）
            block[..n].copy_from_slice(&audio[offset..offset + n]);
        } else if !self.exhausted_logged {
            // 播完了：**继续"假装在录"**（给静音块），直到 stop() 被调用 ——
            // 不给的话控制器会以为录音异常结束（预览线程 / 电平泵都还在跑）。
            self.exhausted_logged = true;
            get_logger("audio.replay").info("回放文件已播完,继续给静音直到 Stop()");
        }

        // 同一个 RMS 顺手喂给底噪估计器 —— 它和电平条看的是同一串块，
        // 不该有第二份数据源（与真录音器同口径）。
        let rms = rms_of(&block);
        self.levels.push_back(rms);
        while self.levels.len() > level_window {
            self.levels.pop_front();
        }
        noise.update(rms);

        self.frames.push(block);
    }
}

/// 拿 WAV 文件冒充麦克风的录音器。
pub struct FileReplayRecorder {
    path: PathBuf,
    audio: Vec<i16>,
    rate: u32,
    level_window: usize,
    /// 环境底噪估计（滑动窗口 p10）：与真录音器同口径、同参数，**跨轮保留**
    /// （底噪是"环境"的属性，不该一轮一变）。
    noise: NoiseFloorTracker,
    state: Mutex<State>,
}

impl FileReplayRecorder {
    /// 造一个回放器。
    ///
    /// **明确失败**：文件不存在 / 格式不对都在构造时报错，不静默、不回落麦克风
    /// （装配层拿到错误就报错，绝不会偷偷改用真麦克风）。
    pub fn new(path: impl AsRef<Path>, level_window: usize) -> Result<Self, String> {
        let path = path.as_ref();
        if path.as_os_str().is_empty() {
            return Err("回放文件路径不能为空".to_string());
        }
        if !path.is_file() {
            return Err(format!("回放文件不存在: {}", path.display()));
        }

        let (audio, rate) = load_wav(path)?;
        let level_window = if level_window == 0 { DEFAULT_LEVEL_WINDOW } else { level_window };

        Ok(Self {
            path: path.to_path_buf(),
            audio,
            rate,
            level_window,
            noise: NoiseFloorTracker::new(level_window, level_window.min(16)),
            state: Mutex::new(State {
                frames: Vec::new(),
                levels: VecDeque::new(),
                running: false,
                start: None,
                chunk_cursor: 0,
                exhausted_logged: false,
            }),
        })
    }

    /// 喂给引擎的块大小（样本数）—— 直接取真录音器的常量，两块永远是同一个粒度（D-08）。
    pub fn block_size() -> usize {
        BLOCK_SIZE
    }

    /// WAV 全文样本数（诊断用）。
    pub fn source_length(&self) -> usize {
        self.audio.len()
    }

    /// WAV 的采样率（Hz）—— 回放器没有"设备原生率"，就是这个。
    pub fn sample_rate(&self) -> u32 {
        self.rate
    }

    fn pump_locked(&self, state: &mut State) {
        state.pump(&self.audio, self.rate, self.level_window, &self.noise);
    }
}

/// 把帧拼成 int16 单声道数组（各帧本来就是单声道 int16）。
fn concat(frames: &[Vec<i16>]) -> Vec<i16> {
    let total: usize = frames.iter().map(|f| f.len()).sum();
    let mut out = Vec::with_capacity(total);
    for frame in frames {
        out.extend_from_slice(frame);
    }
    out
}

/// 读 WAV 全文（int16 单声道 PCM）。
///
/// 用 `hound`：它自己会跳过多余的块（LIST / fact …）并认得 WAVE_FORMAT_EXTENSIBLE，
/// 比手写 RIFF 解析少几处能踩的坑。读的是原始样本，**不做任何重采样 / 混音**
/// （那是识别链路的事）。
fn load_wav(path: &Path) -> Result<(Vec<i16>, u32), String> {
    // 读文件本身可能失败（不是 WAV / 截断 / 被占用）—— 统一包成"读不了"并带上路径
    let mut reader = hound::WavReader::open(path)
        .map_err(|e| format!("读不了回放文件 {}: {e}", path.display()))?;
    let spec = reader.spec();

    // 格式校验要抛自己的错误（说清要什么格式），不能被上面的兜底改写成"读不了"。
    // Extensible 也收：16 bit + 单声道的 extensible 必然是 PCM（float 得 32 bit）。
    if spec.sample_format != hound::SampleFormat::Int || spec.bits_per_sample != 16 || spec.channels != 1 {
        return Err(format!(
            "回放文件格式不对(要 int16 单声道 PCM): {} 实际 {:?}/{}bit/{}ch",
            path.display(),
            spec.sample_format,
            spec.bits_per_sample,
            spec.channels
        ));
    }

    let audio: Vec<i16> = reader
        .samples::<i16>()
        .collect::<Result<Vec<i16>, _>>()
        .map_err(|e| format!("读不了回放文件 {}: {e}", path.display()))?;

    if audio.is_empty() {
        return Err(format!("回放文件里没有音频数据: {}", path.display()));
    }

    Ok((audio, spec.sample_rate))
}

impl LevelSource for FileReplayRecorder {
    /// 最近的音量电平序列（线性 RMS，与真录音器同口径）。
    ///
    /// 读之前先补齐该回放的块 —— 电平条靠这条通道活着，预览关掉时没人调
    /// `drain_chunks`，电平也得照常动。
    fn levels(&self) -> Vec<f64> {
        let mut state = self.state.lock();
        self.pump_locked(&mut state);
        state.levels.iter().copied().collect()
    }

    /// 环境底噪估计（线性 RMS）；样本不足是 `None`（**不是 0**，与真录音器同口径）。
    fn noise_floor(&self) -> Option<f64> {
        let mut state = self.state.lock();
        self.pump_locked(&mut state);
        self.noise.floor()
    }

    /// 已回放时长（秒）。
    ///
    /// 与真录音器同口径：从 `start()` 起算的真实时钟（不是"文件放到哪了"）——
    /// 播完之后继续给静音，时钟照走。
    fn elapsed(&self) -> f64 {
        let state = self.state.lock();
        match state.start {
            Some(start) if state.running => start.elapsed().as_secs_f64(),
            _ => 0.0,
        }
    }
}

impl RecorderTrait for FileReplayRecorder {
    /// 开始回放（从文件头开始）。重复调用 = 重新从头回放。
    ///
    /// 底噪窗口**故意不重置**（同真录音器：底噪是环境的属性，不该一轮一变）。
    fn start(&mut self) -> Result<(), String> {
        {
            let mut state = self.state.lock();
            state.frames.clear();
            state.levels.clear();
            state.chunk_cursor = 0;
            state.exhausted_logged = false;
            state.start = Some(Instant::now());
            state.running = true;
        }

        get_logger("audio.replay").info(format!(
            "回放开始: {}({:.1}s, {} Hz, 块 {BLOCK_SIZE} 样本)",
            self.path.display(),
            self.audio.len() as f64 / f64::from(self.rate),
            self.rate
        ));
        Ok(())
    }

    /// 停止回放，返回**已回放**的样本 + 采样率。
    ///
    /// 先按真实时钟把"到此刻为止该回放的"补齐再收尾 —— 否则最后几块会丢。
    /// 停后帧列表清空：再调 `snapshot` / `drain_chunks` 只会拿到空数组
    /// （与真录音器停后一致）。
    fn stop(&mut self) -> RecorderStopResult {
        let samples = {
            let mut state = self.state.lock();
            self.pump_locked(&mut state);
            let samples = concat(&state.frames);
            state.frames.clear();
            state.chunk_cursor = 0;
            state.running = false;
            state.start = None;
            samples
        };

        get_logger("audio.replay").info(format!(
            "回放结束: 已回放 {:.1}s",
            samples.len() as f64 / f64::from(self.rate)
        ));
        RecorderStopResult { samples, sample_rate: self.rate }
    }

    /// 当前已回放的音频（**不消费**）。
    fn snapshot(&self) -> Vec<i16> {
        let mut state = self.state.lock();
        self.pump_locked(&mut state);
        concat(&state.frames)
    }

    /// 回放器没有"设备原生率"，就是 WAV 的采样率。
    fn native_rate(&self) -> u32 {
        self.rate
    }
}

impl DrainableRecorder for FileReplayRecorder {
    /// 取走"上次取走之后新增"的音频 —— 给流式引擎用，只需要增量。
    ///
    /// 只给**完整的块**：游标与已产出量都按块对齐，所以返回的样本数永远是
    /// `BLOCK_SIZE` 的整数倍。
    fn drain_chunks(&mut self) -> Vec<i16> {
        let mut state = self.state.lock();
        self.pump_locked(&mut state);

        let from = state.chunk_cursor.min(state.frames.len());
        state.chunk_cursor = state.frames.len();
        concat(&state.frames[from..])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::RecordingStore;

    const RATE: u32 = 16_000;
    /// 长文件：10 秒 —— 0.4 秒时远不该播完（"一次性把整个文件塞出去"会在这里露馅）。
    const LONG_SECONDS: f64 = 10.0;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let dir = std::env::temp_dir().join(format!("voice-mikon-audio-replay-{tag}-{}-{nanos}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// 写一个正弦 WAV（int16 单声道，走与留存同一个写入函数）。
    fn write_sine(dir: &Path, name: &str, seconds: f64) -> PathBuf {
        let n = (seconds * f64::from(RATE)) as usize;
        let audio: Vec<i16> = (0..n)
            .map(|i| (8000.0 * (2.0 * std::f64::consts::PI * 440.0 * i as f64 / f64::from(RATE)).sin()) as i16)
            .collect();

        let path = dir.join(name);
        RecordingStore::write_wav(&path, &audio, RATE).unwrap();
        path
    }

    #[test]
    fn 采样率等于wav的采样率() {
        let dir = TempDir::new("rate");
        let rec = FileReplayRecorder::new(write_sine(dir.path(), "a.wav", 1.0), 0).unwrap();
        assert_eq!(rec.native_rate(), RATE);
    }

    #[test]
    fn 块粒度与真录音器一致() {
        assert_eq!(FileReplayRecorder::block_size(), 1024);
        assert_eq!(FileReplayRecorder::block_size(), BLOCK_SIZE);
    }

    #[test]
    fn 刚启动时还没有样本() {
        let dir = TempDir::new("start");
        let mut rec = FileReplayRecorder::new(write_sine(dir.path(), "long.wav", LONG_SECONDS), 0).unwrap();
        rec.start().unwrap();

        let first = rec.snapshot();
        assert!(
            first.len() <= 2 * BLOCK_SIZE,
            "刚启动就给了 {} 个样本(整个文件 {})——不是实时推进",
            first.len(),
            (LONG_SECONDS * f64::from(RATE)) as usize
        );
    }

    #[test]
    fn 按真实时钟推进() {
        let dir = TempDir::new("clock");
        let mut rec = FileReplayRecorder::new(write_sine(dir.path(), "long.wav", LONG_SECONDS), 0).unwrap();

        let began = Instant::now();
        rec.start().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(400));
        let snap = rec.snapshot();
        let elapsed = began.elapsed().as_secs_f64();
        let expected = elapsed * f64::from(RATE);

        assert!(
            snap.len() as f64 >= expected * 0.5 && (snap.len() as f64) <= expected + (2 * BLOCK_SIZE) as f64,
            "样本数 {} 不在 [{:.0}, {:.0}] 之内",
            snap.len(),
            expected * 0.5,
            expected + (2 * BLOCK_SIZE) as f64
        );
        assert!(
            snap.len() < (LONG_SECONDS * f64::from(RATE)) as usize,
            "只过了 {elapsed:.2}s 却已给出 {} 个样本",
            snap.len()
        );
    }

    #[test]
    fn drain只给增量且累计等于全量() {
        let dir = TempDir::new("drain");
        let mut rec = FileReplayRecorder::new(write_sine(dir.path(), "long.wav", LONG_SECONDS), 0).unwrap();
        rec.start().unwrap();

        std::thread::sleep(std::time::Duration::from_millis(250));
        let first = rec.drain_chunks();
        std::thread::sleep(std::time::Duration::from_millis(250));
        let second = rec.drain_chunks();

        assert!(!first.is_empty(), "第一次拉取应该有样本");
        assert!(!second.is_empty(), "第二次拉取应该有新增样本");

        // 用 stop() 冻结时间再核对：两次增量拼起来必须是全量的**前缀**
        // —— 没有重复、没有漏块（这就是"只给新增"的语义）。
        let all = rec.stop();
        let mut joined = first;
        joined.extend_from_slice(&second);
        assert!(joined.len() <= all.samples.len());
        assert_eq!(joined, all.samples[..joined.len()]);

        // 停之后再拉：什么都没有（与真录音器停后清空一致）
        assert!(rec.drain_chunks().is_empty());
        assert!(rec.snapshot().is_empty());
    }

    #[test]
    fn 每次给的都是完整的块() {
        let dir = TempDir::new("block");
        let mut rec = FileReplayRecorder::new(write_sine(dir.path(), "long.wav", LONG_SECONDS), 0).unwrap();
        rec.start().unwrap();

        std::thread::sleep(std::time::Duration::from_millis(300));
        let first = rec.drain_chunks();
        std::thread::sleep(std::time::Duration::from_millis(150));
        let second = rec.drain_chunks();
        let snap = rec.snapshot();
        let all = rec.stop();

        assert!(!first.is_empty() && !second.is_empty());
        assert_eq!(first.len() % BLOCK_SIZE, 0, "绝不给半块");
        assert_eq!(second.len() % BLOCK_SIZE, 0);
        assert_eq!(snap.len() % BLOCK_SIZE, 0);
        assert_eq!(all.samples.len() % BLOCK_SIZE, 0);
    }

    #[test]
    fn 播完后继续给静音直到stop() {
        let dir = TempDir::new("exhaust");
        // 0.1 秒的短文件（不是 1024 的整数倍，顺便验尾巴补零）
        let audio: Vec<i16> = (0..1600).map(|i| (1000 + (i % 100)) as i16).collect();
        let path = dir.path().join("short.wav");
        RecordingStore::write_wav(&path, &audio, RATE).unwrap();

        let mut rec = FileReplayRecorder::new(&path, 0).unwrap();
        rec.start().unwrap();

        std::thread::sleep(std::time::Duration::from_millis(700)); // 远超文件长度
        let snap = rec.snapshot();

        // 播完之后还在继续"录"（否则控制器会以为录音异常结束）
        assert!(snap.len() > audio.len(), "播完后应该继续给静音,实际只有 {}", snap.len());
        // 文件里的内容原样在前
        assert_eq!(&snap[..audio.len()], &audio[..]);
        // 之后全是静音
        assert!(snap[audio.len()..].iter().all(|&s| s == 0));

        let all = rec.stop();
        assert!(all.samples.len() >= snap.len());
        assert_eq!(all.sample_rate, RATE);
    }

    #[test]
    fn stop返回已回放样本与采样率() {
        let dir = TempDir::new("stop");
        let mut rec = FileReplayRecorder::new(write_sine(dir.path(), "long.wav", LONG_SECONDS), 0).unwrap();
        rec.start().unwrap();

        std::thread::sleep(std::time::Duration::from_millis(300));
        let result = rec.stop();

        assert_eq!(result.sample_rate, RATE);
        assert!(!result.samples.is_empty(), "stop 应该带回已回放的样本");
        assert_eq!(result.samples.len() % BLOCK_SIZE, 0);

        assert!(rec.snapshot().is_empty(), "停后清空");
        assert!(rec.drain_chunks().is_empty());
    }

    #[test]
    fn 电平反映当前块的真实rms() {
        let dir = TempDir::new("levels");
        // 幅度 16000 的正弦：RMS ≈ 16000/32768 × 0.707 ≈ 0.345
        let audio: Vec<i16> = (0..RATE)
            .map(|i| (16000.0 * (2.0 * std::f64::consts::PI * 440.0 * i as f64 / f64::from(RATE)).sin()) as i16)
            .collect();
        let path = dir.path().join("sine.wav");
        RecordingStore::write_wav(&path, &audio, RATE).unwrap();

        let mut rec = FileReplayRecorder::new(&path, 0).unwrap();
        rec.start().unwrap();

        std::thread::sleep(std::time::Duration::from_millis(300));
        let levels = rec.levels();

        assert!(!levels.is_empty());
        assert!(levels.iter().all(|v| (0.0..=1.0).contains(v)));
        assert!(levels[levels.len() - 1] > 0.05, "满幅正弦的电平不该接近 0");
    }

    #[test]
    fn 底噪估计在样本不足时是none() {
        let dir = TempDir::new("floor");
        let mut rec = FileReplayRecorder::new(write_sine(dir.path(), "long.wav", LONG_SECONDS), 0).unwrap();
        rec.start().unwrap();

        assert!(rec.noise_floor().is_none(), "攒够 16 帧之前必须是 None,不是 0");
    }

    #[test]
    fn 文件不存在时明确失败() {
        let dir = TempDir::new("missing");
        let path = dir.path().join("不存在.wav");
        let err = FileReplayRecorder::new(&path, 0).err().expect("必须明确失败");
        assert!(err.contains("不存在"), "{err}");
    }

    #[test]
    fn 格式不对时明确失败() {
        let dir = TempDir::new("format");

        // 1) 根本不是 WAV
        let garbage = dir.path().join("garbage.wav");
        std::fs::write(&garbage, [1u8, 2, 3, 4, 5, 6, 7, 8]).unwrap();
        assert!(FileReplayRecorder::new(&garbage, 0).is_err());

        // 2) 是 WAV 但不是"int16 单声道"（双声道）
        let stereo = dir.path().join("stereo.wav");
        let spec = hound::WavSpec {
            channels: 2,
            sample_rate: RATE,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut writer = hound::WavWriter::create(&stereo, spec).unwrap();
        for _ in 0..64 {
            writer.write_sample(0i16).unwrap();
        }
        writer.finalize().unwrap();

        let err = FileReplayRecorder::new(&stereo, 0).err().expect("双声道必须拒绝");
        assert!(err.contains("格式不对"), "{err}");
    }
}
