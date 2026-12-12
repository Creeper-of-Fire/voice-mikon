//! 流式识别引擎：预览位（快）与整段位（准）。
//!
//! 翻译自 `VoiceMikonCSharp.Engines/Streaming/{StreamingEngine,SentencePreviewEngine,FullPassEngine}.cs`。
//!
//! **只有一个引擎接口**（`vm_core::controller::StreamingEngine`）：
//!
//! * `feed(chunk)` —— 持续喂音频 chunk；实现内部可在任意时刻回调 partial(text)
//! * `close() -> final` —— 结束，返回最终文本（必须幂等）
//!
//! 预览位和最终位各插一颗引擎，能力差异全在实现里，接口不做任何特殊化：
//!
//! * 预览位 —— 要"快"：[`SentencePreviewEngine`]，切一句认一句，整体替换预览文字
//! * 最终位 —— 要"准"：`vm-core` 内置的整段引擎，一次性全量识别
//!
//! **任何引擎都能插任何位** —— 插槽只决定"这个引擎的输出给谁用"，不决定引擎本身的能力。
//! 默认组合是"预览位分句 + 最终位整段"；整段引擎插预览位（旧行为的回退）也照样能跑，
//! 见 [`FullPassEngine`] 的刷新策略。
//!
//! 为什么分句不一致只允许污染预览层：分句识别天然会断在奇怪的地方，一句话被切成两半、
//! 标点乱跳都是常态。但最终注入的文字必须干净 —— 所以最终位固定整段引擎，
//! 预览层怎么马虎都不影响它。

mod full_pass;
mod sentence;

pub use full_pass::{
    ClockFn, FullPassEngine, MIN_AUDIO_SECONDS, REFRESH_FACTOR, REFRESH_SECONDS,
};
pub use sentence::{SentencePreviewEngine, MAX_SECONDS, MIN_SECONDS, SILENCE_SECONDS};

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::Arc;

use vm_core::controller::{PreviewEngineSpec, StreamingEngine};

use crate::vad::panic_message;

/// 预览文字回调：给的是**已识别句子的拼接**，调用方按"整体替换"处理。
///
/// 跑在喂音频的那条线程里（分句引擎是在 `feed` 里同步识别的）。
pub type PartialFn = Arc<dyn Fn(&str) + Send + Sync>;

/// 预览位引擎种类。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PreviewEngineKind {
    /// 分句预览：切一句认一句，跟手（默认）。
    Sentence,
    /// 整段引擎插预览位（旧行为的回退）：按节奏把累积音频整体重识别。
    FullPass,
}

/// 预览位用哪种引擎 —— **模块级常量，改这里即可**。
///
/// 刻意不做成用户配置项：这是"实现选择"而不是用户偏好。做成配置只会多一条
/// "预览不出字"的排查路径，而用户在面板上根本分不清这两种引擎的差别。
pub const PREVIEW_ENGINE_KIND: PreviewEngineKind = PreviewEngineKind::Sentence;

/// 按 [`PREVIEW_ENGINE_KIND`] 造一颗预览引擎。
///
/// 签名与 `vm_core::controller::PreviewEngineFactory` 一致，装配层直接传函数本身即可：
/// `ControllerDeps::with_preview_engine_factory(Box::new(make_preview_engine))`。
pub fn make_preview_engine(spec: PreviewEngineSpec) -> Box<dyn StreamingEngine> {
    let PreviewEngineSpec {
        backend,
        sample_rate,
        language,
        context,
        vad_kind,
        partial,
        noise_floor,
        on_vad_fallback,
    } = spec;

    // 0 是"录音器没报采样率"的兜底：C# 版用 16000，这里同样不信任 0。
    // 判定器也必须用归一化后的率 —— 否则 0 会被当成"不支持的采样率"白白降级一次。
    let sample_rate = if sample_rate == 0 { 16000 } else { sample_rate };

    match PREVIEW_ENGINE_KIND {
        PreviewEngineKind::Sentence => {
            // 判定层在这里造：Silero 不可用时 `make_detector` 自己降级成能量判定，
            // 并通过 `on_vad_fallback` 告诉上层为什么（同一原因只通知一次）。
            let detector = crate::vad::make_detector(
                &vad_kind,
                sample_rate,
                Some(noise_floor),
                Some(&*on_vad_fallback),
            );
            Box::new(SentencePreviewEngine::new(
                backend,
                sample_rate,
                language,
                context,
                Some(partial),
                detector,
            ))
        }
        PreviewEngineKind::FullPass => Box::new(FullPassEngine::new(
            backend,
            sample_rate,
            language,
            context,
            Some(partial),
        )),
    }
}

/// 推一次预览文字。
///
/// 回调 panic 只回传消息、不往上抛 —— "认出来了但推不出去"是"预览零出字"的
/// 第二种可能原因，引擎不能因此死掉（C# 版是 try/catch，这里是 catch_unwind）。
pub(crate) fn push_partial(partial: Option<&PartialFn>, text: &str) -> Result<(), String> {
    let Some(callback) = partial else {
        return Ok(());
    };
    if text.is_empty() {
        return Ok(());
    }

    catch_unwind(AssertUnwindSafe(|| callback(text))).map_err(panic_message)
}

#[cfg(test)]
mod tests {
    use super::*;
    use vm_core::controller::PreviewEngineFactory;

    #[test]
    fn 预览工厂签名与_controller_的工厂类型一致() {
        // 装配层会直接 `Box::new(make_preview_engine)` 交给控制器 ——
        // 签名对不上（少一个参数 / 返回类型变了）这里就编译不过，
        // 不用等到真机上才发现"预览引擎造不出来"。
        let _factory: PreviewEngineFactory = Box::new(make_preview_engine);
    }
}

