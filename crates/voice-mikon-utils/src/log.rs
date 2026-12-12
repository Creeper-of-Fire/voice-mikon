//! 轻量日志：同时输出到控制台和文件。
//!
//! 翻译自 `VoiceMikonCSharp.Utils/Log.cs`。
//!
//! 约定：
//! * `setup()` 重复调用只会生效一次。
//! * 日志文件写不了不该拖垮程序。
//! * 级别名非法时退回 INFO。

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::sync::OnceLock;

use parking_lot::Mutex;

/// 日志级别（与 Python 版 logging 的级别名一一对应）。
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum LogLevel {
    Debug,
    Info,
    Warning,
    Error,
}

impl LogLevel {
    /// 级别名（写进日志行的那一个）。
    fn name(self) -> &'static str {
        match self {
            LogLevel::Debug => "DEBUG",
            LogLevel::Info => "INFO",
            LogLevel::Warning => "WARNING",
            LogLevel::Error => "ERROR",
        }
    }

    /// 解析级别名；非法值退回 `INFO`。
    fn parse(level: &str) -> LogLevel {
        match level.trim().to_ascii_uppercase().as_str() {
            "DEBUG" => LogLevel::Debug,
            "INFO" => LogLevel::Info,
            "WARNING" | "WARN" => LogLevel::Warning,
            "ERROR" => LogLevel::Error,
            _ => LogLevel::Info,
        }
    }
}

struct State {
    level: LogLevel,
    file: Option<File>,
}

static STATE: OnceLock<Mutex<State>> = OnceLock::new();

/// 初始化日志，**重复调用只会生效一次**。
///
/// 级别名非法时退回 INFO；日志文件写不了不该拖垮程序（只丢文件那一份）。
pub fn setup(log_file: impl AsRef<Path>, level: &str) {
    let parsed = LogLevel::parse(level);
    let path = log_file.as_ref().to_path_buf();

    STATE.get_or_init(|| {
        let file = (|| {
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir).ok()?;
            }
            OpenOptions::new().create(true).append(true).open(&path).ok()
        })();

        Mutex::new(State { level: parsed, file })
    });
}

/// 一个 logger（名字形如 `voice_mikon.config`）。
pub struct Logger {
    name: String,
}

impl Logger {
    pub fn debug(&self, message: impl std::fmt::Display) {
        write(LogLevel::Debug, &self.name, &message.to_string());
    }

    pub fn info(&self, message: impl std::fmt::Display) {
        write(LogLevel::Info, &self.name, &message.to_string());
    }

    pub fn warning(&self, message: impl std::fmt::Display) {
        write(LogLevel::Warning, &self.name, &message.to_string());
    }

    pub fn error(&self, message: impl std::fmt::Display) {
        write(LogLevel::Error, &self.name, &message.to_string());
    }
}

/// 取 logger（`name` 为空时就是根 logger `voice_mikon`）。
pub fn get_logger(name: &str) -> Logger {
    let full = if name.is_empty() {
        "voice_mikon".to_string()
    } else {
        format!("voice_mikon.{name}")
    };
    Logger { name: full }
}

/// `"voice_mikon.asr.net"` → `"asr.net"`；根 logger `"voice_mikon"` → `"voice_mikon"`。
fn short_name(name: &str) -> &str {
    const PREFIX: &str = "voice_mikon.";
    name.strip_prefix(PREFIX).unwrap_or(name)
}

fn write(level: LogLevel, name: &str, message: &str) {
    let Some(state) = STATE.get() else {
        // 没 setup 过：不写文件，但控制台照样给（否则启动早期的日志全丢）。
        println!("[{}] {} [{}] {}", now_hms(), level.name(), short_name(name), message);
        return;
    };

    let mut guard = state.lock();
    if level < guard.level {
        return;
    }

    let line = format!("[{}] {} [{}] {}", now_hms(), level.name(), short_name(name), message);
    println!("{line}");

    if let Some(file) = guard.file.as_mut() {
        // 文件写失败不影响主流程
        let _ = writeln!(file, "{line}");
        let _ = file.flush();
    }
}

fn now_hms() -> String {
    chrono::Local::now().format("%H:%M:%S").to_string()
}
