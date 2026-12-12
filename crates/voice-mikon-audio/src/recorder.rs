//! 录音器：WASAPI 采集 + 电平 / 底噪 / 增量拉取。
//!
//! 翻译自 `VoiceMikonCSharp.Audio/Recorder.cs`（`RecorderAdapter.cs` 只是换了接口形状，
//! 状态全在 `Recorder` 里，这里直接实现 `voice-mikon-core` 的窄接口，不再套一层）。
//!
//! ## 线程模型（撞过 Windows 音频会话的坑，别改）
//!
//! `cpal::Stream` 在 WASAPI 上**不是 `Send`**：它的事件循环绑在创建它的线程上。
//! 所以每次录音都在**专用线程**里创建、持有并释放音频流 ——
//! `start()` 起线程并等它报"流已就绪"，`stop()` 通知线程收尾后 join。
//! 这样流的一生都留在同一个线程上，和 Windows 音频会话的生命周期不打架。
//!
//! 实时音频回调里只做：采样转换 + 攒块写缓存 + 原子电平快照（+ 顺手喂底噪）。
//! 排序、拼大数组、写文件、探测这些重活全在读侧线程上。

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, StreamTrait};
use parking_lot::{Condvar, Mutex};

use voice_mikon_core::traits::{
    DrainableRecorder, LevelSource, Recorder as RecorderTrait, RecorderStopResult,
};
use voice_mikon_utils::get_logger;

use crate::capture::build_capture_stream;
use crate::device::resolve_input_device;
use crate::gate;
use crate::levels::{rms_of, LevelRing, NoiseFloorTracker};

/// 采集缓存的硬上限（秒）。
///
/// 兜底用的：正常情况下上层有 `max_duration`（默认 120 秒）先一步收尾。
/// 万一那道门没生效，缓存也不能无限涨 —— 10 分钟 @48 kHz 约 57 MB，
/// 再多就该把用户机器拖累了。超限后**不再追加**（不是丢最旧）：
/// 丢掉尾巴只是少一段静音，丢掉开头会把整句话的开头吃掉。
const MAX_RECORD_SECONDS: f64 = 600.0;

/// 打开音频流的等待上限（秒）。
///
/// 蓝牙设备从"被占用"里退出来要好几秒；等不到就明确失败，
/// 不让热键线程无限期挂着。
const START_TIMEOUT_SECS: u64 = 10;

/// 回调侧与读侧共享的状态。
struct Shared {
    store: Mutex<ChunkStore>,
    levels: LevelRing,
    /// 环境底噪估计（滑动窗口 p10）。
    ///
    /// ⚠ **跨轮保留**：故意不在 start() / stop() 里重置。底噪是房间和设备的属性，
    /// 不会一轮一变；留着上一轮的窗口，第二轮录音一开始就有先验，不用再等一秒
    /// 冷启动。换设备才需要重新收敛，而 Recorder 本身就是换设备就重建的。
    noise: NoiseFloorTracker,
    max_samples: AtomicUsize,
    overflow_logged: AtomicBool,
}

struct ChunkStore {
    blocks: Vec<Arc<[i16]>>,
    total: usize,
    /// `drain_chunks` 的块游标（只给"上次取走之后新录到的"）。
    cursor: usize,
}

impl Shared {
    fn new(level_window: usize) -> Self {
        Self {
            store: Mutex::new(ChunkStore { blocks: Vec::new(), total: 0, cursor: 0 }),
            levels: LevelRing::new(level_window),
            // 攒够 16 帧才开始给估计（之前是 None，调用方自己兜底）—— 与 C# 版同参数。
            noise: NoiseFloorTracker::new(level_window, level_window.min(16)),
            max_samples: AtomicUsize::new(usize::MAX),
            overflow_logged: AtomicBool::new(false),
        }
    }

    /// 回调侧：存一整块。
    ///
    /// 锁内只 push 一个 `Arc` 指针（实时线程上持锁时间以纳秒计）；
    /// 读侧 `snapshot` 也只在锁内拷指针列表，真正的拼接在锁外。
    fn push_block(&self, block: &[i16]) {
        let mut store = self.store.lock();

        if store.total + block.len() > self.max_samples.load(Ordering::Relaxed) {
            if !self.overflow_logged.swap(true, Ordering::Relaxed) {
                get_logger("audio.recorder").warning(format!(
                    "录音缓存已到上限({MAX_RECORD_SECONDS:.0} 秒),后续音频不再留存"
                ));
            }
            return;
        }

        store.blocks.push(Arc::from(block));
        store.total += block.len();
    }

    /// 当前已录到的全部音频（**不消费**）。
    fn snapshot(&self) -> Vec<i16> {
        let blocks = self.store.lock().blocks.clone();
        flatten(&blocks)
    }

    /// 只给"上次取走之后新录到的"（推进游标）。
    fn drain(&self) -> Vec<i16> {
        let blocks = {
            let mut store = self.store.lock();
            let from = store.cursor.min(store.blocks.len());
            store.cursor = store.blocks.len();
            store.blocks[from..].to_vec()
        };
        flatten(&blocks)
    }

    /// 取走全部并清空（stop 用；停后再 snapshot / drain 只会拿到空，与 C# 一致）。
    fn take_all(&self) -> Vec<i16> {
        let blocks = std::mem::take(&mut self.store.lock().blocks);
        self.clear();
        flatten(&blocks)
    }

    /// 新一轮开始：清掉上一轮的音频与游标。
    ///
    /// 底噪窗口**故意不清**（见 `noise` 字段的注释）。
    fn clear(&self) {
        let mut store = self.store.lock();
        store.blocks.clear();
        store.total = 0;
        store.cursor = 0;
        self.overflow_logged.store(false, Ordering::Relaxed);
    }
}

fn flatten(blocks: &[Arc<[i16]>]) -> Vec<i16> {
    let total: usize = blocks.iter().map(|b| b.len()).sum();
    let mut out = Vec::with_capacity(total);
    for block in blocks {
        out.extend_from_slice(block);
    }
    out
}

/// 停止信号：worker 线程阻塞在 `wait()` 上。
#[derive(Default)]
struct StopSignal {
    flag: Mutex<bool>,
    cv: Condvar,
}

impl StopSignal {
    fn wait(&self) {
        let mut flag = self.flag.lock();
        while !*flag {
            self.cv.wait(&mut flag);
        }
    }

    fn notify(&self) {
        *self.flag.lock() = true;
        self.cv.notify_all();
    }
}

struct Worker {
    stop: Arc<StopSignal>,
    join: JoinHandle<()>,
}

/// WASAPI 录音器（单声道 int16，设备原生采样率）。
pub struct Recorder {
    /// 采集端点列表内序号；`None` = 自动挑选（口径见 `device` 模块）。
    device: Option<usize>,
    shared: Arc<Shared>,
    worker: Option<Worker>,
    native_rate: u32,
    start_at: Option<Instant>,
}

impl Recorder {
    /// 电平窗口的默认帧数（也是底噪窗口帧数）。
    pub const DEFAULT_LEVEL_WINDOW: usize = 48;

    /// 造一个录音器。
    ///
    /// `device`：采集端点列表内序号，`None` = 自动挑选。
    /// `level_window`：电平窗口帧数（传 0 用默认 48；同时也是底噪估计的窗口帧数）。
    pub fn new(device: Option<usize>, level_window: usize) -> Self {
        let level_window = if level_window == 0 { Self::DEFAULT_LEVEL_WINDOW } else { level_window };
        Self {
            device,
            shared: Arc::new(Shared::new(level_window)),
            worker: None,
            native_rate: 0,
            start_at: None,
        }
    }

    /// 本轮是否正在录音。
    pub fn is_recording(&self) -> bool {
        self.worker.is_some()
    }

    /// 收尾：通知 worker 停流并等它退出（drop 时也走这里）。
    fn shutdown(&mut self) {
        if let Some(worker) = self.worker.take() {
            worker.stop.notify();
            // worker 醒来后在自己的线程上 drop 流 —— 必须等它做完，
            // 否则设备端点还没还回去，下一轮 start() 会撞上"被占用"。
            let _ = worker.join.join();
        }
        self.start_at = None;
    }
}

/// worker 线程主体：拿设备锁 → 建流 → 报就绪 → 等停止 → 在本线程释放流。
fn worker_main(
    device: Option<usize>,
    shared: Arc<Shared>,
    ready: mpsc::Sender<Result<u32, String>>,
    stop: Arc<StopSignal>,
) {
    // 锁和"正在录音"标志都活到函数结束：无论成败都要还回去。
    let Some(token) = gate::try_acquire(Duration::from_secs(START_TIMEOUT_SECS)) else {
        let _ = ready.send(Err("音频设备被其它流占用(等了 10 秒)".to_string()));
        return;
    };
    gate::set_recording(true);

    match open_and_play(device, &shared) {
        Ok((stream, rate)) => {
            let _ = ready.send(Ok(rate));
            stop.wait();
            // 在创建它的线程上释放（cpal::Stream 不是 Send）
            drop(stream);
        }
        Err(err) => {
            let _ = ready.send(Err(err));
        }
    }

    gate::set_recording(false);
    drop(token);
}

fn open_and_play(device: Option<usize>, shared: &Arc<Shared>) -> Result<(cpal::Stream, u32), String> {
    let device = resolve_input_device(device)?;
    let supported = device
        .default_input_config()
        .map_err(|e| format!("取设备格式失败: {e}"))?;
    let rate = supported.sample_rate().0;

    shared
        .max_samples
        .store((MAX_RECORD_SECONDS * f64::from(rate)) as usize, Ordering::Relaxed);

    let sink = Arc::clone(shared);
    let stream = build_capture_stream(&device, &supported, move |block: &[i16]| {
        // 同一个 RMS 顺手喂给底噪估计器 —— 它和电平条看的是同一串帧，
        // 不该有第二份数据源。
        let rms = rms_of(block);
        sink.levels.push(rms);
        sink.noise.update(rms);
        sink.push_block(block);
    })?;

    stream.play().map_err(|e| format!("启动音频流失败: {e}"))?;
    Ok((stream, rate))
}

impl LevelSource for Recorder {
    /// 最近的音量电平序列（**线性 RMS**，0..1 量纲）。
    ///
    /// 映射到 0..1 的显示值在 `voice-mikon-core` 的 `LevelPump` 里做（`dbfs_to_unit` + 底噪门）。
    fn levels(&self) -> Vec<f64> {
        self.shared.levels.snapshot()
    }

    /// 环境底噪估计（线性 RMS）；样本不足是 `None`（不是 0）。
    fn noise_floor(&self) -> Option<f64> {
        self.shared.noise.floor()
    }

    /// 已录音时长（秒）；没在录音时是 0。
    fn elapsed(&self) -> f64 {
        self.start_at.map_or(0.0, |t| t.elapsed().as_secs_f64())
    }
}

impl RecorderTrait for Recorder {
    fn start(&mut self) -> Result<(), String> {
        if self.worker.is_some() {
            return Err("已经在录音".to_string());
        }

        self.shared.clear();

        let (ready_tx, ready_rx) = mpsc::channel();
        let stop = Arc::new(StopSignal::default());
        let stop_for_worker = Arc::clone(&stop);
        let shared = Arc::clone(&self.shared);
        let device = self.device;

        let join = std::thread::Builder::new()
            .name("voice-mikon-audio-capture".into())
            .spawn(move || worker_main(device, shared, ready_tx, stop_for_worker))
            .map_err(|e| format!("起采集线程失败: {e}"))?;

        match ready_rx.recv_timeout(Duration::from_secs(START_TIMEOUT_SECS)) {
            Ok(Ok(rate)) => {
                self.native_rate = rate;
                self.start_at = Some(Instant::now());
                self.worker = Some(Worker { stop, join });
                get_logger("audio.recorder").info(format!(
                    "录音中(设备 {},原生采样率 {rate} Hz)",
                    self.device.map_or_else(|| "自动".to_string(), |i| i.to_string())
                ));
                Ok(())
            }
            Ok(Err(err)) => {
                let _ = join.join();
                Err(err)
            }
            Err(_) => {
                // 线程还卡在打开设备上，不能 join（会一直等）——
                // 通知它收尾，让它自己看到 stop 后退出并还锁。
                stop.notify();
                Err(format!("打开音频流超时({START_TIMEOUT_SECS} 秒)"))
            }
        }
    }

    /// 停止录音并返回**设备原生采样率**的单声道 int16 音频。
    ///
    /// 这里**不做**重采样 —— 由识别引擎内部完成（理由见 crate 文档）。
    fn stop(&mut self) -> RecorderStopResult {
        self.shutdown();
        let samples = self.shared.take_all();
        RecorderStopResult { samples, sample_rate: self.native_rate }
    }

    /// 当前已录到的音频（原生采样率，int16 单声道）—— **不消费、不打断录音**。
    fn snapshot(&self) -> Vec<i16> {
        self.shared.snapshot()
    }

    /// 设备原生采样率（Hz）—— 停止后仍是最后一次的值。
    fn native_rate(&self) -> u32 {
        self.native_rate
    }
}

impl DrainableRecorder for Recorder {
    /// 取走"上次取走之后新录到的音频"（原生采样率，int16 单声道）。
    ///
    /// 给预览线程用：只需要增量，不必每次都把全部音频重新拼一遍。
    /// 与 `snapshot()` 的分工：snapshot 给全量且不消费，drain 给增量且推进游标。
    /// 两者都不打断录音 —— `stop()` 仍然拿到完整音频。
    fn drain_chunks(&mut self) -> Vec<i16> {
        self.shared.drain()
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        // 等价于 C# 的 Dispose：还在录就把流还回去
        self.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capture::BLOCK_SIZE;

    #[test]
    fn 没录音时电平与底噪都是空的() {
        let rec = Recorder::new(None, 0);
        assert!(rec.levels().is_empty());
        assert!(rec.noise_floor().is_none(), "样本不足必须是 None,不是 0");
        assert_eq!(rec.elapsed(), 0.0);
        assert_eq!(rec.native_rate(), 0);
        assert!(rec.snapshot().is_empty());
    }

    #[test]
    fn 缓存拼接与游标语义() {
        let shared = Shared::new(8);
        let a = vec![1i16; BLOCK_SIZE];
        let b = vec![2i16; BLOCK_SIZE];
        shared.push_block(&a);
        shared.push_block(&b);

        assert_eq!(shared.snapshot().len(), BLOCK_SIZE * 2, "snapshot 不消费");
        assert_eq!(shared.snapshot().len(), BLOCK_SIZE * 2);

        let first = shared.drain();
        assert_eq!(first.len(), BLOCK_SIZE * 2, "第一次 drain 拿到全部");
        assert!(first[..BLOCK_SIZE].iter().all(|&s| s == 1));
        assert!(first[BLOCK_SIZE..].iter().all(|&s| s == 2));

        assert!(shared.drain().is_empty(), "没有新增就该是空");

        shared.push_block(&a);
        let second = shared.drain();
        assert_eq!(second.len(), BLOCK_SIZE, "只给新增的那一块");
        assert_eq!(shared.snapshot().len(), BLOCK_SIZE * 3);

        let all = shared.take_all();
        assert_eq!(all.len(), BLOCK_SIZE * 3);
        assert!(shared.snapshot().is_empty(), "停后清空");
        assert!(shared.drain().is_empty());
    }

    #[test]
    fn 超过上限不再追加() {
        let shared = Shared::new(8);
        shared.max_samples.store(BLOCK_SIZE, Ordering::Relaxed);

        let block = vec![7i16; BLOCK_SIZE];
        shared.push_block(&block);
        shared.push_block(&block);

        assert_eq!(shared.snapshot().len(), BLOCK_SIZE, "超限的块不追加");
    }
}
