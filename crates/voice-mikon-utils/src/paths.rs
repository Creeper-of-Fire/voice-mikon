//! 运行时路径 —— 全部 portable，跟着项目目录走。
//!
//! 约定见仓库根 `AGENTS.md`：配置、日志、缓存一律放在项目目录内部，
//! 不要写到 `%APPDATA%` / `%LOCALAPPDATA%` 等系统位置。
//!
//! 原因：这个仓库里的东西迭代很快、配置格式经常变。把配置放到系统目录里，
//! 旧版本留下的文件会污染新版本，而且它不在项目里，`git status` 看不到，
//! 删掉项目目录它还在 —— 换机器还复现不了。状态跟着代码走才能复现和回滚。

use std::path::{Path, PathBuf};

use crate::log::get_logger;

/// 运行时路径集合（全部从项目根派生）。
pub struct Paths;

impl Paths {
    /// 项目根目录。
    ///
    /// 从当前 exe 往上找**带 `[workspace]` 的 `Cargo.toml`**（那是仓库根）；
    /// 找不到就退回 exe 所在目录。
    ///
    /// 为什么不用 `env!("CARGO_MANIFEST_DIR")`：那是编译期的源码路径，
    /// 发布后的 exe 不在源码目录里，用它会把 data 写到开发机上。
    pub fn project_dir() -> PathBuf {
        let base = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(Path::to_path_buf))
            .unwrap_or_else(|| PathBuf::from("."));

        let mut dir: Option<&Path> = Some(base.as_path());
        while let Some(d) = dir {
            let manifest = d.join("Cargo.toml");
            if manifest.is_file() {
                if let Ok(text) = std::fs::read_to_string(&manifest) {
                    if text.contains("[workspace]") {
                        return d.to_path_buf();
                    }
                }
            }
            dir = d.parent();
        }

        base
    }

    /// 运行时数据目录（配置、日志都在这）。
    ///
    /// 环境变量 `VOICE_MIKON_HOME` 覆盖；否则是 `<项目根>/data`。
    pub fn data_dir() -> PathBuf {
        if let Some(over) = env_path("VOICE_MIKON_HOME") {
            return over;
        }
        Self::project_dir().join("data")
    }

    /// 用户配置文件（`VOICE_MIKON_CONFIG` 可覆盖）。
    pub fn config_path() -> PathBuf {
        if let Some(over) = env_path("VOICE_MIKON_CONFIG") {
            return over;
        }
        Self::data_dir().join("config.json")
    }

    /// 日志文件（`VOICE_MIKON_LOG` 可覆盖）。
    ///
    /// ⚠ 这个路径**不是配置项**：曾经允许配置，结果 `Config.Save()` 把当时的
    /// 绝对路径烧进配置文件，项目目录一改名日志就写到旧位置去了。
    /// 路径永远派生自数据目录 + 环境变量。
    pub fn log_path() -> PathBuf {
        if let Some(over) = env_path("VOICE_MIKON_LOG") {
            return over;
        }
        Self::data_dir().join("voice_input.log")
    }

    /// 通知日志（`data/notify.log`）。
    pub fn notify_log_path() -> PathBuf {
        Self::data_dir().join("notify.log")
    }

    /// 术语表文件（一行一词，`#` 开头是注释）。
    ///
    /// 独立于 config.json —— 术语表经常要增删，放单独文件方便编辑。
    /// 文件不存在是正常情况（没有术语）。
    pub fn hotwords_path() -> PathBuf {
        Self::data_dir().join("hotwords.txt")
    }

    /// `data/.env`（`MINIMAX_API_KEY` 的兜底来源）。
    ///
    /// ⚠ key **绝不进 config.json、绝不进日志**（只报长度）。
    pub fn env_path() -> PathBuf {
        Self::data_dir().join(".env")
    }

    /// 识别结果留档（`data/transcripts/transcripts.jsonl`）—— **高隐私**。
    ///
    /// 用户说出口的原文只进这里，不进通知日志、不进运行日志（见 `voice_mikon_core::transcript`）。
    /// 单独一个目录：用户要清掉自己的话，删这一个目录就够。
    pub fn transcripts_path() -> PathBuf {
        Self::data_dir().join("transcripts").join("transcripts.jsonl")
    }

    /// 录音留存目录（调试用的原始音频）。
    ///
    /// 放在 `data/` 下面，跟着项目走 —— 见 portable 约定。
    pub fn recordings_dir() -> PathBuf {
        Self::data_dir().join("recordings")
    }

    /// WebView2 运行时数据目录。
    ///
    /// WebView2 默认把用户数据（Cookies、缓存、LocalStorage）写到
    /// `%LOCALAPPDATA%`，那违反 portable 约定 —— 项目目录之外的东西
    /// `git status` 看不到、删项目也删不掉。所以显式指到项目内的 `data/`。
    pub fn webview_dir() -> PathBuf {
        Self::data_dir().join("webview")
    }

    /// 确保数据目录存在（建不出来不拖垮程序，但**必须留痕**）。
    ///
    /// 目录建不出来意味着这一路的配置 / 日志 / 录音 / 留档全都写不进去，而那些失败各自
    /// 发生在很久之后（用户下一次改设置、下一次录音），没有这条就串不起来。
    ///
    /// ⚠ 装配链里这一步排在日志初始化**之前**，所以这里发出的 ERROR 走的是控制台那一路
    /// （见 `log::write` 的未初始化分支）；有控制台 / 自检时看得见，双击运行时看不到 ——
    /// 那一档的线索由后面每一次写文件失败的报告补上。
    pub fn ensure_dirs() {
        let dirs = [
            Self::data_dir(),
            Self::recordings_dir(),
            Self::webview_dir(),
            // 留档文件自己也会建目录；这里先建好，装配期就能看见目录在不在。
            Self::transcripts_path().parent().map(Path::to_path_buf).unwrap_or_default(),
        ];
        for dir in dirs {
            // 空路径是"没派生出来"，不是故障：建它只会得到一句无意义的报错。
            if dir.as_os_str().is_empty() {
                continue;
            }
            if let Err(error) = std::fs::create_dir_all(&dir) {
                get_logger("paths").error(format!("建目录 {} 失败: {error}", dir.display()));
            }
        }
    }
}

/// 读一个"路径型"环境变量：空白视为没设。
fn env_path(name: &str) -> Option<PathBuf> {
    let raw = std::env::var(name).ok()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    Some(PathBuf::from(trimmed))
}
