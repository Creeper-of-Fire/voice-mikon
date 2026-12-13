//! MiniMax **网络后端**（asr-1.0，multipart 上传音频）。
//!
//! 翻译自 `VoiceMikonCSharp.Engines/Minimax/MinimaxBackend.cs`。
//!
//! ```text
//! POST https://api.minimax.cn/v1/speech_to_text
//! Authorization: Bearer $MINIMAX_API_KEY
//! language: <BCP-47 标签，可选；不传或传空 = 混合语言识别>
//! multipart/form-data:
//!     model=asr-1.0
//!     file=<WAV bytes>
//!     response_format=json
//!     stream=false
//! ```
//!
//! 几个刻意的选择：
//!
//! - **API Key 从环境变量 `MINIMAX_API_KEY` 或 `data/.env` 文件读**（前者临时覆盖，
//!   后者持久存储），绝不进 config.json —— 配置文件会被用户手工编辑、截图、分享。
//!   缺 key 就明确报错，**不静默回落到本地**（那会让用户以为在用网络）。
//! - **key 绝不进日志**：需要提及时只报长度（够判断"配没配上"），
//!   打码串本身也还是进了日志文件 —— 干脆别提。
//! - **串行锁**：每后端实例一条 FIFO 队列，所有出网请求排队。MiniMax 的并发配额是
//!   CONN=2，而预览位和最终位共用同一颗后端实例，一次只放一个请求出去 ——
//!   天然落在配额之内，也不会让"分句预览"的请求和"最终整段"的请求互相抢。
//! - **429 指数退避重试 2 次**（0.5s / 1.5s）：限流是暂时的，直接报错会让用户白白重说一遍。
//! - **热词不注入**：MiniMax 没有 context biasing 入口 —— 见 [`MinimaxBackend::build_context`]。
//!   切换成功的通知里会**明说**这件事，不静默装支持。
//! - **重采样用多相 FIR**（带抗混叠低通），理由与本地引擎一致，见 [`crate::dsp::resample`]。

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Mutex;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use voice_mikon_core::traits::{AsrBackend, AsrError, TranscribeRequest};
use voice_mikon_utils::{get_logger, Paths};

use crate::dsp::{encode_wav, normalize_level, resample, to_float32, GainLimit};

/// API Key 的环境变量名（临时覆盖/测试用；日常持久存储在 `data/.env`）。
pub const API_KEY_ENV: &str = "MINIMAX_API_KEY";

/// key 的持久存储文件（相对项目 data/ 目录）。
///
/// 文件格式：每行 `KEY=VALUE`，`#` 开头是注释。放文件而不是注册表环境变量：
/// 暴露面小（不会被任意进程的用户环境块读到），且跟着项目目录走（portable）。
pub const ENV_FILE_NAME: &str = ".env";

/// 端点前缀：国内站是 api.minimax.cn，海外站改成 https://api.minimax.io。
pub const DEFAULT_BASE_URL: &str = "https://api.minimax.cn";

/// 默认模型（官方目前只对外提供 asr-1.0）。
pub const DEFAULT_MODEL: &str = "asr-1.0";

/// 网络后端要求（也是最通用的组合）：单声道 / 16 kHz / 16-bit PCM WAV。
pub const TARGET_RATE: u32 = 16000;

/// 官方限制：单次 ≤500 秒。
pub const MAX_DURATION_SECONDS: f64 = 500.0;

/// 官方限制：单次 ≤50 MB。
pub const MAX_BYTES: usize = 50 * 1024 * 1024;

/// 429 限流的退避节奏（秒）：第 1 次等 0.5s，第 2 次等 1.5s。
pub const RETRY_DELAYS: [f64; 2] = [0.5, 1.5];

/// 单次请求超时（秒）的默认值。给得比最长的音频还长一点，免得慢网络被误杀。
pub const DEFAULT_TIMEOUT: f64 = 60.0;

/// 上传音频在 multipart 表单里的字段名。
///
/// `build_form` 与请求日志共用这一个常量：日志里写的字段名必须就是实际发出去的那个，
/// 两处各写各的迟早对不上。
const FILE_FIELD_NAME: &str = "file";

/// 上传文件名（有的服务端会拿扩展名判格式）。
const UPLOAD_FILE_NAME: &str = "audio.wav";

/// 上传文件的 MIME（与文件名配套，同样被 `build_form` 与日志共用）。
const UPLOAD_MIME: &str = "audio/wav";

/// 语种请求头的名字（官方要求放在 header，不是表单字段）。
const LANGUAGE_HEADER_NAME: &str = "language";

/// 官方支持的语种标签（BCP-47）。
///
/// 与文档列出的 20 个值一一对应：
/// <https://platform.minimax.cn/docs/api-reference/speech-to-text>
const SUPPORTED_LANGUAGES: [&str; 20] = [
    "zh", "yue", "en", "ja", "ko", "th", "vi", "id", "ms", "fil", "ar", "tr", "fr",
    "de", "es", "it", "pt", "pl", "ru", "uk",
];

/// 响应原文写进日志时保留的字符数上限。
///
/// 2 KB 足够看清错误信封 / 限流说明 / 空 text 这些关键结构，又不会让一次异常响应
/// 把日志文件顶大。
const LOG_BODY_MAX_CHARS: usize = 2048;

/// 日志里替掉密钥的占位串。
const REDACTED_SECRET_MARK: &str = "[已隐去密钥]";

/// MiniMax 网络后端。
pub struct MinimaxBackend {
    model: String,
    base_url: String,
    timeout: Duration,
    /// 显式指定的 data 目录（测试用）；`None` = `Paths::data_dir()`。
    data_dir: Option<PathBuf>,
    ready: AtomicBool,
    state: Mutex<State>,
}

struct State {
    api_key: Option<String>,
    session: Option<Session>,
}

/// 一条 HTTP 会话 = 一颗专属工作线程 + FIFO 队列。
///
/// **为什么不用一把锁 + 同步阻塞的客户端**：`AsrBackend::transcribe` 是同步接口，
/// 而调用方可能是任意线程（预览线程 / 识别线程）。把 tokio 运行时和客户端关在
/// 一颗专属线程里，调用方只需要"投递 + 等回信"，既不会踩"运行时里再起运行时"，
/// 队列本身还天然就是 C# 版那把串行锁（`SemaphoreSlim`）。
struct Session {
    jobs: Sender<Job>,
    /// 随会话一起析构（线程被分离，不 join —— 见 [`MinimaxBackend::unload`]）。
    _worker: JoinHandle<()>,
}

enum Job {
    Post(PostJob),
    Shutdown,
}

struct PostJob {
    url: String,
    authorization: String,
    /// 语种请求头的值；`None` = 不发这个头（混合语言识别）。
    language: Option<String>,
    fields: Vec<(String, String)>,
    file_name: String,
    file_bytes: Vec<u8>,
    reply: Sender<Transport>,
}

/// 传输层的结果（把 reqwest 的错误翻译成能直接写进通知的两档）。
enum Transport {
    Response { status: u16, body: String },
    Timeout(String),
    Failed(String),
}

impl MinimaxBackend {
    /// 造一颗**未加载**的后端。`model` / `base_url` 传空串则用默认值。
    pub fn new(model: impl Into<String>, base_url: impl Into<String>) -> Self {
        let model = model.into();
        let base_url = base_url.into();

        Self {
            model: if model.is_empty() {
                DEFAULT_MODEL.to_string()
            } else {
                model
            },
            // 尾部斜杠要去掉：拼 `/v1/speech_to_text` 时不能变成双斜杠。
            base_url: if base_url.is_empty() {
                DEFAULT_BASE_URL.to_string()
            } else {
                base_url.trim_end_matches('/').to_string()
            },
            timeout: Duration::from_secs_f64(DEFAULT_TIMEOUT),
            data_dir: None,
            ready: AtomicBool::new(false),
            state: Mutex::new(State {
                api_key: None,
                session: None,
            }),
        }
    }

    /// 显式给 key（测试 / 装配层注入）；不给就在 `load` 时从环境变量 / `data/.env` 读。
    pub fn with_api_key(self, key: impl Into<String>) -> Self {
        {
            let mut state = self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            state.api_key = Some(key.into());
        }
        self
    }

    /// 单次请求超时（秒）。
    pub fn with_timeout(mut self, seconds: f64) -> Self {
        self.timeout = Duration::from_secs_f64(seconds);
        self
    }

    /// 指到别的 data 目录（测试用；日常走 `Paths::data_dir()`）。
    pub fn with_data_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.data_dir = Some(dir.into());
        self
    }

    /// MiniMax **没有** context biasing 通道 —— 热词一律不注入。
    ///
    /// 返回空串而不是"忘了调用"：这一路哪天不小心把词表塞进请求，
    /// 拿到的是空串，不会悄悄把词表发出去。用户能不能用热词，
    /// 在切换成功的通知里**明说**，不静默装支持。
    pub fn build_context(&self) -> String {
        String::new()
    }

    /// 取 MiniMax 的 API Key：进程环境变量优先，`data/.env` 文件兜底。
    ///
    /// 优先级是有意的：环境变量是**临时通道**（测试换 key、CI 注入），
    /// `data/.env` 才是**持久真相** —— 用户不用往系统里写任何东西。
    /// 手写的极简解析（键=值、`#` 注释、容忍引号），不引 dotenv。
    ///
    /// `data_dir` 不传就用 `Paths::data_dir()`（`VOICE_MIKON_HOME` 可覆盖）。
    /// 传参只是为了测试能指向临时目录。
    pub fn load_api_key(data_dir: Option<&Path>) -> String {
        if let Ok(raw) = std::env::var(API_KEY_ENV) {
            let trimmed = raw.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }

        let dir = data_dir.map(Path::to_path_buf).unwrap_or_else(Paths::data_dir);
        let env_file = dir.join(ENV_FILE_NAME);
        let text = match std::fs::read_to_string(&env_file) {
            Ok(text) => text,
            // 文件不存在是正常情况（还没配 key），不是错误。
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return String::new(),
            Err(err) => {
                get_logger("asr.net").warning(format!("读取 {ENV_FILE_NAME} 失败: {err}"));
                return String::new();
            }
        };

        let prefix = format!("{API_KEY_ENV}=");
        for raw in text.lines() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }

            if let Some(value) = line.strip_prefix(&prefix) {
                return value.trim().trim_matches(|c| c == '"' || c == '\'').to_string();
            }
        }

        String::new()
    }

    fn lock_state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

impl Default for MinimaxBackend {
    fn default() -> Self {
        Self::new(DEFAULT_MODEL, DEFAULT_BASE_URL)
    }
}

impl AsrBackend for MinimaxBackend {
    fn model_id(&self) -> String {
        self.model.clone()
    }

    fn is_loaded(&self) -> bool {
        self.ready.load(Ordering::SeqCst)
    }

    /// 检查 API Key、建好会话，返回耗时秒数。
    ///
    /// **这一步就会失败**：没配 key 就直接报错，不让用户以为网络后端能用。
    fn load(&self) -> Result<f64, AsrError> {
        let started = Instant::now();

        let explicit = self.lock_state().api_key.clone();
        let key = explicit.unwrap_or_else(|| Self::load_api_key(self.data_dir.as_deref()));
        let key = key.trim().to_string();
        if key.is_empty() {
            return Err(AsrError::Fatal(format!(
                "未配置 {API_KEY_ENV} —— MiniMax 后端不可用。\
                 把 key 写进 data/{ENV_FILE_NAME}({API_KEY_ENV}=...)\
                 或设置同名环境变量后重试(本地后端不受影响)"
            )));
        }

        {
            let mut state = self.lock_state();
            // 已经有会话就复用（C# 版是 `_client ??= new HttpClient()`）。
            if state.session.is_none() {
                let (jobs, queue) = mpsc::channel::<Job>();
                let timeout = self.timeout;
                let worker = std::thread::Builder::new()
                    .name("voice-mikon-minimax-http".to_string())
                    .spawn(move || worker_loop(queue, timeout))
                    .map_err(|err| {
                        AsrError::Fatal(format!("MiniMax HTTP 工作线程启动失败: {err}"))
                    })?;
                state.session = Some(Session {
                    jobs,
                    _worker: worker,
                });
            }
            state.api_key = Some(key.clone());
        }

        self.ready.store(true, Ordering::SeqCst);

        // **只报 key 的长度** —— key 本身绝不能进日志。
        get_logger("asr.net").info(format!(
            "MiniMax 后端就绪: {} ({}, key 长度 {})",
            self.model,
            self.base_url,
            key.chars().count()
        ));

        Ok(started.elapsed().as_secs_f64())
    }

    /// MiniMax 没有本地模型规格可切 —— 换后端不是这里的事。
    ///
    /// 返 `Request` 而不是 `Fatal`：后端本身还活着，只是这次请求没有意义，
    /// 由上层发 `model_switch_failed` 通知。
    fn switch_model(&self, _tag: &str) -> Result<f64, AsrError> {
        Err(AsrError::Request(
            "MiniMax 后端不支持切换模型规格(没有本地权重可切)".to_string(),
        ))
    }

    /// 关掉 HTTP 会话（切回本地时走这条路）。
    fn unload(&self) {
        self.ready.store(false, Ordering::SeqCst);

        let session = self.lock_state().session.take();
        if let Some(session) = session {
            // 只发停止信号、**不等**在途请求：卸载不该被一次 60s 的网络请求卡住。
            // 队列是 FIFO，已经排进去的活儿会做完再退出（回信没人收就丢掉）。
            let _ = session.jobs.send(Job::Shutdown);
        }
    }

    /// 把音频发给 MiniMax，返回识别文本。
    ///
    /// 同一段音频既可能来自最终位（整段），也可能来自分句预览（一句一段）——
    /// 这个方法对两者一视同仁，消费者只认同一个契约。
    fn transcribe(&self, req: &TranscribeRequest) -> Result<String, AsrError> {
        if req.samples.is_empty() {
            // 空音频直接返回空串（与 C# 版同序：早于"尚未加载"的检查）。
            //
            // 这条路会产出"空结果"却一个请求都没发 —— 不记的话，日志里空结果的原因
            // 就只能靠猜（是没发请求，还是 API 回了空）。
            get_logger("asr.net").warning(
                "MiniMax 收到空音频(0 样本),未发请求,直接返回空文本 text=\"\"",
            );
            return Ok(String::new());
        }

        if !self.ready.load(Ordering::SeqCst) {
            return Err(AsrError::Fatal("MiniMax 后端尚未加载".to_string()));
        }

        let started = Instant::now();
        let src_rate = if req.sample_rate == 0 {
            TARGET_RATE
        } else {
            req.sample_rate
        };

        let wav = to_float32(&req.samples);
        let mut wav16 = resample(&wav, src_rate, TARGET_RATE)?;
        // 整段电平归一化：只改幅度，不动时长、不删样本（见 `normalize_level`）。
        let level = normalize_level(&mut wav16);
        let payload = encode_wav(&wav16, TARGET_RATE);
        let duration_seconds = req.samples.len() as f64 / src_rate as f64;
        check_limits(duration_seconds, payload.len())?;

        // ⚠ `req.context` 一律**不注入**：MiniMax 没有 context biasing 入口
        // （见 `build_context`）。词表在这一路是死路，别哪天顺手把它塞进表单。
        let (jobs, key, authorization) = {
            let state = self.lock_state();
            let jobs = state.session.as_ref().map(|session| session.jobs.clone());
            let key = state.api_key.clone().unwrap_or_default();
            (jobs, key.clone(), format!("Bearer {key}"))
        };
        let Some(jobs) = jobs else {
            return Err(AsrError::Fatal("MiniMax 后端尚未加载".to_string()));
        };

        let language_header = match select_language_header(req.language.as_deref()) {
            Ok(header) => header,
            Err(tag) => {
                get_logger("asr.net").warning(format!(
                    "配置的语种 {tag} 不在 MiniMax 支持列表里，本次不传 language 请求头（退回混合语言识别）"
                ));
                None
            }
        };

        let url = format!("{}/v1/speech_to_text", self.base_url);
        let fields = vec![
            ("model".to_string(), self.model.clone()),
            ("response_format".to_string(), "json".to_string()),
            ("stream".to_string(), "false".to_string()),
        ];
        // 电平跟着请求一起进日志：空结果时得能一眼看出"发过去的电平够不够"。
        let level_summary = match level {
            Some(report) => format!(
                "上传电平=原始 RMS {:.1}/峰值 {:.1} dBFS 增益 {:+.1}dB → RMS {:.1}/峰值 {:.1} dBFS 限制={}",
                report.original_rms,
                report.original_peak,
                report.applied_gain,
                report.final_rms,
                report.final_peak,
                describe_gain_limit(report.limit),
            ),
            None => "上传电平=未归一化(空音频或全静音)".to_string(),
        };
        // 请求侧只拼一次：不管请求有没有回来，日志里都带着同一份"发出去的是什么"。
        let request_summary = format!(
            "调用方线程={} 音频={duration_seconds:.2}s 采样率={src_rate}Hz(上传 {TARGET_RATE}Hz) WAV={} 字节 url={url} multipart字段=[{}] {level_summary} {}",
            caller_thread_name(),
            payload.len(),
            describe_multipart_fields(&fields),
            describe_language(language_header.as_deref()),
        );

        let (reply, answer) = mpsc::channel();
        let job = Job::Post(PostJob {
            url,
            authorization,
            language: language_header,
            fields,
            // 文件名给个正经的：有的服务端会拿扩展名判格式。
            file_name: UPLOAD_FILE_NAME.to_string(),
            file_bytes: payload,
            reply,
        });

        let log = get_logger("asr.net");
        if jobs.send(job).is_err() {
            log.warning(format!(
                "MiniMax 请求没能发出(会话已关闭) | {request_summary}"
            ));
            return Err(AsrError::Request("MiniMax HTTP 会话已关闭".to_string()));
        }

        let Ok(transport) = answer.recv() else {
            log.warning(format!(
                "MiniMax 请求没有回信(会话异常结束) | {request_summary} 耗时={:.2}s",
                started.elapsed().as_secs_f64()
            ));
            return Err(AsrError::Request("MiniMax HTTP 会话异常结束".to_string()));
        };
        let elapsed = started.elapsed().as_secs_f64();

        let (status, body) = match transport {
            Transport::Response { status, body } => (status, body),
            Transport::Timeout(detail) => {
                log.warning(format!(
                    "MiniMax 请求超时 | {request_summary} 耗时={elapsed:.2}s 超时上限={:.0}s 详情={detail}",
                    self.timeout.as_secs_f64()
                ));
                return Err(AsrError::Request(format!(
                    "网络请求超时({:.0}s):{detail}",
                    self.timeout.as_secs_f64()
                )));
            }
            Transport::Failed(detail) => {
                log.warning(format!(
                    "MiniMax 请求失败(没拿到 HTTP 响应) | {request_summary} 耗时={elapsed:.2}s 详情={detail}"
                ));
                return Err(AsrError::Request(format!("网络请求失败:{detail}")));
            }
        };

        let body_for_log = response_body_for_log(&body, &key);
        let parse_path = describe_response_shape(&body);

        if status != 200 {
            let error = error_from(&body, status);
            log.warning(format!(
                "MiniMax 响应非 200 | {request_summary} HTTP={status} 耗时={elapsed:.2}s 解析路径={parse_path} 错误信封={error} 响应原文={body_for_log}"
            ));
            return Err(error);
        }

        let text = match parse_text(&body) {
            Ok(text) => text,
            Err(error) => {
                log.warning(format!(
                    "MiniMax 响应解析失败 | {request_summary} HTTP={status} 耗时={elapsed:.2}s 解析路径={parse_path} 错误={error} 响应原文={body_for_log}"
                ));
                return Err(error);
            }
        };

        if text.is_empty() {
            // 空结果以前和成功一样是 INFO、一样叫"识别完成"，日志里根本看不出有一半
            // 请求没认出字。空结果一律 WARNING，并且必须带上响应原文和解析路径 ——
            // 没有这两样，就分不清是 API 回了空 text 还是我们解析时把 text 弄丢了。
            log.warning(format!(
                "MiniMax 识别结果为空 text=\"\" | {request_summary} HTTP={status} 耗时={elapsed:.2}s 解析路径={parse_path} 响应原文={body_for_log}"
            ));
        } else {
            log.info(format!(
                "MiniMax 识别完成 text=\"{text}\" | {request_summary} HTTP={status} 耗时={elapsed:.2}s 解析路径={parse_path} 响应原文={body_for_log}"
            ));
        }

        Ok(text)
    }
}

/// 对照官方的单次上限（≤500 秒 / ≤50 MB）。
fn check_limits(duration: f64, size: usize) -> Result<(), AsrError> {
    if duration > MAX_DURATION_SECONDS {
        return Err(AsrError::Request(format!(
            "音频太长({duration:.0}s):MiniMax 单次上限 {MAX_DURATION_SECONDS:.0}s"
        )));
    }

    if size > MAX_BYTES {
        return Err(AsrError::Request(format!(
            "音频太大({:.1} MB):MiniMax 单次上限 {} MB",
            size as f64 / 1024.0 / 1024.0,
            MAX_BYTES / 1024 / 1024
        )));
    }

    Ok(())
}

/// 从响应里取出识别文本。
///
/// 成功：`{"text": str, "duration": float, "trace_id": str}`
/// 失败：`{"type":"error","error":{"type","message","http_code"}}`
fn parse_text(body: &str) -> Result<String, AsrError> {
    let value: serde_json::Value = serde_json::from_str(body)
        .map_err(|err| AsrError::Request(format!("MiniMax 响应不是合法 JSON:{err}")))?;

    let Some(object) = value.as_object() else {
        return Err(AsrError::Request(
            "MiniMax 响应格式不对(不是 JSON 对象)".to_string(),
        ));
    };

    let Some(text) = object.get("text").and_then(|v| v.as_str()) else {
        let brief: String = body.chars().take(200).collect();
        return Err(AsrError::Request(format!(
            "MiniMax 响应里没有识别文本:{brief}"
        )));
    };

    Ok(text.trim().to_string())
}

/// 把错误响应翻译成 [`AsrError`]（带 http_code 与 message）。
///
/// 官方错误信封：`{"type":"error","error":{"type","message","http_code"}}`
/// —— HTTP 状态码就是错误码（401 鉴权失败 / 429 限流 / 413 超大 …）。
fn error_from(body: &str, status: u16) -> AsrError {
    let mut error_type = String::new();
    let mut detail = String::new();
    let mut http_code = status as i64;

    if let Ok(value) = serde_json::from_str::<serde_json::Value>(body) {
        if let Some(error) = value.get("error").and_then(|v| v.as_object()) {
            if let Some(kind) = error.get("type") {
                if !kind.is_null() {
                    error_type = json_to_string(kind);
                }
            }

            if let Some(message) = error.get("message") {
                if !message.is_null() {
                    detail = json_to_string(message);
                }
            }

            if let Some(code) = error.get("http_code").and_then(|v| v.as_i64()) {
                http_code = code;
            }
        }
    }

    if detail.is_empty() {
        // 响应不是 JSON —— 用原始文本兜底。
        detail = body.chars().take(200).collect();
    }

    let mut tag = format!("http_code={http_code}");
    if !error_type.is_empty() {
        tag.push_str(&format!(" type={error_type}"));
    }

    if status == 429 {
        // 重试过了还是 429 —— 真的被限流了，得说清楚是哪一种。
        return AsrError::Request(format!("MiniMax 限流({tag}):{detail}"));
    }

    AsrError::Request(format!("MiniMax 识别失败({tag}):{detail}"))
}

/// JSON 值 → 文本（字符串取裸值，其它取 JSON 原文 —— 与 C# 的 `JsonElement.ToString()` 同口径）。
fn json_to_string(value: &serde_json::Value) -> String {
    match value.as_str() {
        Some(text) => text.to_string(),
        None => value.to_string(),
    }
}

/// 调用方线程名。
///
/// 后端自己分不清"最终位整段"和"预览位分句"（`transcribe` 对两者一视同仁），
/// 但线程名对得上：最终位跑在 `asr-run`，预览位跑在 `asr-preview`。
fn caller_thread_name() -> String {
    std::thread::current()
        .name()
        .unwrap_or("未命名线程")
        .to_string()
}

/// 校验配置的语种标签能不能原样发给 MiniMax。
///
/// `Ok(None)` = 不发头（未配置 / 空串 → 混合语言识别）；
/// `Err(tag)` = 配了官方没列出的标签，调用方负责记 warning 并退回不发头。
///
/// **只接受官方列出的精确写法**（全小写）：把 `ZH` 悄悄转成 `zh` 会掩盖配置写错，
/// 不如让用户看见一条 warning。
fn select_language_header(configured: Option<&str>) -> Result<Option<String>, String> {
    let Some(tag) = configured.map(str::trim).filter(|tag| !tag.is_empty()) else {
        return Ok(None);
    };
    if SUPPORTED_LANGUAGES.contains(&tag) {
        return Ok(Some(tag.to_string()));
    }
    Err(tag.to_string())
}

/// 日志里写语种请求头（不传就是混合语言识别）。
fn describe_language(language: Option<&str>) -> String {
    match language {
        Some(tag) => format!("language={tag}"),
        None => "language=未传(混合语言识别)".to_string(),
    }
}

/// 日志里写"增益被哪个约束压住了"（没被压住就写"无"）。
fn describe_gain_limit(limit: GainLimit) -> &'static str {
    match limit {
        GainLimit::None => "无",
        GainLimit::PeakCeiling => "峰值上限",
        GainLimit::GainCap => "增益上限",
    }
}

/// 实际发出的 multipart 字段（文本字段记 `名字=值`，文件字段只记文件名与 MIME）。
fn describe_multipart_fields(fields: &[(String, String)]) -> String {
    let mut parts: Vec<String> = fields
        .iter()
        .map(|(name, value)| format!("{name}={value}"))
        .collect();
    parts.push(format!(
        "{FILE_FIELD_NAME}={UPLOAD_FILE_NAME}({UPLOAD_MIME})"
    ));
    parts.join(",")
}

/// 响应原文写进日志的形态：先脱敏、再压成一行、最后截断。
///
/// **顺序不能反**：先截断会把密钥切成两半，留在日志里的那一半照样是泄露。
fn response_body_for_log(body: &str, secret: &str) -> String {
    let redacted = if secret.is_empty() {
        body.to_string()
    } else {
        body.replace(secret, REDACTED_SECRET_MARK)
    };
    // 换行会把一条日志裂成好几行，按时间点 grep 时对不上号。
    let single_line = redacted.replace('\r', "").replace('\n', "\\n");

    let total = single_line.chars().count();
    if total <= LOG_BODY_MAX_CHARS {
        return single_line;
    }

    let head: String = single_line.chars().take(LOG_BODY_MAX_CHARS).collect();
    format!("{head}…(已截断,原文共 {total} 字符)")
}

/// 响应体的解析路径摘要（只给日志看；结果判定仍然只认 [`parse_text`]）。
///
/// 空结果时要能一眼分清四种情况：压根不是 JSON / 顶层不是对象 / 没有 `text` 字段 /
/// `text` 就是空串（或只有空白）。这四种的修法完全不同，只记"结果为空"等于什么都没记。
fn describe_response_shape(body: &str) -> String {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(body) else {
        return "JSON=否".to_string();
    };

    let Some(object) = value.as_object() else {
        return format!("JSON=是 顶层不是对象({})", json_kind(&value));
    };

    let keys: Vec<&str> = object.keys().map(String::as_str).collect();
    let text_field = match object.get("text") {
        None => "text字段=缺失".to_string(),
        Some(field) => match field.as_str() {
            Some(text) => format!("text字段=字符串(长度 {})", text.chars().count()),
            None => format!("text字段=非字符串({})", json_kind(field)),
        },
    };

    format!("JSON=是 顶层字段=[{}] {text_field}", keys.join(","))
}

/// JSON 值的类型名（给日志看）。
fn json_kind(value: &serde_json::Value) -> &'static str {
    match value {
        serde_json::Value::Null => "null",
        serde_json::Value::Bool(_) => "布尔",
        serde_json::Value::Number(_) => "数字",
        serde_json::Value::String(_) => "字符串",
        serde_json::Value::Array(_) => "数组",
        serde_json::Value::Object(_) => "对象",
    }
}

/// 工作线程：一条 FIFO 队列 + 一个当前线程的 tokio 运行时。
fn worker_loop(queue: Receiver<Job>, timeout: Duration) {
    let (runtime, client) = match build_client(timeout) {
        Ok(pair) => pair,
        Err(detail) => {
            // 会话建不起来（tokio 运行时 / TLS 后端初始化失败）——
            // 队列里的活儿全部回绝，免得调用方永远等在 recv 上。
            for job in queue {
                match job {
                    Job::Post(post) => {
                        let _ = post.reply.send(Transport::Failed(detail.clone()));
                    }
                    Job::Shutdown => break,
                }
            }
            return;
        }
    };

    for job in queue {
        match job {
            Job::Post(post) => {
                let result = runtime.block_on(post_with_retry(&client, &post));
                let _ = post.reply.send(result);
            }
            Job::Shutdown => break,
        }
    }
}

fn build_client(timeout: Duration) -> Result<(tokio::runtime::Runtime, reqwest::Client), String> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|err| format!("tokio 运行时创建失败: {err}"))?;

    let client = reqwest::Client::builder()
        .timeout(timeout)
        .build()
        .map_err(|err| format!("HTTP 客户端创建失败: {err}"))?;

    Ok((runtime, client))
}

/// 发请求（含 429 退避重试）。
///
/// 整段（含重试）都在工作线程里 —— 重试等待期间别的请求不许插队，
/// 这正是 C# 版"整段都在串行锁里"的语义。
async fn post_with_retry(client: &reqwest::Client, job: &PostJob) -> Transport {
    let mut attempt = 0usize;

    loop {
        let mut request = client
            .post(&job.url)
            .header(reqwest::header::AUTHORIZATION, job.authorization.as_str())
            .multipart(build_form(job));
        if let Some(language) = job.language.as_deref() {
            request = request.header(LANGUAGE_HEADER_NAME, language);
        }
        let response = request.send().await;

        let (status, body) = match response {
            Ok(response) => {
                let status = response.status().as_u16();
                match response.text().await {
                    Ok(body) => (status, body),
                    Err(err) => return classify(err),
                }
            }
            Err(err) => return classify(err),
        };

        if status == 429 && attempt < RETRY_DELAYS.len() {
            let delay = RETRY_DELAYS[attempt];
            get_logger("asr.net").warning(format!(
                "MiniMax 限流(HTTP 429),{delay:.1}s 后重试({}/{})",
                attempt + 1,
                RETRY_DELAYS.len()
            ));
            tokio::time::sleep(Duration::from_secs_f64(delay)).await;
            attempt += 1;
            continue;
        }

        return Transport::Response { status, body };
    }
}

fn classify(err: reqwest::Error) -> Transport {
    if err.is_timeout() {
        Transport::Timeout(err.to_string())
    } else {
        Transport::Failed(err.to_string())
    }
}

/// 拼 multipart 表单（每次重试都要重拼 —— `Form` 不能复用）。
fn build_form(job: &PostJob) -> reqwest::multipart::Form {
    let mut form = reqwest::multipart::Form::new();
    for (name, value) in &job.fields {
        form = form.text(name.clone(), value.clone());
    }

    let part = reqwest::multipart::Part::bytes(job.file_bytes.clone())
        .file_name(job.file_name.clone());
    let part = match part.mime_str(UPLOAD_MIME) {
        Ok(part) => part,
        Err(err) => {
            // 常量 MIME 解析不了不该发生；真发生了就退一步只靠扩展名
            // （有的服务端会拿文件名判格式），别让一次识别因此失败。
            get_logger("asr.net").warning(format!("multipart 的 MIME 设置失败({err}),退回仅文件名"));
            reqwest::multipart::Part::bytes(job.file_bytes.clone()).file_name(job.file_name.clone())
        }
    };

    form.part(FILE_FIELD_NAME, part)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 动环境变量的用例必须串行：同一进程里别的用例也在读 `MINIMAX_API_KEY`。
    static ENV_LOCK: Mutex<()> = Mutex::new(());

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("voice-mikon-minimax-test-{tag}-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        dir
    }

    fn request(samples: usize) -> TranscribeRequest {
        TranscribeRequest {
            samples: vec![0i16; samples],
            sample_rate: 16000,
            language: None,
            // 词表给上了也不该被发出去（MiniMax 没有 context biasing）。
            context: vec!["词A".to_string()],
        }
    }

    #[test]
    fn 从_data_dot_env_读_key() {
        let _guard = ENV_LOCK.lock().unwrap();
        std::env::remove_var(API_KEY_ENV);

        let dir = temp_dir("dotenv");
        std::fs::write(
            dir.join(ENV_FILE_NAME),
            "# 注释\nMINIMAX_API_KEY=\"sk-test-123\"\n",
        )
        .unwrap();

        assert_eq!(MinimaxBackend::load_api_key(Some(&dir)), "sk-test-123");
    }

    #[test]
    fn 环境变量优先于_dot_env_文件() {
        let _guard = ENV_LOCK.lock().unwrap();

        let dir = temp_dir("env-first");
        std::fs::write(dir.join(ENV_FILE_NAME), "MINIMAX_API_KEY=sk-from-file\n").unwrap();
        std::env::set_var(API_KEY_ENV, "sk-from-env");

        assert_eq!(MinimaxBackend::load_api_key(Some(&dir)), "sk-from-env");

        std::env::remove_var(API_KEY_ENV);
    }

    #[test]
    fn 没配_key_时明确报错_不静默回落() {
        let _guard = ENV_LOCK.lock().unwrap();
        std::env::remove_var(API_KEY_ENV);

        let dir = temp_dir("no-key");
        let backend = MinimaxBackend::default().with_data_dir(&dir);

        let err = backend.load().unwrap_err();

        assert!(err.message().contains(API_KEY_ENV), "{err}");
        assert!(err.message().contains("data/.env"), "{err}");
        assert!(!backend.is_loaded());
    }

    #[test]
    fn 成功响应_取出识别文本() {
        assert_eq!(
            parse_text("{\"text\": \" 你好 \", \"duration\": 1.0}").unwrap(),
            "你好"
        );
    }

    #[test]
    fn 响应不是_json_明确报错() {
        let err = parse_text("<html>不是 json</html>").unwrap_err();
        assert!(err.message().contains("不是合法 JSON"), "{err}");
    }

    #[test]
    fn 响应里没有识别文本_明确报错() {
        let err = parse_text("{\"foo\": 1}").unwrap_err();
        assert!(err.message().contains("没有识别文本"), "{err}");
    }

    #[test]
    fn 响应不是对象_明确报错() {
        let err = parse_text("[1, 2]").unwrap_err();
        assert!(err.message().contains("不是 JSON 对象"), "{err}");
    }

    #[test]
    fn 鉴权失败_错误文案带_http_code() {
        let body = r#"{"type":"error","error":{"type":"auth","message":"invalid api key","http_code":401}}"#;
        let err = error_from(body, 401);
        assert!(err.message().contains("http_code=401"), "{err}");
        assert!(err.message().contains("invalid api key"), "{err}");
        assert!(err.message().contains("type=auth"), "{err}");
    }

    #[test]
    fn 限流_文案说清楚是限流() {
        let body = r#"{"type":"error","error":{"type":"rate","message":"slow down","http_code":429}}"#;
        let err = error_from(body, 429);
        assert!(err.message().contains("限流"), "{err}");
        assert!(err.message().contains("http_code=429"), "{err}");
    }

    #[test]
    fn 错误信封不是_json_用原始文本兜底() {
        let err = error_from("<html>502</html>", 502);
        assert!(err.message().contains("http_code=502"), "{err}");
        assert!(err.message().contains("<html>502</html>"), "{err}");
    }

    #[test]
    fn 超出官方上限_明确报错() {
        let err = check_limits(501.0, 1024).unwrap_err();
        assert!(err.message().contains("音频太长"), "{err}");

        let err = check_limits(1.0, MAX_BYTES + 1).unwrap_err();
        assert!(err.message().contains("音频太大"), "{err}");
    }

    #[test]
    fn 热词一律不注入_minimax_没有_context_biasing() {
        let backend = MinimaxBackend::default();
        assert_eq!(backend.build_context(), "");
    }

    #[test]
    fn 切换模型规格_不支持_明确报错() {
        let backend = MinimaxBackend::default();
        let err = backend.switch_model("1.7B").unwrap_err();
        assert!(err.message().contains("不支持切换模型"), "{err}");
        assert!(!err.is_fatal());
    }

    #[test]
    fn 未加载时识别_明确报错() {
        let backend = MinimaxBackend::default();
        let err = backend.transcribe(&request(1600)).unwrap_err();
        assert!(err.message().contains("尚未加载"), "{err}");
    }

    #[test]
    fn 空音频_直接返回空串() {
        let backend = MinimaxBackend::default();
        assert_eq!(backend.transcribe(&request(0)).unwrap(), "");
    }

    #[test]
    fn 响应原文进日志前_脱敏且压成一行() {
        let body = "{\"text\":\"ok\",\"echo\":\"sk-secret-123\"}\n第二行";
        let logged = response_body_for_log(body, "sk-secret-123");

        assert!(!logged.contains("sk-secret-123"), "{logged}");
        assert!(logged.contains(REDACTED_SECRET_MARK), "{logged}");
        assert!(!logged.contains('\n'), "{logged}");
        assert!(logged.contains("第二行"), "{logged}");
    }

    #[test]
    fn 响应原文超长时截断并注明原长() {
        let body = "a".repeat(LOG_BODY_MAX_CHARS + 10);
        let logged = response_body_for_log(&body, "");

        assert!(logged.contains("已截断"), "{logged}");
        assert!(logged.contains(&(LOG_BODY_MAX_CHARS + 10).to_string()), "{logged}");
        assert_eq!(logged.chars().filter(|c| *c == 'a').count(), LOG_BODY_MAX_CHARS);
    }

    #[test]
    fn 解析路径_区分四种拿不到文本的响应() {
        assert_eq!(describe_response_shape("<html>502</html>"), "JSON=否");
        assert_eq!(describe_response_shape("[1, 2]"), "JSON=是 顶层不是对象(数组)");
        assert_eq!(
            describe_response_shape("{\"foo\":1}"),
            "JSON=是 顶层字段=[foo] text字段=缺失"
        );
        assert_eq!(
            describe_response_shape("{\"text\":\"\",\"duration\":6.8}"),
            "JSON=是 顶层字段=[text,duration] text字段=字符串(长度 0)"
        );
        assert_eq!(
            describe_response_shape("{\"text\":null}"),
            "JSON=是 顶层字段=[text] text字段=非字符串(null)"
        );
    }

    #[test]
    fn multipart_字段清单_与实际发出的字段一致() {
        let fields = vec![
            ("model".to_string(), "asr-1.0".to_string()),
            ("response_format".to_string(), "json".to_string()),
            ("stream".to_string(), "false".to_string()),
        ];
        assert_eq!(
            describe_multipart_fields(&fields),
            "model=asr-1.0,response_format=json,stream=false,file=audio.wav(audio/wav)"
        );
    }

    #[test]
    fn 海外站_base_url_可配() {
        let backend = MinimaxBackend::new("asr-1.0", "https://api.minimax.io/");
        assert_eq!(backend.base_url, "https://api.minimax.io");
        assert_eq!(backend.model_id(), "asr-1.0");
    }

    #[test]
    fn 支持列表与官方文档的二十个标签一致() {
        assert_eq!(SUPPORTED_LANGUAGES.len(), 20);
        assert_eq!(SUPPORTED_LANGUAGES.iter().filter(|tag| tag.is_empty()).count(), 0);
    }

    #[test]
    fn 官方支持的语种标签原样发出() {
        for tag in SUPPORTED_LANGUAGES {
            assert_eq!(select_language_header(Some(tag)), Ok(Some(tag.to_string())));
        }
    }

    #[test]
    fn 未配置语种时不发头() {
        assert_eq!(select_language_header(None), Ok(None));
    }

    #[test]
    fn 空串与纯空白当作未配置() {
        assert_eq!(select_language_header(Some("")), Ok(None));
        assert_eq!(select_language_header(Some("   ")), Ok(None));
    }

    #[test]
    fn 不支持的标签被拒绝而不是悄悄改写() {
        assert_eq!(select_language_header(Some("klingon")), Err("klingon".to_string()));
        assert_eq!(select_language_header(Some("ZH")), Err("ZH".to_string()));
    }

    #[test]
    fn 标签前后空白被去掉() {
        assert_eq!(select_language_header(Some(" zh ")), Ok(Some("zh".to_string())));
    }
}