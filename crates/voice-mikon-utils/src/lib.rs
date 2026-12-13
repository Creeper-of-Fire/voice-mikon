//! 横切关注点：日志与运行时路径。
//!
//! 翻译自 `VoiceMikonCSharp.Utils`（`Paths.cs` / `Log.cs`）。
//!
//! 这是依赖图的最底层 —— **不引用本仓库任何其它 crate**。
//! 日志和路径每层都要用，所以住在叶子节点；别把它们搬进 `voice-mikon-core`，
//! 也别在下游自己打日志（Release 下哪都不去）。
//!
//! portable 约定（见仓库根 `AGENTS.md`）：配置、日志、缓存、会话数据一律放在
//! 项目目录内部，不写 `%APPDATA%` / `%LOCALAPPDATA%` / 注册表 / 用户主目录。

pub mod log;
pub mod panic_hook;
pub mod paths;

pub use log::{get_logger, setup as setup_log, LogLevel, Logger};
pub use panic_hook::install_panic_hook;
pub use paths::Paths;
