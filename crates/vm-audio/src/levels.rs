//! 电平与底噪：线性 RMS + 滑动窗口 p10。
//!
//! 翻译自 `VoiceMikonCSharp.Audio/NoiseFloor.cs`（`NoiseFloorTracker`）
//! 与 `DevicePicker.RmsOf`。

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use parking_lot::Mutex;

/// 音频的均方根电平（线性 RMS，0..1 量纲）。
///
/// 除以 32768 而不是 32767：满幅负样本 -32768 才能映射到 -1.0，
/// 与 Python / C# 版的 `rms_of` 同口径（满幅 = 1）。
pub fn rms_of(samples: &[i16]) -> f64 {
    if samples.is_empty() {
        return 0.0;
    }

    let mut sum = 0.0f64;
    for &s in samples {
        let v = f64::from(s) / 32768.0;
        sum += v * v;
    }

    (sum / samples.len() as f64).sqrt()
}

/// 定长电平环：实时回调只写原子槽，读侧无锁取快照。
///
/// 为什么不用 `Mutex<VecDeque<f64>>`：电平快照每 33ms 就要读一次，
/// 而回调跑在**实时音频线程**上 —— 读侧一旦持锁（拷贝 / 排序），回调就被卡住，
/// 代价是爆音。原子槽让回调永远不等任何人。
pub(crate) struct LevelRing {
    slots: Box<[AtomicU64]>,
    written: AtomicUsize,
}

impl LevelRing {
    pub(crate) fn new(len: usize) -> Self {
        let len = len.max(1);
        let slots = (0..len).map(|_| AtomicU64::new(0)).collect::<Vec<_>>();
        Self { slots: slots.into_boxed_slice(), written: AtomicUsize::new(0) }
    }

    /// 写一帧电平（回调侧）。`fetch_add` 是 wrapping 的，跑多久都不会溢出。
    pub(crate) fn push(&self, value: f64) {
        let idx = self.written.fetch_add(1, Ordering::Relaxed) % self.slots.len();
        self.slots[idx].store(value.to_bits(), Ordering::Relaxed);
    }

    /// 取最近的电平序列（读侧，旧的在前）。
    ///
    /// 并发下可能读到刚被覆盖的槽 —— 电平是统计量，下一帧就追回来了，
    /// 不值得为它上锁。
    pub(crate) fn snapshot(&self) -> Vec<f64> {
        let written = self.written.load(Ordering::Relaxed);
        let len = self.slots.len();
        let count = written.min(len);
        let start = written - count;

        (start..written)
            .map(|i| f64::from_bits(self.slots[i % len].load(Ordering::Relaxed)))
            .collect()
    }
}

/// 噪声底跟踪：用滑动窗口的低分位数估计环境底噪。
///
/// 翻译自 `VoiceMikonCSharp.Audio/NoiseFloor.cs`。
///
/// 为什么需要它：环境底噪是"测出来的"，不是"定出来的"。旧做法给三处
/// （电平显示门 / VAD 切句门 / 前端死区）各配一个按**某次录音**标定的绝对 RMS 常量，
/// 2026-10-29 按当时的 USB 麦标定（底噪 -63~-60 dBFS），换环境后底噪抬到
/// -52.6 dBFS，三处阈值同一天全部失效。固定值在环境面前活不过一次换麦 / 换房间。
///
/// 怎么做：滚动窗口收最近一串 RMS，取**低分位数 p10**。
/// * 为什么是 p10 而不是 min：min 会被偶发脉冲压低（一次 USB 咔哒的静音帧把估计
///   拖得过低，门就漏底噪）；p10 意味着"窗口里最安静的那 10% 帧"，对孤立脉冲免疫。
/// * 样本不足（`min_samples` 之前）返回 `None`：语义是"还不知道环境有多吵"，
///   而不是"环境很安静"。冷启动那不到一秒宁可把底噪包进句子。
///
/// 这个类型是**纯估计**，不含任何门系数：开门 / 关门用几倍底噪，是消费者
/// （显示 / 切句）各自的策略，不在这里定。
pub struct NoiseFloorTracker {
    samples: Mutex<VecDeque<f64>>,
    max_len: usize,
    min_samples: usize,
}

impl NoiseFloorTracker {
    /// 造一个跟踪器。
    ///
    /// `window`：窗口按**帧数**算 —— 调用方自己换算（1024 样本的块 @48 kHz
    /// 约 21ms，48 帧约 1 秒）。`min_samples`：攒够这么多帧才开始给估计。
    pub fn new(window: usize, min_samples: usize) -> Self {
        let max_len = window.max(2);
        let min_samples = min_samples.max(1).min(max_len);
        Self {
            samples: Mutex::new(VecDeque::with_capacity(max_len)),
            max_len,
            min_samples,
        }
    }

    /// 喂一帧 RMS。只收有限值 —— NaN / inf 会把分位数毒死。
    ///
    /// 窗口满了之后是循环复用已有容量，所以实时线程上不会反复分配。
    pub fn update(&self, rms: f64) {
        if !rms.is_finite() {
            return;
        }

        let mut samples = self.samples.lock();
        samples.push_back(rms);
        while samples.len() > self.max_len {
            samples.pop_front();
        }
    }

    /// 当前底噪估计；样本不足返回 `None`（**不是 0**）。
    pub fn floor(&self) -> Option<f64> {
        let snapshot: Vec<f64> = {
            let samples = self.samples.lock();
            if samples.len() < self.min_samples {
                return None;
            }
            samples.iter().copied().collect()
        };

        Some(percentile(&snapshot, 10.0))
    }
}

/// 线性插值分位数（与 numpy.percentile 的默认 linear 模式一致）。
fn percentile(values: &[f64], percentile: f64) -> f64 {
    if values.is_empty() {
        return 0.0;
    }

    let mut sorted = values.to_vec();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));

    if sorted.len() == 1 {
        return sorted[0];
    }

    let pos = (percentile / 100.0) * (sorted.len() - 1) as f64;
    let lower = pos.floor() as usize;
    let upper = pos.ceil() as usize;

    if lower == upper {
        return sorted[lower];
    }

    let frac = pos - lower as f64;
    sorted[lower] + (sorted[upper] - sorted[lower]) * frac
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 满幅正弦的rms符合预期() {
        // 幅度 16000 的满周期正弦：RMS = 16000/32768 × 0.707 ≈ 0.345
        let n = 16_000;
        let samples: Vec<i16> = (0..n)
            .map(|i| (16000.0 * (2.0 * std::f64::consts::PI * i as f64 / n as f64).sin()) as i16)
            .collect();
        let rms = rms_of(&samples);
        assert!((rms - 0.345).abs() < 0.01, "rms={rms}");
    }

    #[test]
    fn 空音频的rms是0() {
        assert_eq!(rms_of(&[]), 0.0);
    }

    #[test]
    fn 样本不足时返回none() {
        let tracker = NoiseFloorTracker::new(150, 50);
        assert!(tracker.floor().is_none());

        for _ in 0..49 {
            tracker.update(0.01);
        }
        assert!(tracker.floor().is_none(), "49 < 50，不该给估计");
    }

    #[test]
    fn 攒够样本后返回p10估计() {
        let tracker = NoiseFloorTracker::new(150, 50);

        // 稳定底噪 0.01 + 少量高电平帧（模拟说话）
        for i in 0..100 {
            tracker.update(if i % 20 == 0 { 0.5 } else { 0.01 });
        }

        let floor = tracker.floor().expect("攒够样本就该有估计");
        // p10 落在底噪附近（不是被偶发脉冲拉低，也不是被拉高）
        assert!((0.009..=0.011).contains(&floor), "floor={floor}");
    }

    #[test]
    fn 非有限值被忽略不会毒死估计() {
        let tracker = NoiseFloorTracker::new(10, 5);

        tracker.update(f64::NAN);
        tracker.update(f64::INFINITY);
        for _ in 0..5 {
            tracker.update(0.02);
        }

        let floor = tracker.floor().expect("NaN/inf 不该占样本数");
        assert!((0.019..=0.021).contains(&floor), "floor={floor}");
    }

    #[test]
    fn 窗口只保留最近的样本() {
        // window=10：喂 100 个 0.01 再喂 10 个 0.5，估计应该跟着抬上去
        let tracker = NoiseFloorTracker::new(10, 10);

        for _ in 0..100 {
            tracker.update(0.01);
        }
        let floor = tracker.floor().unwrap();
        assert!((0.009..=0.011).contains(&floor), "floor={floor}");

        for _ in 0..10 {
            tracker.update(0.5);
        }
        let floor = tracker.floor().unwrap();
        assert!((0.49..=0.51).contains(&floor), "floor={floor}");
    }

    #[test]
    fn 电平环只留最近的几帧() {
        let ring = LevelRing::new(4);
        for v in 1..=6 {
            ring.push(v as f64);
        }
        // 6 帧进 4 个槽：留下的是最近的 4 帧，旧的在前
        assert_eq!(ring.snapshot(), vec![3.0, 4.0, 5.0, 6.0]);
    }

    #[test]
    fn 电平环没写满时不给多余的零() {
        let ring = LevelRing::new(8);
        ring.push(0.25);
        ring.push(0.5);
        assert_eq!(ring.snapshot(), vec![0.25, 0.5]);
    }
}
