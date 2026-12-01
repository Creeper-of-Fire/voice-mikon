using VoiceMikonCSharp.WebView;
using Xunit;

namespace VoiceMikonCSharp.WebView.Tests;

/// <summary>
/// 拖拽语义的单元测试。
///
/// <para>⚠ 这套断言原在 <c>VoiceMikonCSharp.Ui.Tests</c>，测的是 Avalonia 版的
/// <c>DragGeometry</c>（**增量位移** → 窗口位移：鼠标挪 30 像素，窗口挪 30 像素）。
/// WebView2 版不是那个机制：前端持续发**绝对目标位置</c>（不是增量），
/// 宿主只负责换算与夹取 —— 所以"增量位移换算"那条断言已随机制作废。</para>
///
/// <para>留下来的这条是两种机制**共有**的语义：<b>点一下 vs 拖一下</b>。
/// 它决定"这次松手要不要记住位置"—— 没挪过就别写配置（点球是开始录音，不是摆位）。</para>
/// </summary>
public class DragSessionTests
{
    /// <summary>横向挪过 = 拖。</summary>
    [Fact]
    public void 动过_横向是拖()
    {
        Assert.True(DragSession.HasMoved((0, 0), (1, 0)));
    }

    /// <summary>纵向挪过 = 拖。</summary>
    [Fact]
    public void 动过_纵向是拖()
    {
        Assert.True(DragSession.HasMoved((0, 0), (0, 1)));
    }

    /// <summary>没动过 = 点（开始录音），不记位置。</summary>
    [Fact]
    public void 没动过_算点()
    {
        Assert.False(DragSession.HasMoved((5, 5), (5, 5)));
    }

    /// <summary>挪回去了（回到原位）也算"没动过"—— 位置没变就不该写配置。</summary>
    [Fact]
    public void 挪回原位_算没动()
    {
        Assert.False(DragSession.HasMoved((100, 200), (100, 200)));
    }

    // ==================== 会话状态 ====================

    /// <summary>拖动中标志：Begin 之后为 true，End 之后回到 false。</summary>
    [Fact]
    public void 会话_拖动标志随开始结束翻转()
    {
        var session = NewSession();

        Assert.False(session.IsDragging);

        session.Begin();
        Assert.True(session.IsDragging);

        session.End();
        Assert.False(session.IsDragging);
    }

    /// <summary>松手时一定会归还焦点（哪怕只是点了一下）。</summary>
    [Fact]
    public void 会话_松手归还焦点()
    {
        int restored = 0;
        var session = NewSession(restoreFocus: () => restored++);

        session.Begin();
        session.End();

        Assert.Equal(1, restored);
    }

    /// <summary>
    /// 窗口句柄拿不到时，按下位置无从记录 → 松手时**仍然**记一次位置。
    ///
    /// <para>（<c>Moved(null)</c> 返回 true：拿不到起点就当"动过"，
    /// 宁可多记一次位置，也别让用户拖完的位置丢掉。）</para>
    /// </summary>
    [Fact]
    public void 会话_拿不到窗口句柄时仍记位置()
    {
        int saved = 0;
        var session = NewSession(saveGeometry: () => saved++);

        session.Begin();
        session.End();

        Assert.Equal(1, saved);
    }

    /// <summary>造一个不依赖真实窗口的拖动会话（句柄恒为 0，摆位策略恒定）。</summary>
    private static DragSession NewSession(Action? saveGeometry = null, Action? restoreFocus = null)
        => new(
            windowHandle: () => IntPtr.Zero,
            windowScale: () => 1.0,
            windowSize: () => (512, 260),
            saveGeometry: saveGeometry ?? (() => { }),
            restoreFocus: restoreFocus ?? (() => { }),
            placement: (x, y) => ((int)x, (int)y));
}
