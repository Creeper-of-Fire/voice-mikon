using VoiceMikonCSharp.WebView;
using Xunit;

namespace VoiceMikonCSharp.WebView.Tests;

/// <summary>
/// 面板位置记忆（<c>config.panel_geometry</c> + <c>config.panel_monitor</c>）的编解码测试。
///
/// <para>格式 <c>"dx,dy,w,h"</c>：<b>dx/dy 是相对所在显示器工作区的逻辑偏移</b>，
/// 与悬浮球的 <c>orb.geometry</c> 同一套约定。</para>
///
/// <para><b>为什么不用绝对坐标</b>：绝对坐标只在"哪一块屏、哪种缩放"都固定时才有意义。
/// 本机是两块缩放率不同的屏（主屏 175%、副屏 150%），同一个绝对坐标换块屏就跑到别处去了 ——
/// 面板每次打开都在漂，看着像"位置没保存"。
/// 存"相对那块屏工作区的偏移 + 设备名"，换屏换缩放都能还原到同一个相对位置。</para>
///
/// <para>⚠ 这套断言原在 <c>VoiceMikonCSharp.Ui.Tests</c>（Avalonia 版 UI 层）。
/// Avalonia 版删掉后平移到这里：<c>PanelGeometry</c> 是纯计算。</para>
/// </summary>
public class PanelGeometryTests
{
    [Fact]
    public void 编码_是逗号分隔的四个整数()
    {
        Assert.Equal("120,80,320,340", PanelGeometry.Format(120, 80));
    }

    [Fact]
    public void 解码_读出偏移()
    {
        Assert.True(PanelGeometry.TryParse("120,80,320,340", out int dx, out int dy));
        Assert.Equal(120, dx);
        Assert.Equal(80, dy);
    }

    [Fact]
    public void 往返_编完再解还是同一个位置()
    {
        string text = PanelGeometry.Format(-37, 1543);
        Assert.True(PanelGeometry.TryParse(text, out int dx, out int dy));
        Assert.Equal(-37, dx);
        Assert.Equal(1543, dy);
    }

    [Theory]
    [InlineData("")]
    [InlineData("   ")]
    [InlineData(null)]
    [InlineData("120,80")]
    [InlineData("120,80,320,340,1")]
    [InlineData("a,b,320,340")]
    [InlineData("120.5,80,320,340")]
    public void 解码_认不出来就返回false(string? geometry)
    {
        // 段数不对 / 不是整数 → 退回默认摆位（不崩）。
        Assert.False(PanelGeometry.TryParse(geometry, out _, out _));
    }

    [Fact]
    public void 基准尺寸固定()
    {
        Assert.Equal(320, PanelGeometry.BaseWidth);
        Assert.Equal(340, PanelGeometry.BaseHeight);
    }

    // ==================== 物理坐标 ↔ 工作区偏移 ====================

    [Fact]
    public void 转偏移_减去工作区原点再除缩放()
    {
        // 窗口在物理 (2120, 100)，工作区从 (1920, 0) 开始，缩放 2.0
        // → 偏移 = ((2120-1920)/2, (100-0)/2) = (100, 50)
        (int dx, int dy) = PanelGeometry.ToOffset(2120, 100, 1920, 0, 2.0);

        Assert.Equal(100, dx);
        Assert.Equal(50, dy);
    }

    [Fact]
    public void 转偏移_主屏工作区原点为零()
    {
        (int dx, int dy) = PanelGeometry.ToOffset(300, 200, 0, 0, 1.5);

        Assert.Equal(200, dx);
        Assert.Equal(133, dy);
    }

    [Fact]
    public void 转物理_偏移乘缩放再加工作区原点()
    {
        (int x, int y) = PanelGeometry.ToPhysical(100, 50, 1920, 0, 2.0);

        Assert.Equal(2120, x);
        Assert.Equal(100, y);
    }

    [Fact]
    public void 转物理_与转偏移往返一致()
    {
        const int areaLeft = -960;
        const int areaTop = 0;
        const double scale = 1.5;

        (int dx, int dy) = PanelGeometry.ToOffset(-500, 300, areaLeft, areaTop, scale);
        (int x, int y) = PanelGeometry.ToPhysical(dx, dy, areaLeft, areaTop, scale);

        Assert.Equal(-500, x);
        Assert.Equal(300, y);
    }

    [Fact]
    public void 转偏移_缩放为零按一比一处理()
    {
        // 拿不到缩放时不该算出 NaN / 崩溃。
        (int dx, int dy) = PanelGeometry.ToOffset(100, 200, 0, 0, 0);

        Assert.Equal(100, dx);
        Assert.Equal(200, dy);
    }

    [Fact]
    public void 转物理_缩放为零按一比一处理()
    {
        (int x, int y) = PanelGeometry.ToPhysical(100, 200, 0, 0, 0);

        Assert.Equal(100, x);
        Assert.Equal(200, y);
    }
}
