//! WASAPI 采集源：把设备的原生格式统一读成 **int16 单声道**，并按固定块攒齐。
//!
//! 翻译自 `VoiceMikonCSharp.Audio/Int16CaptureSource.cs`。
//!
//! 为什么要有这一层：WASAPI 共享模式下拿到的流格式因设备而异（32-bit float /
//! 16-bit / 24-bit、1 或 2 声道都有）。上层（录音、探测）只想要一件事：
//! **int16 单声道、原始采样率**的样本流。
//!
//! 块大小固定 1024 样本（对齐 C# / Python 的 blocksize=1024）：WASAPI 的事件块
//! 由驱动决定、不固定，所以这里自己攒块 —— 攒够 1024 才算一块。回放器必须按
//! **同样的粒度**切音频喂引擎（D-08），否则复现不出真实的喂入节奏。

use cpal::traits::DeviceTrait;
use cpal::{
    FromSample, InputCallbackInfo, Sample, SampleFormat, SizedSample, StreamConfig,
    SupportedStreamConfig,
};

use voice_mikon_utils::get_logger;

/// 每次攒齐的块大小（样本数，单声道口径）。
pub const BLOCK_SIZE: usize = 1024;

/// 把 -1..1 的线性采样**饱和**地转成 int16。
///
/// ⚠ 必须 clamp 而不是直接 `as i16`：超出范围的浮点值直接转整数是**回绕**的
/// （1.5 会变成负数），多声道混音一旦过载就会冒出负尖峰 —— C# 版实测踩过这个坑。
/// 乘 32767 而不是 32768，是为了让 ±1.0 对称地落在 int16 范围内。
pub fn unit_to_i16(value: f64) -> i16 {
    let scaled = (value * 32767.0).round();
    if scaled >= f64::from(i16::MAX) {
        i16::MAX
    } else if scaled <= f64::from(i16::MIN) {
        i16::MIN
    } else {
        scaled as i16
    }
}

/// 单声道混音 + 攒块器。
///
/// 混音在 **f64 域**求平均再饱和转换：C# 版是 int16 域求和后整除，
/// 那个写法多声道过载时会回绕（这正是要修的负尖峰），f64 域平均没有溢出面。
pub(crate) struct MonoBlocker {
    channels: usize,
    staging: Vec<i16>,
    filled: usize,
}

impl MonoBlocker {
    pub(crate) fn new(channels: u16) -> Self {
        Self {
            channels: usize::from(channels.max(1)),
            staging: vec![0; BLOCK_SIZE],
            filled: 0,
        }
    }

    /// 喂一包设备样本：混成单声道 int16，凑满整块就交给 `on_block`。
    ///
    /// 末尾不足一帧的样本直接丢 —— WASAPI 不会给半帧，给了也只能是坏包。
    pub(crate) fn feed<T>(&mut self, data: &[T], on_block: &mut impl FnMut(&[i16]))
    where
        T: Sample,
        f32: FromSample<T>,
    {
        let frames = data.len() / self.channels;
        for f in 0..frames {
            let base = f * self.channels;
            let mut acc = 0.0f64;
            for c in 0..self.channels {
                acc += f64::from(data[base + c].to_sample::<f32>());
            }

            self.staging[self.filled] = unit_to_i16(acc / self.channels as f64);
            self.filled += 1;
            if self.filled == BLOCK_SIZE {
                on_block(&self.staging);
                self.filled = 0;
            }
        }
    }
}

/// 按设备默认（共享模式）格式建一条采集流。
///
/// 返回的 `cpal::Stream` **不是 `Send`**（WASAPI 的事件循环绑在创建它的线程上），
/// 所以调用方必须在**同一个线程**上创建、持有并释放它 —— 见 `recorder` 的专用线程。
pub(crate) fn build_capture_stream<F>(
    device: &cpal::Device,
    supported: &SupportedStreamConfig,
    on_block: F,
) -> Result<cpal::Stream, String>
where
    F: FnMut(&[i16]) + Send + 'static,
{
    let config: StreamConfig = supported.config();
    let channels = supported.channels();

    let stream = match supported.sample_format() {
        SampleFormat::F32 => build_typed::<f32>(device, &config, channels, on_block),
        SampleFormat::I16 => build_typed::<i16>(device, &config, channels, on_block),
        SampleFormat::I32 => build_typed::<i32>(device, &config, channels, on_block),
        SampleFormat::I8 => build_typed::<i8>(device, &config, channels, on_block),
        SampleFormat::I24 => build_typed::<cpal::I24>(device, &config, channels, on_block),
        SampleFormat::I64 => build_typed::<i64>(device, &config, channels, on_block),
        SampleFormat::U8 => build_typed::<u8>(device, &config, channels, on_block),
        SampleFormat::U16 => build_typed::<u16>(device, &config, channels, on_block),
        SampleFormat::U32 => build_typed::<u32>(device, &config, channels, on_block),
        SampleFormat::U64 => build_typed::<u64>(device, &config, channels, on_block),
        SampleFormat::F64 => build_typed::<f64>(device, &config, channels, on_block),
        // SampleFormat 是 non_exhaustive：以后 cpal 加了新格式，宁可明确报错，
        // 也不要悄悄按错的格式解包（那样只是噪声，还查不出原因）。
        other => return Err(format!("不支持的设备采样格式: {other:?}")),
    };

    stream.map_err(|e| format!("打开音频流失败: {e}"))
}

fn build_typed<T>(
    device: &cpal::Device,
    config: &StreamConfig,
    channels: u16,
    mut on_block: impl FnMut(&[i16]) + Send + 'static,
) -> Result<cpal::Stream, cpal::BuildStreamError>
where
    T: SizedSample,
    f32: FromSample<T>,
{
    let mut blocker = MonoBlocker::new(channels);

    device.build_input_stream::<T, _, _>(
        config,
        move |data: &[T], _: &InputCallbackInfo| blocker.feed(data, &mut on_block),
        move |err| {
            // 流错误（设备被拔 / 端点失效）只记一条：它多半意味着这一轮录音已经废了，
            // 但录音器照常收尾，上层该拿到的样本一个不少。
            get_logger("audio.capture").debug(format!("采集流错误: {err}"));
        },
        // None = 阻塞式打开（WASAPI 事件驱动，不存在"等不到数据"的超时问题）
        None,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 过载值饱和而不是回绕() {
        assert_eq!(unit_to_i16(1.0), i16::MAX);
        assert_eq!(unit_to_i16(-1.0), -i16::MAX);
        // 超出 ±1 的值必须钉在边界上：直接 as i16 会回绕成负数（负尖峰）
        assert_eq!(unit_to_i16(2.0), i16::MAX);
        assert_eq!(unit_to_i16(-2.0), i16::MIN);
        assert_eq!(unit_to_i16(0.0), 0);
    }

    #[test]
    fn 双声道混音取平均() {
        let mut blocker = MonoBlocker::new(2);
        let mut blocks: Vec<Vec<i16>> = Vec::new();
        // 左右声道相反 → 平均是 0
        let data = [1.0f32, -1.0, 0.5, 0.5, -0.5, 0.5];
        blocker.feed(&data, &mut |b| blocks.push(b.to_vec()));
        assert!(blocks.is_empty(), "不足一块不该产出");

        // 单独验证混音值：把 staging 填满再取
        let mut blocker = MonoBlocker::new(2);
        let mut got = Vec::new();
        let one = [1.0f32, 1.0, -1.0, -1.0, 0.0, 0.0];
        let filler: Vec<f32> = std::iter::repeat(one).take(BLOCK_SIZE / 3 + 1).flatten().collect();
        blocker.feed(&filler, &mut |b| got = b.to_vec());
        assert_eq!(got.len(), BLOCK_SIZE);
        assert_eq!(got[0], i16::MAX, "左右都是满幅 → 平均仍是满幅");
        assert_eq!(got[1], -i16::MAX);
        assert_eq!(got[2], 0);
    }

    #[test]
    fn 攒够整块才产出() {
        let mut blocker = MonoBlocker::new(1);
        let mut count = 0usize;
        let mut sizes = Vec::new();
        let data = vec![0.25f32; BLOCK_SIZE * 2 + 500];
        blocker.feed(&data, &mut |b| {
            count += 1;
            sizes.push(b.len());
        });

        assert_eq!(count, 2, "2500 样本里只有 2 个整块");
        assert!(sizes.iter().all(|&n| n == BLOCK_SIZE), "绝不给半块");
    }
}
