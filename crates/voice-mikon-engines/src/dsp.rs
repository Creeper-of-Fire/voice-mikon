//! DSP：多相重采样 / WAV 编码 / int16 ↔ float32 / 多声道混音。
//!
//! 翻译自 `VoiceMikonCSharp.Engines/Dsp`（`Resampler.cs` / `WavEncoder.cs`），
//! 混音那一条来自 `Streaming/StreamingEngine.cs` 的 `AsAudio`。
//!
//! 手写而不是引音频库：滤波器参数是要与 Python 版**逐项对齐**的
//! （scipy `resample_poly` 的默认值），换来换去就没法互相验证了。

use voice_mikon_core::traits::AsrError;

/// Kaiser 窗的 beta（scipy 的 `window=('kaiser', 5.0)` 默认值）。
pub const KAISER_BETA: f64 = 5.0;

/// 半长系数（scipy 的 `half_len = 10 * max(up, down)`）。
pub const HALF_LEN_FACTOR: usize = 10;

/// 把 int16 统一成 [-1, 1] 的 float32（单声道）。
///
/// int16 的刻度是 ±32768，除完正好落在 ±1；clamp 是为了挡住越界值。
///
/// ⚠ 注意顺序：**先记住原始 dtype**，再混音 —— mean 会把 int16 提升成浮点，
/// 之后再判断"是不是整数"就永远判不到了 —— 那样 int16 的刻度会被当成
/// 已经归一化的浮点，直接 clip 成 ±1（全幅方波）。
pub fn to_float32(samples: &[i16]) -> Vec<f32> {
    samples
        .iter()
        .map(|s| (*s as f32 / 32768.0).clamp(-1.0, 1.0))
        .collect()
}

/// 多声道（交错排列）混成单声道。
///
/// `channels <= 1` 时原样返回；帧数不足一帧时返回 `None`。
///
/// ⚠ 与 numpy 的差别：numpy 的 `astype(np.int16)` 越界是**回绕**
/// （+32768 会变成 -32768），这里用**饱和**（clamp 到 ±32767/32768）——
/// 全幅正样本混音后不会出现负尖峰（C# 版实测修过这个）。差的是一个极端边界。
pub fn to_mono(chunk: &[i16], channels: usize) -> Option<Vec<i16>> {
    if chunk.is_empty() {
        return None;
    }

    if channels <= 1 {
        return Some(chunk.to_vec());
    }

    let frames = chunk.len() / channels;
    if frames == 0 {
        return None;
    }

    let mut mono = Vec::with_capacity(frames);
    for i in 0..frames {
        let base = i * channels;
        let mut sum: i64 = 0;
        for c in 0..channels {
            sum += chunk[base + c] as i64;
        }

        // 整数除法向零取整（与 numpy 的 astype 截断同口径），再饱和。
        let avg = sum / channels as i64;
        mono.push(avg.clamp(i16::MIN as i64, i16::MAX as i64) as i16);
    }

    Some(mono)
}

/// 重采样到目标采样率（设备原生率 → 模型要的 `sample_rate`，通常 48k → 16k）。
///
/// 采样率相同就原样返回（和 Python 版一致）。
pub fn resample(audio: &[f32], src_rate: u32, dst_rate: u32) -> Result<Vec<f32>, AsrError> {
    if src_rate == 0 || dst_rate == 0 {
        return Err(AsrError::Request(format!("采样率不合法: {src_rate} → {dst_rate}")));
    }

    if src_rate == dst_rate {
        return Ok(audio.to_vec());
    }

    let g = gcd(src_rate as u64, dst_rate as u64);
    let up = (dst_rate as u64 / g) as usize;
    let down = (src_rate as u64 / g) as usize;
    resample_poly(audio, up, down)
}

/// 多相重采样：`y[i] = up * Σ_m h[i*down + half_len - up*m] * x[m]`。
///
/// 输出长度 = `ceil(n * up / down)`（与 scipy 一致）。
///
/// 底层等价于 `scipy.signal.resample_poly(x, up, down)`（多相滤波，**带抗混叠低通**）。
/// 不能用线性插值：它没有抗混叠滤波，8~24 kHz 的成分会折叠回低频，
/// 叠在人声基频上（实测失真能量占比 98.71%）。
pub fn resample_poly(x: &[f32], up: usize, down: usize) -> Result<Vec<f32>, AsrError> {
    if up < 1 || down < 1 {
        return Err(AsrError::Request(format!("重采样倍率不合法: up={up}, down={down}")));
    }

    let n = x.len();
    if n == 0 {
        return Ok(Vec::new());
    }

    let half = HALF_LEN_FACTOR * up.max(down);
    let taps = 2 * half + 1;
    let h = design_filter(up, down, half, taps);

    let out_len = ((n as u64 * up as u64 + down as u64 - 1) / down as u64) as usize;
    let mut y = Vec::with_capacity(out_len);

    for i in 0..out_len {
        let center = i as u64 * down as u64 + half as u64;

        // m 的合法范围：0 <= m < n（输入样本），且抽头下标 k = center - up*m 落在 [0, taps)
        let m_hi = ((n as u64 - 1).min(center / up as u64)) as i64;
        let numer = center as f64 - (taps as f64 - 1.0);
        let m_lo = if numer <= 0.0 { 0 } else { (numer / up as f64).ceil() as i64 };

        let mut acc = 0.0f64;
        let mut m = m_hi;
        while m >= m_lo {
            let k = center as i64 - up as i64 * m;
            if k >= 0 && (k as usize) < taps {
                acc += h[k as usize] * x[m as usize] as f64;
            }
            m -= 1;
        }

        // 抽头上乘过 up（插零的幅度补偿），这里不再除。
        y.push((up as f64 * acc) as f32);
    }

    Ok(y)
}

/// 设计低通 FIR 抽头（线性相位、零延迟）。
///
/// `h[k] = f_c * sinc(f_c * (k - center)) * kaiser[k]`，最后归一化到 `sum(h) = 1`。
pub fn design_filter(up: usize, down: usize, half: usize, taps: usize) -> Vec<f64> {
    let fc = 1.0 / up.max(down) as f64;
    let window = kaiser_window(taps, KAISER_BETA);

    let mut h = vec![0.0f64; taps];
    let mut sum = 0.0f64;
    for k in 0..taps {
        let x = fc * (k as f64 - half as f64);
        let sinc = if x.abs() < 1e-12 {
            1.0
        } else {
            let pix = std::f64::consts::PI * x;
            pix.sin() / pix
        };
        h[k] = fc * sinc * window[k];
        sum += h[k];
    }

    if sum != 0.0 {
        for v in h.iter_mut() {
            *v /= sum;
        }
    }

    h
}

/// Kaiser 窗（numpy 口径：`w[n] = I0(beta*sqrt(1-(n/N)^2)) / I0(beta)`，n 取 -(N-1) … N-1 步长 2）。
///
/// ⚠ 与 MATLAB 的 `kaiser` 差一个 π：numpy 把 beta 直接放进 I0 的自变量，
/// scipy 的 `get_window(('kaiser', 5.0), N)` 走的正是 numpy 这条路。
pub fn kaiser_window(n: usize, beta: f64) -> Vec<f64> {
    let mut w = vec![0.0f64; n];
    let denom = bessel_i0(beta);
    for i in 0..n {
        let nn = 2.0 * i as f64 - (n as f64 - 1.0);
        let t = 1.0 - (nn / n as f64) * (nn / n as f64);
        w[i] = if t <= 0.0 { 0.0 } else { bessel_i0(beta * t.sqrt()) / denom };
    }

    w
}

/// 修正贝塞尔函数 I0（级数求和）。
pub fn bessel_i0(x: f64) -> f64 {
    let half = x / 2.0;
    let mut sum = 1.0f64;
    let mut term = 1.0f64;
    for k in 1..200 {
        let r = half / k as f64;
        term *= r * r;
        sum += term;
        if term < sum * 1e-16 {
            break;
        }
    }

    sum
}

/// 编码成 WAV（RIFF/WAVE，PCM 16-bit，单声道）—— 录音留存用。
///
/// 手写 44 字节标准头，不引音频库（与 Python 版用标准库 `wave` 同口径）。
///
/// 刻度：`pcm * 32767` 后**向零截断**成 int16（与 numpy 的 `astype(np.int16)` 同口径）；
/// 越界做**饱和**处理（numpy 那边是回绕 —— 差一个极端边界，饱和更安全）。
pub fn encode_wav(audio: &[f32], sample_rate: u32) -> Vec<u8> {
    let byte_count = audio.len() * 2;
    let mut out = Vec::with_capacity(44 + byte_count);

    // RIFF 头
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&((36 + byte_count) as u32).to_le_bytes());
    out.extend_from_slice(b"WAVE");

    // fmt 子块（PCM）
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes()); // Subchunk1Size
    out.extend_from_slice(&1u16.to_le_bytes()); // AudioFormat = PCM
    out.extend_from_slice(&1u16.to_le_bytes()); // NumChannels = 单声道
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&(sample_rate * 2).to_le_bytes()); // ByteRate = sr * blockAlign
    out.extend_from_slice(&2u16.to_le_bytes()); // BlockAlign = 2 字节（16-bit 单声道）
    out.extend_from_slice(&16u16.to_le_bytes()); // BitsPerSample

    // data 子块
    out.extend_from_slice(b"data");
    out.extend_from_slice(&(byte_count as u32).to_le_bytes());

    for s in audio {
        let v = s.clamp(-1.0, 1.0);
        let pcm = (v * 32767.0) as i32;
        out.extend_from_slice(&(pcm.clamp(i16::MIN as i32, i16::MAX as i32) as i16).to_le_bytes());
    }

    out
}

fn gcd(mut a: u64, mut b: u64) -> u64 {
    while b != 0 {
        let t = a % b;
        a = b;
        b = t;
    }
    a
}

/// 上传前电平归一化的目标下限（整段 RMS，dBFS）。
///
/// 低于这个量级，服务端会整段返回空 text：实测一段 26 秒录音在 RMS -50.2 dBFS 时
/// 返回 `text=""` 且 `n_speakers=0`，同一段音频加 6 dB 就完整识别。下限比那个已验证
/// 能出字的位置再高 4 dB，留出余量。
pub const UPLOAD_RMS_FLOOR_DBFS: f64 = -40.0;

/// 上传前电平归一化的目标上限（整段 RMS，dBFS）。
///
/// 增益不是越大越好：实测把同一段录音推到 RMS -26 dBFS 时，结尾的词从"混淆"变成
/// "出错"；推到 -14 dBFS（已经削波）直接少字。上限比质量开始下降的位置低 6 dB。
pub const UPLOAD_RMS_CEILING_DBFS: f64 = -32.0;

/// 增益后的峰值上限（dBFS）。
///
/// 留 1 dB 余量，**不允许削波** —— 削波是失真，宁可少加一点增益。
pub const UPLOAD_PEAK_CEILING_DBFS: f64 = -1.0;

/// 单次归一化允许的最大增益绝对值（dB）。
///
/// 挡住"整段几乎只有底噪"的输入：把 -70 dBFS 的底噪硬拉到目标下限，只会让模型
/// 把噪声听成文字。
pub const UPLOAD_MAX_GAIN_DB: f64 = 24.0;

/// 增益被哪个约束压住（没被压住就是正好把 RMS 送到目标区间边界）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GainLimit {
    /// 没被压住。
    None,
    /// 峰值会超过上限，增益被压低 —— 此时 RMS 可能仍然低于目标下限。
    PeakCeiling,
    /// 增益绝对值超过上限，被截到上限。
    GainCap,
}

/// 一次电平归一化的前后对比（全部是 dBFS，RMS 指整段均方根）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LevelNormalization {
    pub original_rms: f64,
    pub original_peak: f64,
    pub applied_gain: f64,
    pub final_rms: f64,
    pub final_peak: f64,
    pub limit: GainLimit,
}

/// 把整段电平归一化到目标区间（就地修改）。
///
/// **只改幅度，不改时长、不删样本。** 裁静音会破坏"最终结果来自整段识别"这个契约，
/// 判定误一次就丢字，所以这里一个样本都不动。
///
/// 返回 `None` 表示没有可处理的内容（空音频或全静音）。
pub fn normalize_level(audio: &mut [f32]) -> Option<LevelNormalization> {
    if audio.is_empty() {
        return None;
    }

    let original_rms = root_mean_square(audio);
    let original_peak = peak_amplitude(audio);
    if original_rms <= 0.0 {
        // 全是数字零：放大也还是零，不做处理。
        return None;
    }

    let original_rms_dbfs = amplitude_to_dbfs(original_rms);
    let original_peak_dbfs = amplitude_to_dbfs(original_peak);

    let target_rms_dbfs =
        original_rms_dbfs.clamp(UPLOAD_RMS_FLOOR_DBFS, UPLOAD_RMS_CEILING_DBFS);
    let mut gain_dbfs = target_rms_dbfs - original_rms_dbfs;
    let mut limit = GainLimit::None;

    if gain_dbfs.abs() > UPLOAD_MAX_GAIN_DB {
        gain_dbfs = gain_dbfs.signum() * UPLOAD_MAX_GAIN_DB;
        limit = GainLimit::GainCap;
    }

    if original_peak_dbfs + gain_dbfs > UPLOAD_PEAK_CEILING_DBFS {
        gain_dbfs = UPLOAD_PEAK_CEILING_DBFS - original_peak_dbfs;
        limit = GainLimit::PeakCeiling;
    }

    let gain = dbfs_to_amplitude(gain_dbfs) as f32;
    for sample in audio.iter_mut() {
        *sample *= gain;
    }

    Some(LevelNormalization {
        original_rms: original_rms_dbfs,
        original_peak: original_peak_dbfs,
        applied_gain: gain_dbfs,
        final_rms: amplitude_to_dbfs(root_mean_square(audio)),
        final_peak: amplitude_to_dbfs(peak_amplitude(audio)),
        limit,
    })
}

fn root_mean_square(audio: &[f32]) -> f64 {
    if audio.is_empty() {
        return 0.0;
    }
    let sum: f64 = audio
        .iter()
        .map(|value| {
            let value = *value as f64;
            value * value
        })
        .sum();
    (sum / audio.len() as f64).sqrt()
}

fn peak_amplitude(audio: &[f32]) -> f64 {
    audio
        .iter()
        .fold(0.0f64, |accumulated, value| {
            accumulated.max((*value as f64).abs())
        })
}

/// 线性幅度 → dBFS（全刻度正弦 = 0 dBFS）。静音记成 -120，免得日志里出现负无穷。
fn amplitude_to_dbfs(amplitude: f64) -> f64 {
    if amplitude <= 0.0 {
        -120.0
    } else {
        20.0 * amplitude.log10()
    }
}

fn dbfs_to_amplitude(dbfs: f64) -> f64 {
    10f64.powf(dbfs / 20.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 混音饱和不回绕() {
        // 两个全幅正样本的平均是 +32767，不能回绕成负尖峰。
        let chunk = [i16::MAX, i16::MAX, i16::MIN, i16::MIN];
        let mono = to_mono(&chunk, 2).unwrap();
        assert_eq!(mono, vec![i16::MAX, i16::MIN]);
    }

    #[test]
    fn to_float32_落在正负一() {
        assert_eq!(to_float32(&[0]), vec![0.0]);
        assert_eq!(to_float32(&[i16::MAX]), vec![32767.0 / 32768.0]);
        assert_eq!(to_float32(&[i16::MIN]), vec![-1.0]);
    }

    #[test]
    fn 采样率相同原样返回() {
        let x = vec![0.1f32, -0.2, 0.3];
        assert_eq!(resample(&x, 16000, 16000).unwrap(), x);
    }

    #[test]
    fn 降采样长度与直流保持() {
        // 直流输入：抽头归一化到 sum(h)=1，降采样后幅度应保持。
        let x = vec![1.0f32; 480];
        let y = resample(&x, 48000, 16000).unwrap();
        assert_eq!(y.len(), 160);
        for v in &y[20..140] {
            assert!((v - 1.0).abs() < 1e-3, "直流被压低了: {v}");
        }
    }

    #[test]
    fn wav_头与样本() {
        let bytes = encode_wav(&[1.0, -1.0], 16000);
        assert_eq!(&bytes[0..4], b"RIFF");
        assert_eq!(&bytes[8..12], b"WAVE");
        assert_eq!(&bytes[36..40], b"data");
        assert_eq!(bytes.len(), 44 + 4);
        assert_eq!(i16::from_le_bytes([bytes[44], bytes[45]]), 32767);
        assert_eq!(i16::from_le_bytes([bytes[46], bytes[47]]), -32767);
    }

    /// 100 个样本一个周期的正弦波：RMS = 幅度 / √2，峰均比恒为 3 dB。
    fn sine(amplitude: f32, len: usize) -> Vec<f32> {
        (0..len)
            .map(|index| {
                amplitude * (2.0 * std::f32::consts::PI * index as f32 / 100.0).sin()
            })
            .collect()
    }

    #[test]
    fn 电平已在目标区间内时不动() {
        // 幅度 0.02 → RMS -37.0 dBFS，落在 [-40, -32] 之间。
        let mut audio = sine(0.02, 10_000);
        let before = audio.clone();
        let report = normalize_level(&mut audio).expect("应有报告");
        assert_eq!(report.applied_gain, 0.0);
        assert_eq!(report.limit, GainLimit::None);
        assert_eq!(audio, before);
    }

    #[test]
    fn 低电平被提升到目标下限() {
        // 幅度 0.001 → RMS -63.0 dBFS。
        let mut audio = sine(0.001, 10_000);
        let report = normalize_level(&mut audio).expect("应有报告");
        assert_eq!(report.limit, GainLimit::None);
        assert!((report.final_rms - UPLOAD_RMS_FLOOR_DBFS).abs() < 0.1, "{report:?}");
    }

    #[test]
    fn 高电平被削弱到目标上限() {
        // 幅度 0.5 → RMS -9.0 dBFS。
        let mut audio = sine(0.5, 10_000);
        let report = normalize_level(&mut audio).expect("应有报告");
        assert_eq!(report.limit, GainLimit::None);
        assert!((report.final_rms - UPLOAD_RMS_CEILING_DBFS).abs() < 0.1, "{report:?}");
    }

    #[test]
    fn 峰值超限时压低增益而不是削波() {
        // 低 RMS + 一个尖峰：按 RMS 要 +23 dB，但峰值会冲到 +17 dBFS。
        let mut audio = sine(0.001, 10_000);
        audio[5_000] = 0.5;
        let report = normalize_level(&mut audio).expect("应有报告");
        assert_eq!(report.limit, GainLimit::PeakCeiling);
        assert!(report.final_peak <= UPLOAD_PEAK_CEILING_DBFS + 1e-6, "{report:?}");
    }

    #[test]
    fn 增益绝对值不超过上限() {
        // RMS 约 -103 dBFS：到下限要 +63 dB，被截到 +24 dB。
        let mut audio = sine(1e-5, 10_000);
        let report = normalize_level(&mut audio).expect("应有报告");
        assert_eq!(report.limit, GainLimit::GainCap);
        assert!((report.applied_gain - UPLOAD_MAX_GAIN_DB).abs() < 1e-9);
    }

    #[test]
    fn 归一化不改动样本数() {
        // 静音段也原样留着 —— 裁静音会破坏"整段识别"的契约。
        let mut audio = sine(0.001, 10_000);
        audio.extend(std::iter::repeat(0.0f32).take(5_000));
        let original_len = audio.len();
        normalize_level(&mut audio);
        assert_eq!(audio.len(), original_len);
    }

    #[test]
    fn 全静音不做处理() {
        let mut audio = vec![0.0f32; 1_000];
        assert!(normalize_level(&mut audio).is_none());
    }

    #[test]
    fn 空音频不做处理() {
        let mut audio: Vec<f32> = Vec::new();
        assert!(normalize_level(&mut audio).is_none());
    }
}
