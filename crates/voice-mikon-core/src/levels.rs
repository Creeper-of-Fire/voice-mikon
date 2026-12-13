//! 电平映射（dBFS → 0..1）与 30fps 电平推送。
//!
//! 翻译自 `VoiceMikonCSharp.Core/Levels/LevelPump.cs`。
//!
//! 规则不许改（实测教训）：
//! * 推给前端的必须是 **`dbfs_to_unit`** 的输出（对数映射 + 底噪门），不是线性 RMS；
//! * **绝不能**按窗口内最大值归一化 —— 归一化之后电平条永远是满的，用户就没法
//!   从条的高低看出"我说话声音大不大"，那条条就只剩装饰作用。
//!
//! 关于"底噪门"：门限不是常数，而是**底噪估计 × 系数**（`LEVEL_GATE_FACTOR`）。
//! 固定门限是按"某次录音"标定的，环境一变就被整个穿过（2026-11 实测：换环境后
//! 底噪抬高 9 dB，固定门被穿过，安静时电平条 65% 满格）。门随底噪走才是对的。

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use parking_lot::Mutex;

use voice_mikon_utils::get_logger;

use crate::notify::panic_text;
use crate::traits::LevelSource;

/// 电平映射区间：dBFS → 0..1。
pub const DB_FLOOR: f64 = -70.0;
pub const DB_CEIL: f64 = 0.0;

/// 显示门的动态门限 = `max(LEVEL_GATE_MIN, 底噪估计 × LEVEL_GATE_FACTOR)`。
///
/// 系数 1.5：比底噪高 50% 以内都算底噪（门限附近的过渡帧不闪）。
/// 绝对下限 1e-5 只是兜底：防止"底噪估计接近 0"（近哑设备）时门坍缩成 0，
/// 让任何数值都算"有声"。真正的静音判零由 `dbfs_to_unit` 自带的 `rms<=1e-6` 承担，
/// 两层各管各的。
pub const LEVEL_GATE_FACTOR: f64 = 1.5;
pub const LEVEL_GATE_MIN: f64 = 1e-5;

/// 电平推送频率：30fps（前端电平条按这个节奏画）。
pub const PUSH_INTERVAL: f64 = 1.0 / 30.0;

/// 一帧电平（已映射到 0..1）+ 计时。
#[derive(Clone, Debug)]
pub struct LevelFrame {
    pub levels: Vec<f64>,
    pub elapsed: f64,
}

/// 把线性 RMS 映射到 0..1（对数域）。
///
/// `DB_FLOOR` dBFS 映射到 0，0 dBFS 映射到 1，中间线性插值。
/// 对数域而不是线性域，是因为人耳对 loudness 的感知接近对数，线性映射会让
/// 正常说话的音量全部挤在 0.05 以下。
///
/// `floor_rms` 是**噪声门**：低于它的直接判 0。门限不是常数 ——
/// 由调用方用噪声底估计动态算（见 [`level_gate`]）。
pub fn dbfs_to_unit(rms: f64, floor_rms: f64) -> f64 {
    if rms <= floor_rms || rms <= 1e-6 {
        return 0.0;
    }

    let db = 20.0 * rms.log10();
    if db <= DB_FLOOR {
        return 0.0;
    }
    if db >= DB_CEIL {
        return 1.0;
    }

    (db - DB_FLOOR) / (DB_CEIL - DB_FLOOR)
}

/// 按底噪估计算出显示门限。
///
/// `floor_rms` 是录音器 `noise_floor()` 的读数（线性 RMS）；**样本不足时它是
/// `None`**（底噪估计还没收敛），这时退回绝对下限 `LEVEL_GATE_MIN` ——
/// 宁可让头几帧底噪照常显示，也不能把轻声开头错杀成 0。
pub fn level_gate(floor_rms: Option<f64>) -> f64 {
    match floor_rms {
        None => LEVEL_GATE_MIN,
        Some(f) => LEVEL_GATE_MIN.max(f * LEVEL_GATE_FACTOR),
    }
}

type LevelCallback = Box<dyn Fn(&LevelFrame) + Send + Sync>;

/// 30fps 电平泵。
///
/// 每轮录音由控制器**现造**（数据源是那一轮的录音器）；UI 不订阅某个 pump 实例，
/// 而是订阅控制器的转发入口。
pub struct LevelPump {
    source: Arc<Mutex<Option<Box<dyn LevelSource>>>>,
    listeners: Arc<Mutex<Vec<LevelCallback>>>,
    stop: Arc<AtomicBool>,
    thread: Arc<Mutex<Option<std::thread::JoinHandle<()>>>>,
}

impl Default for LevelPump {
    fn default() -> Self {
        Self::new()
    }
}

impl LevelPump {
    /// 电平泵（无数据源时只提供静态映射函数）。
    pub fn new() -> Self {
        Self {
            source: Arc::new(Mutex::new(None)),
            listeners: Arc::new(Mutex::new(Vec::new())),
            stop: Arc::new(AtomicBool::new(false)),
            thread: Arc::new(Mutex::new(None)),
        }
    }

    /// 换上本轮的数据源（录音器）。
    pub fn set_source(&self, source: Box<dyn LevelSource>) {
        *self.source.lock() = Some(source);
    }

    /// 订阅电平（录音期间 30fps 推一次）。
    pub fn subscribe<F>(&self, callback: F)
    where
        F: Fn(&LevelFrame) + Send + Sync + 'static,
    {
        self.listeners.lock().push(Box::new(callback));
    }

    /// 启动电平泵（幂等）。
    pub fn start(&self) {
        let mut guard = self.thread.lock();
        if guard.is_some() {
            return;
        }

        self.stop.store(false, Ordering::SeqCst);

        let source = Arc::clone(&self.source);
        let listeners = Arc::clone(&self.listeners);
        let stop = Arc::clone(&self.stop);

        let handle = std::thread::Builder::new()
            .name("core-levels".into())
            .spawn(move || {
                let interval = Duration::from_secs_f64(PUSH_INTERVAL);
                let mut next = Instant::now();

                while !stop.load(Ordering::SeqCst) {
                    if let Some(frame) = map_frame(&source) {
                        publish(&listeners, &frame);
                    }

                    // 按**固定节拍**推进（deadline 补偿），而不是"睡 interval 再来"：
                    // 后者会把每次采集的耗时累加进去，节奏会越走越慢。
                    next += interval;
                    let now = Instant::now();
                    if next > now {
                        std::thread::sleep(next - now);
                    } else {
                        // 落后太多（机器卡了）就重新对齐，不要疯狂补帧
                        next = now;
                    }
                }
            });

        if let Ok(h) = handle {
            *guard = Some(h);
        }
    }

    /// 停止电平泵（幂等）。
    pub fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
        let thread_handle = self.thread.lock().take();
        if let Some(thread_handle) = thread_handle {
            // join 失败 = 泵线程自己 panic 过：电平推送从那一刻起就是哑的，
            // 界面电平条会一直冻在旧值上，必须留痕。
            if thread_handle.join().is_err() {
                get_logger("core.levels").warning(
                    "电平泵线程异常结束（join 失败），电平推送可能已经停摆",
                );
            }
        }
    }
}

impl Drop for LevelPump {
    fn drop(&mut self) {
        self.stop();
    }
}

/// 采一次电平并映射到 0..1（门限随底噪走）。
fn map_frame(source: &Arc<Mutex<Option<Box<dyn LevelSource>>>>) -> Option<LevelFrame> {
    let guard = source.lock();
    let src = guard.as_ref()?;

    let raw = src.levels();
    if raw.is_empty() {
        return None;
    }

    let gate = level_gate(src.noise_floor());
    let mapped = raw.into_iter().map(|v| dbfs_to_unit(v, gate)).collect();

    Some(LevelFrame { levels: mapped, elapsed: src.elapsed() })
}

/// 电平订阅者 panic 的累计次数（限流用）。
///
/// 电平是 30fps 推的：订阅者一旦炸了就是**每帧**炸一次，全记会把日志刷满，
/// 反而把真正的那一条淹掉。
static LISTENER_PANIC_COUNT: AtomicU64 = AtomicU64::new(0);

/// 首次之后每隔多少次再记一条汇总（30fps 下约 20 秒一条）。
const LISTENER_PANIC_REPORT_INTERVAL: u64 = 600;

/// 推给订阅者（一个炸了不影响其它）。
fn publish(listeners: &Arc<Mutex<Vec<LevelCallback>>>, frame: &LevelFrame) {
    let targets = listeners.lock();
    for callback in targets.iter() {
        // 一个订阅者 panic 不该带垮泵，但也不能静默：订阅者哑掉之后界面电平条就冻住了，
        // 日志里必须看得出"是谁哑的、说了什么"。
        if let Err(payload) =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| callback(frame)))
        {
            let count = LISTENER_PANIC_COUNT.fetch_add(1, Ordering::Relaxed) + 1;
            if count == 1 {
                get_logger("core.levels").error(format!(
                    "电平订阅者 panic，已拦下: {}",
                    panic_text(payload)
                ));
            } else if count % LISTENER_PANIC_REPORT_INTERVAL == 0 {
                get_logger("core.levels").error(format!(
                    "电平订阅者仍在 panic（累计 {count} 次）"
                ));
            }
        }
    }
}
