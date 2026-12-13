//! 能量域判定：底噪估计 + 滞回双门。
//!
//! 翻译自 `VoiceMikonCSharp.Engines/Vad/VoiceDetector.cs` 的 `EnergyVadDetector`。
//!
//! 这是**旧实现，原样保留** —— 阈值、滞回方向、底噪口径一个都没改。
//! 它现在的身份是 **Silero 不可用时的降级路径**
//! （模型加载失败 / 采样率不支持 / ONNX Runtime 动态库没装）。

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicU64, Ordering};

use voice_mikon_utils::get_logger;

use super::{frame_rms, panic_message, NoiseFloorFn, VadError, VoiceDetector};

/// 底噪供数 panic 的累计次数（限流用）。
///
/// 底噪是**每帧**问一次（20ms 一帧）：一旦供数口炸了就是每帧都炸，全记会把日志刷满。
static FLOOR_PANIC_COUNT: AtomicU64 = AtomicU64::new(0);

/// 首次之后每隔多少次再记一条汇总。
const FLOOR_PANIC_REPORT_INTERVAL: u64 = 500;

/// 开门：超过底噪 2.5 倍才算"说话了"。
pub const GATE_OPEN_FACTOR: f64 = 2.5;

/// 关门：低于底噪 1.5 倍才算"停了"。
pub const GATE_CLOSE_FACTOR: f64 = 1.5;

/// 估计不可用时的兜底门（≈ -80 dBFS）。
pub const GATE_MIN: f64 = 1e-4;

/// 分析帧长（毫秒）：断句必须在**固定粒度**上判断。
///
/// 不这样的话，识别期间攒下的一大块音频会被当成一整段，
/// 里面的句边界就全丢了。
pub const FRAME_MS: f64 = 20.0;

/// 能量域判定器。
///
/// **开关门限为什么要不一样（滞后）**：门限附近若只有一个门，RMS 在门附近抖一下，
/// "有声/静音"就翻转一次，silence_run 反复清零，一句话永远攒不出 0.3s 的连续静音
/// —— 该切的时候切不出来。开门严（2.5×）、关门松（1.5×），中间留一条滞回带，状态才稳。
pub struct EnergyVadDetector {
    noise_floor: Option<NoiseFloorFn>,
    frame_samples: usize,
    in_speech: bool,
}

impl EnergyVadDetector {
    /// `sample_rate`：音频采样率；`frame_ms`：判定帧长（毫秒）。
    pub fn new(sample_rate: u32, noise_floor: Option<NoiseFloorFn>, frame_ms: f64) -> Self {
        Self {
            noise_floor,
            // 至少 1 样本：帧长算成 0 的话切帧循环会原地打转。
            frame_samples: ((frame_ms * sample_rate as f64 / 1000.0) as usize).max(1),
            in_speech: false,
        }
    }

    /// 当前（开门, 关门）门限。估计没收敛就双双退到兜底门。
    fn gates(&self) -> (f64, f64) {
        match self.current_floor() {
            Some(floor) if floor > 0.0 => (
                GATE_MIN.max(floor * GATE_OPEN_FACTOR),
                GATE_MIN.max(floor * GATE_CLOSE_FACTOR),
            ),
            // 冷启动头一秒估计还没收敛：门退到 GATE_MIN —— 宁可把底噪包进句子
            // （识别不在乎句首尾一点底噪），也不能把轻声开头判成静音
            // （旧注释的教训：0.01 的门曾把 94% 的语音帧判成静音，句子碎成渣）。
            _ => (GATE_MIN, GATE_MIN),
        }
    }

    /// 问一次底噪；供数口没给、给了非正数、或者**自己 panic 了**，都当"没收敛"。
    ///
    /// panic 也要兜住：底噪那条链路上挂的是录音器的锁，出了岔子不该把判定层带崩。
    fn current_floor(&self) -> Option<f64> {
        let source = self.noise_floor.as_ref()?;
        match catch_unwind(AssertUnwindSafe(|| source())) {
            Ok(floor) => floor,
            Err(payload) => {
                // panic 之后门限会退到兜底值，判定可能整轮失灵（预览一直不出字），
                // 必须留痕；但这是每帧调用，只记第一次，之后按累计次数汇总。
                let count = FLOOR_PANIC_COUNT.fetch_add(1, Ordering::Relaxed) + 1;
                if count == 1 {
                    get_logger("asr.vad").error(format!(
                        "底噪供数 panic，判定门限已退到兜底值: {}",
                        panic_message(payload)
                    ));
                } else if count % FLOOR_PANIC_REPORT_INTERVAL == 0 {
                    get_logger("asr.vad").error(format!("底噪供数仍在 panic（累计 {count} 次）"));
                }
                None
            }
        }
    }
}

impl VoiceDetector for EnergyVadDetector {
    fn frame_samples(&self) -> usize {
        self.frame_samples
    }

    fn reset(&mut self) {
        self.in_speech = false;
    }

    /// 判定用**滞后双门**：
    ///
    /// * 不在说话态：frame_rms 越过开门门（2.5×底噪）才进说话态；
    /// * 说话态中：frame_rms 跌破关门门（1.5×底噪）才算停。
    fn is_speech(&mut self, frame: &[i16]) -> Result<bool, VadError> {
        let level = frame_rms(frame);
        let (gate_open, gate_close) = self.gates();

        if self.in_speech {
            if level < gate_close {
                self.in_speech = false;
            }
        } else if level > gate_open {
            self.in_speech = true;
        }

        Ok(self.in_speech)
    }

    fn in_speech(&self) -> bool {
        self.in_speech
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    const RATE: u32 = 16000;

    /// 造一帧恒定幅度为 rms 的样本（RMS 就是这个值）。
    fn frame_with_rms(rms: f64) -> Vec<i16> {
        let value = (rms * 32768.0).round() as i16;
        vec![value; 320]
    }

    fn fixed(floor: f64) -> Option<NoiseFloorFn> {
        Some(Arc::new(move || Some(floor)))
    }

    #[test]
    fn 帧长是_20ms() {
        let detector = EnergyVadDetector::new(RATE, None, FRAME_MS);
        assert_eq!(detector.frame_samples(), 320);
        assert!(!detector.requires_exact_frames());
    }

    #[test]
    fn 低于开门门限_不算说话() {
        let mut detector = EnergyVadDetector::new(RATE, fixed(0.01), FRAME_MS);
        // 开门门 = 0.01 × 2.5 = 0.025
        assert!(!detector.is_speech(&frame_with_rms(0.02)).unwrap());
    }

    #[test]
    fn 超过开门门限_算说话() {
        let mut detector = EnergyVadDetector::new(RATE, fixed(0.01), FRAME_MS);
        assert!(detector.is_speech(&frame_with_rms(0.03)).unwrap());
    }

    #[test]
    fn 滞回_中间带保持说话状态() {
        let mut detector = EnergyVadDetector::new(RATE, fixed(0.01), FRAME_MS);
        assert!(detector.is_speech(&frame_with_rms(0.03)).unwrap()); // 进说话态
        // 关门门 = 0.01 × 1.5 = 0.015；0.02 在滞回带里 → 保持说话
        assert!(detector.is_speech(&frame_with_rms(0.02)).unwrap());
    }

    #[test]
    fn 滞回_中间带保持静音状态() {
        let mut detector = EnergyVadDetector::new(RATE, fixed(0.01), FRAME_MS);
        assert!(!detector.is_speech(&frame_with_rms(0.02)).unwrap());
        assert!(!detector.is_speech(&frame_with_rms(0.02)).unwrap());
    }

    #[test]
    fn 跌破关门门限_停止说话() {
        let mut detector = EnergyVadDetector::new(RATE, fixed(0.01), FRAME_MS);
        assert!(detector.is_speech(&frame_with_rms(0.03)).unwrap());
        assert!(!detector.is_speech(&frame_with_rms(0.01)).unwrap()); // < 关门门 0.015
    }

    #[test]
    fn 底噪未收敛时退到兜底门() {
        let mut detector = EnergyVadDetector::new(RATE, Some(Arc::new(|| None)), FRAME_MS);
        // 兜底门 1e-4：极小的声音也算说话（宁可把底噪包进句子）
        assert!(detector.is_speech(&frame_with_rms(0.001)).unwrap());
    }

    #[test]
    fn 底噪回调抛异常时也退到兜底门() {
        let mut detector =
            EnergyVadDetector::new(RATE, Some(Arc::new(|| panic!("boom"))), FRAME_MS);
        assert!(detector.is_speech(&frame_with_rms(0.001)).unwrap());
    }

    #[test]
    fn reset_清掉滞回状态() {
        let mut detector = EnergyVadDetector::new(RATE, fixed(0.01), FRAME_MS);
        assert!(detector.is_speech(&frame_with_rms(0.03)).unwrap());
        assert!(detector.in_speech());

        detector.reset();

        assert!(!detector.in_speech());
    }
}