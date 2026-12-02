using System;
using System.ComponentModel;
using System.Drawing;
using System.Text.Json;
using System.Threading;
using System.Threading.Tasks;
using System.Windows.Forms;
using VoiceMikonCSharp.Core.Presentation;
using VoiceMikonCSharp.Shell;
using VoiceMikonCSharp.Utils;

// 隐式 using 里有 System.Threading / System.Windows.Forms，两边都有同名类型
// （Timer / Monitor）—— 这里点名要哪一个。
using Monitor = VoiceMikonCSharp.Core.Interop.Monitor;
using Monitors = VoiceMikonCSharp.Core.Interop.Monitors;
using Timer = System.Threading.Timer;

namespace VoiceMikonCSharp.WebView;

/// <summary>
/// 设置面板窗口（WinForms 壳 + WebView2 前端）。
///
/// <para>翻译自 voice-mikon/src/voice_mikon/host/panel.py。前端是原版
/// <c>panel.html/css/js</c>（一字未改）。</para>
///
/// <para>与胶囊**相反**的三点：
/// <list type="bullet">
/// <item><b>普通不透明</b>：窗口底色是实色，可以用圆角卡片与阴影。</item>
/// <item><b>可激活</b>：面板是要拿焦点做交互的（点分段、点开关）——
/// 所以**不加** <c>WS_EX_NOACTIVATE</c>，只保留"不进任务栏 / Alt+Tab"。</item>
/// <item><b>按需创建、关闭即销毁</b>：托盘菜单或球菜单才打开。</item>
/// </list></para>
///
/// <para>几何记忆格式与 Python 版逐字兼容：<c>"x,y,w,h"</c>，逻辑像素。</para>
/// </summary>
public sealed class PanelWindow : WebViewForm
{
    private static readonly Logger _log = Log.GetLogger("webview.panel");

    /// <summary>窗口离工作区边缘的最小留白（物理像素）。来源：panel.py 的 <c>EDGE_MARGIN</c>。</summary>
    private const int EdgeMargin = 8;

    /// <summary>提示语的停留时长（秒）。</summary>
    private static readonly TimeSpan NoticeLifetime = TimeSpan.FromSeconds(8);

    /// <summary>页面加载完成前的窗口底色（浅色）。必须与 panel.css 的 <c>--bg</c> 一致。</summary>
    private static readonly Color WindowBgLight = ColorTranslator.FromHtml("#ffffff");

    /// <summary>页面加载完成前的窗口底色（深色）。必须与 panel.css 的 <c>--bg</c> 一致。</summary>
    private static readonly Color WindowBgDark = ColorTranslator.FromHtml("#0f0f11");

    private int? _posX;
    private int? _posY;

    /// <summary>记住位置时所在的那块显示器（设备名）。</summary>
    private string _savedMonitor = string.Empty;

    private DragSession _drag = null!;

    /// <summary>
    /// 上次记住的窗口位置（<c>"dx,dy,w,h"</c>，<b>dx/dy 是相对所在显示器工作区的逻辑偏移</b>）。
    /// </summary>
    [DesignerSerializationVisibility(DesignerSerializationVisibility.Hidden)]
    public Func<string> GeometryProvider { get; set; } = () => string.Empty;

    /// <summary>记住位置时所在的那块显示器（设备名）。</summary>
    [DesignerSerializationVisibility(DesignerSerializationVisibility.Hidden)]
    public Func<string> MonitorProvider { get; set; } = () => string.Empty;

    /// <summary>记住窗口位置（几何 + 显示器设备名）。</summary>
    [DesignerSerializationVisibility(DesignerSerializationVisibility.Hidden)]
    public Action<string, string> GeometrySaver { get; set; } = (_, _) => { };

    /// <summary>识别后端切换（local / minimax）。</summary>
    public event EventHandler<string>? BackendChanged;

    /// <summary>模型规格切换（0.6B / 1.7B）。</summary>
    public event EventHandler<string>? ModelChanged;

    /// <summary>主题档位切换（auto / light / dark）。</summary>
    public event EventHandler<string>? ThemeChanged;

    /// <summary>界面形态切换（orb / resident / on_demand）。</summary>
    public event EventHandler<string>? UiModeChanged;

    /// <summary>实时预览开关。</summary>
    public event EventHandler<bool>? PreviewChanged;

    /// <summary>粘贴后归还原剪贴板内容的开关。</summary>
    public event EventHandler<bool>? RestoreClipboardChanged;

    /// <summary>关闭面板（**不是**退出程序）。</summary>
    public event EventHandler? CloseRequested;

    /// <summary>退出整个程序。</summary>
    public event EventHandler? QuitRequested;

    /// <summary>提示语淡出（8 秒后自己没了）。</summary>
    public event EventHandler? NoticeExpired;

    /// <summary>造一个面板窗口。</summary>
    /// <param name="theme">主题档位（决定页面加载前的窗口底色）。</param>
    /// <param name="savedGeometry">
    /// 上次记住的位置（<c>"dx,dy,w,h"</c>，dx/dy 是相对工作区的逻辑偏移）。
    /// <para>⚠ <b>必须用构造参数传，不能用属性后设</b>：
    /// 构造函数里就要读它来恢复位置，而属性是在构造**之后**才赋值的 ——
    /// 那时读到的永远是空串 → 位置记忆整个失效（面板每次都弹到右下角）。</para>
    /// </param>
    /// <param name="savedMonitor">上次记住位置时所在的那块显示器（设备名）。</param>
    public PanelWindow(string theme = "auto", string savedGeometry = "", string savedMonitor = "")
        : base("panel.html", ThemeBackgroundColor(theme), transparent: false)
    {
        ShowInTaskbar = false;

        _drag = new DragSession(
            windowHandle: () => Handle,
            windowScale: CurrentScale,
            windowSize: WindowSize,
            saveGeometry: SaveGeometry,
            restoreFocus: () => { },
            placement: DragSession.WindowPlacement(CurrentScale, WindowSize, EdgeMargin));

        // 位置记忆：先读出来（偏移是相对那块屏工作区的，所以要连设备名一起存）。
        if (PanelGeometry.TryParse(savedGeometry, out int dx, out int dy))
        {
            _posX = dx;
            _posY = dy;
            _savedMonitor = savedMonitor;
        }

        // 建好句柄（不显示）。
        _ = Handle;

        // ⚠ **立刻摆位**，别等到前端就绪才摆。
        //
        // 窗口是在构造函数返回后才 Show 的，但 WinForms 的默认位置是
        // 屏幕中间 —— 如果摆位放在"前端就绪"回调里，就会先在默认位置
        // 闪一下，再瞬移到记忆位置（用户看到的"闪一下再瞬移"）。
        //
        // 摆在这里（窗口还没显示）就没事：Show 出来时它已经在正确的位置上了。
        // （Python 版是同一个道理：create_window 时就把 x/y 传进去。）
        ApplyPosition();
    }

    /// <inheritdoc />
    protected override string BridgeTarget => "__panel";

    /// <inheritdoc />
    protected override (int Width, int Height) LogicalSize
        => (PanelGeometry.BaseWidth, PanelGeometry.BaseHeight);

    /// <summary>
    /// 按主题档位给建窗底色。
    ///
    /// <para>底色只是"页面加载前的那一瞬间" —— 后面的配色由 CSS 决定，
    /// 所以这里跟 CSS 的 <c>--bg</c> 保持一致就行。</para>
    /// </summary>
    /// <param name="theme">auto / light / dark。</param>
    public static Color ThemeBackgroundColor(string theme) => theme switch
    {
        "light" => WindowBgLight,
        "dark" => WindowBgDark,
        _ => SystemPrefersDark() ? WindowBgDark : WindowBgLight,
    };

    /// <summary>系统是不是深色主题（读注册表）。</summary>
    private static bool SystemPrefersDark()
    {
        try
        {
            using Microsoft.Win32.RegistryKey? key = Microsoft.Win32.Registry.CurrentUser.OpenSubKey(
                @"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize");
            if (key?.GetValue("AppsUseLightTheme") is int value)
            {
                return value == 0;
            }
        }
        catch (Exception ex)
        {
            _log.Debug($"读系统主题失败，按浅色处理: {ex.Message}");
        }

        return false;
    }

    /// <inheritdoc />
    protected override void OnFrontendReadyCore()
    {
        ApplyToolStyle();

        // ⚠ **这里不再摆位** —— 位置在构造函数里就摆好了（那时窗口还没显示）。
        // 在这儿再摆一次会看到面板"闪一下再瞬移"：前端就绪的时刻已经在
        // Show 之后了，那时候再挪位置就是肉眼可见的瞬移。
        //
        // 只做尺寸自适应：页面加载完之后才量得到内容高度。
        _ = FitAsync();
    }

    // ==================== 快照 → 前端 ====================

    /// <summary>把面板快照铺到前端（面板 UI 的**唯一**数据入口）。</summary>
    /// <param name="snapshot">快照。</param>
    public void ApplySnapshot(PanelSnapshot snapshot)
    {
        Push("setState", snapshot.State);
        Push("setHealth", snapshot.HealthStatus, snapshot.HealthReason);
        Push("setModel", snapshot.Model);
        Push("setBackend", snapshot.Backend);
        Push("setTheme", snapshot.Theme);
        Push("setPreviewEnabled", snapshot.PreviewEnabled);
        Push("setRestoreClipboardEnabled", snapshot.RestoreClipboardEnabled);
        Push("setUiMode", snapshot.UiMode);
        Push("setNotice", snapshot.Notice);
        Push("setHotkey", snapshot.Hotkey);

        ScheduleNoticeExpire(snapshot.Notice);
    }

    /// <summary>
    /// 提示语 8 秒后自己淡掉 —— 事实也归零，免得下一条快照把它顶回来。
    ///
    /// <para>前端那边自己会淡掉视觉，但"提示语还在"这件事得有人管
    /// （否则状态一变，旧提示语又冒出来了）。</para>
    /// </summary>
    /// <param name="notice">当前提示语文本。</param>
    private void ScheduleNoticeExpire(string notice)
    {
        lock (_noticeLock)
        {
            _noticeTimer?.Dispose();
            _noticeTimer = null;

            if (string.IsNullOrEmpty(notice))
            {
                return;
            }

            _noticeTimer = new Timer(
                _ => UiDispatch.Post(() => NoticeExpired?.Invoke(this, EventArgs.Empty)),
                null,
                NoticeLifetime,
                Timeout.InfiniteTimeSpan);
        }
    }

    private readonly object _noticeLock = new();
    private Timer? _noticeTimer;

    // ==================== 前端 → 宿主 ====================

    /// <inheritdoc />
    protected override void OnBridgeMessageCore(BridgeMessage message)
    {
        switch (message.Method)
        {
            case "switch_model":
                ModelChanged?.Invoke(this, message.ArgString(0));
                break;

            case "switch_backend":
                BackendChanged?.Invoke(this, message.ArgString(0));
                break;

            case "set_theme":
                ThemeChanged?.Invoke(this, message.ArgString(0));
                break;

            case "set_preview":
                PreviewChanged?.Invoke(this, message.ArgBool(0));
                break;

            case "set_ui_mode":
                UiModeChanged?.Invoke(this, message.ArgString(0));
                break;

            case "set_restore_clipboard":
                RestoreClipboardChanged?.Invoke(this, message.ArgBool(0));
                break;

            case "close_panel":
                CloseRequested?.Invoke(this, EventArgs.Empty);
                break;

            case "quit_app":
                QuitRequested?.Invoke(this, EventArgs.Empty);
                break;

            case "begin_drag":
                _drag.Begin();
                break;

            case "move_window":
                _drag.Move(message.ArgDouble(0), message.ArgDouble(1));
                break;

            case "end_drag":
                _drag.End();
                break;
        }
    }

    // ==================== 尺寸自适应 ====================

    /// <summary>把窗口调整到刚好能容纳内容。</summary>
    private async Task FitAsync()
    {
        try
        {
            int need = PanelGeometry.BaseHeight;

            for (int i = 0; i < 3; i++)
            {
                if (!ResizeTo(PanelGeometry.BaseWidth, PanelGeometry.BaseHeight))
                {
                    return;
                }

                await Task.Delay(250).ConfigureAwait(true);

                need = await ContentHeightAsync().ConfigureAwait(true);
                if (need <= PanelGeometry.BaseHeight)
                {
                    KeepOnScreen(PanelGeometry.BaseHeight);
                    return;
                }

                if (!ResizeTo(PanelGeometry.BaseWidth, need))
                {
                    return;
                }

                await Task.Delay(250).ConfigureAwait(true);
            }

            KeepOnScreen(need);
        }
        catch (Exception ex)
        {
            _log.Debug($"面板 fit 失败: {ex.Message}");
        }
    }

    /// <summary>改窗口尺寸（逻辑像素）。</summary>
    /// <param name="width">宽（逻辑像素）。</param>
    /// <param name="height">高（逻辑像素）。</param>
    /// <returns>成功返回 true。</returns>
    private bool ResizeTo(int width, int height)
    {
        IntPtr hwnd = Handle;
        if (hwnd == IntPtr.Zero)
        {
            return false;
        }

        try
        {
            double scale = CurrentScale();
            return NativeMethods.SetWindowPos(
                hwnd,
                IntPtr.Zero,
                0,
                0,
                (int)Math.Round(width * scale, MidpointRounding.ToEven),
                (int)Math.Round(height * scale, MidpointRounding.ToEven),
                NativeMethods.SWP_NOMOVE | NativeMethods.SWP_NOZORDER | NativeMethods.SWP_NOACTIVATE);
        }
        catch (Exception ex)
        {
            _log.Debug($"调整窗口尺寸失败: {ex.Message}");
            return false;
        }
    }

    /// <summary>页面内容实际需要的高度（逻辑像素）。</summary>
    /// <returns>内容高度；量不到返回 0。</returns>
    private async Task<int> ContentHeightAsync()
    {
        WebViewBridge? bridge = Bridge;
        if (bridge is null || !FrontendReady)
        {
            return 0;
        }

        try
        {
            string script = "(function(){return {sh:document.body.scrollHeight,ih:window.innerHeight};})()";
            string json = await bridge.EvaluateAsync(script).ConfigureAwait(true);
            if (string.IsNullOrWhiteSpace(json))
            {
                return 0;
            }

            using JsonDocument doc = JsonDocument.Parse(json);
            if (doc.RootElement.TryGetProperty("sh", out JsonElement sh)
                && sh.ValueKind == JsonValueKind.Number)
            {
                return sh.GetInt32();
            }

            return 0;
        }
        catch (Exception ex)
        {
            _log.Debug($"读取内容高度失败: {ex.Message}");
            return 0;
        }
    }

    /// <summary>窗口变高后别让它长出屏幕底部。</summary>
    /// <param name="height">当前高度（逻辑像素）。</param>
    private void KeepOnScreen(int height)
    {
        if (_posX is null || _posY is null)
        {
            return;
        }

        try
        {
            // ⚠ **必须按面板所在的那块屏来夹**，不能拿主屏尺寸。
            //
            // GetSystemMetrics(0/1) 给的是**主屏**的尺寸。
            // 面板常被拖到副屏上 —— 副屏的逻辑工作区跟主屏不一样（缩放不同），
            // 拿主屏尺寸去夹副屏上的面板，算出来的边界是错的：
            // 面板会被"夹"到一个它本来不在的位置上。
            // 症状：面板每次打开都跑到别处去 —— 看着就像"位置没保存"。
            //
            // ⚠ 位置现在是**相对那块屏工作区的偏移**，所以夹取也在同一个坐标系里做：
            // 偏移的合法范围是 [0, 工作区逻辑宽 - 面板宽]。
            Monitor? mon = Monitors.MonitorByDevice(_savedMonitor);
            if (mon is null)
            {
                mon = Monitors.PrimaryMonitor();
            }

            if (mon is null)
            {
                return;
            }

            double scale = mon.Scale;
            NativeMethods.RECT area = mon.WorkArea;

            int sw = (int)(area.Width / scale);
            int sh = (int)(area.Height / scale);

            int x = Math.Max(0, Math.Min(_posX.Value, sw - PanelGeometry.BaseWidth));
            int y = Math.Max(0, Math.Min(_posY.Value, sh - height));

            if (x != _posX.Value || y != _posY.Value)
            {
                _posX = x;
                _posY = y;

                // 偏移 → 物理坐标（MoveTo 收的是物理像素）。
                (int px, int py) = PanelGeometry.ToPhysical(
                    x, y, area.Left, area.Top, scale);
                MoveTo(px, py);
            }
        }
        catch (Exception ex)
        {
            _log.Debug($"把窗口拉回屏幕内失败: {ex.Message}");
        }
    }

    // ==================== 位置 ====================

    /// <summary>摆位：有保存位置就精确校准，没有就摆到主屏右下角。</summary>
    private void ApplyPosition()
    {
        if (_posX is null || _posY is null)
        {
            PlaceDefault();
            return;
        }

        // 记忆里存的是**相对那块屏工作区的逻辑偏移** + 设备名 ——
        // 还原时按设备名找到那块屏，用**它的工作区和缩放**换算成绝对物理坐标。
        //
        // ⚠ 不能用"窗口当前的缩放"：摆位发生在窗口还没挪过去的时候，
        // 此刻它还在默认位置（主屏），拿主屏的缩放去算副屏的记忆 → 位置偏。
        Monitor? mon = Monitors.MonitorByDevice(_savedMonitor);
        if (mon is null)
        {
            // 设备名对不上（换机器 / 拔了显示器）→ 退回主屏，别硬套旧坐标。
            mon = Monitors.PrimaryMonitor();
        }

        if (mon is null)
        {
            PlaceDefault();
            return;
        }

        NativeMethods.RECT area = mon.WorkArea;
        (int px, int py) = PanelGeometry.ToPhysical(
            _posX.Value, _posY.Value, area.Left, area.Top, mon.Scale);

        MoveTo(px, py);
    }

    /// <summary>没有保存过位置时，摆到主屏右下角。</summary>
    private void PlaceDefault()
    {
        // 用**主屏**自己的工作区与缩放（默认位置就是主屏右下角）。
        // GetSystemMetrics 给的是主屏尺寸，但缩放要跟主屏走 ——
        // 用窗口所在屏的缩放去折算主屏尺寸，位置会偏。
        Monitor? mon = Monitors.PrimaryMonitor();

        double scale = mon?.Scale ?? CurrentScale();
        int sw;
        int sh;
        int left;
        int top;

        if (mon is not null)
        {
            NativeMethods.RECT area = mon.WorkArea;
            left = area.Left;
            top = area.Top;
            sw = (int)(area.Width / scale);
            sh = (int)(area.Height / scale);
            _savedMonitor = mon.Device;
        }
        else
        {
            left = 0;
            top = 0;
            sw = (int)(NativeMethods.GetSystemMetrics(0) / scale);
            sh = (int)(NativeMethods.GetSystemMetrics(1) / scale);
        }

        // 偏移是**相对那块屏工作区**的 —— 所以这里也是工作区内的偏移。
        _posX = Math.Max(0, sw - PanelGeometry.BaseWidth - 30);
        _posY = Math.Max(0, sh - PanelGeometry.BaseHeight - 60);

        (int px, int py) = PanelGeometry.ToPhysical(
            _posX.Value, _posY.Value, left, top, scale);
        MoveTo(px, py);
    }

    /// <summary>把窗口左上角移到物理像素 (x, y)。</summary>
    private void MoveTo(int x, int y)
    {
        IntPtr hwnd = Handle;
        if (hwnd == IntPtr.Zero)
        {
            return;
        }

        try
        {
            NativeMethods.SetWindowPos(
                hwnd,
                IntPtr.Zero,
                x,
                y,
                0,
                0,
                NativeMethods.SWP_NOSIZE | NativeMethods.SWP_NOZORDER | NativeMethods.SWP_NOACTIVATE);
        }
        catch (Exception ex)
        {
            _log.Debug($"移动面板失败: {ex.Message}");
        }
    }

    /// <summary>
    /// 保存窗口位置（相对所在工作区的逻辑偏移 + 显示器设备名）。
    ///
    /// <para>先用 <c>GetWindowRect</c> 读**真实位置**再存 —— 记账式的
    /// <c>_posX/_posY</c> 可能和真实窗口脱钩（取整、夹取），读为准。</para>
    /// </summary>
    private void SaveGeometry()
    {
        SyncPositionFromWindow();
        if (_posX is null || _posY is null)
        {
            return;
        }

        try
        {
            GeometrySaver(PanelGeometry.Format(_posX.Value, _posY.Value), _savedMonitor);
        }
        catch (Exception ex)
        {
            _log.Debug($"保存窗口位置失败: {ex.Message}");
        }
    }

    /// <summary>
    /// 关窗前把位置记下来。
    ///
    /// <para>⚠ **必须有这一步**：用户可能拖完面板就直接点关闭，
    /// 之后程序退出 —— 这中间没有"松手"事件（松手才触发 <c>DragSession</c> 的保存），
    /// 位置就丢了。照 Python 版（<c>host/panel.py</c> 的 <c>hide</c>）的做法：
    /// <b>隐藏前先存</b>。</para>
    /// </summary>
    protected override void OnFormClosing(FormClosingEventArgs e)
    {
        try
        {
            SaveGeometry();
        }
        catch (Exception ex)
        {
            _log.Debug($"关窗前保存位置失败: {ex.Message}");
        }

        base.OnFormClosing(e);
    }

    /// <summary>
    /// 用窗口的**真实物理位置**回填「相对所在工作区的逻辑偏移」，并记下那块屏。
    /// </summary>
    private void SyncPositionFromWindow()
    {
        IntPtr hwnd = Handle;
        if (hwnd == IntPtr.Zero || !NativeMethods.GetWindowRect(hwnd, out NativeMethods.RECT rect))
        {
            return;
        }

        // 找窗口当前所在的那块屏（用中心点，再用左上角兜底）。
        int cx = (rect.Left + rect.Right) / 2;
        int cy = (rect.Top + rect.Bottom) / 2;
        Monitor? mon = Monitors.MonitorAtPoint(cx, cy) ?? Monitors.MonitorAtPoint(rect.Left, rect.Top);

        if (mon is null)
        {
            // 问不到屏就退回"按窗口自己的缩放算相对主屏的偏移" —— 至少不会崩。
            double s = CurrentScale();
            _posX = (int)Math.Round(rect.Left / s, MidpointRounding.ToEven);
            _posY = (int)Math.Round(rect.Top / s, MidpointRounding.ToEven);
            return;
        }

        NativeMethods.RECT area = mon.WorkArea;
        (int dx, int dy) = PanelGeometry.ToOffset(rect.Left, rect.Top, area.Left, area.Top, mon.Scale);
        _posX = dx;
        _posY = dy;
        _savedMonitor = mon.Device;
    }

    /// <summary>窗口当前的**物理**像素尺寸。</summary>
    private (int Width, int Height)? WindowSize()
    {
        IntPtr hwnd = Handle;
        if (hwnd == IntPtr.Zero || !NativeMethods.GetWindowRect(hwnd, out NativeMethods.RECT rect))
        {
            return null;
        }

        int width = rect.Width;
        int height = rect.Height;
        return width <= 0 || height <= 0 ? null : (width, height);
    }

    /// <summary>把窗口改成"工具窗口"，但**保留可激活性**。</summary>
    private void ApplyToolStyle()
    {
        IntPtr hwnd = Handle;
        if (hwnd == IntPtr.Zero)
        {
            return;
        }

        int ex = NativeMethods.GetWindowExStyle(hwnd);
        ex |= NativeMethods.WS_EX_TOOLWINDOW;
        ex &= ~NativeMethods.WS_EX_APPWINDOW;

        // ⚠ WS_EX_NOACTIVATE **不加** —— 面板要能拿焦点做交互，
        // 这一点和胶囊正好相反（胶囊抢了焦点，识别出来的文字就没有落点了）。
        ex &= ~NativeMethods.WS_EX_NOACTIVATE;
        NativeMethods.SetWindowExStyle(hwnd, ex);
    }

    /// <summary>面板关闭时把位置记下来（用户可能拖完就直接关）。</summary>
    /// <inheritdoc />
    protected override void OnFormClosed(FormClosedEventArgs e)
    {
        try
        {
            SaveGeometry();
        }
        catch (Exception ex)
        {
            _log.Debug($"保存面板位置失败: {ex.Message}");
        }

        base.OnFormClosed(e);
    }
}
