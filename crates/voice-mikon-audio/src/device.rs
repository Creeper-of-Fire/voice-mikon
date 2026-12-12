//! 音频设备枚举、实测与自动选择。
//!
//! 翻译自 `VoiceMikonCSharp.Audio/DevicePicker.cs`。
//!
//! ⚠ **序号口径与 Python 版不同**：Python 记的是 PortAudio 的**全局设备索引**
//! （输出设备也占号），这里记的是**采集端点列表内**的序号。
//! 后果：从 Python 版拷过来的 `input_device` 数值**不能直接沿用**，
//! 首次要重选一次设备或留 `null`（= 自动挑选）。
//! 硬凑一张 PortAudio → WASAPI 的映射表反而更不可靠：枚举顺序本身就不保证稳定。

use std::sync::Arc;
use std::time::Duration;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use parking_lot::Mutex;

use voice_mikon_core::traits::MicProbe;
use voice_mikon_utils::get_logger;

use crate::capture::build_capture_stream;
use crate::gate;
use crate::levels::rms_of;

/// 实测时长（秒）。
pub const PROBE_DURATION: f64 = 2.0;

/// 采集速度正常的判定阈值（实测 2 秒，得到 >= 1.2 秒算正常）。
pub const PROBE_OK_RATIO: f64 = 0.6;

// 明显是虚拟 / 回环设备，除非没有别的选择否则跳过。
// "wave" 这条特别宽（会误伤带 wave 字样的真设备），但它挡掉的是
// "Primary Sound Capture Driver" / "立体声混音" 这类回环端点 —— 留着。
const VIRTUAL_HINTS: [&str; 12] = [
    "声音映射器",
    "sound mapper",
    "streaming",
    "virtual",
    "虚拟",
    "回环",
    "loopback",
    "cable output",
    "primary sound capture",
    "立体声混音",
    "stereo mix",
    "wave",
];

/// 一个输入设备。
#[derive(Clone, Debug)]
pub struct InputDevice {
    /// **采集端点列表内**的序号（口径见模块文档）。
    pub index: usize,
    pub name: String,
    pub max_channels: u16,
    /// 设备原生（共享模式）采样率。
    pub default_rate: u32,
    pub is_virtual: bool,
}

impl InputDevice {
    /// 展示用文字（对齐 Python / C# 的 display）。
    pub fn display(&self) -> String {
        format!("[{}] {}", self.index, self.name)
    }
}

/// 一次设备实测的结果。
#[derive(Clone, Copy, Debug)]
pub struct DeviceProbe {
    /// 原生采样率。
    pub rate: u32,
    /// 实际采到的时长（秒）—— 采不到数据时是 0。
    pub duration: f64,
    /// 采到的音频的 RMS —— 判断"有没有真的采到声音"的关键指标。
    pub rms: f64,
}

/// 设备挑选的结果（设备号 + 说明文字）。
#[derive(Clone, Debug)]
pub struct DeviceChoice {
    /// `None` = 自动挑选（实际上意味着"没有可用麦克风"）。
    pub index: Option<i32>,
    pub description: String,
}

fn input_devices() -> Result<Vec<cpal::Device>, String> {
    cpal::default_host()
        .input_devices()
        .map(|devices| devices.collect())
        .map_err(|e| format!("枚举音频设备失败: {e}"))
}

/// 列出所有可用的输入设备（序号 = 采集端点列表内序号）。
pub fn list_inputs() -> Vec<InputDevice> {
    let devices = match input_devices() {
        Ok(d) => d,
        Err(err) => {
            get_logger("audio.devices").error(err);
            return Vec::new();
        }
    };

    devices
        .into_iter()
        .enumerate()
        .map(|(index, device)| {
            let name = device.name().unwrap_or_else(|_| "未知设备".to_string());
            // 共享模式下没有"选采样率"这回事：流格式由系统的共享格式决定，
            // default_input_config 给的就是设备当前的原生率（通常 48 kHz）。
            let config = device.default_input_config().ok();
            InputDevice {
                index,
                is_virtual: is_virtual(&name),
                name,
                max_channels: config.as_ref().map_or(1, |c| c.channels()),
                default_rate: config.as_ref().map_or(48_000, |c| c.sample_rate().0),
            }
        })
        .collect()
}

/// 名字里带虚拟 / 回环特征的设备？
pub fn is_virtual(name: &str) -> bool {
    let low = name.to_lowercase();
    VIRTUAL_HINTS.iter().any(|hint| low.contains(hint))
}

/// 取设备的**原生采样率**（共享模式的流格式）。
pub fn supported_rate(index: usize) -> u32 {
    input_devices()
        .ok()
        .and_then(|devices| devices.into_iter().nth(index))
        .and_then(|device| device.default_input_config().ok())
        .map_or(48_000, |c| c.sample_rate().0)
}

/// 按"采集端点列表内序号"取设备。
///
/// `None` = 自动挑选：第一个非虚拟设备；全是虚拟设备就退而求其次用第一个
/// （与 C# 的 `Recorder.ResolveDevice` 一致）。
pub(crate) fn resolve_input_device(index: Option<usize>) -> Result<cpal::Device, String> {
    let devices = input_devices()?;

    if let Some(index) = index {
        return devices
            .into_iter()
            .nth(index)
            .ok_or_else(|| format!("找不到输入设备 [{index}]"));
    }

    let mut fallback: Option<cpal::Device> = None;
    for device in devices {
        let name = device.name().unwrap_or_default();
        if !is_virtual(&name) {
            return Ok(device);
        }
        if fallback.is_none() {
            fallback = Some(device);
        }
    }

    fallback.ok_or_else(|| "找不到可用的输入设备".to_string())
}

/// 实测设备：原生采样率、实际采集时长、rms。
///
/// ⚠ **不能放在热键路径上**：它要占着设备 2 秒，会把用户说话的开头吃掉。
pub fn probe(index: usize, duration: f64) -> DeviceProbe {
    // 录音进行中 → 后台探测主动让路（不抢音频端点）
    if gate::is_recording() {
        return DeviceProbe { rate: 0, duration: 0.0, rms: 0.0 };
    }

    let Ok(devices) = input_devices() else {
        return DeviceProbe { rate: 0, duration: 0.0, rms: 0.0 };
    };
    let Some(device) = devices.into_iter().nth(index) else {
        return DeviceProbe { rate: 0, duration: 0.0, rms: 0.0 };
    };

    let rate = device
        .default_input_config()
        .map(|c| c.sample_rate().0)
        .unwrap_or(48_000);

    // 探测流与录音流互斥：同一端点同时被两个流占着，其中一方只拿到部分数据。
    let Some(_token) = gate::try_acquire(Duration::from_secs(2)) else {
        return DeviceProbe { rate, duration: 0.0, rms: 0.0 };
    };

    match capture_for(&device, duration) {
        Ok((samples, rate)) => {
            let duration = samples.len() as f64 / f64::from(rate.max(1));
            DeviceProbe { rate, duration, rms: rms_of(&samples) }
        }
        Err(err) => {
            get_logger("audio.devices").debug(format!("探测设备 {index} 失败: {err}"));
            DeviceProbe { rate, duration: 0.0, rms: 0.0 }
        }
    }
}

/// 在**当前线程**建流、采 `duration` 秒、释放流（探测用）。
fn capture_for(device: &cpal::Device, duration: f64) -> Result<(Vec<i16>, u32), String> {
    let supported = device
        .default_input_config()
        .map_err(|e| format!("取设备格式失败: {e}"))?;
    let rate = supported.sample_rate().0;

    let collected = Arc::new(Mutex::new(Vec::<i16>::new()));
    let sink = Arc::clone(&collected);
    let stream = build_capture_stream(device, &supported, move |block: &[i16]| {
        sink.lock().extend_from_slice(block);
    })?;

    stream.play().map_err(|e| format!("启动音频流失败: {e}"))?;
    std::thread::sleep(Duration::from_secs_f64(duration));
    // 在创建它的线程上释放
    drop(stream);

    let samples = std::mem::take(&mut *collected.lock());
    Ok((samples, rate))
}

/// 挑选一个可用的输入设备。
///
/// 优先级：显式指定 → 名称关键词匹配（且实测能采到数据）→ 所有非虚拟设备里实测最好的。
///
/// 为什么要实测而不是看名字：蓝牙耳机在 WASAPI 共享模式下会被 Steam / 网易云等程序
/// 占住音频端点。设备声称支持某个采样率，实际打开后却只拿到零星数据 ——
/// 表现为「录音被截断」或「完全采不到声音」。所以逐个候选实测，选采集速度正常的那个；
/// 都不正常就退而求其次。
pub fn choose_device(explicit: Option<i32>, name_hints: &[String]) -> DeviceChoice {
    let devices = list_inputs();
    if devices.is_empty() {
        return DeviceChoice { index: None, description: "没有找到任何输入设备".to_string() };
    }

    if let Some(explicit) = explicit {
        if let Some(device) = devices.iter().find(|d| d.index as i32 == explicit) {
            return DeviceChoice {
                index: Some(explicit),
                description: format!("使用指定设备 {}", device.display()),
            };
        }
        get_logger("audio.devices").warning(format!("指定的设备 [{explicit}] 不存在,改为自动选择"));
    }

    // 名称关键词（如 ["USB"]）
    for hint in name_hints {
        let hint = hint.to_lowercase();
        for device in &devices {
            if !device.name.to_lowercase().contains(&hint) {
                continue;
            }

            let result = probe(device.index, PROBE_DURATION);
            if result.duration >= PROBE_DURATION * PROBE_OK_RATIO {
                return DeviceChoice {
                    index: Some(device.index as i32),
                    description: format!(
                        "按名称匹配 {}(原生 {} Hz)",
                        device.display(),
                        result.rate
                    ),
                };
            }

            get_logger("audio.devices").info(format!(
                "名称匹配 {} 但采集不到数据(可能被其它程序占用),继续找",
                device.display()
            ));
        }
    }

    // 全量实测
    let mut good: Vec<(DeviceProbe, &InputDevice)> = Vec::new();
    let mut fallback: Vec<(DeviceProbe, &InputDevice)> = Vec::new();

    for device in devices.iter().filter(|d| !d.is_virtual) {
        let result = probe(device.index, PROBE_DURATION);
        if result.duration >= PROBE_DURATION * PROBE_OK_RATIO {
            good.push((result, device));
        } else if result.duration > 0.0 {
            fallback.push((result, device));
        }
    }

    // 信号强的优先
    let by_rms_desc = |a: &(DeviceProbe, &InputDevice), b: &(DeviceProbe, &InputDevice)| {
        b.0.rms.partial_cmp(&a.0.rms).unwrap_or(std::cmp::Ordering::Equal)
    };

    if !good.is_empty() {
        good.sort_by(by_rms_desc);
        let (result, device) = good[0];
        return DeviceChoice {
            index: Some(device.index as i32),
            description: format!(
                "自动选择 {}(原生 {} Hz, rms={:.4})",
                device.display(),
                result.rate,
                result.rms
            ),
        };
    }

    if !fallback.is_empty() {
        fallback.sort_by(by_rms_desc);
        let (result, device) = fallback[0];
        return DeviceChoice {
            index: Some(device.index as i32),
            description: format!(
                "仅 {} 有信号但采集偏慢({:.1}s/{:.0}s),可能有其它程序占用音频设备",
                device.display(),
                result.duration,
                PROBE_DURATION
            ),
        };
    }

    DeviceChoice { index: None, description: "找不到可用麦克风".to_string() }
}

/// `MicProbe` 的实现：按配置里的显式设备 / 名称关键词挑一个麦克风。
///
/// ⚠ `probe()` 是**同步阻塞**的（每个候选要实测 2 秒），
/// 装配层必须在后台线程上调，不能放在热键路径上。
pub struct CpalMicProbe {
    explicit: Option<i32>,
    hints: Vec<String>,
}

impl CpalMicProbe {
    pub fn new(explicit: Option<i32>, hints: Vec<String>) -> Self {
        Self { explicit, hints }
    }
}

impl MicProbe for CpalMicProbe {
    fn probe(&self) -> Result<(Option<i32>, String), String> {
        let choice = choose_device(self.explicit, &self.hints);
        match choice.index {
            // 挑到了：序号 + 说明文字
            Some(index) => Ok((Some(index), choice.description)),
            // 没挑到 = 没有可用麦克风。这是**明确失败**，不返回 `Ok((None, ..))` ——
            // `None` 的语义是"自动挑选"，拿它去开工只会在录音时才报错。
            None => Err(choice.description),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 虚拟设备名被认出来() {
        assert!(is_virtual("立体声混音 (Realtek)"));
        assert!(is_virtual("VB-Cable Output"));
        assert!(is_virtual("Virtual Audio Cable"));
        assert!(!is_virtual("USB Microphone"));
        assert!(!is_virtual("麦克风 (2- USB Audio Device)"));
    }
}
