//! **本地后端**：Qwen3-ASR（transformers + GPU，完全离线）。
//!
//! 翻译自 `VoiceMikonCSharp.Engines/Local/LocalBackend.cs`。
//!
//! 本地推理跑在 **Python 子进程**里（`python/asr_server/asr_server.py`），
//! 主进程只通过 Windows 命名管道发命令收结果 —— 进程内 `import torch` 那几百 MB
//! 常驻内存就是这么省掉的。**不要为了"少一个进程"把 torch 拉回主进程。**
//!
//! 模型常驻显存（子进程里），按热键时零等待；0.6B / 1.7B 可运行时切换。
//! 热词由 [`HotwordSource`]（config 列表 + `data/hotwords.txt`，mtime 热加载）提供，
//! 以**词表数组**发给子进程 —— 拼接成官方 `"Vocabulary: a, b, c."` 格式是子进程的事。

pub mod pipe;

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use parking_lot::Mutex;
use serde_json::json;

use voice_mikon_core::traits::{AsrBackend, AsrError, TranscribeRequest};
use voice_mikon_utils::get_logger;

use crate::hotwords::HotwordSource;
use pipe::{AsrResponse, PipeAsrClient};

/// 管道名前缀。
///
/// ⚠ 与 C# 版的 `voice-mikon-csharp-asr-` **故意不同**：两条线会同时跑，
/// 同名管道会互相撞上（后连的那个连到别人的子进程上）。
const PIPE_PREFIX: &str = "voice-mikon-rust-asr-";

/// 覆盖 Python 解释器的环境变量。
const PYTHON_ENV: &str = "VOICE_MIKON_RUST_PYTHON";

/// 可变状态：全在锁里，因为 trait 要求 `&self` 也能加载 / 识别。
struct State {
    client: Option<PipeAsrClient>,
    ready: bool,
    /// 收到过 fatal 错误 —— 不健康的后端不该被当成可用。
    fatal: bool,
    last_fatal: Option<String>,
    req_counter: u64,
    model_tag: String,
}

/// 本地后端。
pub struct LocalBackend {
    model_root: PathBuf,
    language: Option<String>,
    python_exe: String,
    script_path: PathBuf,
    mock: bool,
    ready_timeout: Duration,
    hotwords: HotwordSource,
    state: Mutex<State>,
}

impl LocalBackend {
    /// 支持的模型规格。
    pub const SUPPORTED_TAGS: [&'static str; 2] = ["0.6B", "1.7B"];

    /// `model_root` 是本地 Qwen3-ASR 权重所在的根目录（其下应有 `Qwen3-ASR-<tag>/`）。
    pub fn new(model_root: impl Into<PathBuf>, model_tag: impl Into<String>) -> Self {
        Self {
            model_root: model_root.into(),
            language: None,
            python_exe: resolve_python_exe(),
            script_path: resolve_script_path(),
            mock: false,
            ready_timeout: Duration::from_secs(300),
            hotwords: HotwordSource::new(None, None),
            state: Mutex::new(State {
                client: None,
                ready: false,
                fatal: false,
                last_fatal: None,
                req_counter: 0,
                model_tag: model_tag.into(),
            }),
        }
    }

    /// 识别语种（`None` = 自动检测）。
    ///
    /// 单次请求的 `TranscribeRequest::language` 优先；这个是构造时的默认值。
    pub fn with_language(mut self, language: Option<String>) -> Self {
        self.language = language;
        self
    }

    /// config.json 的术语表 + 词表文件（默认 `data/hotwords.txt`）。
    pub fn with_hotwords(mut self, config_words: Vec<String>, hotwords_file: Option<PathBuf>) -> Self {
        self.hotwords = HotwordSource::new(Some(config_words), hotwords_file);
        self
    }

    /// Python 解释器（默认取环境变量 `VOICE_MIKON_RUST_PYTHON`，其次系统 `python`）。
    pub fn with_python_exe(mut self, python_exe: impl Into<String>) -> Self {
        self.python_exe = python_exe.into();
        self
    }

    /// `asr_server.py` 路径（默认在仓库里向上找）。
    pub fn with_script_path(mut self, script_path: impl Into<PathBuf>) -> Self {
        self.script_path = script_path.into();
        self
    }

    /// mock 模式（不加载真模型，子进程不 import torch / qwen_asr）。
    pub fn with_mock(mut self, mock: bool) -> Self {
        self.mock = mock;
        self
    }

    /// 连接 / 加载的超时（秒）。
    pub fn with_ready_timeout(mut self, seconds: f64) -> Self {
        self.ready_timeout = Duration::from_secs_f64(seconds.max(1.0));
        self
    }

    /// 当前模型规格。
    pub fn model_tag(&self) -> String {
        self.state.lock().model_tag.clone()
    }

    /// 本地推理子进程是否还活着。
    pub fn process_alive(&self) -> bool {
        self.state
            .lock()
            .client
            .as_mut()
            .map(PipeAsrClient::is_alive)
            .unwrap_or(false)
    }

    /// 最后一次 fatal 错误文案（诊断用）。
    pub fn last_fatal_error(&self) -> Option<String> {
        self.state.lock().last_fatal.clone()
    }

    /// 请求子进程优雅退出（运维 / 诊断用；正常卸载用 [`AsrBackend::unload`]）。
    ///
    /// 退出后 `is_loaded()` 变 false；需要再用本地后端时调 `load()` 重新拉起子进程。
    pub fn stop_server(&self) {
        let mut st = self.state.lock();
        if let Some(client) = st.client.as_mut() {
            // 进程已经没了 —— 照样算退出成功。
            let _ = client.send(&json!({ "cmd": "shutdown" }), None);
        }
        st.ready = false;
    }

    /// 管道名由主进程生成（带 PID + 8 位随机后缀，多实例不打架）。
    pub fn build_pipe_name() -> String {
        format!("{PIPE_PREFIX}{}-{}", std::process::id(), random_suffix())
    }

    /// int16 → 小端裸字节（协议里的音频帧）。
    pub fn to_little_endian_bytes(samples: &[i16]) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(samples.len() * 2);
        for s in samples {
            bytes.extend_from_slice(&s.to_le_bytes());
        }
        bytes
    }

    /// 本地权重目录（`model_root/Qwen3-ASR-<tag>`）。
    fn weights_dir(&self, tag: &str) -> PathBuf {
        self.model_root.join(format!("Qwen3-ASR-{tag}"))
    }

    /// `load` / `switch` 前的本地权重预检。
    ///
    /// **只认本地目录，绝不静默联网下载** —— 缺了就把原因和出路说清楚，
    /// 由用户（或他的 AI 助手）决定下载权重还是走网络后端。
    ///
    /// 为什么在 Rust 侧查：C# 版的 Python 侧 `asr/engine.py` 自己会先查本地目录再 import torch，
    /// 而本分支继承的 `asr/` 是共同祖先版本（`load()` 会回退成 HuggingFace 仓库名 →
    /// `from_pretrained` 直接联网拉几百 MB）。这条预检是拦住它的唯一一道闸。
    ///
    /// mock 模式不查：mock 根本不加载模型，自检时也没有权重目录。
    fn ensure_local_weights(&self, tag: &str) -> Result<(), AsrError> {
        if self.mock {
            return Ok(());
        }

        let local = self.weights_dir(tag);
        if local.is_dir() {
            return Ok(());
        }

        Err(AsrError::Fatal(format!(
            "本地权重缺失:{local} 不存在\n\
             本地后端不会联网下载 —— 请二选一:\n\
             \x20 1) 下载权重后,在 data/config.json 的 model_root 里配好权重根目录\
             (其下应有 Qwen3-ASR-{tag}/ 子目录),国内可用 ModelScope:\n\
             \x20    modelscope download --model Qwen/Qwen3-ASR-{tag} --local_dir \"{local}\"\n\
             \x20 2) 或把后端切成 minimax 网络接口(不需要本地权重,音频会出本机)",
            local = local.display(),
        )))
    }

    /// 确保子进程已启动并连上管道。
    fn ensure_client(&self, st: &mut State) -> Result<(), AsrError> {
        if st.client.as_mut().map(PipeAsrClient::is_alive).unwrap_or(false) {
            return Ok(());
        }

        if let Some(mut old) = st.client.take() {
            old.shutdown();
        }

        st.client = Some(PipeAsrClient::start(
            &Self::build_pipe_name(),
            &self.python_exe,
            &self.script_path,
            self.mock,
            &[],
            self.ready_timeout,
        )?);
        Ok(())
    }

    /// 这次识别要发给子进程的词表数组。
    ///
    /// 请求里带来的词 + 本后端自己的 [`HotwordSource`]（config 列表 + 词表文件），
    /// 合并去重后交给子进程 —— 子进程还会再与它自己那份词表文件合并一次，
    /// **两边都合并，任一侧的词都不会丢**。
    ///
    /// 传数组而不是拼好的串：官方 `"Vocabulary: a, b, c."` 格式由子进程统一拼，
    /// 主进程不拼第二遍（两套拼接逻辑迟早会漂）。
    fn merged_context(&self, request_context: &[String]) -> Vec<String> {
        let mut words: Vec<String> = Vec::new();
        for raw in request_context {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                continue;
            }
            words.push(trimmed.to_string());
        }

        let mut seen: HashSet<String> = words.iter().cloned().collect();
        for w in self.hotwords.effective_words() {
            if seen.insert(w.clone()) {
                words.push(w);
            }
        }

        words
    }

    /// fatal 错误 → 标记后端不健康。
    fn mark_fatal_if_needed(st: &mut State, response: &AsrResponse) {
        if !response.fatal {
            return;
        }

        st.fatal = true;
        st.ready = false;
        st.last_fatal = response.message.clone();
        get_logger("asr").warning(format!(
            "本地后端进入不健康状态: {}",
            response.message.clone().unwrap_or_default()
        ));
    }
}

impl AsrBackend for LocalBackend {
    /// 当前模型的标识（面板显示用）。
    ///
    /// 永远显示本地权重路径 —— 目录不存在也照实显示，**不回退**成 HuggingFace 仓库名：
    /// `load()` 不允许从那里拉取，显示仓库名等于谎称"会自动下载"。
    fn model_id(&self) -> String {
        let tag = self.state.lock().model_tag.clone();
        self.weights_dir(&tag).to_string_lossy().into_owned()
    }

    /// 模型是否就绪。
    ///
    /// 子进程退出 / 收到 fatal 错误 → 立刻变 false。
    fn is_loaded(&self) -> bool {
        let mut st = self.state.lock();
        if !st.ready || st.fatal {
            return false;
        }
        st.client.as_mut().map(PipeAsrClient::is_alive).unwrap_or(false)
    }

    /// 加载模型，返回耗时秒数。
    fn load(&self) -> Result<f64, AsrError> {
        let mut st = self.state.lock();
        let tag = st.model_tag.clone();

        self.ensure_local_weights(&tag)?;
        self.ensure_client(&mut st)?;

        let command = json!({
            "cmd": "load",
            "model_root": self.model_root.to_string_lossy(),
            "tag": tag,
        });
        let response = st
            .client
            .as_mut()
            .ok_or_else(|| AsrError::Fatal("本地推理管道未连接".to_string()))?
            .send(&command, None)?;

        if response.kind == "error" {
            Self::mark_fatal_if_needed(&mut st, &response);
            return Err(response_error(&response, "本地模型加载失败"));
        }

        if response.kind != "ready" {
            return Err(AsrError::Fatal(format!(
                "本地模型加载返回了意外响应: {}",
                response.kind
            )));
        }

        st.ready = true;
        st.fatal = false;
        st.last_fatal = None;
        let elapsed = response.elapsed.unwrap_or(0.0);
        get_logger("asr").info(format!("模型加载完成,耗时 {elapsed:.1}s"));
        Ok(elapsed)
    }

    /// 切换模型规格（重新加载），返回耗时秒数。
    fn switch_model(&self, tag: &str) -> Result<f64, AsrError> {
        if !Self::SUPPORTED_TAGS.contains(&tag) {
            return Err(AsrError::Request(format!("不支持的模型规格: {tag}")));
        }

        let mut st = self.state.lock();
        self.ensure_local_weights(tag)?;
        self.ensure_client(&mut st)?;

        let response = st
            .client
            .as_mut()
            .ok_or_else(|| AsrError::Fatal("本地推理管道未连接".to_string()))?
            .send(&json!({ "cmd": "switch", "tag": tag }), None)?;

        if response.kind == "error" {
            Self::mark_fatal_if_needed(&mut st, &response);
            return Err(response_error(&response, "切换模型失败"));
        }

        if response.kind != "loaded" {
            return Err(AsrError::Request(format!(
                "切换模型返回了意外响应: {}",
                response.kind
            )));
        }

        st.model_tag = tag.to_string();
        Ok(response.elapsed.unwrap_or(0.0))
    }

    /// 卸载模型，**连子进程一起结束**。
    ///
    /// 切到网络后端时走这条路 —— 本地模型常驻显存是几 GB，不卸掉的话"切到网络省显存"
    /// 就是空话。进程外推理下"空壳 Python 进程"没有意义：torch 运行时自己还占几百 MB，
    /// 所以连进程一起还回去（与 C# 版一致）。需要再用时调 `load()` 重新拉起。
    fn unload(&self) {
        let mut st = self.state.lock();

        if let Some(client) = st.client.as_mut() {
            match client.send(&json!({ "cmd": "unload" }), None) {
                Ok(response) if response.kind == "error" => {
                    Self::mark_fatal_if_needed(&mut st, &response);
                }
                // 进程已经没了 / 管道断了 —— 卸载照样算成功。
                _ => {}
            }
        }

        if let Some(mut client) = st.client.take() {
            client.shutdown();
        }
        st.ready = false;
    }

    /// 识别音频，返回文本。
    ///
    /// `req.sample_rate` 是**传入音频的实际采样率**（设备原生率，通常 48 kHz）。
    /// 重采样到 16 kHz 由 `qwen_asr` 内部用 librosa 完成 —— 不要在外面自己降采样
    /// （线性插值没有抗混叠滤波）。
    ///
    /// 音频以 int16 裸帧（管道里小端）发给 Python 侧，那边再转成 [-1, 1] 的 float32
    /// 交给 qwen_asr（**必须是浮点** —— librosa 只接受浮点）。
    fn transcribe(&self, req: &TranscribeRequest) -> Result<String, AsrError> {
        if req.samples.is_empty() {
            return Ok(String::new());
        }

        let mut st = self.state.lock();
        if !st.ready || st.fatal {
            return Err(AsrError::Request("模型尚未加载".to_string()));
        }

        st.req_counter += 1;
        let req_id = st.req_counter.to_string();
        let context = self.merged_context(&req.context);
        let language = req.language.clone().or_else(|| self.language.clone());

        let command = json!({
            "cmd": "transcribe",
            "req_id": req_id,
            "sample_rate": req.sample_rate,
            "language": language,
            "context": context,
            "n_samples": req.samples.len(),
        });
        let audio = Self::to_little_endian_bytes(&req.samples);

        let response = st
            .client
            .as_mut()
            .ok_or_else(|| AsrError::Fatal("本地推理管道未连接".to_string()))?
            .send(&command, Some(&audio))?;

        if response.kind == "error" {
            Self::mark_fatal_if_needed(&mut st, &response);
            return Err(response_error(&response, "识别失败"));
        }

        if response.kind != "result" {
            return Err(AsrError::Request(format!(
                "识别返回了意外响应: {}",
                response.kind
            )));
        }

        if response.req_id.as_deref() != Some(req_id.as_str()) {
            return Err(AsrError::Request(format!(
                "识别响应 req_id 不匹配(期望 {req_id},实际 {})",
                response.req_id.clone().unwrap_or_default()
            )));
        }

        Ok(response.text.unwrap_or_default())
    }
}

impl Drop for LocalBackend {
    fn drop(&mut self) {
        self.unload();
    }
}

/// 响应的 `error` → `AsrError`。
///
/// `fatal: true` = 后端**整体不可用**；`fatal: false` = 单次请求失败，后端还活着。
fn response_error(response: &AsrResponse, fallback: &str) -> AsrError {
    let message = response.message.clone().unwrap_or_else(|| fallback.to_string());
    if response.fatal {
        AsrError::Fatal(message)
    } else {
        AsrError::Request(message)
    }
}

/// Python 解释器：环境变量 `VOICE_MIKON_RUST_PYTHON` 优先，其次系统 `python`。
fn resolve_python_exe() -> String {
    std::env::var(PYTHON_ENV)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "python".to_string())
}

/// 从 exe 所在目录向上找 `python/asr_server/asr_server.py`（最多 6 层）。
fn resolve_script_path() -> PathBuf {
    let base = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| PathBuf::from("."));

    let mut dir: Option<&Path> = Some(base.as_path());
    for _ in 0..6 {
        let Some(current) = dir else { break };
        let candidate = current.join("python").join("asr_server").join("asr_server.py");
        if candidate.is_file() {
            return candidate;
        }
        dir = current.parent();
    }

    base.join("python").join("asr_server").join("asr_server.py")
}

/// 8 位随机后缀（十六进制）。
///
/// 不引 `rand`：`RandomState` 的种子本来就来自操作系统，够用了。
fn random_suffix() -> String {
    use std::collections::hash_map::RandomState;
    use std::hash::{BuildHasher, Hasher};
    use std::time::{SystemTime, UNIX_EPOCH};

    let mut hasher = RandomState::new().build_hasher();
    hasher.write_u64(std::process::id() as u64);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    hasher.write_u128(nanos);
    format!("{:08x}", hasher.finish() as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// zlib 口径的 crc32（mock 子进程回的就是这个值）。
    fn crc32(data: &[u8]) -> u32 {
        let mut crc = 0xFFFF_FFFFu32;
        for b in data {
            crc ^= *b as u32;
            for _ in 0..8 {
                let mask = (crc & 1).wrapping_neg();
                crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
            }
        }
        !crc
    }

    /// 前缀是跨线约定：与 C# 版的 `voice-mikon-csharp-asr-` 刻意不同，两条线同时跑时
    /// 同名管道会互相撞上（后连的那个会连到别人的子进程上）。
    ///
    /// 后缀的**格式**不锁：管道名由主进程整体生成、经 `--pipe` 交给子进程，子进程只用整串
    /// 建管道、不解析后缀（`python/asr_server/asr_server.py` 的 `serve()` 只判断有没有带
    /// `\\.\\pipe\` 路径前缀），所以"8 位十六进制"是实现选择。真正要保证的是两个实例不撞名。
    #[test]
    fn 管道名带前缀且不同实例不冲突() {
        let first = LocalBackend::build_pipe_name();
        let second = LocalBackend::build_pipe_name();
        assert!(first.starts_with("voice-mikon-rust-asr-"));
        assert_ne!(first, second, "两次生成的管道名相同，多实例会连到别人的子进程上");
    }

    #[test]
    fn 小端裸帧() {
        assert_eq!(LocalBackend::to_little_endian_bytes(&[0x0102, -2]), vec![0x02, 0x01, 0xFE, 0xFF]);
    }

    /// mock 往返：验证 IPC 真的能通、音频原样到达。
    ///
    /// 需要系统 python + 仓库里的 `python/asr_server/asr_server.py`：
    /// `cargo test -p voice-mikon-engines -- --ignored`
    #[test]
    #[ignore = "需要系统 python 与 asr_server.py"]
    fn mock_往返_音频原样到达() {
        let backend = LocalBackend::new(std::env::temp_dir(), "0.6B").with_mock(true);
        backend.load().expect("mock load");
        assert!(backend.is_loaded());

        let samples: Vec<i16> = (0..1600).map(|i| ((i * 37) % 30000) as i16 - 15000).collect();
        let text = backend
            .transcribe(&TranscribeRequest {
                samples: samples.clone(),
                sample_rate: 16000,
                language: None,
                context: vec!["测试词".to_string()],
            })
            .expect("mock transcribe");

        let bytes = LocalBackend::to_little_endian_bytes(&samples);
        assert_eq!(text, format!("[mock:{}:{:08x}]", samples.len(), crc32(&bytes)));

        backend.unload();
        assert!(!backend.is_loaded());
    }
}
