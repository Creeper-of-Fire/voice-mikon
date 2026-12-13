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
use std::sync::atomic::{AtomicBool, Ordering};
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

/// 日志文件写失败是否已经报过（**只报一次**，见 [`write`]）。
static FILE_WRITE_FAILURE_REPORTED: AtomicBool = AtomicBool::new(false);

/// 初始化日志，**重复调用只会生效一次**。
///
/// 级别名非法时退回 INFO；日志文件写不了不该拖垮程序（只丢文件那一份），
/// 但打不开这件事本身必须当场报出来 —— 见 [`setup`] 里那条 ERROR 的说明。
pub fn setup(log_file: impl AsRef<Path>, level: &str) {
    let parsed = LogLevel::parse(level);
    let path = log_file.as_ref().to_path_buf();

    STATE.get_or_init(|| {
        let file = match open_log_file(&path) {
            Ok(file) => Some(file),
            Err(error) => {
                // 日志文件打不开 = 之后的日志只在有控制台时看得见，而双击运行时没有控制台，
                // 等于整份日志全丢。这是最难查的一类问题（"程序明明在跑，日志却是空的"），
                // 所以必须在初始化当场说清楚，不能因为"日志写不了不该拖垮程序"就咽下去。
                //
                // 此刻 logger 还没就绪，只能直写控制台 —— 这也是为什么它必须发生在 setup 里：
                // 晚一帧就再没有别的出口能说这句话。
                println!(
                    "[{}] ERROR [log] 日志文件打不开（{}）：{error}；后续日志只在有控制台时可见",
                    now_hms(),
                    path.display()
                );
                None
            }
        };

        Mutex::new(State { level: parsed, file })
    });
}

/// 打开日志文件（必要时先建目录）。
fn open_log_file(path: &Path) -> std::io::Result<File> {
    if let Some(directory) = path.parent() {
        std::fs::create_dir_all(directory)?;
    }
    OpenOptions::new().create(true).append(true).open(path)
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
        // 写失败不影响主流程，但也不能一声不响：磁盘满 / 权限变了之后日志会整份消失，
        // 而"日志没了"恰恰是最难查的那类问题。
        //
        // 只报第一次：写失败一旦发生就会每条都失败，全报等于刷屏。
        // 也不能回头再走 logger 自己 —— 那会无限递归，所以直写控制台。
        if let Err(error) = writeln!(file, "{line}").and_then(|()| file.flush()) {
            if !FILE_WRITE_FAILURE_REPORTED.swap(true, Ordering::SeqCst) {
                println!(
                    "[{}] ERROR [log] 写日志文件失败（后续不再重复报告）：{error}",
                    now_hms()
                );
            }
        }
    }
}

fn now_hms() -> String {
    chrono::Local::now().format("%H:%M:%S").to_string()
}
