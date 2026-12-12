//! 音频层：WASAPI 采集 / 设备挑选与探测 / 录音留存 / 文件回放。
//!
//! 翻译自 `VoiceMikonCSharp.Audio`（`Recorder` / `Int16CaptureSource` /
//! `DevicePicker` / `NoiseFloor` / `RecordingStore` / `FileReplayRecorder`）。
//!
//! ## 依赖方向
//!
//! `voice-mikon-audio` → `voice-mikon-core`（只取 `traits` 里的窄接口）+ `voice-mikon-utils`（日志 / 路径）。
//! 业务核心不认识音频设备，录音器 / 探测器的实现都在这里。
//!
//! ## 几条踩过坑的规矩（改之前先想清楚）
//!
//! * **采集用设备原生采样率**（通常 48 kHz），这里**不做重采样**。
//!   蓝牙耳机声称支持 16 kHz，但 WASAPI 共享模式下会悄悄降速（实测 2 秒只采到
//!   0.38 秒），按 16 kHz 直接开会得到残缺数据；而自己用线性插值降采样没有抗混叠
//!   滤波，8~24 kHz 的成分会折叠回低频叠在人声基频上（实测失真能量占比高达 98%）。
//!   重采样交给识别引擎内部做。
//! * **电平只出线性 RMS**（0..1 量纲）：映射到 0..1 的显示值（`dbfs_to_unit` +
//!   底噪门）在 `voice-mikon-core` 的 `LevelPump` 里做。**绝不能**按窗口内最大值归一化 ——
//!   归一化之后电平条永远是满的，用户就没法从条的高低看出"我说话声音大不大"。
//! * **底噪样本不足时是 `None`，不是 0**：0 是"环境很安静"，None 是"还不知道"，
//!   两者对调用方（显示门 / 切句门）意义完全不同。
//! * **块粒度固定 1024 样本**（D-08）：回放器必须按同样的粒度切音频喂引擎，
//!   否则复现不出真实的喂入节奏 —— 分句引擎内部按帧切分的边界会跟着变。
//! * **portable**：录音留存只进项目内的 `data/recordings/`（`Paths::recordings_dir()`），
//!   不写 `%APPDATA%` / `%LOCALAPPDATA%` / 注册表。

pub mod capture;
pub mod device;
pub mod gate;
pub mod levels;
pub mod recorder;
pub mod replay;
pub mod store;

pub use capture::{unit_to_i16, BLOCK_SIZE};
pub use device::{
    choose_device, is_virtual, list_inputs, probe, supported_rate, CpalMicProbe, DeviceChoice,
    DeviceProbe, InputDevice, PROBE_DURATION, PROBE_OK_RATIO,
};
pub use levels::{rms_of, NoiseFloorTracker};
pub use recorder::Recorder;
pub use replay::FileReplayRecorder;
pub use store::{RecordingStore, KEEP_RECORDINGS};
