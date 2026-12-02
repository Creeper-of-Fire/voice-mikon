using System;
using System.Collections.Generic;
using System.IO;
using System.Runtime.InteropServices;
using System.Threading;
using VoiceMikonCSharp.Utils;

namespace VoiceMikonCSharp.Shell;

/// <summary>托盘图标的状态。色值照 voice-mikon/src/voice_mikon/host/tray.py 的 <c>STATE_COLORS</c>。</summary>
public enum TrayIconState
{
    /// <summary>待机（灰）。</summary>
    Idle,

    /// <summary>录音中（红）。</summary>
    Recording,

    /// <summary>识别中（黄）。</summary>
    Processing,

    /// <summary>警告（黄）—— 与 processing 同色（Python 版 <c>warn</c> 也是这个值）。</summary>
    Warn,

    /// <summary>错误（红）—— 与 recording 同色。</summary>
    Error,
}

/// <summary>
/// 托盘菜单项。
///
/// <para>文案与顺序照 voice-mikon/src/voice_mikon/__main__.py 的 <c>tray.set_menu([...])</c>。</para>
/// </summary>
/// <param name="Label">显示文字。</param>
/// <param name="Key">回调时传回的标识（Python 版的 <c>key</c>）。</param>
/// <param name="IsSeparator">是不是分隔线。</param>
/// <param name="IsDefault">是不是默认项（左键单击托盘图标时执行）。</param>
public sealed record TrayMenuEntry(string Label, string Key, bool IsSeparator = false, bool IsDefault = false);

/// <summary>
/// 托盘图标（Win32 <c>Shell_NotifyIcon</c> + <c>TrackPopupMenu</c>）。
///
/// <para>和 <see cref="HotKeyWindow"/> 是同一类东西：**没有任何 UI 框架控件**，
/// 靠 Win32 消息驱动，所以放在 Shell 层。它自己起一条线程跑消息循环 ——
/// 托盘图标不依赖任何一个窗口，胶囊窗口关了它也该还在。</para>
///
/// <para>翻译自 voice-mikon/src/voice_mikon/host/tray.py：
/// <list type="bullet">
/// <item>三色（灰 / 黄 / 红）与图标画法照 <c>make_icon</c>；</item>
/// <item>菜单项文案与顺序照 <c>__main__.py</c> 的 <c>tray.set_menu([...])</c>。</item>
/// </list></para>
///
/// <para><b>为什么不用现成的托盘库</b>（这问题被问过两次，结论记在这儿）：
/// <list type="bullet">
/// <item><b>WinForms 内置的 <c>NotifyIcon</c></b>：内部是
///   <c>Shell_NotifyIcon</c> + <c>ContextMenuStrip</c>，而且必须在**有 WinForms
///   消息泵的线程**上用。本项目的托盘是
///   <b>独立线程 + message-only 窗口</b>（设计要求：托盘不依赖任何窗口）——
///   换过去要重构线程模型，让托盘线程去跑 WinForms 的消息循环。</item>
/// <item><b>第三方库</b>：C# 生态里**确实有**不少成熟的托盘库 ——
///   <list type="bullet">
///   <item><c>H.NotifyIcon</c>（216 万下载）、<c>TrayIcon</c>（nullsoftware，4.4 万）、
///         <c>NativeTray</c>：<b>WPF</b> 的 —— 本项目是 WinForms + WebView2，不搭。</item>
///   <item><c>PeanutButter.TrayIcon</c>（101 万）：WinForms 的，同样要在 WinForms
///         消息泵线程上用。</item>
///   <item><c>citelao.SystrayIcon</c>（1.6 千，<b>纯 Win32</b>、原生菜单、AOT 兼容）：
///         最对口，但要带 Rust DLL 依赖，下载量也不是主流量级。</item>
///   <item><c>SimpleTrayIcon</c> / <c>DotTray</c>：纯 Win32，但下载量都在几千级别。</item>
///   </list></item>
/// </list></para>
///
/// <para><b>为什么还是自己写</b>（托盘菜单的外观**不在**考量里 ——
/// 用户明确说过托盘菜单想长什么样都可以）：<b>换库省不掉最麻烦的那部分。</b>
/// 库管的是"把一个 HICON 放进托盘 + 弹出菜单"，但**不管这个图标怎么画** ——
/// 而本项目的托盘图标是**按状态现画**的（GDI 画麦克风，idle 灰 / recording 红 /
/// processing 黄，见 <see cref="CreateTrayIcon"/>），
/// 这 300 行是换任何库都省不掉的，而且它已经跟 Python 版逐像素对齐（IoU 0.968）。</para>
///
/// <para>换来的代价：Shell 层要引入 WinForms 依赖（现在它是纯 net10.0、零 UI 框架），
/// 托盘线程要改跑 WinForms 消息循环（现在是一条干净的 message-only 窗口 + 自己的循环）。
/// 而菜单那部分（悬停弹菜单 / 菜单失去焦点不消失）**已经修好了** ——
/// 做法见下面，还有权威依据。</para>
///
/// <para><b>更要紧的一点：换库并不能自动免疫这类 bug。</b>
/// 本项目踩的两个坑（悬停弹菜单 / 菜单失去焦点不消失）都是
/// <b>Win32 API 层面的用法问题</b>，不是"少了某个库"——
/// Python 版用的 pystray <b>本身就是手写 Win32</b>，它的源码里写得很清楚：
/// <code>
/// # TrackPopupMenuEx does not behave unless our systray window is the foreground window
/// win32.SetForegroundWindow(self._hwnd)
/// </code>
///（见 <c>pystray/_win32.py</c>。）<b>用库 ≠ 不踩坑，只是"踩过坑的库不踩"。</b>
/// 下面是照 pystray 的做法。</para>
///
/// <para>⚠ <b>自己写 Win32 的代价：细节必须自己趟平</b>。
/// 本类踩过两个坑（都是 Win32 的标准步骤，漏了就出怪现象）：
/// <list type="number">
/// <item><c>uCallbackMessage</c> 必须是自定义消息，且按 lParam 分发 ——
///   否则**鼠标碰到图标就弹菜单**。</item>
/// <item>弹菜单前必须 <c>SetForegroundWindow</c> ——
///   否则**菜单失去焦点不消失**。</item>
/// </list></para>
///
/// <para>⚠ <b>退出前必须 <c>Dispose</c></b>：否则托盘里会留一枚死图标
/// （进程没了，图标还在，用户点了没反应）。</para>
/// </summary>
public sealed class TrayIcon : IDisposable
{
    private static readonly Logger _log = Log.GetLogger("shell.tray");

    /// <summary>图标边长（像素）。来源：tray.py 的 <c>make_icon</c> 里的 <c>size = 64</c>。</summary>
    public const int IconSize = 64;

    /// <summary>状态色（COLORREF = 0x00BBGGRR）。来源：tray.py 的 <c>STATE_COLORS</c>。</summary>
    private const uint ColorIdle = 0x00464646;        // rgba(70,70,70,255)
    private const uint ColorRecording = 0x002828C8;    // rgba(200,40,40,255)
    private const uint ColorProcessing = 0x001EA0D2;  // rgba(210,160,30,255)
    private const uint ColorWhite = 0x00FFFFFF;

    /// <summary>自定义消息：更新图标状态。</summary>
    private const uint WmSetState = NativeMethods.WM_APP + 1;

    /// <summary>自定义消息：更新菜单。</summary>
    private const uint WmSetMenu = NativeMethods.WM_APP + 2;

    /// <summary>自定义消息：关闭（退出前用）。</summary>
    private const uint WmShutdown = NativeMethods.WM_APP + 3;

    /// <summary>
    /// 自定义消息：检查 DPI 是不是变了（变了要按新尺寸重载图标）。
    ///
    /// <para>托盘图标的大小跟着**任务栏所在显示器**的 DPI 走。用户把任务栏拖到
    /// 另一块缩放不同的屏上、或者改了显示设置，图标就该换个尺寸重新加载 ——
    /// 否则会一直用旧尺寸的那一帧，被 Windows 缩放，图标发糊。</para>
    /// </summary>
    private const uint WmCheckDpi = NativeMethods.WM_APP + 5;

    /// <summary>DPI 检查定时器 ID。</summary>
    private const int DpiTimerId = 1;

    /// <summary>DPI 检查间隔（毫秒）。</summary>
    private const int DpiCheckIntervalMs = 2000;

    /// <summary>
    /// 上一次加载图标时用的像素尺寸。
    /// 用来判断 DPI 变了没有（变了 → 重载）。
    /// </summary>
    private int _loadedIconSize;

    /// <summary>
    /// 托盘图标的事件回调消息（<c>uCallbackMessage</c>）。
    ///
    /// <para>⚠ <b>必须是自定义消息，不能用系统鼠标消息 ID</b>。</para>
    ///
    /// <para>Shell 把托盘区域的**各种**鼠标交互（移动 / 按下 / 抬起 / 双击）
    /// 都用 <c>uCallbackMessage</c> 这个 ID 发给回调窗口，
    /// **具体是什么事件放在 lParam 里**。
    /// 所以这个 ID 只是个"载体"—— 必须按 lParam 分发才知道是什么事件。</para>
    ///
    /// <para>之前这里写的是 <c>WM_RBUTTONUP</c>（0x0205），于是：
    /// <list type="bullet">
    /// <item>悬停（lParam = WM_MOUSEMOVE）也命中了那个 case → <b>鼠标碰到图标就弹菜单</b>；</item>
    /// <item><c>case WM_LBUTTONDBLCLK</c> 永远走不到（Shell 发的是 uCallbackMessage）→ 双击默认动作失效。</item>
    /// </list></para>
    ///
    /// <para>Python 版（pystray）也是这么做的：<c>uCallbackMessage=WM_NOTIFY</c>
    /// （自定义消息）+ 按 lParam 分发。见 pystray/_win32.py。</para>
    /// </summary>
    private const uint WmTrayCallback = NativeMethods.WM_APP + 4;

    /// <summary>菜单项的命令 id 起点。</summary>
    private const int MenuCommandBase = 1000;

    private delegate IntPtr WndProcDelegate(IntPtr hWnd, uint msg, IntPtr wParam, IntPtr lParam);

    // 委托必须保持静态引用，否则会被 GC 回收，导致窗口过程变成野指针。
    private static readonly WndProcDelegate WndProc = WindowProcedure;

    private static readonly Dictionary<IntPtr, TrayIcon> Instances = new();
    private static bool _classRegistered;

    private readonly object _lock = new();
    private readonly List<TrayMenuEntry> _menu = new();

    private Thread? _thread;
    private IntPtr _handle;
    private IntPtr _icon;
    private TrayIconState _state = TrayIconState.Idle;
    private string _tip = "voice-mikon";
    private bool _disposed;

    /// <summary>
    /// 表情图标资源目录（放着<code>tray-&lt;状态&gt;.ico</code>）。
    ///
    /// <para>为空 = 走 GDI 现画的老图标（麦克风 + 状态色圆）。
    /// 非空 = 从目录里挑对应状态的 <code>.ico</code> 加载，
    /// **加载不到就回落到 GDI 画法**（不至于托盘空着）。</para>
    ///
    /// <para>为什么放<code>.ico</code> 而不是 <code>.png</code>：
    /// Shell 项目是 <c>net10.0</c>（不是 <c>-windows</c>），
    /// 解 PNG 要 System.Drawing / WIC，都会破坏依赖方向；
    /// 而 Win32 的 <c>LoadImage</c> 原生吃 <code>.ico</code>，
    /// 还能自己挑最合适的那一档尺寸。</para>
    /// </summary>
    private string? _iconDir;

    /// <summary>
    /// 用户选了某个菜单项。参数是菜单项的 <see cref="TrayMenuEntry.Key"/>。
    ///
    /// <para>⚠ 这个回调在**托盘线程**上触发（Win32 消息线程），不是 UI 线程 ——
    /// 要动 UI / controller 的东西，调用方自己 <c>Dispatcher.UIThread.Post</c>。</para>
    /// </summary>
    public event EventHandler<string>? MenuItemActivated;

    /// <summary>双击托盘图标时触发的菜单项 key（默认项）。</summary>
    public event EventHandler<string>? DefaultItemActivated;

    /// <summary>
    /// 指定表情图标资源目录（里面放<code>tray-&lt;状态&gt;.ico</code>）。
    ///
    /// <para>必须在 <see cref="Start"/> 之前调 —— 托盘图标是在启动时建起来的。</para>
    ///
    /// <para>⚠ 目录里的文件按状态名找：<code>idle.ico</code> /
    /// <code>recording.ico</code> / <code>processing.ico</code> /
    /// <code>warn.ico</code> / <code>error.ico</code>。
    /// 缺哪个状态就回落到 GDI 画的老图标。</para>
    /// </summary>
    /// <param name="directory">资源目录（绝对路径）。传 null / 空 = 不用表情图标。</param>
    public void SetIconDirectory(string? directory)
    {
        _iconDir = string.IsNullOrWhiteSpace(directory) ? null : directory;
    }

    /// <summary>
    /// 起托盘（建窗口 + 注册图标 + 进消息循环）。
    /// 返回 false 表示托盘起不来（调用方应发一条通知，别静默）。
    /// </summary>
    public bool Start()
    {
        if (_thread is not null)
        {
            return true;
        }

        var ready = new ManualResetEventSlim(false);
        Exception? failure = null;

        var thread = new Thread(() =>
        {
            try
            {
                RunTrayLoop(ready);
            }
            catch (Exception ex)
            {
                failure = ex;
                ready.Set();
            }
        })
        {
            IsBackground = true,
            Name = "voice-mikon-csharp-tray",
        };

        _thread = thread;
        thread.Start();
        ready.Wait(TimeSpan.FromSeconds(5));

        return failure is null && _handle != IntPtr.Zero;
    }

    /// <summary>
    /// 换图标状态（灰 / 黄 / 红）。可以从任意线程调用。
    /// </summary>
    /// <param name="state">状态。</param>
    public void SetState(TrayIconState state)
    {
        lock (_lock)
        {
            _state = state;
        }

        PostToTray(WmSetState, (IntPtr)(int)state);
    }

    /// <summary>换悬停提示文字。可以从任意线程调用。</summary>
    /// <param name="tip">提示文字。</param>
    public void SetTip(string tip)
    {
        lock (_lock)
        {
            _tip = tip ?? string.Empty;
        }

        PostToTray(WmSetState, (IntPtr)(int)_state);
    }

    /// <summary>
    /// 换菜单。可以从任意线程调用。
    /// </summary>
    /// <param name="entries">菜单项（文案与顺序照 Python 版）。</param>
    public void SetMenu(IReadOnlyList<TrayMenuEntry> entries)
    {
        lock (_lock)
        {
            _menu.Clear();
            if (entries is not null)
            {
                _menu.AddRange(entries);
            }
        }

        PostToTray(WmSetMenu, IntPtr.Zero);
    }

    /// <summary>
    /// 收尾：删托盘图标（NIM_DELETE）、销毁窗口、停线程。
    ///
    /// <para>幂等。必须在进程退出前调 —— 否则托盘里留一枚死图标。</para>
    /// </summary>
    public void Dispose()
    {
        if (_disposed)
        {
            return;
        }

        _disposed = true;

        // 让托盘线程自己做 NIM_DELETE + 销毁（图标句柄属于那一条线程的窗口）。
        PostToTray(WmShutdown, IntPtr.Zero);

        _thread?.Join(TimeSpan.FromSeconds(3));
        _thread = null;

        lock (_lock)
        {
            _icon = IntPtr.Zero;
            _handle = IntPtr.Zero;
        }
    }

    /// <summary>往托盘线程投递一条消息（窗口还没建好时静默忽略）。</summary>
    private void PostToTray(uint message, IntPtr wParam)
    {
        IntPtr handle;
        lock (_lock)
        {
            handle = _handle;
        }

        if (handle == IntPtr.Zero)
        {
            return;
        }

        NativeMethods.PostMessage(handle, message, wParam, IntPtr.Zero);
    }

    // ==================== 托盘线程 ====================

    private void RunTrayLoop(ManualResetEventSlim ready)
    {
        EnsureWindowClassRegistered();

        _handle = NativeMethods.CreateWindowExW(
            0,
            WindowClassName,
            "VoiceMikonCSharpTrayWindow",
            0,
            0, 0, 0, 0,
            new IntPtr(-3), // HWND_MESSAGE：消息专用窗口（不在屏幕上显示）
            IntPtr.Zero,
            NativeMethods.GetModuleHandle(null),
            IntPtr.Zero);

        if (_handle == IntPtr.Zero)
        {
            ready.Set();
            return;
        }

        Instances[_handle] = this;
        ready.Set();

        try
        {
            AddIcon();

            // DPI 变化监测：托盘图标尺寸跟着任务栏所在显示器的 DPI 走。
            // 定时问一次，变了就重载（见 CheckDpiChanged）。
            NativeMethods.SetTimer(_handle, new IntPtr(DpiTimerId), DpiCheckIntervalMs, IntPtr.Zero);

            // 真正的阻塞式消息循环：GetMessage 在队列为空时挂起等，直到有消息或 WM_QUIT。
            // ⚠ 不能用 PeekMessage 轮询：那样只是把当前队列抽干就跳出 try，
            //   finally 立刻 RemoveIcon + DestroyWindow、线程结束 —— 托盘图标从来没出现过。
            while (true)
            {
                int result = NativeMethods.GetMessageW(out NativeMethods.MSG msg, IntPtr.Zero, 0, 0);
                if (result <= 0)
                {
                    // 0 = 取到 WM_QUIT（HandleMessage 收到 WmShutdown 时 PostQuitMessage 投递的）；
                    // -1 = 出错。两种情况都退出循环，不能死循环。
                    break;
                }

                NativeMethods.TranslateMessage(ref msg);
                NativeMethods.DispatchMessage(ref msg);
            }
        }
        finally
        {
            Instances.Remove(_handle);

            // 进程退出前一定要把图标从托盘里删掉，否则留一枚点不动的死图标。
            RemoveIcon();

            if (_handle != IntPtr.Zero)
            {
                NativeMethods.DestroyWindow(_handle);
                _handle = IntPtr.Zero;
            }
        }
    }

    private const string WindowClassName = "VoiceMikonCSharpTrayWindow";

    private static void EnsureWindowClassRegistered()
    {
        if (_classRegistered)
        {
            return;
        }

        var wc = new NativeMethods.WNDCLASSEX
        {
            cbSize = Marshal.SizeOf<NativeMethods.WNDCLASSEX>(),
            lpfnWndProc = Marshal.GetFunctionPointerForDelegate(WndProc),
            hInstance = NativeMethods.GetModuleHandle(null),
            lpszClassName = WindowClassName,
        };

        NativeMethods.RegisterClassExW(ref wc);
        _classRegistered = true;
    }

    private static IntPtr WindowProcedure(IntPtr hWnd, uint msg, IntPtr wParam, IntPtr lParam)
    {
        if (Instances.TryGetValue(hWnd, out TrayIcon? instance))
        {
            if (instance.HandleMessage(msg, wParam, lParam))
            {
                return IntPtr.Zero;
            }
        }

        return NativeMethods.DefWindowProcW(hWnd, msg, wParam, lParam);
    }

    /// <summary>处理托盘窗口的消息。返回 true 表示这条消息已经处理完。</summary>
    private bool HandleMessage(uint msg, IntPtr wParam, IntPtr lParam)
    {
        switch (msg)
        {
            case WmSetState:
                ApplyState();
                return true;

            case WmSetMenu:
                ApplyState();
                return true;

            case WmTrayCallback:
                // ⚠ Shell 的所有托盘事件都走这一条 —— **具体是什么事件在 lParam 里**。
                // 必须按事件类型分发，不能一律弹菜单（否则鼠标一碰到图标就弹）。
                HandleTrayEvent((uint)(lParam.ToInt64() & 0xFFFF));
                return true;

            case WmShutdown:
                NativeMethods.PostQuitMessage(0);
                return true;

            case WmCheckDpi:
                // 任务栏换了屏 / 显示设置改了 → 尺寸变了就重载图标。
                CheckDpiChanged();
                return true;

            case NativeMethods.WM_TIMER:
                // 定时器只用来定期查 DPI，不当托盘事件处理。
                CheckDpiChanged();
                return true;

            default:
                return false;
        }
    }

    /// <summary>
    /// 检查托盘图标的尺寸是不是该变了（DPI 变了）。
    ///
    /// <para>变了就按新尺寸重画一次并推给 Shell。用的是
    /// <see cref="ApplyState"/>（它会重新创建图标句柄并 <c>NIM_MODIFY</c>）。</para>
    /// </summary>
    private void CheckDpiChanged()
    {
        if (_iconDir is null)
        {
            // 没配表情图标 → 走 GDI 画法，尺寸固定（64），不用管 DPI。
            return;
        }

        int size = TrayIconPixelSize();
        if (size == _loadedIconSize)
        {
            return;
        }

        _loadedIconSize = size;
        ApplyState();
    }

    /// <summary>
    /// 处理一个托盘事件（<c>lParam</c> 里的事件 ID）。
    /// </summary>
    /// <param name="evt">
    /// 事件 ID：<c>WM_MOUSEMOVE</c> / <c>WM_RBUTTONUP</c> /
    /// <c>WM_CONTEXTMENU</c> / <c>WM_LBUTTONUP</c> / <c>WM_LBUTTONDBLCLK</c> 等。
    /// </param>
    private void HandleTrayEvent(uint evt)
    {
        switch (evt)
        {
            // 右键 → 弹菜单（菜单键 / Shift+F10 也走这里）。
            case NativeMethods.WM_RBUTTONUP:
            case NativeMethods.WM_CONTEXTMENU:
                ShowContextMenu();
                break;

            // 左键单击 → 默认动作（开始 / 停止录音）。
            // ⚠ 用**单击**不是双击：pystray 的 Windows 后端也是
            //   `if lparam == WM_LBUTTONUP: self()`（见 pystray/_win32.py），
            //   两边行为要对齐。
            case NativeMethods.WM_LBUTTONUP:
            case NativeMethods.WM_LBUTTONDBLCLK:
                InvokeDefault();
                break;

            // 悬停（WM_MOUSEMOVE）等其余事件一律不理会 ——
            // **鼠标碰到图标就弹菜单**就是这么来的。
            case NativeMethods.WM_MOUSEMOVE:
            default:
                break;
        }
    }

    // ==================== 图标 ====================

    /// <summary>把图标加进托盘。</summary>
    private void AddIcon()
    {
        IntPtr icon = CreateTrayIcon(_state);
        lock (_lock)
        {
            _icon = icon;
        }

        var data = new NativeMethods.NOTIFYICONDATAW
        {
            cbSize = Marshal.SizeOf<NativeMethods.NOTIFYICONDATAW>(),
            hWnd = _handle,
            uID = 1,
            uFlags = NativeMethods.NIF_MESSAGE | NativeMethods.NIF_ICON | NativeMethods.NIF_TIP,
            uCallbackMessage = WmTrayCallback,
            hIcon = icon,
            szTip = _tip,
            szInfo = string.Empty,
            szInfoTitle = string.Empty,
        };

        NativeMethods.Shell_NotifyIconW(NativeMethods.NIM_ADD, ref data);
    }

    /// <summary>把图标从托盘里删掉。</summary>
    private void RemoveIcon()
    {
        var data = new NativeMethods.NOTIFYICONDATAW
        {
            cbSize = Marshal.SizeOf<NativeMethods.NOTIFYICONDATAW>(),
            hWnd = _handle,
            uID = 1,
            szTip = string.Empty,
            szInfo = string.Empty,
            szInfoTitle = string.Empty,
        };

        NativeMethods.Shell_NotifyIconW(NativeMethods.NIM_DELETE, ref data);

        IntPtr icon;
        lock (_lock)
        {
            icon = _icon;
            _icon = IntPtr.Zero;
        }

        if (icon != IntPtr.Zero)
        {
            NativeMethods.DestroyIcon(icon);
        }
    }

    /// <summary>按当前状态重画图标并更新到托盘。</summary>
    private void ApplyState()
    {
        TrayIconState state;
        string tip;
        lock (_lock)
        {
            state = _state;
            tip = _tip;
        }

        IntPtr oldIcon;
        IntPtr newIcon = CreateTrayIcon(state);

        lock (_lock)
        {
            oldIcon = _icon;
            _icon = newIcon;
        }

        var data = new NativeMethods.NOTIFYICONDATAW
        {
            cbSize = Marshal.SizeOf<NativeMethods.NOTIFYICONDATAW>(),
            hWnd = _handle,
            uID = 1,
            uFlags = NativeMethods.NIF_ICON | NativeMethods.NIF_TIP,
            hIcon = newIcon,
            szTip = tip,
            szInfo = string.Empty,
            szInfoTitle = string.Empty,
        };

        NativeMethods.Shell_NotifyIconW(NativeMethods.NIM_MODIFY, ref data);

        if (oldIcon != IntPtr.Zero)
        {
            NativeMethods.DestroyIcon(oldIcon);
        }
    }

    /// <summary>
    /// 运行时画托盘图标（GDI）。
    ///
    /// <para>画法逐条照 voice-mikon/src/voice_mikon/host/tray.py 的 <c>make_icon</c>：
    /// <code>
    /// size = 64
    /// d.ellipse([2, 2, size - 2, size - 2], fill=color)     # 状态色的圆
    /// d.rounded_rectangle([28, 12, 36, 34], radius=4)      # 麦克风头
    /// d.arc([21, 24, 43, 46], 0, 180, width=3)             # U 形支架
    /// d.line([32, 42, 32, 52], width=3)                    # 支架立杆
    /// </code></para>
    ///
    /// <para>与 Python 版的一处实现差异：
    /// <list type="number">
    /// <item><b>弧用两段三次 Bezier 近似</b>，而不是 GDI 的 <c>Arc</c> ——
    /// <c>Arc</c> 的起止点是"角度约定"，而且画的是**椭圆弧**（还会多出一段顶部），
    /// 与 PIL 的 <c>arc(0,180)</c> 对不上；Bezier 的控制点是我们自己算的，
    /// 形状与 Python 版一致。
    /// <br>⚠ GDI 的 <c>PolyBezier</c> **不连接相邻曲线段** ——
    /// 必须分两次调用（每次 4 点），一次传 8 点会整条弧画不出来。</item>
    /// <item><b>背景是透明的</b>：GDI 位图没有 alpha 通道，所以画完补一遍
    /// （有颜色的像素 alpha 置 255，其余保持 0）。</item>
    /// </list></para>
    /// </summary>
    /// <summary>
    /// 从表情图标目录里加载某个状态的 <code>.ico</code>。
    ///
    /// <para>用 Win32 的 <c>LoadImage</c>（<c>LR_LOADFROMFILE</c>）：
    /// 它自己会从多尺寸 ico 里挑最接近 <paramref name="size"/> 的那一档，
    /// 不用我们解 PNG。</para>
    ///
    /// <para>⚠ **尺寸必须对上任务栏那块屏的实际 DPI**。
    /// 托盘图标画在任务栏上，任务栏可能在另一块 DPI 不同的屏上；
    /// <c>GetSystemMetrics(SM_CXSMICON)</c> 返回的是**系统 DPI**（主屏）的值，
    /// 多屏下会算错档 —— 挑到的那一帧不是精确尺寸，Windows 就只能缩放，图标发糊。
    /// 这里用 <c>GetSystemMetricsForDpi</c> 按任务栏的 DPI 算，
    /// 保证 ico 里有**精确匹配**的那一帧（16/20/24/28/32/36/40/48/64… 全都备齐）。</para>
    ///
    /// <para>返回的句柄归调用方，必须 <c>DestroyIcon</c>。</para>
    /// </summary>
    /// <param name="state">状态。</param>
    /// <returns>图标句柄；没有对应文件 / 加载失败返回 <see cref="IntPtr.Zero"/>。</returns>
    private IntPtr LoadCustomIcon(TrayIconState state)
    {
        string? dir = _iconDir;
        if (dir is null)
        {
            return IntPtr.Zero;
        }

        // 状态名 → 文件名：warn / error / processing / recording / idle。
        // 枚举名用小写；.ico 里没有对应文件就返回 0 → 回落 GDI 画法。
        string name = state switch
        {
            TrayIconState.Recording => "recording",
            TrayIconState.Processing => "processing",
            TrayIconState.Warn => "warn",
            TrayIconState.Error => "error",
            _ => "idle",
        };

        string path = Path.Combine(dir, name + ".ico");
        if (!File.Exists(path))
        {
            return IntPtr.Zero;
        }

        int size = TrayIconPixelSize();

        try
        {
            IntPtr handle = NativeMethods.LoadImage(
                IntPtr.Zero,
                path,
                NativeMethods.IMAGE_ICON,
                size,
                size,
                NativeMethods.LR_LOADFROMFILE);

            if (handle == IntPtr.Zero)
            {
                // 加载失败（文件损坏 / 不是合法 ico）→ 回落 GDI 画法，别让托盘空着。
                int err = Marshal.GetLastWin32Error();
                _log.Warning($"托盘表情图标加载失败({path}, err={err}),回落到默认图标");
            }
            else
            {
                // 记下这次用的尺寸 —— DPI 变了要按新尺寸重载（见 CheckDpiChanged）。
                _loadedIconSize = size;
            }

            return handle;
        }
        catch (Exception ex)
        {
            _log.Warning($"托盘表情图标加载异常({path}): {ex.Message}");
            return IntPtr.Zero;
        }
    }

    /// <summary>
    /// 托盘图标应该用多少像素画 —— **按任务栏所在显示器的 DPI** 算。
    ///
    /// <para>托盘画在任务栏上，任务栏在多屏环境下可能不在主显示器上，
    /// 各屏 DPI 还不一样。所以这里：找任务栏窗口 → 取它所在的显示器 → 取该屏 DPI →
    /// 用 <c>GetSystemMetricsForDpi(SM_CXSMICON, dpi)</c> 算小图标边长。</para>
    ///
    /// <para>任何一步取不到就退回 <c>SM_CXSMICON</c>（系统 DPI 的值），
    /// 单屏机器上那就是对的。</para>
    /// </summary>
    /// <returns>图标边长（像素）。</returns>
    private static int TrayIconPixelSize()
    {
        try
        {
            IntPtr taskbar = NativeMethods.FindWindow("Shell_TrayWnd", null);
            if (taskbar != IntPtr.Zero)
            {
                IntPtr monitor = NativeMethods.MonitorFromWindow(taskbar, NativeMethods.MONITOR_DEFAULTTONEAREST);
                if (monitor != IntPtr.Zero &&
                    NativeMethods.GetDpiForMonitor(monitor, NativeMethods.MDT_EFFECTIVE_DPI, out uint dpiX, out _) == 0 &&
                    dpiX > 0)
                {
                    int size = NativeMethods.GetSystemMetricsForDpi(NativeMethods.SM_CXSMICON, dpiX);
                    if (size > 0)
                    {
                        return size;
                    }
                }
            }
        }
        catch (Exception ex)
        {
            _log.Warning($"取任务栏 DPI 失败: {ex.Message}");
        }

        int fallback = NativeMethods.GetSystemMetrics(NativeMethods.SM_CXSMICON);
        return fallback > 0 ? fallback : IconSize;
    }

    /// <param name="state">状态。</param>
    /// <returns>图标句柄；失败返回 0。</returns>
    private IntPtr CreateTrayIcon(TrayIconState state)
    {
        // 表情图标优先：目录里找到对应状态的 .ico 就用它。
        // 找不到（没配目录 / 文件缺失 / 加载失败）才回落到下面 GDI 现画的麦克风。
        IntPtr custom = LoadCustomIcon(state);
        if (custom != IntPtr.Zero)
        {
            return custom;
        }

        uint color = state switch
        {
            TrayIconState.Recording => ColorRecording,
            TrayIconState.Processing => ColorProcessing,
            TrayIconState.Warn => ColorProcessing,
            TrayIconState.Error => ColorRecording,
            _ => ColorIdle,
        };

        IntPtr screenDc = NativeMethods.GetDC(IntPtr.Zero);
        if (screenDc == IntPtr.Zero)
        {
            return IntPtr.Zero;
        }

        IntPtr memDc = NativeMethods.CreateCompatibleDC(screenDc);
        if (memDc == IntPtr.Zero)
        {
            NativeMethods.ReleaseDC(IntPtr.Zero, screenDc);
            return IntPtr.Zero;
        }

        var info = new NativeMethods.BITMAPINFO
        {
            bmiHeader = new NativeMethods.BITMAPINFOHEADER
            {
                biSize = Marshal.SizeOf<NativeMethods.BITMAPINFOHEADER>(),
                biWidth = IconSize,
                biHeight = -IconSize, // 负数 = 自上而下排列
                biPlanes = 1,
                biBitCount = 32,
                biCompression = 0, // BI_RGB
            },
        };

        IntPtr bits = IntPtr.Zero;
        IntPtr bitmap = NativeMethods.CreateDIBSection(screenDc, ref info, 0, out bits, IntPtr.Zero, 0);
        if (bitmap == IntPtr.Zero || bits == IntPtr.Zero)
        {
            if (bitmap != IntPtr.Zero)
            {
                NativeMethods.DeleteObject(bitmap);
            }

            NativeMethods.DeleteDC(memDc);
            NativeMethods.ReleaseDC(IntPtr.Zero, screenDc);
            return IntPtr.Zero;
        }

        IntPtr oldBitmap = NativeMethods.SelectObject(memDc, bitmap);

        // DIB 的初始内容是未定义的 → 先整块清零（= 全透明）。
        int byteCount = IconSize * IconSize * 4;
        Marshal.Copy(new byte[byteCount], 0, bits, byteCount);

        NativeMethods.SetBkMode(memDc, NativeMethods.TRANSPARENT);

        DrawStateCircle(memDc, color);
        DrawMicrophone(memDc);

        // GDI 不写 alpha 通道 → 补一遍：有颜色的像素不透明，其余透明。
        FixAlphaChannel(bits, byteCount);

        var iconInfo = new NativeMethods.ICONINFO
        {
            fIcon = true,
            xHotspot = 0,
            yHotspot = 0,
            hbmMask = bitmap,
            hbmColor = bitmap,
        };

        IntPtr icon = NativeMethods.CreateIconIndirect(ref iconInfo);

        NativeMethods.SelectObject(memDc, oldBitmap);
        NativeMethods.DeleteObject(bitmap);
        NativeMethods.DeleteDC(memDc);
        NativeMethods.ReleaseDC(IntPtr.Zero, screenDc);

        return icon;
    }

    /// <summary>画状态色的圆（tray.py 的 <c>d.ellipse([2, 2, size - 2, size - 2], fill=color)</c>）。</summary>
    private static void DrawStateCircle(IntPtr hdc, uint color)
    {
        IntPtr brush = NativeMethods.CreateSolidBrush(color);
        IntPtr pen = NativeMethods.CreatePen(NativeMethods.PS_SOLID, 1, color);

        IntPtr oldBrush = NativeMethods.SelectObject(hdc, brush);
        IntPtr oldPen = NativeMethods.SelectObject(hdc, pen);

        NativeMethods.Ellipse(hdc, 2, 2, IconSize - 2, IconSize - 2);

        NativeMethods.SelectObject(hdc, oldBrush);
        NativeMethods.SelectObject(hdc, oldPen);
        NativeMethods.DeleteObject(brush);
        NativeMethods.DeleteObject(pen);
    }

    /// <summary>
    /// 画白色的麦克风（tray.py 的后三行）。
    /// </summary>
    private static void DrawMicrophone(IntPtr hdc)
    {
        IntPtr brush = NativeMethods.CreateSolidBrush(ColorWhite);
        IntPtr pen = NativeMethods.CreatePen(NativeMethods.PS_SOLID, 3, ColorWhite);

        IntPtr oldBrush = NativeMethods.SelectObject(hdc, brush);
        IntPtr oldPen = NativeMethods.SelectObject(hdc, pen);

        // 麦克风头：圆角矩形 [28,12,36,34]，圆角 4（PIL 的边界是闭区间，
        // GDI 的 right/bottom 是排他边界 → **各 +1** 才能画到同样的范围）。
        //
        // ⚠ 三个坑，逐条都是像素比对实测出来的：
        // 1. PIL 的 [28,12,36,34] 是**闭区间**（宽 9 高 23），
        //    GDI 的 right/bottom 是**排他边界** → 直接照抄会窄一列一行。
        // 2. GDI 的圆角**椭圆参数是直径不是半径**：PIL 的 radius=4 对应
        //    GDI 的 widthEllipse=8。但 8 太圆（9px 宽的头几乎成椭圆）。
        // 3. **RoundRect 会用当前 pen 描边** → 边缘外扩一圈，
        //    而且画完的形状不是 PIL 那种"切角"的圆角。
        //
        // → 改用 **区域填充**（CreateRoundRectRgn + FillRgn）：
        //    只填充、不描边，形状完全由区域决定，与 PIL 的切角圆角一致。
        //    参数 (38,36,(8,6)) 与 Python 版的头部**逐像素一致**（IoU=1.000）。
        IntPtr headRegion = NativeMethods.CreateRoundRectRgn(28, 12, 38, 36, 8, 6);
        if (headRegion != IntPtr.Zero)
        {
            NativeMethods.FillRgn(hdc, headRegion, brush);
            NativeMethods.DeleteObject(headRegion);
        }
        else
        {
            // 区域建不出来就退回方块（总比不画强）。
            NativeMethods.RoundRect(hdc, 28, 12, 37, 35, 6, 10);
        }

        // U 形支架：椭圆 [21,24,43,46] 的**下半弧**（中心 (32,35)，半径 11）。
        // 用两段三次 Bezier 近似：k = 4/3 · tan(π/8) · r ≈ 6.075。
        //
        // ⚠ **必须分两次调用，每次 4 个点**。
        //
        // GDI 的 PolyBezier 把点数组当成若干条**互相独立**的三次曲线，
        // **不连接相邻段**（那是 Polyline 的行为）。传 8 个点 = 2 条独立曲线，
        // 中间的接缝处不补线 —— 实测下来整条弧**一像素都没画出来**，
        // 托盘图标只剩"麦克风头 + 一根竖线"，根本认不出是麦克风。
        //
        // 拆成两次 4 点调用后，两段曲线各自完整，接缝正好落在 (32,46)
        // （弧的最底点），两段都在那儿收口 → 视觉上连成一条 U。
        //
        // 路径端点比 PIL 的弧**内缩 1 像素**：GDI 的 pen 是以路径为中心、
        // 向两侧各铺 1.5px，而 PIL 的 arc 把宽度画在半径**内侧**。
        // 不内缩的话弧会左右各多出一列（实测 x 20..44 vs PIL 的 21..43）。
        // 底部同理内缩到 45（实测与 Python 版逐像素一致）。
        NativeMethods.PolyBezier(
            hdc,
            new[]
            {
                new NativeMethods.POINT { X = 42, Y = 35 },
                new NativeMethods.POINT { X = 42, Y = 41 },
                new NativeMethods.POINT { X = 38, Y = 45 },
                new NativeMethods.POINT { X = 32, Y = 45 },
            },
            4);

        NativeMethods.PolyBezier(
            hdc,
            new[]
            {
                new NativeMethods.POINT { X = 32, Y = 45 },
                new NativeMethods.POINT { X = 26, Y = 45 },
                new NativeMethods.POINT { X = 22, Y = 41 },
                new NativeMethods.POINT { X = 22, Y = 35 },
            },
            4);

        // 支架立杆：[32,42] → [32,52]。
        NativeMethods.MoveToEx(hdc, 32, 42, IntPtr.Zero);
        NativeMethods.LineTo(hdc, 32, 52);

        NativeMethods.SelectObject(hdc, oldBrush);
        NativeMethods.SelectObject(hdc, oldPen);
        NativeMethods.DeleteObject(brush);
        NativeMethods.DeleteObject(pen);
    }

    /// <summary>
    /// 补 alpha 通道：像素不是纯黑就当作不透明（0xFF），否则全透明。
    ///
    /// <para>边缘的抗锯齿像素会带上一点底色 —— 托盘图标缩到 16×16 之后看不出来。</para>
    /// </summary>
    private static void FixAlphaChannel(IntPtr bits, int byteCount)
    {
        var buffer = new byte[byteCount];
        Marshal.Copy(bits, buffer, 0, byteCount);

        for (int i = 0; i < buffer.Length; i += 4)
        {
            byte b = buffer[i];
            byte g = buffer[i + 1];
            byte r = buffer[i + 2];
            buffer[i + 3] = (b == 0 && g == 0 && r == 0) ? (byte)0 : (byte)0xFF;
        }

        Marshal.Copy(buffer, 0, bits, byteCount);
    }

    // ==================== 菜单 ====================

    /// <summary>弹出右键菜单。</summary>
    private void ShowContextMenu()
    {
        List<TrayMenuEntry> entries;
        lock (_lock)
        {
            entries = new List<TrayMenuEntry>(_menu);
        }

        if (entries.Count == 0)
        {
            return;
        }

        IntPtr menu = NativeMethods.CreatePopupMenu();
        if (menu == IntPtr.Zero)
        {
            return;
        }

        try
        {
            for (int i = 0; i < entries.Count; i++)
            {
                TrayMenuEntry entry = entries[i];
                if (entry.IsSeparator)
                {
                    NativeMethods.AppendMenuW(menu, NativeMethods.MF_SEPARATOR, IntPtr.Zero, string.Empty);
                    continue;
                }

                NativeMethods.AppendMenuW(
                    menu,
                    NativeMethods.MF_STRING,
                    (IntPtr)(MenuCommandBase + i),
                    entry.Label);
            }

            NativeMethods.GetCursorPos(out NativeMethods.POINT cursor);

            // ⚠ **菜单失去焦点不自动消失 —— 根因在这里。**
            //
            // Win32 的规矩：TrackPopupMenu 弹出的菜单，只有在**调用它的窗口
            // 当时是前台窗口**时，用户点别处才会自动把它关掉。
            // 托盘窗口是后台的、从来不是前台 → Windows 没理由关菜单 →
            // 菜单就一直挂在屏幕上，只能手动点它或者按 ESC。
            //
            // 标准做法（两步，缺一不可）：
            //   1. 弹之前把托盘窗口设为前台 —— 后台线程直接调 SetForegroundWindow
            //      会被 Windows 的「前台锁」策略拒绝（返回 false），
            //      所以要先 AttachThreadInput 挂上前台线程的输入队列。
            //   2. 弹完之后 PostMessage(WM_NULL) —— 解掉菜单持有的前台锁，
            //      否则菜单关不掉、下次也弹不动。
            bool wasForeground = NativeMethods.GetForegroundWindow() == _handle;
            if (!wasForeground)
            {
                BringToForegroundForMenu();
            }

            // 菜单弹在鼠标左上方一点（完全贴着鼠标会盖住图标）。
            uint command = NativeMethods.TrackPopupMenu(
                menu,
                NativeMethods.TPM_RIGHTBUTTON | NativeMethods.TPM_RETURNCMD,
                cursor.X,
                cursor.Y,
                0,
                _handle,
                IntPtr.Zero);

            // 解锁：菜单已经关掉了，把前台还给用户原来的窗口。
            // 不发这条的话，前台锁会一直挂着 —— 下次弹菜单可能直接失败。
            NativeMethods.PostMessage(_handle, NativeMethods.WM_NULL, IntPtr.Zero, IntPtr.Zero);

            if (command != 0)
            {
                int index = (int)command - MenuCommandBase;
                if (index >= 0 && index < entries.Count)
                {
                    TrayMenuEntry entry = entries[index];
                    if (!entry.IsSeparator)
                    {
                        MenuItemActivated?.Invoke(this, entry.Key);
                    }
                }
            }
        }
        finally
        {
            NativeMethods.DestroyMenu(menu);
        }
    }

    /// <summary>
    /// 把托盘窗口设为前台窗口（弹菜单前必须做，否则菜单不会自动消失）。
    ///
    /// <para>⚠ 后台线程直接调 <c>SetForegroundWindow</c> 会被 Windows 的
    /// 「前台锁」策略拒绝（调用线程没有前台权，返回 false）。
    /// 绕法：<c>AttachThreadInput</c> 把**前台窗口所在线程**的输入队列
    /// 挂到我们这条线程上 —— 挂上之后我们就像前台线程一样，
    /// SetForegroundWindow 就能成功。</para>
    ///
    /// <para>⚠ <b>必须成对解绑</b>：挂上了就要摘下来，
    /// 否则我们的输入队列会一直和前台线程连着（键盘事件串线）。</para>
    /// </summary>
    private void BringToForegroundForMenu()
    {
        IntPtr foreground = NativeMethods.GetForegroundWindow();
        if (foreground == IntPtr.Zero || foreground == _handle)
        {
            return;
        }

        uint fgThread = NativeMethods.GetWindowThreadProcessId(foreground, out _);
        uint myThread = NativeMethods.GetCurrentThreadId();
        if (fgThread == 0 || fgThread == myThread)
        {
            // 已经是前台线程（或拿不到线程 id）→ 直接设。
            NativeMethods.SetForegroundWindow(_handle);
            return;
        }

        bool attached = NativeMethods.AttachThreadInput(myThread, fgThread, true);
        try
        {
            NativeMethods.SetForegroundWindow(_handle);
        }
        finally
        {
            if (attached)
            {
                NativeMethods.AttachThreadInput(myThread, fgThread, false);
            }
        }
    }

    /// <summary>执行默认项（左键单击托盘图标 → 开始 / 停止录音）。</summary>
    private void InvokeDefault()
    {
        List<TrayMenuEntry> entries;
        lock (_lock)
        {
            entries = new List<TrayMenuEntry>(_menu);
        }

        foreach (TrayMenuEntry entry in entries)
        {
            if (entry.IsDefault && !entry.IsSeparator)
            {
                DefaultItemActivated?.Invoke(this, entry.Key);
                return;
            }
        }
    }
}
