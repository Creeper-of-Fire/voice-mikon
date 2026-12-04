using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.IO;
using System.Linq;
using System.Text;
using System.Threading;
using VoiceMikonCSharp.Audio;
using VoiceMikonCSharp.Core.Controller;
using Xunit;

namespace VoiceMikonCSharp.Audio.Tests;

/// <summary>
/// 文件回放录音器的单元测试。
///
/// 只验**纯逻辑**：实时推进、1024 块粒度、增量语义、播完给静音、明确失败。
/// **不占麦克风、不注入输入、不抢焦点**（AGENTS.md 原则 4）—— 回放器压根不碰音频设备。
/// 测试用的 WAV 由测试自己生成到临时目录，**不用** <c>data/recordings/</c> 里的真实录音
/// （那是用户隐私）。
/// </summary>
public class FileReplayRecorderTests
{
    private const int Rate = 16000;

    /// <summary>长文件：10 秒 —— 0.4 秒时远不该播完（"一次性把整个文件塞出去"会在这里露馅）。</summary>
    private const double LongSeconds = 10.0;

    [Fact]
    public void 采样率等于Wav的采样率()
    {
        string dir = TempDir();
        try
        {
            var rec = new FileReplayRecorder(WriteSine(dir, "a.wav", 1.0));

            Assert.Equal(Rate, rec.NativeRate);
        }
        finally
        {
            Directory.Delete(dir, recursive: true);
        }
    }

    [Fact]
    public void 块粒度与真录音器一致()
    {
        // 喂进引擎的音频粒度必须与真录音器一样（D-08），否则分句边界跟着变。
        Assert.Equal(1024, FileReplayRecorder.BlockSize);
        Assert.Equal(Recorder.RecorderBlockSize, FileReplayRecorder.BlockSize);
    }

    [Fact]
    public void 刚启动时还没有样本()
    {
        // 回放器必须按**实时速率**推进：刚 Start 的一瞬间不该已经有一堆样本。
        string dir = TempDir();
        try
        {
            var rec = new FileReplayRecorder(WriteSine(dir, "long.wav", LongSeconds));

            Assert.True(rec.Start());
            short[] first = rec.Snapshot();

            Assert.True(
                first.Length <= 2 * FileReplayRecorder.BlockSize,
                $"刚启动就给了 {first.Length} 个样本(整个文件 {LongSeconds * Rate})——不是实时推进");
        }
        finally
        {
            Directory.Delete(dir, recursive: true);
        }
    }

    [Fact]
    public void 按真实时钟推进()
    {
        string dir = TempDir();
        try
        {
            var rec = new FileReplayRecorder(WriteSine(dir, "long.wav", LongSeconds));

            var sw = Stopwatch.StartNew();
            Assert.True(rec.Start());
            Thread.Sleep(400);
            short[] snap = rec.Snapshot();
            double elapsed = sw.Elapsed.TotalSeconds;

            double expected = elapsed * Rate;

            // 样本数 ≈ 经过秒数 × 采样率（向整块取整，留一整块 + 计时误差的余量）
            Assert.InRange(snap.Length, (int)(expected * 0.5), (int)expected + (2 * FileReplayRecorder.BlockSize));

            // 10 秒的文件，0.4 秒时远不该播完
            Assert.True(snap.Length < (int)(LongSeconds * Rate), $"只过了 {elapsed:F2}s 却已给出 {snap.Length} 个样本");
        }
        finally
        {
            Directory.Delete(dir, recursive: true);
        }
    }

    [Fact]
    public void DrainChunks只给增量且累计等于全量()
    {
        string dir = TempDir();
        try
        {
            var rec = new FileReplayRecorder(WriteSine(dir, "long.wav", LongSeconds));
            Assert.True(rec.Start());

            Thread.Sleep(250);
            short[] first = rec.DrainChunks();

            Thread.Sleep(250);
            short[] second = rec.DrainChunks();

            Assert.True(first.Length > 0, "第一次拉取应该有样本");
            Assert.True(second.Length > 0, "第二次拉取应该有**新增**样本");

            // 用 Stop() 冻结时间再核对：两次增量拼起来必须是全量的**前缀**
            // —— 没有重复、没有漏块（这就是"只给新增"的语义）。
            RecorderStopResult all = rec.Stop();
            short[] joined = first.Concat(second).ToArray();

            Assert.True(joined.Length <= all.Samples.Length);
            Assert.Equal(joined, all.Samples.Take(joined.Length).ToArray());

            // 停之后再拉：什么都没有（与真录音器停后清空一致）
            Assert.Empty(rec.DrainChunks());
            Assert.Empty(rec.Snapshot());
        }
        finally
        {
            Directory.Delete(dir, recursive: true);
        }
    }

    [Fact]
    public void 每次给的都是完整的块()
    {
        string dir = TempDir();
        try
        {
            var rec = new FileReplayRecorder(WriteSine(dir, "long.wav", LongSeconds));
            Assert.True(rec.Start());

            Thread.Sleep(300);
            short[] first = rec.DrainChunks();

            Thread.Sleep(150);
            short[] second = rec.DrainChunks();

            short[] snap = rec.Snapshot();
            RecorderStopResult all = rec.Stop();

            Assert.True(first.Length > 0);
            Assert.True(second.Length > 0);

            // 绝不给半块：增量 / 快照 / 停止结果都是 1024 的整数倍
            Assert.Equal(0, first.Length % FileReplayRecorder.BlockSize);
            Assert.Equal(0, second.Length % FileReplayRecorder.BlockSize);
            Assert.Equal(0, snap.Length % FileReplayRecorder.BlockSize);
            Assert.Equal(0, all.Samples.Length % FileReplayRecorder.BlockSize);
        }
        finally
        {
            Directory.Delete(dir, recursive: true);
        }
    }

    [Fact]
    public void 播完后继续给静音直到Stop()
    {
        string dir = TempDir();
        try
        {
            // 0.1 秒的短文件（不是 1024 的整数倍，顺便验尾巴补零）
            var audio = new short[1600];
            for (int i = 0; i < audio.Length; i++)
            {
                audio[i] = (short)(1000 + (i % 100));
            }

            string path = Path.Combine(dir, "short.wav");
            RecordingStore.WriteWav(path, audio, Rate);

            var rec = new FileReplayRecorder(path);
            Assert.True(rec.Start());

            Thread.Sleep(700);   // 远超文件长度
            short[] snap = rec.Snapshot();

            // 播完之后还在继续"录"（否则控制器会以为录音异常结束）
            Assert.True(snap.Length > audio.Length, $"播完后应该继续给静音,实际只有 {snap.Length} 个样本");

            // 文件里的内容原样在前
            for (int i = 0; i < audio.Length; i++)
            {
                Assert.Equal(audio[i], snap[i]);
            }

            // 之后全是静音
            for (int i = audio.Length; i < snap.Length; i++)
            {
                Assert.Equal(0, snap[i]);
            }

            // Stop() 也带着这段静音
            RecorderStopResult all = rec.Stop();
            Assert.True(all.Samples.Length >= snap.Length);
            Assert.Equal(Rate, all.SampleRate);
        }
        finally
        {
            Directory.Delete(dir, recursive: true);
        }
    }

    [Fact]
    public void Stop返回已回放样本与采样率()
    {
        string dir = TempDir();
        try
        {
            var rec = new FileReplayRecorder(WriteSine(dir, "long.wav", LongSeconds));
            Assert.True(rec.Start());

            Thread.Sleep(300);
            RecorderStopResult result = rec.Stop();

            Assert.Equal(Rate, result.SampleRate);
            Assert.True(result.Samples.Length > 0, "Stop 应该带回已回放的样本");
            Assert.Equal(0, result.Samples.Length % FileReplayRecorder.BlockSize);

            // 停后清空（与真录音器一致）
            Assert.Empty(rec.Snapshot());
            Assert.Empty(rec.DrainChunks());
        }
        finally
        {
            Directory.Delete(dir, recursive: true);
        }
    }

    [Fact]
    public void 电平反映当前块的真实Rms()
    {
        string dir = TempDir();
        try
        {
            // 幅度 16000 的正弦：RMS ≈ 16000/32768 × 0.707 ≈ 0.345
            var audio = new short[Rate];
            for (int i = 0; i < audio.Length; i++)
            {
                audio[i] = (short)(16000 * Math.Sin(2.0 * Math.PI * 440.0 * i / Rate));
            }

            string path = Path.Combine(dir, "sine.wav");
            RecordingStore.WriteWav(path, audio, Rate);

            var rec = new FileReplayRecorder(path);
            Assert.True(rec.Start());

            Thread.Sleep(300);
            IReadOnlyList<double> levels = rec.Levels;

            Assert.NotEmpty(levels);
            Assert.All(levels, v => Assert.InRange(v, 0.0, 1.0));
            Assert.True(levels[^1] > 0.05, $"满幅正弦的电平不该接近 0: {levels[^1]}");
        }
        finally
        {
            Directory.Delete(dir, recursive: true);
        }
    }

    [Fact]
    public void 底噪估计在样本不足时是null()
    {
        // 与真录音器同口径：攒够 16 帧（约 1 秒）才开始给估计，之前是 null（不是 0）。
        string dir = TempDir();
        try
        {
            var rec = new FileReplayRecorder(WriteSine(dir, "long.wav", LongSeconds));
            Assert.True(rec.Start());

            Assert.Null(rec.NoiseFloor);
        }
        finally
        {
            Directory.Delete(dir, recursive: true);
        }
    }

    [Fact]
    public void 文件不存在时明确失败()
    {
        string dir = TempDir();
        try
        {
            string path = Path.Combine(dir, "不存在.wav");

            // 不静默、不回落：构造时就抛
            Assert.Throws<FileNotFoundException>(() => { _ = new FileReplayRecorder(path); });
        }
        finally
        {
            Directory.Delete(dir, recursive: true);
        }
    }

    [Fact]
    public void 格式不对时明确失败()
    {
        string dir = TempDir();
        try
        {
            // 1) 根本不是 WAV
            string garbage = Path.Combine(dir, "garbage.wav");
            File.WriteAllBytes(garbage, new byte[] { 1, 2, 3, 4, 5, 6, 7, 8 });
            Assert.Throws<InvalidDataException>(() => { _ = new FileReplayRecorder(garbage); });

            // 2) 是 WAV 但不是"int16 单声道"（双声道）
            string stereo = Path.Combine(dir, "stereo.wav");
            WriteRawWav(stereo, channels: 2, bits: 16, rate: Rate, data: new byte[64]);
            Assert.Throws<InvalidDataException>(() => { _ = new FileReplayRecorder(stereo); });
        }
        finally
        {
            Directory.Delete(dir, recursive: true);
        }
    }

    // ---------- 辅助 ----------

    /// <summary>写一个正弦 WAV（int16 单声道，走与留存同一个写入函数）。</summary>
    private static string WriteSine(string dir, string name, double seconds, int rate = Rate)
    {
        int n = (int)(seconds * rate);
        var audio = new short[n];
        for (int i = 0; i < n; i++)
        {
            audio[i] = (short)(8000 * Math.Sin(2.0 * Math.PI * 440.0 * i / rate));
        }

        string path = Path.Combine(dir, name);
        RecordingStore.WriteWav(path, audio, rate);
        return path;
    }

    /// <summary>手写一个格式"不对"的 WAV（声道数 / 位深可调），用来验明确失败。</summary>
    private static void WriteRawWav(string path, int channels, int bits, int rate, byte[] data)
    {
        int blockAlign = channels * bits / 8;

        using var fs = new FileStream(path, FileMode.Create, FileAccess.Write);
        using var writer = new BinaryWriter(fs, new UTF8Encoding(false));

        writer.Write(Encoding.ASCII.GetBytes("RIFF"));
        writer.Write(36 + data.Length);
        writer.Write(Encoding.ASCII.GetBytes("WAVE"));

        writer.Write(Encoding.ASCII.GetBytes("fmt "));
        writer.Write(16);
        writer.Write((short)1);              // PCM
        writer.Write((short)channels);
        writer.Write(rate);
        writer.Write(rate * blockAlign);
        writer.Write((short)blockAlign);
        writer.Write((short)bits);

        writer.Write(Encoding.ASCII.GetBytes("data"));
        writer.Write(data.Length);
        writer.Write(data);
        writer.Flush();
    }

    private static string TempDir()
    {
        string dir = Path.Combine(Path.GetTempPath(), "voice-mikon-csharp-replaytests", Guid.NewGuid().ToString("N"));
        Directory.CreateDirectory(dir);
        return dir;
    }
}
