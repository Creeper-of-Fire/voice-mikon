//! 识别结果留档（**高隐私数据**）。
//!
//! 每一轮识别出的最终文本单独落盘，供用户复原与复盘：注入失败时它是唯一能把
//! 那段话找回来的地方，平时则用来对照"音频 + 文本"回看识别得对不对。
//!
//! ## 为什么与通知日志分开
//!
//! 通知是**系统事件**（切后端失败、热键没注册上、麦克风探测失败……），
//! 排查时随手就能看，记多少都不涉及用户说的话。识别原文是**用户说出口的内容**，
//! 隐私级别完全不同：混在一起的话，用户既不知道自己的话落在哪一行，也没法单独删掉。
//! 所以两条路径物理分开 ——
//!
//! * 通知日志（`data/notify.log`）绝不记原文，见 [`crate::notify::LOG_PRIVATE_FIELDS`]
//! * 识别原文只进这里（`data/transcripts/transcripts.jsonl`）
//!
//! 通知对象**本身**仍然带着原文（注入失败的文案分档、错误态的「复制」都要用），
//! 脱敏只发生在落盘那一刻 —— 内存里的通知是给 UI 的，不是给日志的。
//!
//! ## 约定
//!
//! * portable：只写项目内的 `data/`，路径由 `Paths::transcripts_path()` 派生
//! * 一轮一行 JSON（JSONL），追加写
//! * `audio` 字段给出配对的录音文件名 —— 复盘时音频与文本按这个键一一对应，
//!   不靠文件名长得像去猜（录音在识别之前就存好了，两边时间戳天然对不齐）
//! * **每一轮识别完成都写**（注入成功 / 失败 / 没听清都算）：复盘要能对上每一轮，
//!   只记失败的话，缺的那一轮分不清是"识别成功"还是"压根没识别出来"
//! * 作废的一轮（用户取消）不写：用户明确不要这段话
//! * 不轮转：文本体积可忽略（一轮一行），删掉这个文件就是清空复盘资料
//! * 写失败只记日志，绝不影响主流程 —— 留档是副产品，不是这一轮的必需品

use std::path::Path;

use serde::Serialize;

use voice_mikon_utils::get_logger;

/// 没听清（最终文本是空的）这一轮的原因码。
///
/// 与注入器的原因码同一套写法（见 `voice_mikon_shell::inject`）：复盘时一眼能看出
/// "没注入"是因为没识别出字，而不是注入环节出了问题。
pub const REASON_EMPTY_TEXT: &str = "empty_text";

/// 一轮识别结果的留档条目。
#[derive(Debug, Clone, Serialize)]
pub struct TranscriptRecord {
    /// 识别完成时刻（本地时间 `yyyy-MM-dd HH:mm:ss`）。
    pub time: String,
    /// 第几轮（控制器每开始一轮录音 +1）。
    pub session: u64,
    /// 识别后端（`local` / `minimax`）。
    pub backend: String,
    /// 模型规格（本地 0.6B / 1.7B；网络后端是远端模型名）。
    pub model: String,
    /// 配对的录音文件名（`data/recordings/` 下的 WAV）；这一轮没留音频就是 `null`。
    pub audio: Option<String>,
    /// 最终识别文本（**原文**）。
    pub text: String,
    /// 文本是否已经送进目标窗口。
    pub injected: bool,
    /// 没送达时的原因码；送达了就是空串。
    pub reason: String,
}

/// 当前时刻（本地时间 `yyyy-MM-dd HH:mm:ss`）。
pub fn now_stamp() -> String {
    let dt: chrono::DateTime<chrono::Local> = std::time::SystemTime::now().into();
    dt.format("%Y-%m-%d %H:%M:%S").to_string()
}

/// 追加一条留档。
///
/// 目录不存在就现建；失败返回 `Err` —— 调用方负责兜住，不影响主流程。
///
/// 失败就地留一条 WARNING：留档写不进去 = 这一轮的话找不回来了（注入失败时它是唯一的
/// 找回路径），而这个损失对用户是实打实的，不能因为"留档是副产品"就把它咽下去。
pub fn append(path: &Path, record: &TranscriptRecord) -> Result<(), String> {
    let result = append_record(path, record);
    if let Err(message) = &result {
        get_logger("core.transcript").warning(message.clone());
    }
    result
}

/// 追加一条留档（只返回失败原因，日志由 [`append`] 统一记）。
fn append_record(path: &Path, record: &TranscriptRecord) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)
            .map_err(|e| format!("建转录目录 {} 失败: {e}", dir.display()))?;
    }

    let line = serde_json::to_string(record).map_err(|e| format!("序列化转录条目失败: {e}"))?;

    use std::io::Write;
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|e| format!("打开转录文件 {} 失败: {e}", path.display()))?;
    writeln!(file, "{line}").map_err(|e| format!("写转录文件 {} 失败: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(text: &str) -> TranscriptRecord {
        TranscriptRecord {
            time: "2026-12-12 23:57:00".to_string(),
            session: 7,
            backend: "local".to_string(),
            model: "0.6B".to_string(),
            audio: Some("20261212-235659_3s.wav".to_string()),
            text: text.to_string(),
            injected: false,
            reason: REASON_EMPTY_TEXT.to_string(),
        }
    }

    #[test]
    fn 一轮一行且目录现建() {
        let dir = std::env::temp_dir().join("voice-mikon-core-transcript-test");
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("nested").join("transcripts.jsonl");

        append(&path, &record("第一轮")).unwrap();
        append(&path, &record("第二轮")).unwrap();

        let body = std::fs::read_to_string(&path).unwrap();
        let lines: Vec<&str> = body.lines().collect();
        assert_eq!(lines.len(), 2);

        let first: serde_json::Value = serde_json::from_str(lines[0]).unwrap();
        assert_eq!(first["text"], "第一轮");
        assert_eq!(first["audio"], "20261212-235659_3s.wav");
        assert_eq!(first["injected"], false);
        assert_eq!(first["reason"], REASON_EMPTY_TEXT);
        assert_eq!(first["session"], 7);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
