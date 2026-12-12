//! 通知 kind 常量表。
//!
//! 逐字取自 `docs/core-api.md` §3 —— 上层（胶囊 / 面板 / presenter）按 kind 分支，
//! 改一个字符就是改契约。
//!
//! 表里**全量**列出 24 个 kind，而不是"控制器自己发的那几个"：这张表是给
//! 装配层 / 注入器实现 / 热键绑定共用的唯一出口，散在各处各写一份字符串的话，
//! 迟早有人写错一个字，而错字的表现是"通知收得到但 UI 不分支"——最难查的那种。
//!
//! "全量"按**谁会发通知**算，不按"谁在 core 里发"算：托盘与附属工具的失败
//! 由装配层（`voice-mikon-app`）发出，它们同样要进这张表 —— 表不全，就等于给了下一个
//! 人一个"再写一个字面量"的理由。

/// 命令被拒（已在录音 / 识别中 / 模型还在加载）。级别 error，带 `reason`。
pub const RECORDING_REJECTED: &str = "recording_rejected";
/// 录音器启动失败。级别 error。
pub const RECORDING_FAILED: &str = "recording_failed";
/// 达到 `max_duration` 自动停止。级别 info。
pub const RECORDING_TIMEOUT: &str = "recording_timeout";
/// 识别失败（error）/ 没听清（warning）。
pub const ASR_FAILED: &str = "asr_failed";
/// 注入没送达（文案按实况分档）。带 `text`（原文）、`reason`。
pub const INJECT_FAILED: &str = "inject_failed";
/// 注入在等用户松开修饰键。带 `text`（最终识别文本）。
///
/// 由**注入器实现**发出（等键发生在注入器内部，控制器看不到那几百毫秒）。
pub const MODIFIER_WAIT: &str = "modifier_wait";
/// 后端加载失败（权重缺失 / 没配 key）。带 `backend`。
pub const BACKEND_LOAD_FAILED: &str = "backend_load_failed";
/// 正在切后端。级别 info。
pub const BACKEND_SWITCHING: &str = "backend_switching";
/// 后端切好了。级别 info。
pub const BACKEND_SWITCHED: &str = "backend_switched";
/// 切后端失败（error）/ 录音中拒绝切（warning）。
pub const BACKEND_SWITCH_FAILED: &str = "backend_switch_failed";
/// 正在切模型规格。级别 info。
pub const MODEL_SWITCHING: &str = "model_switching";
/// 模型规格切好了。级别 info。
pub const MODEL_SWITCHED: &str = "model_switched";
/// 切模型失败（error）/ 网络后端不支持（warning）。
pub const MODEL_SWITCH_FAILED: &str = "model_switch_failed";
/// 麦克风探测成功。级别 info。
pub const MICROPHONE_READY: &str = "microphone_ready";
/// 麦克风探测失败。级别 warning。
pub const MICROPHONE_UNAVAILABLE: &str = "microphone_unavailable";
/// Silero 不可用，预览断句降级为能量判定（同一原因只通知一次）。带 `reason`。
pub const VAD_FALLBACK: &str = "vad_fallback";
/// 热键写法不对。带 `combo`、`reason`。由热键绑定发出。
pub const HOTKEY_INVALID: &str = "hotkey_invalid";
/// 热键没注册上。带 `combo`、`reason`。由热键绑定发出。
pub const HOTKEY_FAILED: &str = "hotkey_failed";
/// 热键触发的动作抛异常。带 `reason`。由热键绑定发出。
pub const HOTKEY_CALLBACK_FAILED: &str = "hotkey_callback_failed";
/// 托盘图标建不出来（菜单功能不可用，程序照常跑）。由装配层发出。
pub const TRAY_FAILED: &str = "tray_failed";
/// 拉起附属工具「屏幕画板」失败（拿不到程序目录 / spawn 失败）。由装配层发出。
pub const SCREEN_PEN_LAUNCH_FAILED: &str = "screen_pen_launch_failed";
/// 附属工具「屏幕画板」缺失（报出期望路径）。由装配层发出。
pub const SCREEN_PEN_MISSING: &str = "screen_pen_missing";
/// 拉起附属工具「二维码扫描」失败（拿不到程序目录 / spawn 失败）。由装配层发出。
pub const QR_SCANNER_LAUNCH_FAILED: &str = "qr_scanner_launch_failed";
/// 附属工具「二维码扫描」缺失（报出期望路径）。由装配层发出。
pub const QR_SCANNER_MISSING: &str = "qr_scanner_missing";

/// 全部 kind（给 UI / 测试做穷举校验用）。
pub const ALL: [&str; 24] = [
    RECORDING_REJECTED,
    RECORDING_FAILED,
    RECORDING_TIMEOUT,
    ASR_FAILED,
    INJECT_FAILED,
    MODIFIER_WAIT,
    BACKEND_LOAD_FAILED,
    BACKEND_SWITCHING,
    BACKEND_SWITCHED,
    BACKEND_SWITCH_FAILED,
    MODEL_SWITCHING,
    MODEL_SWITCHED,
    MODEL_SWITCH_FAILED,
    MICROPHONE_READY,
    MICROPHONE_UNAVAILABLE,
    VAD_FALLBACK,
    HOTKEY_INVALID,
    HOTKEY_FAILED,
    HOTKEY_CALLBACK_FAILED,
    TRAY_FAILED,
    SCREEN_PEN_LAUNCH_FAILED,
    SCREEN_PEN_MISSING,
    QR_SCANNER_LAUNCH_FAILED,
    QR_SCANNER_MISSING,
];
