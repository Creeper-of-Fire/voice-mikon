//! 通知中心：订阅者 + 日志出口（`data/notify.log`）。
//!
//! 翻译自 `VoiceMikonCSharp.Core/Notifier.cs`。
//!
//! `level` / `kind` / `message` 三元组是**契约**，别改名字 ——
//! 上层（胶囊、面板）按 kind 分支处理。

use std::collections::HashMap;
use std::sync::Arc;
use std::time::SystemTime;

use parking_lot::Mutex;

use voice_mikon_utils::{get_logger, Paths};

/// 合法级别。
pub const LEVELS: [&str; 3] = ["error", "warning", "info"];

/// 通知字段名：识别原文。
///
/// 字段名与 kind 同属通知契约（UI 按字段取值），所以和 kind 一样只在这里定义一次。
/// 它的值是**高隐私**的：通知对象里带着（注入失败的文案分档、错误态的「复制」
/// 都要用），但落盘时由 [`LOG_PRIVATE_FIELDS`] 拦掉 —— 原文只进
/// `data/transcripts/` 那条复盘路径（见 `crate::transcript`）。
pub const FIELD_TEXT: &str = "text";
/// 通知字段名：失败原因码 / 说明。
pub const FIELD_REASON: &str = "reason";

/// 写日志时**不落值**的字段名。
///
/// 通知日志（`data/notify.log`）是给排查系统事件用的：切后端失败、热键没注册上、
/// 麦克风探测失败…… 这些不含用户说的话。识别原文不一样 —— 那是用户说出口的内容，
/// 落进日志就等于把用户的话留在磁盘上，而且是混在一堆系统事件里，
/// 用户既不知道它在哪、也没法单独删掉。
///
/// 键**保留**、值换成占位符：读日志的人能看出"这条通知原本带了原文，是有意不记的"，
/// 而不是"字段丢了"（后者会被当成 bug 去查）。
pub const LOG_PRIVATE_FIELDS: [&str; 1] = [FIELD_TEXT];

/// [`LOG_PRIVATE_FIELDS`] 里的值在日志中显示成的占位符。
pub const LOG_PRIVATE_PLACEHOLDER: &str = "<不记录原文>";

/// 一条通知。
#[derive(Clone, Debug)]
pub struct Notification {
    pub level: String,
    pub kind: String,
    pub message: String,
    pub fields: HashMap<String, String>,
    pub timestamp: SystemTime,
}

type Subscriber = Box<dyn Fn(&Notification) + Send + Sync>;

struct Inner {
    subscribers: Vec<Subscriber>,
}

/// 通知中心。
#[derive(Clone)]
pub struct NotificationHub {
    inner: Arc<Mutex<Inner>>,
    log_file: Arc<std::path::PathBuf>,
}

impl Default for NotificationHub {
    fn default() -> Self {
        Self::new(None)
    }
}

impl NotificationHub {
    /// 建一个通知中心；`log_file` 缺省是 `data/notify.log`。
    pub fn new(log_file: Option<std::path::PathBuf>) -> Self {
        Self {
            inner: Arc::new(Mutex::new(Inner { subscribers: Vec::new() })),
            log_file: Arc::new(log_file.unwrap_or_else(Paths::notify_log_path)),
        }
    }

    /// 订阅通知（回调在发布的那一刻同步跑）。
    pub fn subscribe<F>(&self, callback: F)
    where
        F: Fn(&Notification) + Send + Sync + 'static,
    {
        self.inner.lock().subscribers.push(Box::new(callback));
    }

    /// 当前订阅者数量。
    pub fn subscriber_count(&self) -> usize {
        self.inner.lock().subscribers.len()
    }

    /// 发布一条通知。
    ///
    /// 校验规则与 Python / C# 版一致：level 必须是 error/warning/info 之一，
    /// kind 必须是非空字符串。违反 → panic（不是"悄悄忽略"）——
    /// 这是装配期的编程错误，不是运行时用户输入。
    pub fn publish(&self, level: &str, kind: &str, message: &str, fields: HashMap<String, String>) {
        assert!(
            LEVELS.contains(&level),
            "通知 level 非法:期望 {} 之一,实际 '{level}'",
            LEVELS.join(" / ")
        );
        assert!(!kind.trim().is_empty(), "通知 kind 非法:期望非空字符串");

        let note = Notification {
            level: level.to_string(),
            kind: kind.to_string(),
            message: message.to_string(),
            fields,
            timestamp: SystemTime::now(),
        };

        self.write_log(&note);

        let targets = self.inner.lock();
        for (index, callback) in targets.subscribers.iter().enumerate() {
            // 一个订阅者炸了不该影响其它订阅者（对齐 Python 版逐个 try），
            // 但"炸了"必须留痕：订阅者 panic 之后它那条链路就哑了（界面不再更新），
            // 不记的话日志里只剩一句"界面没反应"，查不出是谁哑的、为什么哑的。
            if let Err(payload) =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| callback(&note)))
            {
                get_logger("notify").error(format!(
                    "通知订阅者 panic（kind={}，第 {index} 个订阅者），已拦下: {}",
                    note.kind,
                    panic_text(payload)
                ));
            }
        }
    }

    /// 便捷发布（不带字段）。
    pub fn notify(&self, level: &str, kind: &str, message: impl Into<String>) {
        self.publish(level, kind, &message.into(), HashMap::new());
    }

    /// 写通知日志（`data/notify.log`）并走统一 logger。
    fn write_log(&self, note: &Notification) {
        let stamp = chrono_stamp(note.timestamp);
        let mut line = format!("{stamp} | {} | {} | {}", note.level, note.kind, note.message);
        if !note.fields.is_empty() {
            // 字段序列化：中文不转义（对齐 Python 的 ensure_ascii=False）
            let flat: serde_json::Map<String, serde_json::Value> = note
                .fields
                .iter()
                .map(|(k, v)| {
                    let value = if LOG_PRIVATE_FIELDS.contains(&k.as_str()) {
                        LOG_PRIVATE_PLACEHOLDER
                    } else {
                        v.as_str()
                    };
                    (k.clone(), serde_json::Value::from(value))
                })
                .collect();
            line.push_str(" | ");
            line.push_str(&serde_json::Value::Object(flat).to_string());
        }

        let log = get_logger("notify");
        if let Some(directory) = self.log_file.parent() {
            if let Err(error) = std::fs::create_dir_all(directory) {
                log.warning(format!("建通知日志目录 {} 失败: {error}", directory.display()));
            }
        }
        // 通知日志是排查系统事件的唯一落盘出口：写不进去必须说清楚原因，
        // 否则"通知发了但日志里没有"会被当成没发过。
        match std::fs::OpenOptions::new().create(true).append(true).open(&*self.log_file) {
            Ok(mut file) => {
                use std::io::Write;
                if let Err(error) = writeln!(file, "{line}") {
                    log.warning(format!("写通知日志 {} 失败: {error}", self.log_file.display()));
                }
            }
            Err(error) => {
                log.warning(format!("通知日志 {} 打不开: {error}", self.log_file.display()));
            }
        }

        let text = format!("notify {}: {}", note.kind, note.message);
        match note.level.as_str() {
            "error" => log.error(text),
            "warning" => log.warning(text),
            _ => log.info(text),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::controller::kinds;

    #[test]
    fn 通知日志不落识别原文但内存里仍带着() {
        let path = std::env::temp_dir().join("voice-mikon-core-notify-test.log");
        let _ = std::fs::remove_file(&path);

        let hub = NotificationHub::new(Some(path.clone()));
        let seen: Arc<Mutex<Vec<Notification>>> = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&seen);
        hub.subscribe(move |note| sink.lock().push(note.clone()));

        hub.publish(
            "warning",
            kinds::INJECT_FAILED,
            "文字已复制到剪贴板,但没能自动粘贴出去,按 Ctrl+V 即可",
            HashMap::from([
                (FIELD_TEXT.to_string(), "这句是用户说的话".to_string()),
                (FIELD_REASON.to_string(), "keys_not_sent".to_string()),
            ]),
        );

        // 落盘：没有原文，但看得出"这条通知原本带了原文"。
        let body = std::fs::read_to_string(&path).unwrap();
        assert!(!body.contains("这句是用户说的话"), "识别原文不该进通知日志: {body}");
        assert!(body.contains(LOG_PRIVATE_PLACEHOLDER));
        assert!(body.contains("keys_not_sent"), "非隐私字段照常记");
        assert!(body.contains(kinds::INJECT_FAILED));

        // 内存：订阅者拿到的通知对象仍带原文（注入失败的文案分档、错误态「复制」要用）。
        let notes = seen.lock();
        assert_eq!(notes.len(), 1);
        assert_eq!(notes[0].fields.get(FIELD_TEXT).map(String::as_str), Some("这句是用户说的话"));

        let _ = std::fs::remove_file(&path);
    }
}

/// 把 panic 载荷还原成一句话（写日志用）。
///
/// 订阅者 panic 的现场只会发生一次，日志里必须留下它说了什么 —— 只写"某订阅者 panic"
/// 等于没写，排查时无从判断是哪个回调炸的。
pub(crate) fn panic_text(payload: Box<dyn std::any::Any + Send>) -> String {
    if let Some(text) = payload.downcast_ref::<&str>() {
        return (*text).to_string();
    }
    if let Some(text) = payload.downcast_ref::<String>() {
        return text.clone();
    }
    "未知 panic".to_string()
}

/// `yyyy-MM-dd HH:mm:ss`（本地时间）。
fn chrono_stamp(t: SystemTime) -> String {
    let dt: chrono::DateTime<chrono::Local> = t.into();
    dt.format("%Y-%m-%d %H:%M:%S").to_string()
}
