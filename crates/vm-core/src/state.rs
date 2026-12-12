//! 应用状态与后端健康度。
//!
//! 翻译自 `VoiceMikonCSharp.Core/State.cs`。

/// 应用状态常量（对外只有四个）。
///
/// ⚠ **ERROR 没有对外状态**：`core/state.py` 里只有
/// starting / idle / recording / processing 四个（error 态已退役）。
/// 出错信息不靠状态走 —— 走 `backend_health`（failed + reason）和通知流
/// （backend_load_failed / asr_failed），状态本身回到 idle，好让用户能直接再来一轮。
pub struct AppStates;

impl AppStates {
    /// 启动中（模型还在加载）。
    pub const STARTING: &'static str = "starting";
    /// 待机。
    pub const IDLE: &'static str = "idle";
    /// 录音中。
    pub const RECORDING: &'static str = "recording";
    /// 识别中。
    pub const PROCESSING: &'static str = "processing";

    pub const ALL: [&'static str; 4] = [Self::STARTING, Self::IDLE, Self::RECORDING, Self::PROCESSING];
}

/// 后端健康度状态。
pub struct HealthStatuses;

impl HealthStatuses {
    pub const LOADING: &'static str = "loading";
    pub const READY: &'static str = "ready";
    pub const FAILED: &'static str = "failed";

    pub const ALL: [&'static str; 3] = [Self::LOADING, Self::READY, Self::FAILED];
}

/// 后端健康度（不可变快照）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BackendHealth {
    pub status: String,
    pub reason: String,
}

impl Default for BackendHealth {
    fn default() -> Self {
        Self { status: HealthStatuses::LOADING.to_string(), reason: String::new() }
    }
}

impl BackendHealth {
    pub fn ready() -> Self {
        Self { status: HealthStatuses::READY.to_string(), reason: String::new() }
    }

    pub fn failed(reason: impl Into<String>) -> Self {
        Self { status: HealthStatuses::FAILED.to_string(), reason: reason.into() }
    }

    pub fn is_ready(&self) -> bool {
        self.status == HealthStatuses::READY
    }

    pub fn is_failed(&self) -> bool {
        self.status == HealthStatuses::FAILED
    }

    pub fn is_loading(&self) -> bool {
        self.status == HealthStatuses::LOADING
    }
}

/// 应用状态快照（不可变）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppState {
    pub state: String,
    pub backend: String,
    pub backend_health: BackendHealth,
    pub model: String,
    pub preview_text: String,
}

impl Default for AppState {
    fn default() -> Self {
        Self {
            state: AppStates::STARTING.to_string(),
            backend: "local".to_string(),
            backend_health: BackendHealth::default(),
            model: String::new(),
            preview_text: String::new(),
        }
    }
}

/// 命令执行结果。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandResult {
    pub ok: bool,
    pub reason: String,
    pub message: String,
    pub text: String,
}

impl CommandResult {
    pub fn ok() -> Self {
        Self { ok: true, reason: String::new(), message: String::new(), text: String::new() }
    }

    pub fn rejected(reason: impl Into<String>, message: impl Into<String>) -> Self {
        Self { ok: false, reason: reason.into(), message: message.into(), text: String::new() }
    }

    pub fn is_rejected(&self) -> bool {
        !self.ok
    }
}
