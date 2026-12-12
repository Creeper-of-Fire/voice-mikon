//! 显示协议：mode 枚举 + dwell 转移表 + payload 字段。
//!
//! 翻译自 `VoiceMikonCSharp.Core/Presentation/DisplayProtocol.cs`。
//!
//! 这些字符串是**前端契约**：前端只演，不决策 —— 什么时候发生
//! （停多久、到点回哪）全归 presenter 的 dwell 表。

use std::collections::HashMap;

/// 显示状态（mode）常量。
pub struct DisplayModes;

impl DisplayModes {
    /// 常驻球形态（待机）。
    pub const ORB: &'static str = "orb";
    /// 启动中。
    pub const STARTING: &'static str = "starting";
    /// 展开中（进入录音的过渡态）。
    pub const EXPANDING: &'static str = "expanding";
    /// 录音中。
    pub const RECORDING: &'static str = "recording";
    /// 识别中。
    pub const PROCESSING: &'static str = "processing";
    /// 结果终态（已输入）。
    pub const RESULT: &'static str = "result_terminal";
    /// 错误终态（无原文）。
    pub const ERROR: &'static str = "error_terminal";
    /// 取消终态。
    pub const CANCELLED: &'static str = "cancelled_terminal";
    /// 被拒（命令被拒绝时的弹跳提示）。
    pub const REJECTED: &'static str = "rejected_bounce";

    /// 带原文的错误态（注入失败）的**标记**。
    ///
    /// 为什么单独标一个：`ERROR` 只说明"现在是错误态"，区分不了
    /// "错误带原文（常驻，可无限次点复制重试）"和"错误没原文（自动收回）"
    /// —— 而这两种的**何时收回**正好相反，得让 dwell 表能分开查。
    ///
    /// ⚠ 它**不是独立的 mode**，而是 **dwell 表的键**。
    pub const ERROR_WITH_TEXT: &'static str = "error_terminal+has-text";

    /// 全部 mode（顺序同 Python 的 MODES）。
    pub const ALL: [&'static str; 9] = [
        Self::ORB,
        Self::STARTING,
        Self::EXPANDING,
        Self::RECORDING,
        Self::PROCESSING,
        Self::RESULT,
        Self::ERROR,
        Self::CANCELLED,
        Self::REJECTED,
    ];
}

/// 显示协议。
pub struct DisplayProtocol;

impl DisplayProtocol {
    /// dwell 转移表：**整个项目只有这一份**。
    ///
    /// "何时发生"归 presenter：终态停多久、到点回哪，都查这张表；
    /// 前端不再有任何收回定时器（"如何呈现"归前端，那是动画的事）。
    ///
    /// key = 终态，value = 停留秒数；到点回 orb（常驻模式则收成球）。
    /// value 为 `None` = **不排自动转移**（带原文的错误态）。
    pub fn dwell_seconds() -> &'static HashMap<&'static str, Option<f64>> {
        static TABLE: std::sync::OnceLock<HashMap<&'static str, Option<f64>>> = std::sync::OnceLock::new();
        TABLE.get_or_init(|| {
            let mut m = HashMap::new();
            // 成功 / 取消：**不驻留，立刻开始收回**（用户拍板）。
            //
            // 文字已经注入、取消是用户自己按的 —— 这两件事发生的那一刻用户就都知道了，
            // 再停 1.5s / 1.0s 只会让界面"卡着不动"。收起的形变动画本身（.8s 快起慢收）
            // 已经是过渡，不需要额外驻留。
            m.insert(DisplayModes::RESULT, Some(0.0));
            m.insert(DisplayModes::CANCELLED, Some(0.0));
            // **无原文**的错误：错误文案要让人看清，停久一点
            m.insert(DisplayModes::ERROR, Some(4.5));
            m.insert(DisplayModes::REJECTED, Some(0.6));
            // 带原文的错误态：**无自动转移**（值 None = 不排）。
            //
            // 用户可能要反复点「复制」重试（剪贴板被占、目标窗口不给焦点），
            // 自动收回会把重试的口子堵上。只有点 ✕（dismiss）或开始下一轮录音才收。
            m.insert(DisplayModes::ERROR_WITH_TEXT, None);
            m
        })
    }

    /// 取 dwell 秒数；键不存在或值为 `None` 表示"不排自动转移"。
    pub fn dwell_for(key: &str) -> Option<f64> {
        Self::dwell_seconds().get(key).copied().flatten()
    }

    /// 文字条保留表：**整个项目只有这一份**。
    ///
    /// 球与文字条是**两条**计时，共用同一批键：dwell 表管"球什么时候收回"，
    /// 这张表管"球收回之后框再留多久"。到点回 orb 时按排表时的键查这张表。
    ///
    /// 值就是球 dwell 改成 0 之前的那张表（用户实测后拍板：框的延迟
    /// "跟现在时间差不多长"）。带原文的错误态同样不排 —— 原文得一直留着
    /// 等用户复制走。
    pub fn textbar_hold_seconds() -> &'static HashMap<&'static str, Option<f64>> {
        static TABLE: std::sync::OnceLock<HashMap<&'static str, Option<f64>>> = std::sync::OnceLock::new();
        TABLE.get_or_init(|| {
            let mut m = HashMap::new();
            m.insert(DisplayModes::RESULT, Some(1.5));
            // **无原文**的错误：错误文案要让人看清，框留久一点。
            m.insert(DisplayModes::ERROR, Some(4.5));
            m.insert(DisplayModes::CANCELLED, Some(1.0));
            m.insert(DisplayModes::REJECTED, Some(0.6));
            // 带原文的错误态：不排（球本来也不收回，框跟着常驻）。
            m.insert(DisplayModes::ERROR_WITH_TEXT, None);
            m
        })
    }

    /// 取文字条保留秒数；键不存在或值为 `None` 表示"不排（框常驻）"。
    pub fn textbar_hold_for(key: &str) -> Option<f64> {
        Self::textbar_hold_seconds().get(key).copied().flatten()
    }
}

/// 一条显示状态的载荷。
///
/// 字段**按 mode 取用**，用不到的字段一律给空值（前端不按 mode 猜）：
///
/// * `message` —— 提示文案：错误原因 / 识别中 / 已输入 / 已取消 / 被拒的原因
/// * `text` —— 识别正文：结果态是识别出来的文字；带原文的错误态是
///   **用户还能复制回来的那段原文**（注入失败时没送出去）
/// * `can_copy` —— 有没有可复制的原文。带原文的错误态为 `true`。
///   这类错误**不自动收回**，只有 dismiss 或新一轮录音才收
/// * `reason` —— 机器可读的原因码（暂不参与渲染，留着以后排查）
/// * `warn` / `body` —— 只在"等用户松开修饰键"的瞬态覆盖里出现
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DisplayPayload {
    pub message: String,
    pub text: String,
    pub can_copy: bool,
    pub reason: String,
    pub warn: bool,
    pub body: String,
}

impl DisplayPayload {
    /// 空载荷（全部字段默认）。
    pub fn empty() -> Self {
        Self::default()
    }
}
