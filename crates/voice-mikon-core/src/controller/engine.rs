//! 双插槽引擎接口 + 最终位固定用的整段引擎。
//!
//! 翻译自 `VoiceMikonCSharp.Engines/Streaming/{StreamingEngine,FullPassEngine}.cs`。
//!
//! ## 为什么接口定义在 controller 里，而不是 traits.rs
//!
//! `voice-mikon-core` 不依赖 `voice-mikon-engines`，而"预览位 / 最终位"是**编排**概念 ——
//! 槽位归控制器管，引擎只是插进来的东西。接口跟着槽位的所有者走，
//! `voice-mikon-engines` 反过来实现它。
//!
//! ## 为什么最终位的整段引擎**内置**在这里
//!
//! 「最终注入的文字必须永远来自整段识别」是硬规矩（分句预览的不一致只允许
//! 污染预览层）。如果最终位也走工厂注入，装配层一个手滑就能把分句引擎插到
//! 最终位 —— 而这种错在测试里看不出来，只有用户发现"注入的文字和预览对不上"
//! 才会暴露。所以最终位没有选择权：控制器自己造这颗引擎。
//!
//! 预览位相反：断句要 VAD（Silero 是 ONNX 模型），`voice-mikon-core` 不认识那些，
//! 所以预览引擎走 `ControllerDeps::preview_engine_factory` 注入。

use std::sync::Arc;

use crate::traits::{AsrBackend, AsrError, TranscribeRequest};

/// 流式识别引擎：**预览位和最终位共用的唯一接口**。
///
/// 能力差异全在实现里，接口不做任何特殊化：
///
/// * 预览位 —— 要"快"：分句预览引擎，切一句认一句，整体替换预览文字；
/// * 最终位 —— 要"准"：[`FullPassEngine`]，一次性全量识别。
///
/// **任何引擎都能插任何位**：插槽只决定"这个引擎的输出给谁用"，
/// 不决定引擎本身的能力。
///
/// 实现方：`voice-mikon-engines`（预览位）；[`FullPassEngine`]（最终位，控制器内置）。
pub trait StreamingEngine: Send {
    /// 喂一段音频进来（单声道 int16，采样率 = 构造时的那个）。
    ///
    /// 实现内部可以在任意时刻回调 partial 报告进展。
    fn feed(&mut self, chunk: &[i16]) -> Result<(), AsrError>;

    /// 结束，返回最终文本。
    ///
    /// 必须**幂等**：重复调用返回同一个结果，不重复识别。
    /// 失败也必须把状态定死 —— 否则 close 被重试一次就再跑一遍推理。
    fn close(&mut self) -> Result<String, AsrError>;
}

/// 整段引擎：`feed` 只攒 chunk，`close()` 时一次性全量识别。
///
/// **最终位用的就是它** —— 所以最终注入的文字和"直接调 transcribe"完全等价，
/// 一个字都不会因为预览层改了而变。
///
/// ⚠ 它**不给 partial 回调**：整段引擎只在 close 时给结果，那时预览早结束了。
/// 预览位要的是"过程中的文字"，那是分句预览引擎的活（由 `voice-mikon-engines` 实现）。
pub struct FullPassEngine {
    backend: Arc<dyn AsrBackend>,
    sample_rate: u32,
    language: Option<String>,
    context: Vec<String>,
    parts: Vec<Vec<i16>>,
    closed: bool,
    /// close 的结果（幂等缓存）；`Some("")` 也算"已经 close 过"。
    final_text: Option<String>,
}

impl FullPassEngine {
    /// 造一颗整段引擎。
    ///
    /// `sample_rate` 必须是**音频的实际采样率**（设备原生率，通常 48 kHz），
    /// 重采样由后端内部做 —— 传错会让后端把 48k 的数据当 16k 听，语速直接慢三倍。
    pub fn new(
        backend: Arc<dyn AsrBackend>,
        sample_rate: u32,
        language: Option<String>,
        context: Vec<String>,
    ) -> Self {
        Self {
            backend,
            // 0 是"录音器没报采样率"的兜底：C# 版用 16000，这里同样不信任 0。
            sample_rate: if sample_rate == 0 { 16000 } else { sample_rate },
            language,
            context,
            parts: Vec::new(),
            closed: false,
            final_text: None,
        }
    }

    /// 累计的样本数（诊断用）。
    pub fn total_samples(&self) -> usize {
        self.parts.iter().map(Vec::len).sum()
    }
}

impl StreamingEngine for FullPassEngine {
    fn feed(&mut self, chunk: &[i16]) -> Result<(), AsrError> {
        if self.closed || chunk.is_empty() {
            // close 之后再喂进来的音频直接丢：那一轮已经定稿了，
            // 再攒进去只会让下一次 close（如果有）识别出一段不存在的尾巴。
            return Ok(());
        }

        self.parts.push(chunk.to_vec());
        Ok(())
    }

    fn close(&mut self) -> Result<String, AsrError> {
        if let Some(text) = &self.final_text {
            return Ok(text.clone());
        }

        self.closed = true;

        if self.parts.is_empty() {
            // 一帧都没喂进来：空音频不该去跑一次推理（本地后端会直接报"空音频"）。
            self.final_text = Some(String::new());
            return Ok(String::new());
        }

        let total: usize = self.parts.iter().map(Vec::len).sum();
        let mut audio = Vec::with_capacity(total);
        for part in self.parts.drain(..) {
            audio.extend_from_slice(&part);
        }

        let req = TranscribeRequest {
            samples: audio,
            sample_rate: self.sample_rate,
            language: self.language.clone(),
            context: self.context.clone(),
        };

        match self.backend.transcribe(&req) {
            Ok(text) => {
                self.final_text = Some(text.clone());
                Ok(text)
            }
            Err(err) => {
                // 失败也要把状态定死，免得 close 被重试一次再跑一遍推理。
                self.final_text = Some(String::new());
                Err(err)
            }
        }
    }
}
