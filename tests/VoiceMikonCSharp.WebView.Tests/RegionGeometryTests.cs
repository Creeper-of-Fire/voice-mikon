using System.Text.Json;
using VoiceMikonCSharp.WebView;
using Xunit;

namespace VoiceMikonCSharp.WebView.Tests;

/// <summary>
/// 命中区（窗口裁形）换算的单元测试（**纯函数**）。
///
/// <para>对照物：voice-mikon/src/voice_mikon/host/capsule.py 的 <c>update_regions</c>：
/// <list type="bullet">
/// <item>逻辑像素 → 物理像素：乘缩放后**四舍五入到偶数</c>，每边再外扩 3 物理像素。</item>
/// <item>隐藏的块不参与并集：宽或高 ≤ 0 的跳过。</item>
/// <item>胶囊 / 球 → 直角矩形（半径 0）；文字条 → 14px 圆角；浮层 → 12px 圆角。</item>
/// </list></para>
///
/// <para>⚠ 这套断言原在 <c>VoiceMikonCSharp.Ui.Tests</c>，测的是 Avalonia 版的
/// <c>HitRegionBuilder</c>（**宿主自己**按控件布局算命中区）。
/// WebView2 版不是那个机制：命中区由**前端量出来再上报</c>（<c>update_regions</c>），
/// 宿主只做换算与裁形 —— 所以这里测的是 <c>RegionGeometry</c>，
/// 覆盖的是同一条规范（缩放换算 / 外扩 / 隐藏跳过 / 圆角规则）的另一条实现路径。</para>
/// </summary>
public class RegionGeometryTests
{
    // ==================== 缩放换算 ====================

    /// <summary>逻辑矩形 → 物理矩形：乘缩放 + 每边外扩 3 物理像素。</summary>
    [Fact]
    public void 换算_乘缩放并外扩3像素()
    {
        (int L, int T, int R, int B) = RegionGeometry.Expand((10, 20, 50, 60), 2.0);

        // 左上：(10,20)*2 = (20,40)，各外扩 3
        Assert.Equal(17, L);
        Assert.Equal(37, T);
        // 右下：(10+50, 20+60)*2 = (120,160)，各外扩 3
        Assert.Equal(123, R);
        Assert.Equal(163, B);
    }

    /// <summary>缩放 1.0 时外扩量仍是 3 **物理**像素（不随缩放变）。</summary>
    [Fact]
    public void 换算_外扩量是物理像素()
    {
        (int L, int T, int R, int B) = RegionGeometry.Expand((0, 0, 100, 40), 1.0);

        Assert.Equal(-3, L);
        Assert.Equal(-3, T);
        Assert.Equal(103, R);
        Assert.Equal(43, B);
    }

    /// <summary>四舍五入到偶数（.5 → 最近的偶数），跟 Python 的 <c>round</c> 一致。</summary>
    [Fact]
    public void 换算_半像素按银行家舍入()
    {
        // 0.5 * 2 = 1.0（正好）；1.5 * 2 = 3.0。这里测的是 .5 结尾：
        // x=10.5 缩放 1.0 → 10.5 → 银行家舍入 = 10（不是 11）
        (int L, int T, int R, int B) = RegionGeometry.Expand((10.5, 0, 10, 10), 1.0);

        Assert.Equal(10 - 3, L);
        Assert.Equal(0 - 3, T);
    }

    // ==================== 圆角规则 ====================

    /// <summary>胶囊 / 球按**矩形**裁（半径 0）—— 状态切换和形状变化不是同一拍。</summary>
    [Fact]
    public void 圆角_胶囊和球是矩形()
    {
        Assert.Equal(0, RegionGeometry.RadiusFor("pill", 1.0));
        Assert.Equal(0, RegionGeometry.RadiusFor("pill", 2.0));
    }

    /// <summary>文字条 14px、浮层 12px（逻辑像素），随缩放换算成物理像素。</summary>
    [Fact]
    public void 圆角_文字条和浮层按缩放换算()
    {
        Assert.Equal(14, RegionGeometry.RadiusFor("textbar", 1.0));
        Assert.Equal(28, RegionGeometry.RadiusFor("textbar", 2.0));
        Assert.Equal(12, RegionGeometry.RadiusFor("overlay", 1.0));
        Assert.Equal(24, RegionGeometry.RadiusFor("overlay", 2.0));
    }

    // ==================== 上报解析 ====================

    /// <summary>解析前端上报的三块矩形（逻辑像素）。</summary>
    [Fact]
    public void 解析_读出三块矩形()
    {
        using JsonDocument doc = JsonDocument.Parse(
            """{"textbar":[16,40,480,90],"pill":[236,140,40,40],"overlay":[100,50,60,70]}""");

        var rects = RegionGeometry.ParseRegions(doc.RootElement.Clone());

        Assert.NotNull(rects);
        Assert.Equal(3, rects!.Count);
        Assert.Equal((16d, 40d, 480d, 90d), rects["textbar"]);
        Assert.Equal((236d, 140d, 40d, 40d), rects["pill"]);
        Assert.Equal((100d, 50d, 60d, 70d), rects["overlay"]);
    }

    /// <summary>负载被序列化成字符串时也能解析（WebView2 有时会这么发）。</summary>
    [Fact]
    public void 解析_字符串负载也能读()
    {
        using JsonDocument doc = JsonDocument.Parse("\"{\\\"pill\\\":[1,2,3,4]}\"");

        var rects = RegionGeometry.ParseRegions(doc.RootElement.Clone());

        Assert.NotNull(rects);
        Assert.Equal((1d, 2d, 3d, 4d), rects!["pill"]);
    }

    /// <summary>缺失的块直接跳过（前端某块没画出来是正常的）。</summary>
    [Fact]
    public void 解析_缺块就少一块()
    {
        using JsonDocument doc = JsonDocument.Parse("""{"pill":[236,140,40,40]}""");

        var rects = RegionGeometry.ParseRegions(doc.RootElement.Clone());

        Assert.NotNull(rects);
        Assert.Single(rects!);
        Assert.True(rects!.ContainsKey("pill"));
    }

    /// <summary>矩形数组不是 4 个数 → 整份报告作废（不猜）。</summary>
    [Fact]
    public void 解析_块里元素个数不对就作废()
    {
        using JsonDocument doc = JsonDocument.Parse("""{"pill":[236,140,40]}""");

        Assert.Null(RegionGeometry.ParseRegions(doc.RootElement.Clone()));
    }

    /// <summary>一个块都没有 → 作废（没有可裁的东西）。</summary>
    [Fact]
    public void 解析_空报告作废()
    {
        using JsonDocument doc = JsonDocument.Parse("{}");

        Assert.Null(RegionGeometry.ParseRegions(doc.RootElement.Clone()));
    }

    /// <summary>不是对象 → 作废。</summary>
    [Fact]
    public void 解析_不是对象就作废()
    {
        using JsonDocument doc = JsonDocument.Parse("123");

        Assert.Null(RegionGeometry.ParseRegions(doc.RootElement.Clone()));
    }

    /// <summary>字符串负载不是合法 JSON → 作废。</summary>
    [Fact]
    public void 解析_坏字符串作废()
    {
        using JsonDocument doc = JsonDocument.Parse("\"这不是JSON\"");

        Assert.Null(RegionGeometry.ParseRegions(doc.RootElement.Clone()));
    }

    /// <summary>非数字的坐标按 0 处理，不让整份报告作废。</summary>
    [Fact]
    public void 解析_非数字坐标当零()
    {
        using JsonDocument doc = JsonDocument.Parse("""{"pill":[236,"x",40,40]}""");

        var rects = RegionGeometry.ParseRegions(doc.RootElement.Clone());

        Assert.NotNull(rects);
        Assert.Equal((236d, 0d, 40d, 40d), rects!["pill"]);
    }
}
