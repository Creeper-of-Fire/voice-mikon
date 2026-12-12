//! 热词来源：config 列表 + 词表文件的**双来源合并去重**。
//!
//! 翻译自 `VoiceMikonCSharp.Engines/AsrBackend.cs` 的 `HotwordSource`。
//!
//! **词表以用户在 `data/hotwords.txt` 的编辑为准** —— 自动打分只是排序建议，
//! 这条通道只负责"把用户写的词原样送进模型"，不要在这里加筛选逻辑。
//!
//! 词表文件**每次识别时**检查 mtime：变了才重读，所以改完立即生效、不用重启。
//! "每次识别都 stat 一下"是对的，"每次识别都重读一遍文件"是浪费。

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use parking_lot::Mutex;

use voice_mikon_utils::get_logger;

/// 词表文件的 mtime 缓存：命中就不重读。
#[derive(Default)]
struct FileCache {
    mtime: Option<SystemTime>,
    words: Vec<String>,
}

/// 热词来源（config 列表 + 词表文件）。
pub struct HotwordSource {
    /// config.json 里配的术语表。
    config_words: Vec<String>,
    /// 术语表文件（`None` = 不读文件）。
    hotwords_file: Option<PathBuf>,
    cache: Mutex<FileCache>,
}

impl HotwordSource {
    /// `config_words` 来自 config.json 的 `hotwords` 字段；
    /// `hotwords_file` 默认是 `data/hotwords.txt`（空串 / 空白按"不读文件"处理，
    /// 与 C# 的 `string.IsNullOrWhiteSpace` 同口径）。
    pub fn new(config_words: Option<Vec<String>>, hotwords_file: Option<PathBuf>) -> Self {
        Self {
            config_words: config_words.unwrap_or_default(),
            hotwords_file: hotwords_file.filter(|p| !p.as_os_str().is_empty()),
            cache: Mutex::new(FileCache::default()),
        }
    }

    /// 词表文件路径（`None` = 不读文件）。
    pub fn hotwords_file(&self) -> Option<&Path> {
        self.hotwords_file.as_deref()
    }

    /// 合并两个来源的热词：构造时传入的 + 词表文件的。
    ///
    /// 去重口径与 Python / C# 版**逐字一致**：
    /// * config 列表内部**不去重**（那边是 `[w.strip() for w in self.hotwords ...]`，
    ///   只滤空、不去重）；
    /// * 词表文件内部的重复由文件读取时去掉；
    /// * 词表文件的词相对**已经收集到的全部词**去重后再追加。
    pub fn effective_words(&self) -> Vec<String> {
        let file_words = self.refresh_file_words();

        let mut words: Vec<String> = Vec::new();
        for raw in &self.config_words {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                continue;
            }
            words.push(trimmed.to_string());
        }

        let mut seen: HashSet<String> = words.iter().cloned().collect();
        for w in file_words {
            if seen.insert(w.clone()) {
                words.push(w);
            }
        }

        words
    }

    /// 拼成 context biasing 提示串（官方格式 `"Vocabulary: a, b, c."`）。
    ///
    /// 格式必须对：模型在 SFT 阶段就是用这种格式训练上下文偏置的，
    /// 自己编一句提示效果会打折。没有词就返回空串。
    pub fn build_context(&self) -> String {
        let words = self.effective_words();
        if words.is_empty() {
            return String::new();
        }

        format!("Vocabulary: {}.", words.join(", "))
    }

    /// 按 mtime 检查词表文件，变了才重读。
    ///
    /// ⚠ 与 Python / C# 版一致的行为：文件**不存在**（或不可访问）时走的是
    /// `except OSError: pass` 分支 —— 缓存里的旧词**继续生效**，不会因为文件被删
    /// 就把词表清空。这条看着像 bug，但它是实际行为，这里如实翻译。
    fn refresh_file_words(&self) -> Vec<String> {
        let Some(path) = self.hotwords_file.as_deref() else {
            return Vec::new();
        };

        let mut cache = self.cache.lock();

        // 文件不存在 / 不可访问 —— 不是错误，保留旧缓存。
        let Ok(meta) = fs::metadata(path) else {
            return cache.words.clone();
        };
        let Ok(mtime) = meta.modified() else {
            return cache.words.clone();
        };

        if cache.mtime == Some(mtime) {
            // mtime 没变 —— 命中缓存，不重读。
            return cache.words.clone();
        }

        cache.words = Self::load_hotwords_file(path);
        cache.mtime = Some(mtime);
        cache.words.clone()
    }

    /// 读术语表文件（一行一词，`#` 开头是注释，空行忽略，文件内去重）。
    ///
    /// 文件不存在是正常情况 —— 没有术语而已，不算错误。
    pub fn load_hotwords_file(path: &Path) -> Vec<String> {
        if !path.is_file() {
            return Vec::new();
        }

        let text = match fs::read_to_string(path) {
            Ok(t) => t,
            Err(ex) => {
                get_logger("asr").warning(format!("术语表 {} 读取失败: {ex}", path.display()));
                return Vec::new();
            }
        };

        let mut words: Vec<String> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        for raw in text.split('\n') {
            let w = raw.trim();
            if w.is_empty() || w.starts_with('#') {
                continue;
            }

            if seen.insert(w.to_string()) {
                words.push(w.to_string());
            }
        }

        words
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_内部不去重_文件词相对全部词去重() {
        let dir = std::env::temp_dir().join(format!("voice-mikon-hotwords-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("hotwords.txt");
        std::fs::write(&file, "# 注释\n甲\n\n乙\n甲\n").unwrap();

        let src = HotwordSource::new(
            Some(vec!["甲".into(), "  ".into(), "丙".into(), "丙".into()]),
            Some(file.clone()),
        );

        // config 列表原样（不去重、只滤空），文件词只补没见过的。
        assert_eq!(src.effective_words(), vec!["甲", "丙", "丙", "乙"]);
        assert_eq!(src.build_context(), "Vocabulary: 甲, 丙, 丙, 乙.");

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn 文件被删后旧词继续生效() {
        let dir = std::env::temp_dir().join(format!("voice-mikon-hotwords-del-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("hotwords.txt");
        std::fs::write(&file, "甲\n").unwrap();

        let src = HotwordSource::new(None, Some(file.clone()));
        assert_eq!(src.effective_words(), vec!["甲"]);

        std::fs::remove_file(&file).unwrap();
        // 与 Python / C# 版一致：文件没了不清空词表。
        assert_eq!(src.effective_words(), vec!["甲"]);

        std::fs::remove_dir_all(&dir).ok();
    }
}
