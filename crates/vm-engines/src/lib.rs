//! 识别引擎：本地（Python 子进程管道）/ MiniMax 网络 / VAD / DSP。
//!
//! 翻译自 `VoiceMikonCSharp.Engines`。
//!
//! 引擎层的输入就是 int16 单声道 PCM + 采样率，不认识录音设备、不认识窗口。

pub mod dsp;
pub mod hotwords;
pub mod local;
pub mod minimax;
pub mod streaming;
pub mod vad;

pub use hotwords::HotwordSource;
pub use local::LocalBackend;
