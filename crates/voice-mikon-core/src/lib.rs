//! 业务核心：状态机 / presenter / 配置 / 通知 / 电平。
//!
//! 翻译自 `VoiceMikonCSharp.Core`。
//!
//! ## 依赖方向（别改）
//!
//! `voice-mikon-core` **只依赖 `voice-mikon-utils`**。它不认识 Win32、不认识音频设备、
//! 不认识识别后端 —— 这些都以**窄接口**（见 [`traits`]）的形式定义在本 crate，
//! 由 `voice-mikon-shell` / `voice-mikon-audio` / `voice-mikon-engines` 各自实现。
//!
//! 为什么用 trait 倒置而不是像 C# 那样 `Core → Shell + Engines`：
//! Rust 侧没有"项目引用"，直接依赖会让业务核心绑死 Win32 细节；
//! 倒置之后业务核心可以脱离音频层 / 窗口层单测，也和各实现 crate 的开发并行。
//!
//! ## 规矩（来自 `docs/core-api.md`，每轮开工先读它）
//!
//! * **识别前不加本地预判**：录到的音频**整段**丢给模型，不做静音门 / 时长门 / 音量门。
//! * **预览层 VAD 只用于断句**，最终结果永远来自整段识别。
//! * **注入落点 = 识别完成时的前台窗口**，不是开始录音时那个。
//! * **退出先停推送、再注销热键**（热键是全局资源）。
//! * **不静默回落**：本地权重缺失就明确报错指路；未知配置键 warning + 忽略，不崩。
//! * **API key 不进 config**：环境变量优先，`data/.env` 兜底；绝不进配置文件、绝不进日志。
//! * **隐私分级**：通知是系统事件，可以照常记；**识别原文是高隐私** ——
//!   通知日志（`data/notify.log`）与运行日志绝不记原文，识别结果单独存到
//!   `data/transcripts/`（见 [`transcript`]），供用户复原与复盘。
//!   通知对象在内存里仍带着原文（注入失败的文案分档要用），脱敏只发生在落盘那一刻。

pub mod config;
pub mod controller;
pub mod hotkey_binding;
pub mod levels;
pub mod notify;
pub mod panel;
pub mod presenter;
pub mod protocol;
pub mod state;
pub mod traits;
pub mod transcript;

pub use config::{Config, OrbConfig};
pub use controller::CoreController;
pub use levels::{LevelFrame, LevelPump};
pub use notify::{Notification, NotificationHub};
pub use presenter::VoiceBarPresenter;
pub use protocol::{DisplayModes, DisplayPayload, DisplayProtocol};
pub use state::{AppState, AppStates, BackendHealth, CommandResult, HealthStatuses};
