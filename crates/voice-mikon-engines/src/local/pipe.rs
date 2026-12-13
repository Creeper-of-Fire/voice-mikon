//! 命名管道客户端：拉起 Python 子进程 → 连管道 → 发命令收响应。
//!
//! 翻译自 `VoiceMikonCSharp.Engines/Local/PipeAsrClient.cs`。
//!
//! **协议的行/块混排**：控制消息是 UTF-8 JSON 行；`transcribe` 请求后面紧跟
//! `n_samples × 2` 字节 int16 小端裸帧（没有额外长度头 —— 长度在 JSON 里）。
//! 所以读侧要自己管缓冲：先按行切 JSON，剩下的字节留给裸帧。

use std::collections::VecDeque;
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use serde_json::Value;

use voice_mikon_core::traits::AsrError;
use voice_mikon_utils::get_logger;

/// 一次读的块大小（与 C# 版的 8192 对齐）。
const READ_CHUNK: usize = 8192;

/// 连管道的重试间隔：服务端要先 `CreateNamedPipe` 建实例，客户端早到必然扑空。
const CONNECT_RETRY: Duration = Duration::from_millis(50);

/// stderr 只留尾部若干行（连接失败时给用户看原因）。
const STDERR_TAIL_LINES: usize = 20;

/// 错误文案里最多带多少字符的 stderr 尾部。
const STDERR_TAIL_CHARS: usize = 400;

/// `ERROR_PIPE_BUSY`：实例都在忙，稍后重试。
const ERROR_PIPE_BUSY: i32 = 231;

/// `CREATE_NO_WINDOW`：不要给子进程弹控制台窗口。
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// IPC 的一行响应（协议见 `python/asr_server/README.md`）。
#[derive(Clone, Debug, Default)]
pub struct AsrResponse {
    /// 响应类型：`pong` / `ready` / `loaded` / `unloaded` / `result` / `error` / `bye`。
    pub kind: String,
    /// 请求 id（result / error 带）。
    pub req_id: Option<String>,
    /// 识别文本（result 带）。
    pub text: Option<String>,
    /// 错误文案（error 带）。
    pub message: Option<String>,
    /// 错误是否致命（error 带）：致命 = 后端整体不可用。
    pub fatal: bool,
    /// 耗时秒数（ready / loaded 带）。
    pub elapsed: Option<f64>,
    /// 模型规格（loaded 带）。
    pub tag: Option<String>,
}

impl AsrResponse {
    /// 解析一行 JSON 响应。
    ///
    /// 缺字段一律当没有（C# 版是 `TryGetProperty`），协议多一个字段不该把客户端搞崩。
    pub fn parse(line: &str) -> Result<Self, AsrError> {
        let value: Value = serde_json::from_str(line)
            .map_err(|e| AsrError::Fatal(format!("本地推理进程返回了无法解析的响应: {line}({e})")))?;

        let obj = value
            .as_object()
            .ok_or_else(|| AsrError::Fatal(format!("本地推理进程返回的响应不是对象: {line}")))?;

        let text_of = |key: &str| obj.get(key).and_then(Value::as_str).map(str::to_string);

        Ok(Self {
            kind: text_of("type").unwrap_or_default(),
            req_id: text_of("req_id"),
            text: text_of("text"),
            message: text_of("message"),
            // 只认布尔 true；缺失 / 别的类型都按"不致命"（与 C# 的 ValueKind == True 同口径）。
            fatal: obj.get("fatal").and_then(Value::as_bool).unwrap_or(false),
            elapsed: obj.get("elapsed").and_then(Value::as_f64),
            tag: text_of("tag"),
        })
    }
}

/// 本地推理子进程的管道客户端。
pub struct PipeAsrClient {
    process: Option<Child>,
    pipe: Option<File>,
    stderr_thread: Option<JoinHandle<()>>,
    stderr_tail: Arc<Mutex<VecDeque<String>>>,
    /// 读侧缓冲：按行切完 JSON 剩下的字节留给裸帧。
    buffer: VecDeque<u8>,
}

impl PipeAsrClient {
    /// 启动子进程并连上管道。
    ///
    /// `connect_timeout` 是**连接**超时（不是模型加载超时）——
    /// 子进程要先 `import torch` 再 `CreateNamedPipe`，慢机器上这段能到几十秒。
    pub fn start(
        pipe_name: &str,
        python_exe: &str,
        script_path: &Path,
        mock: bool,
        extra_args: &[String],
        connect_timeout: Duration,
    ) -> Result<Self, AsrError> {
        if !script_path.is_file() {
            return Err(AsrError::Fatal(format!(
                "本地推理脚本不存在: {}",
                script_path.display()
            )));
        }

        let mut cmd = Command::new(python_exe);
        cmd.arg(script_path).arg("--pipe").arg(pipe_name);
        if mock {
            cmd.arg("--mock");
        }
        for arg in extra_args {
            cmd.arg(arg);
        }
        // 工作目录 = 脚本所在目录（与 C# 版一致）：脚本靠相对位置找仓库根的 asr/。
        if let Some(dir) = script_path.canonicalize().ok().and_then(|p| p.parent().map(Path::to_path_buf)) {
            cmd.current_dir(dir);
        }
        cmd.stdin(Stdio::null());
        // 协议走管道、诊断走 stderr，stdout 没人读 —— 给 null 而不是没人消费的管道，
        // 否则子进程往 stdout 写满 64KB 就会卡死。
        cmd.stdout(Stdio::null());
        cmd.stderr(Stdio::piped());
        cmd.creation_flags(CREATE_NO_WINDOW);

        let mut child = cmd
            .spawn()
            .map_err(|e| AsrError::Fatal(format!("启动 Python 子进程失败({python_exe}): {e}")))?;

        // stderr 必须有人消费 —— 否则管道写满会把子进程卡死。
        let stderr_tail: Arc<Mutex<VecDeque<String>>> = Arc::new(Mutex::new(VecDeque::new()));
        let stderr_thread = child.stderr.take().map(|stderr| {
            let tail = Arc::clone(&stderr_tail);
            thread::spawn(move || {
                for line in BufReader::new(stderr).lines() {
                    let Ok(line) = line else { break };
                    get_logger("asr.pipe").debug(format!("python: {line}"));
                    let mut guard = tail.lock();
                    guard.push_back(line);
                    while guard.len() > STDERR_TAIL_LINES {
                        guard.pop_front();
                    }
                }
            })
        });

        let pipe_path = format!(r"\\.\pipe\{pipe_name}");
        let deadline = Instant::now() + connect_timeout;
        let mut connected: Option<File> = None;
        let mut last_error = String::new();
        while Instant::now() < deadline {
            match OpenOptions::new().read(true).write(true).open(&pipe_path) {
                Ok(file) => {
                    connected = Some(file);
                    break;
                }
                Err(e) => {
                    let retryable = e.kind() == ErrorKind::NotFound || e.raw_os_error() == Some(ERROR_PIPE_BUSY);
                    last_error = e.to_string();
                    if !retryable {
                        break;
                    }
                    thread::sleep(CONNECT_RETRY);
                }
            }
        }

        let Some(pipe) = connected else {
            // 连不上就别留个孤儿进程在那边等客户端。
            let tail = {
                let guard = stderr_tail.lock();
                guard.iter().cloned().collect::<Vec<_>>().join("\n")
            };
            kill(&mut child);
            let detail = if tail.is_empty() { String::new() } else { format!("；子进程输出: {tail}") };
            return Err(AsrError::Fatal(format!(
                "连接本地推理管道超时或失败({pipe_name}): {last_error}{detail}"
            )));
        };

        Ok(Self {
            process: Some(child),
            pipe: Some(pipe),
            stderr_thread,
            stderr_tail,
            buffer: VecDeque::new(),
        })
    }

    /// 子进程是否还活着。
    pub fn is_alive(&mut self) -> bool {
        match self.process.as_mut() {
            // try_wait 返 Ok(None) = 还在跑；已经退出的顺手回收掉。
            Some(p) => matches!(p.try_wait(), Ok(None)),
            None => false,
        }
    }

    /// 发一条命令（可带裸音频帧），返回响应。
    ///
    /// 裸帧必须**紧跟**请求行：中间不能插任何别的写入，所以这两段在同一个持锁周期里发。
    pub fn send(&mut self, command: &Value, audio: Option<&[u8]>) -> Result<AsrResponse, AsrError> {
        let mut line = serde_json::to_vec(command)
            .map_err(|e| AsrError::Request(format!("序列化请求失败: {e}")))?;
        line.push(b'\n');

        {
            let pipe = self
                .pipe
                .as_mut()
                .ok_or_else(|| AsrError::Fatal("本地推理管道未连接".to_string()))?;

            let write_err = |e: std::io::Error| {
                AsrError::Fatal(format!("向本地推理进程发送命令失败: {e}"))
            };
            pipe.write_all(&line).map_err(write_err)?;
            if let Some(payload) = audio {
                if !payload.is_empty() {
                    pipe.write_all(payload).map_err(write_err)?;
                }
            }
            pipe.flush().map_err(write_err)?;
        }

        self.read()
    }

    /// 读一条响应（按行切 JSON）。
    pub fn read(&mut self) -> Result<AsrResponse, AsrError> {
        let line = self.read_line()?;
        if line.is_empty() {
            return Err(AsrError::Fatal("本地推理进程返回了空响应".to_string()));
        }

        AsrResponse::parse(&line)
    }

    /// 读满 n 个字节（裸音频帧）。
    ///
    /// 本客户端只**发**裸帧；留着这一条是因为协议是双向对称的，
    /// 而且读侧缓冲必须能"先切行、剩下的字节留给块"。
    pub fn read_exact(&mut self, count: usize) -> Result<Vec<u8>, AsrError> {
        if count == 0 {
            return Ok(Vec::new());
        }

        let mut result = Vec::with_capacity(count);
        while result.len() < count {
            if !self.buffer.is_empty() {
                let take = self.buffer.len().min(count - result.len());
                result.extend(self.buffer.drain(..take));
                continue;
            }

            match self.fill() {
                Ok(0) => return Err(self.closed_error()),
                Ok(_) => {}
                Err(e) => return Err(self.io_error(e)),
            }
        }

        Ok(result)
    }

    /// 读一行（`\n` 分隔），返回不含换行的 UTF-8 文本。
    fn read_line(&mut self) -> Result<String, AsrError> {
        loop {
            if let Some(pos) = self.buffer.iter().position(|b| *b == b'\n') {
                let mut line: Vec<u8> = self.buffer.drain(..=pos).collect();
                line.pop(); // 去掉 '\n'
                return Ok(String::from_utf8_lossy(&line).trim_end_matches('\r').to_string());
            }

            match self.fill() {
                Ok(0) => return Err(self.closed_error()),
                Ok(_) => {}
                Err(e) => return Err(self.io_error(e)),
            }
        }
    }

    /// 从管道补一次缓冲，返回读到的字节数（0 = 对端关闭）。
    ///
    /// 只返回 io 错误：调用方负责翻译成带 stderr 尾部的 `AsrError`
    /// （那时 `self` 的可变借用已经还回去了，才读得到 tail）。
    fn fill(&mut self) -> std::io::Result<usize> {
        let Some(pipe) = self.pipe.as_mut() else {
            return Err(std::io::Error::new(
                std::io::ErrorKind::NotConnected,
                "本地推理管道未连接",
            ));
        };

        let mut chunk = [0u8; READ_CHUNK];
        let n = pipe.read(&mut chunk)?;
        self.buffer.extend(&chunk[..n]);
        Ok(n)
    }

    /// 子进程 stderr 的尾部（只留最后 400 字符）。
    ///
    /// 子进程崩了 / 连不上时，这是用户唯一能看到的现场 —— 错误文案里带上它，
    /// 比一句没头没尾的"连接已关闭"有用得多。
    pub fn stderr_tail(&self) -> String {
        let text = {
            let guard = self.stderr_tail.lock();
            guard.iter().cloned().collect::<Vec<_>>().join("\n")
        };

        let chars: Vec<char> = text.chars().collect();
        if chars.len() > STDERR_TAIL_CHARS {
            chars[chars.len() - STDERR_TAIL_CHARS..].iter().collect()
        } else {
            text
        }
    }

    fn stderr_suffix(&self) -> String {
        let tail = self.stderr_tail();
        if tail.is_empty() {
            String::new()
        } else {
            format!("；子进程输出: {tail}")
        }
    }

    fn io_error(&self, e: std::io::Error) -> AsrError {
        AsrError::Fatal(format!("读本地推理进程响应失败: {e}{}", self.stderr_suffix()))
    }

    fn closed_error(&self) -> AsrError {
        AsrError::Fatal(format!(
            "本地推理进程已退出或关闭了连接{}",
            self.stderr_suffix()
        ))
    }

    /// 结束子进程（连同读 stderr 的线程）。
    pub fn shutdown(&mut self) {
        self.pipe.take();
        if let Some(mut child) = self.process.take() {
            kill(&mut child);
        }
        if let Some(handle) = self.stderr_thread.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for PipeAsrClient {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// 杀进程并回收。
///
/// 只杀直接子进程、不杀整棵进程树：C# 版用的是 `Kill(entireProcessTree: true)`，
/// 但这里拉起的是 `python asr_server.py` 本体（没有中间 shell），
/// torch / qwen_asr 也不会自己再 fork —— 引 JobObject 换来的确定性不值这个复杂度。
fn kill(child: &mut Child) {
    // 已经退出的进程不必再杀：Windows 上 TerminateProcess 对已退出进程会报错，
    // 那不是故障（子进程自己崩了也是这种情况）。try_wait 顺带把它回收了。
    if let Ok(Some(_)) = child.try_wait() {
        return;
    }

    // 杀不掉 = 子进程还活着：它占着显存和管道句柄，下次 load() 会另起一个，越积越多。
    // 卸载路径不该因此失败，但必须留痕。
    if let Err(error) = child.kill() {
        get_logger("asr.pipe").warning(format!("结束本地推理子进程失败: {error}"));
    }
    if let Err(error) = child.wait() {
        get_logger("asr.pipe").warning(format!("回收本地推理子进程失败: {error}"));
    }
}
