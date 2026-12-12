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

use vm_utils::{get_logger, Paths};

/// 合法级别。
pub const LEVELS: [&str; 3] = ["error", "warning", "info"];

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
        for cb in targets.subscribers.iter() {
            // 一个订阅者炸了不该影响其它订阅者（对齐 Python 版逐个 try）。
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| cb(&note)));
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
                .map(|(k, v)| (k.clone(), serde_json::Value::from(v.as_str())))
                .collect();
            line.push_str(" | ");
            line.push_str(&serde_json::Value::Object(flat).to_string());
        }

        let log = get_logger("notify");
        if let Some(dir) = self.log_file.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&*self.log_file)
        {
            use std::io::Write;
            let _ = writeln!(f, "{line}");
        } else {
            log.warning(format!("通知日志 {} 写入失败", self.log_file.display()));
        }

        let text = format!("notify {}: {}", note.kind, note.message);
        match note.level.as_str() {
            "error" => log.error(text),
            "warning" => log.warning(text),
            _ => log.info(text),
        }
    }
}

/// `yyyy-MM-dd HH:mm:ss`（本地时间）。
fn chrono_stamp(t: SystemTime) -> String {
    let dt: chrono::DateTime<chrono::Local> = t.into();
    dt.format("%Y-%m-%d %H:%M:%S").to_string()
}
