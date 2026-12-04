using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.IO;
using NAudio.Wave;
using VoiceMikonCSharp.Core.Controller;
using VoiceMikonCSharp.Core.Levels;
using VoiceMikonCSharp.Utils;

namespace VoiceMikonCSharp.Audio;

/// <summary>
/// **测试用**的"文件回放录音器"：拿一个 WAV 文件冒充麦克风。
///
/// 为什么要有它：夜里跑自动化测试要验"文字条按下时临时摘掉 WS_EX_NOACTIVATE 拿前台"
/// （<c>CapsuleWindow.FocusTextbar</c>），而文字条只在**有预览文本**时出现，预览文本
/// 要靠识别后端对**真实音频**出字 —— 测试时不能占用户的麦克风（人在睡觉，环境里也
/// 录不到内容）。回放器把 <c>data/recordings/*.wav</c> 里现成的录音按**真实时序**喂进
/// Core，让预览引擎照常出字。
///
/// ── 关键设计（错了整个测试就白做）──
///
/// 1. **按实时速率推进**：不把整个文件一下子塞出去，而是用 <see cref="Stopwatch"/>
///    算"从 <see cref="Start"/> 到现在应该回放到第几个样本"。预览引擎的分句与 VAD
///    依赖真实时序，加速喂会让出字节奏失真。
/// 2. **块粒度与真录音器一致**：<see cref="BlockSize"/>（= <c>Recorder.RecorderBlockSize</c>
///    = 1024，见 docs/decisions.md D-08）。喂进引擎的音频粒度不同，分句引擎内部按帧
///    切分的边界也跟着变 —— 所以 <see cref="DrainChunks"/> 只给**完整的块**，绝不给半块。
/// 3. **播完了继续"假装在录"**：文件播完后继续给静音块，直到 <see cref="Stop"/> 被调用
///    —— 否则控制器会以为录音异常结束（预览线程 / 电平泵都还在跑）。播完那一刻记一条日志。
///
/// ── 推进模型：按需补齐（不是后台线程）──
///
/// 没有采集线程：每次读（<see cref="Snapshot"/> / <see cref="DrainChunks"/> /
/// <see cref="Levels"/> / <see cref="NoiseFloor"/> / <see cref="Stop"/>）都先按真实时钟
/// 把"该回放的整块"补齐。好处是时序完全由时钟决定、与调用频率无关（不会因为预览线程
/// 忙就变慢），也没有多余线程要收尾。
///
/// 电平与底噪与 <see cref="Recorder"/> **同口径**：同一个块 RMS 既进电平窗口也喂底噪
/// 估计器（底噪跨轮保留，同 Recorder 的做法）。
/// </summary>
public sealed class FileReplayRecorder : IDrainableRecorder
{
    /// <summary>
    /// 喂给引擎的块大小（样本数）。
    ///
    /// 直接取真录音器的常量而不是自己写一个数：两块必须永远是同一个粒度（D-08）。
    /// 它是编译期常量，不会碰 <see cref="Recorder"/> 的任何运行时状态（更不会碰设备）。
    /// </summary>
    public const int BlockSize = Recorder.RecorderBlockSize;

    private static readonly Logger _log = Log.GetLogger("audio.replay");

    private readonly object _lock = new();
    private readonly string _path;
    private readonly short[] _audio;
    private readonly int _rate;
    private readonly int _levelWindow;

    // 环境底噪估计（滑动窗口 p10）：与 Recorder 同口径、同参数，**跨轮保留**
    // （底噪是"环境"的属性，不该一轮一变；留着上一轮的窗口，下一轮一开始就有先验）。
    private readonly NoiseFloorTracker _noise;

    private readonly List<short[]> _frames = new();
    private readonly Queue<double> _levels = new();

    private bool _running;
    private long _startTicks;         // Stopwatch 时间戳；0 = 没在回放
    private int _chunkCursor;         // DrainChunks 的帧游标（帧下标）
    private bool _exhaustedLogged;    // "播完了"只提示一次，不刷屏

    /// <summary>
    /// 造一个回放器。
    /// </summary>
    /// <param name="wavPath">WAV 文件路径（int16 单声道 PCM）。</param>
    /// <param name="levelWindow">电平窗口帧数（同时也是底噪估计的窗口帧数，与 Recorder 同默认）。</param>
    /// <exception cref="ArgumentException">路径为空。</exception>
    /// <exception cref="FileNotFoundException">文件不存在。</exception>
    /// <exception cref="InvalidDataException">不是 WAV / 格式不是 int16 单声道 / 没有音频数据。</exception>
    public FileReplayRecorder(string wavPath, int levelWindow = 48)
    {
        if (string.IsNullOrWhiteSpace(wavPath))
        {
            throw new ArgumentException("回放文件路径不能为空", nameof(wavPath));
        }

        _path = wavPath;
        _levelWindow = Math.Max(1, levelWindow);
        _noise = new NoiseFloorTracker(window: _levelWindow, minSamples: Math.Min(16, _levelWindow));

        // **明确失败**：文件不存在 / 格式不对都在构造时抛，不静默、不回落麦克风。
        // （装配层拿到异常就报错，绝不会偷偷改用真麦克风 —— 见 AppHost.MakeRecorder。）
        if (!File.Exists(wavPath))
        {
            throw new FileNotFoundException($"回放文件不存在: {wavPath}", wavPath);
        }

        (_audio, _rate) = LoadWav(wavPath);
    }

    /// <summary>WAV 的采样率（Hz）—— 回放器没有"设备原生率"，就是这个。</summary>
    public int NativeRate => _rate;

    /// <summary>WAV 全文样本数（诊断用）。</summary>
    public int SourceLength => _audio.Length;

    /// <summary>
    /// 已回放时长（秒）。
    ///
    /// 与 <see cref="Recorder.Elapsed"/> 同口径：从 <see cref="Start"/> 起算的真实时钟
    /// （不是"文件放到哪了"）—— 播完之后继续给静音，时钟照走。它与"已产出的样本数 /
    /// 采样率"只差一个块以内的取整（见 <see cref="Pump"/>）。
    /// </summary>
    public double Elapsed
    {
        get
        {
            lock (_lock)
            {
                if (!_running || _startTicks == 0)
                {
                    return 0.0;
                }

                return (Stopwatch.GetTimestamp() - _startTicks) / (double)Stopwatch.Frequency;
            }
        }
    }

    /// <summary>
    /// 最近的音量电平序列（线性 RMS，与 Recorder 同口径）。
    ///
    /// 读之前先补齐该回放的块 —— 电平条靠这条通道活着，预览关掉时没人调
    /// <see cref="DrainChunks"/>，电平也得照常动。
    /// </summary>
    public IReadOnlyList<double> Levels
    {
        get
        {
            lock (_lock)
            {
                Pump();
                return new List<double>(_levels);
            }
        }
    }

    /// <summary>
    /// 环境底噪估计（线性 RMS）；样本不足返回 null（**不是 0** —— 与 Recorder 同口径）。
    /// </summary>
    public double? NoiseFloor
    {
        get
        {
            lock (_lock)
            {
                Pump();
                return _noise.Floor();
            }
        }
    }

    /// <summary>
    /// 开始回放（从文件头开始）。重复调用 = 重新从头回放。
    ///
    /// 底噪窗口**故意不重置**（同 Recorder：底噪是环境的属性，不该一轮一变）。
    /// </summary>
    public bool Start()
    {
        lock (_lock)
        {
            _frames.Clear();
            _levels.Clear();
            _chunkCursor = 0;
            _exhaustedLogged = false;
            _startTicks = Stopwatch.GetTimestamp();
            _running = true;
        }

        _log.Info($"回放开始: {_path}({_audio.Length / (double)_rate:F1}s, {_rate} Hz, 块 {BlockSize} 样本)");
        return true;
    }

    /// <summary>
    /// 停止回放，返回**已回放**的样本 + 采样率。
    ///
    /// 先按真实时钟把"到此刻为止该回放的"补齐再收尾 —— 否则最后几块会丢。
    /// 停后帧列表清空：再调 <see cref="Snapshot"/> / <see cref="DrainChunks"/> 只会拿到空数组
    /// （与 <see cref="Recorder"/> 停后一致）。
    /// </summary>
    public RecorderStopResult Stop()
    {
        short[] samples;
        lock (_lock)
        {
            Pump();
            samples = Concat(_frames);
            _frames.Clear();
            _chunkCursor = 0;
            _running = false;
            _startTicks = 0;
        }

        _log.Info($"回放结束: 已回放 {samples.Length / (double)_rate:F1}s");
        return new RecorderStopResult(samples, _rate);
    }

    /// <summary>当前已回放的音频（**不消费**）。</summary>
    public short[] Snapshot()
    {
        lock (_lock)
        {
            Pump();
            return Concat(_frames);
        }
    }

    /// <summary>
    /// 取走"上次取走之后新增"的音频 —— 给流式引擎用，只需要增量。
    ///
    /// 只给**完整的块**：游标与已产出量都按块对齐（见 <see cref="Pump"/>），
    /// 所以返回的样本数永远是 <see cref="BlockSize"/> 的整数倍。
    /// </summary>
    public short[] DrainChunks()
    {
        lock (_lock)
        {
            Pump();

            int start = _chunkCursor;
            if (start >= _frames.Count)
            {
                return Array.Empty<short>();
            }

            _chunkCursor = _frames.Count;
            return Concat(_frames.GetRange(start, _frames.Count - start));
        }
    }

    // ---------- 内部 ----------

    /// <summary>
    /// 按**真实时钟**把该回放的块补齐（调用方必须已持锁）。
    ///
    /// 目标样本数 = 已过去的秒数 × 采样率，再**向下取整到整块** —— 不到一整块就先不给，
    /// 所以外面永远拿不到半块。回放速率只由时钟决定，与调用频率无关：预览线程忙着
    /// 识别、隔了几百毫秒才来拉一次，攒下的音频会在这次一次性喂出去（引擎内部自己按
    /// 帧切分，句边界不会丢）—— 与真录音器"识别期间攒音频"的行为一致。
    /// </summary>
    private void Pump()
    {
        if (!_running)
        {
            return;
        }

        double elapsed = (Stopwatch.GetTimestamp() - _startTicks) / (double)Stopwatch.Frequency;
        long targetBlocks = (long)(elapsed * _rate) / BlockSize;

        while (_frames.Count < targetBlocks)
        {
            AppendBlock();
        }
    }

    /// <summary>产出一块：文件里的内容 / 播完后的静音；顺手算 RMS 喂电平与底噪。</summary>
    private void AppendBlock()
    {
        int offset = _frames.Count * BlockSize;
        var block = new short[BlockSize];

        if (offset < _audio.Length)
        {
            int n = Math.Min(BlockSize, _audio.Length - offset);
            Array.Copy(_audio, offset, block, 0, n);

            // 文件尾巴不足一块时剩下的补 0（数组默认就是 0）。
        }
        else if (!_exhaustedLogged)
        {
            // 播完了：**继续"假装在录"**（给静音块），直到 Stop() 被调用 ——
            // 不给的话控制器会以为录音异常结束（预览线程 / 电平泵都还在跑）。
            // 只提示一次。
            _exhaustedLogged = true;
            _log.Info("回放文件已播完,继续给静音直到 Stop()");
        }

        _frames.Add(block);

        // 同一个 RMS 顺手喂给底噪估计器 —— 它和电平条看的是同一串块，
        // 不该有第二份数据源（与 Recorder.Loop 同口径）。
        double rms = DevicePicker.RmsOf(block);

        _levels.Enqueue(rms);
        while (_levels.Count > _levelWindow)
        {
            _levels.Dequeue();
        }

        _noise.Update(rms);
    }

    /// <summary>把帧拼成 int16 单声道数组（各帧本来就是单声道 int16）。</summary>
    private static short[] Concat(List<short[]> frames)
    {
        if (frames.Count == 0)
        {
            return Array.Empty<short>();
        }

        int total = 0;
        foreach (short[] frame in frames)
        {
            total += frame.Length;
        }

        var result = new short[total];
        int offset = 0;
        foreach (short[] frame in frames)
        {
            Array.Copy(frame, 0, result, offset, frame.Length);
            offset += frame.Length;
        }

        return result;
    }

    /// <summary>
    /// 读 WAV 全文（int16 单声道 PCM）。
    ///
    /// 用 NAudio 的 <see cref="WaveFileReader"/>：它自己会跳过多余的块（LIST / fact …）
    /// 并认得 WAVE_FORMAT_EXTENSIBLE，比手写 RIFF 解析少几处能踩的坑。读的是原始字节，
    /// 再按小端 int16 拼回来 —— 不做任何重采样 / 混音（那是识别链路的事）。
    /// </summary>
    private static (short[] Audio, int Rate) LoadWav(string path)
    {
        WaveFormat format;
        byte[] bytes;

        // 读文件本身可能失败（不是 WAV / 截断 / 被占用）—— 统一包成 InvalidDataException
        // 并带上路径，调用方一眼看得出是哪个文件的问题。
        try
        {
            using var reader = new WaveFileReader(path);
            format = reader.WaveFormat;

            long length = reader.Length;
            if (length <= 0)
            {
                bytes = Array.Empty<byte>();
            }
            else if (length > int.MaxValue)
            {
                throw new InvalidDataException($"回放文件太大({length} 字节),不支持");
            }
            else
            {
                bytes = new byte[(int)length];
                int read = 0;
                while (read < bytes.Length)
                {
                    int n = reader.Read(bytes, read, bytes.Length - read);
                    if (n <= 0)
                    {
                        break;
                    }

                    read += n;
                }

                if (read != bytes.Length)
                {
                    Array.Resize(ref bytes, read);
                }
            }
        }
        catch (Exception ex)
        {
            throw new InvalidDataException($"读不了回放文件 {path}: {ex.Message}", ex);
        }

        // 格式校验放在 try **外面**：要抛的是自己的 InvalidDataException（说清要什么格式），
        // 不能被上面的兜底改写成"读不了"。
        // Extensible 也收：16 bit + 单声道的 extensible 必然是 PCM（float 得 32 bit）。
        bool pcm = format.Encoding is WaveFormatEncoding.Pcm or WaveFormatEncoding.Extensible;
        if (!pcm || format.BitsPerSample != 16 || format.Channels != 1)
        {
            throw new InvalidDataException(
                $"回放文件格式不对(要 int16 单声道 PCM): {path} " +
                $"实际 {format.Encoding}/{format.BitsPerSample}bit/{format.Channels}ch");
        }

        int count = bytes.Length / 2;
        if (count == 0)
        {
            throw new InvalidDataException($"回放文件里没有音频数据: {path}");
        }

        var audio = new short[count];
        Buffer.BlockCopy(bytes, 0, audio, 0, count * 2);
        return (audio, format.SampleRate);
    }
}
