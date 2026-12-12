//! 录音留存：把每轮录音的原始音频落成 WAV。
//!
//! 翻译自 `VoiceMikonCSharp.Audio/RecordingStore.cs`。
//!
//! 为什么要有这个：真机上调"预览零出字"这类问题时，光看日志不够 —— 得能拿
//! **同一段真实录音**反复回放，看分句引擎到底断没断句、识别出了什么。
//! 日志会骗人（没喂进去 / 全判有声 / 断句识别为空三种情况在日志上都可能长得一样），
//! 音频不会。
//!
//! 约束：
//! * 落盘在 `data/recordings/`（portable 约定：数据只进项目内的 `data/`）
//! * int16 单声道、原生采样率**原样**落盘（重采样是识别链路的事，留存要保真）
//! * 只留最近 `KEEP_RECORDINGS` 个：调试期够用，又不会让 `data/` 无限膨胀。

use std::path::{Path, PathBuf};

use voice_mikon_utils::{get_logger, Paths};

/// 最多保留几个录音文件（超出就把最旧的删掉）。
pub const KEEP_RECORDINGS: usize = 20;

/// 录音留存（无状态，函数都在这上面）。
pub struct RecordingStore;

impl RecordingStore {
    /// 把音频写成 WAV（int16 单声道，小端）。
    pub fn write_wav(path: &Path, audio: &[i16], sample_rate: u32) -> Result<(), String> {
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };

        let mut writer = hound::WavWriter::create(path, spec)
            .map_err(|e| format!("写 WAV {} 失败: {e}", path.display()))?;
        for &sample in audio {
            writer
                .write_sample(sample)
                .map_err(|e| format!("写 WAV {} 失败: {e}", path.display()))?;
        }
        writer
            .finalize()
            .map_err(|e| format!("收尾 WAV {} 失败: {e}", path.display()))?;
        Ok(())
    }

    /// 只保留最近 `keep` 个录音，其余删掉，返回被删的路径。
    ///
    /// 排序用**文件名**：文件名以时间戳开头，字典序就是时间序，比 mtime 可靠
    /// （改文件时间不会把顺序搞乱）。`keep == 0` 表示全删。
    pub fn prune_recordings_in(dir: &Path, keep: usize) -> Vec<PathBuf> {
        if !dir.is_dir() {
            return Vec::new();
        }

        let Ok(entries) = std::fs::read_dir(dir) else {
            return Vec::new();
        };

        let mut files: Vec<PathBuf> = entries
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("wav")))
            .collect();
        files.sort();

        let mut removed = Vec::new();
        let cut = files.len().saturating_sub(keep);
        for path in &files[..cut] {
            match std::fs::remove_file(path) {
                Ok(()) => removed.push(path.clone()),
                Err(err) => get_logger("audio.store").debug(format!(
                    "删除旧录音 {} 失败: {err}",
                    path.display()
                )),
            }
        }

        removed
    }

    /// 默认目录（`Paths::recordings_dir()`）下的轮转。
    pub fn prune_recordings(keep: usize) -> Vec<PathBuf> {
        Self::prune_recordings_in(&Paths::recordings_dir(), keep)
    }

    /// 存一轮录音，返回落盘路径（音频为空时返回 `Ok(None)`）。
    ///
    /// 文件名带时间戳和时长（例如 `20261029-164630_31s.wav`）—— 拿到文件名就知道
    /// 是哪一轮、多长，不用逐个打开听。
    ///
    /// **失败返回 `Err`** —— 调用方负责兜住，保证不影响主流程。
    pub fn save_recording_in(
        audio: &[i16],
        sample_rate: u32,
        dir: &Path,
        keep: usize,
    ) -> Result<Option<PathBuf>, String> {
        if audio.is_empty() {
            return Ok(None);
        }

        std::fs::create_dir_all(dir)
            .map_err(|e| format!("建录音目录 {} 失败: {e}", dir.display()))?;

        let duration = audio.len() as f64 / f64::from(sample_rate.max(1));
        let stem = format!(
            "{}_{}s",
            chrono::Local::now().format("%Y%m%d-%H%M%S"),
            duration.round() as u64
        );
        let path = Self::unique_path(dir, &stem);

        Self::write_wav(&path, audio, sample_rate)?;
        get_logger("audio.store").debug(format!("录音已留存: {}", path.display()));

        // 清理失败不影响这一轮已经落盘
        Self::prune_recordings_in(dir, keep);

        Ok(Some(path))
    }

    /// 默认目录（`Paths::recordings_dir()`）下存一轮录音。
    pub fn save_recording(audio: &[i16], sample_rate: u32) -> Result<Option<PathBuf>, String> {
        Self::save_recording_in(audio, sample_rate, &Paths::recordings_dir(), KEEP_RECORDINGS)
    }

    /// 同一秒里录了两轮也不会互相覆盖。
    fn unique_path(dir: &Path, stem: &str) -> PathBuf {
        let mut path = dir.join(format!("{stem}.wav"));
        let mut idx = 1;
        while path.exists() {
            path = dir.join(format!("{stem}-{idx}.wav"));
            idx += 1;
        }
        path
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let dir = std::env::temp_dir().join(format!("voice-mikon-audio-{tag}-{}-{nanos}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn 写出的wav是int16单声道原生采样率() {
        let dir = TempDir::new("wav");
        let path = dir.path().join("a.wav");
        let audio = [0i16, 1000, -1000, 32767, -32768];

        RecordingStore::write_wav(&path, &audio, 48_000).unwrap();

        let mut reader = hound::WavReader::open(&path).unwrap();
        let spec = reader.spec();
        assert_eq!(spec.channels, 1);
        assert_eq!(spec.sample_rate, 48_000);
        assert_eq!(spec.bits_per_sample, 16);
        assert_eq!(spec.sample_format, hound::SampleFormat::Int);

        let back: Vec<i16> = reader.samples::<i16>().map(|s| s.unwrap()).collect();
        assert_eq!(back, audio);
    }

    #[test]
    fn 只留最近20个录音() {
        let dir = TempDir::new("prune");
        for i in 0..25 {
            std::fs::write(dir.path().join(format!("{i:04}.wav")), [1u8, 2, 3]).unwrap();
        }

        let removed = RecordingStore::prune_recordings_in(dir.path(), KEEP_RECORDINGS);
        assert_eq!(removed.len(), 5);

        let mut left: Vec<String> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
            .collect();
        left.sort();
        assert_eq!(left.len(), 20);
        assert_eq!(left[0], "0005.wav", "留下的是名字靠后的 20 个");
        assert_eq!(left[19], "0024.wav");
    }

    #[test]
    fn 存一轮录音后自动轮转() {
        let dir = TempDir::new("rotate");
        for i in 0..20 {
            // 假录音也要用真实的时间戳命名：轮转是按**文件名**排序的（字典序 = 时间序）
            std::fs::write(
                dir.path().join(format!("20260101-0000{i:02}_1s.wav")),
                [1u8],
            )
            .unwrap();
        }

        let path = RecordingStore::save_recording_in(&[1, 2, 3], 16_000, dir.path(), KEEP_RECORDINGS)
            .unwrap()
            .expect("非空音频必须落盘");

        assert!(path.is_file());
        let count = std::fs::read_dir(dir.path()).unwrap().count();
        assert_eq!(count, 20);
    }

    #[test]
    fn 空音频不落盘() {
        let dir = TempDir::new("empty");
        let path = RecordingStore::save_recording_in(&[], 16_000, dir.path(), KEEP_RECORDINGS).unwrap();
        assert!(path.is_none());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn 同一秒两轮不互相覆盖() {
        let dir = TempDir::new("unique");
        let first = RecordingStore::save_recording_in(&[1, 2, 3], 16_000, dir.path(), 20)
            .unwrap()
            .unwrap();
        let second = RecordingStore::save_recording_in(&[4, 5, 6], 16_000, dir.path(), 20)
            .unwrap()
            .unwrap();
        assert_ne!(first, second, "同一秒里的两轮必须落在不同文件上");
        assert!(first.is_file() && second.is_file());
    }
}
