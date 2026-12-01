using System.Text.Json;

namespace VoiceMikonCSharp.WebView;

/// <summary>
/// 命中区（窗口裁形）的几何换算：**纯计算**，不碰窗口句柄。
///
/// <para>⚠ 这套逻辑原在 <c>CapsuleWindow</c> 里（私有方法），
/// 删掉 Avalonia 版 UI 层时把可测的部分抽到这里 ——
/// 原来测的是 Avalonia 的 <c>HitRegionBuilder</c>（宿主自己算命中区），
/// WebView2 版**不是**那个机制：命中区由**前端用 <c>getBoundingClientRect()</c>
/// 量出来再上报</c>（<c>update_regions</c>），宿主只负责换算与裁形。</para>
///
/// <para>对照物：voice-mikon 的 <c>host/capsule.py</c> 的 <c>update_regions</c>：
/// <list type="bullet">
/// <item>逻辑像素 → 物理像素：乘缩放系数后**四舍五入到偶数</c>（<c>round</c> 的银行家舍入）。</item>
/// <item>每边外扩 3 **物理**像素（<c>REGION_MARGIN</c>）。</item>
/// <item>隐藏的块（宽或高 ≤ 0）不参与并集。</item>
/// <item>胶囊 / 球 → 直角矩形；文字条 → 14px 圆角；浮层 → 12px 圆角。</item>
/// </list></para>
/// </summary>
internal static class RegionGeometry
{
    /// <summary>命中裁形每边外扩的余量（**物理**像素）。来源：capsule.py 的 <c>REGION_MARGIN</c>。</summary>
    internal const int RegionMargin = 3;

    /// <summary>文字条的圆角半径（逻辑 CSS 像素）。来源：capsule.py 的 <c>TEXTBAR_RADIUS_PX</c>。</summary>
    internal const int TextbarRadiusPx = 14;

    /// <summary>浮层的圆角半径（逻辑 CSS 像素）。来源：capsule.py 的 <c>OVERLAY_RADIUS_PX</c>。</summary>
    internal const int OverlayRadiusPx = 12;

    /// <summary>上报里认识的块名（顺序固定，决定裁形块的顺序）。</summary>
    internal static readonly string[] KnownKeys = { "textbar", "pill", "overlay" };

    /// <summary>
    /// 解析前端上报的矩形（逻辑像素）。
    /// </summary>
    /// <param name="payload">上报的矩形。允许是对象，也允许是**装着对象的 JSON 字符串</param>
    /// （WebView2 的消息负载有时会被序列化成字符串）。</param>
    /// <returns>各块的矩形；解析不了返回 null。</returns>
    internal static IReadOnlyDictionary<string, (double X, double Y, double W, double H)>? ParseRegions(
        JsonElement payload)
    {
        JsonElement root = payload;
        if (root.ValueKind == JsonValueKind.String)
        {
            try
            {
                using JsonDocument doc = JsonDocument.Parse(root.GetString() ?? string.Empty);
                root = doc.RootElement.Clone();
            }
            catch (JsonException)
            {
                return null;
            }
        }

        if (root.ValueKind != JsonValueKind.Object)
        {
            return null;
        }

        var result = new Dictionary<string, (double, double, double, double)>(StringComparer.Ordinal);

        foreach (string key in KnownKeys)
        {
            if (!root.TryGetProperty(key, out JsonElement raw) || raw.ValueKind != JsonValueKind.Array)
            {
                continue;
            }

            double[] values = raw.EnumerateArray()
                .Select(v => v.ValueKind == JsonValueKind.Number ? v.GetDouble() : 0d)
                .ToArray();
            if (values.Length != 4)
            {
                return null;
            }

            result[key] = (values[0], values[1], values[2], values[3]);
        }

        if (result.Count == 0)
        {
            return null;
        }

        return result;
    }

    /// <summary>逻辑矩形 → 物理矩形（外扩 <see cref="RegionMargin"/> 物理像素）。</summary>
    internal static (int L, int T, int R, int B) Expand(
        (double X, double Y, double W, double H) rect,
        double scale)
        => (
            (int)Math.Round(rect.X * scale, MidpointRounding.ToEven) - RegionMargin,
            (int)Math.Round(rect.Y * scale, MidpointRounding.ToEven) - RegionMargin,
            (int)Math.Round((rect.X + rect.W) * scale, MidpointRounding.ToEven) + RegionMargin,
            (int)Math.Round((rect.Y + rect.H) * scale, MidpointRounding.ToEven) + RegionMargin);

    /// <summary>
    /// 某一块的圆角半径（**物理**像素）。胶囊 / 球按矩形裁（半径 0）。
    /// </summary>
    /// <param name="key">块名。</param>
    /// <param name="scale">缩放系数。</param>
    internal static int RadiusFor(string key, double scale)
        => key switch
        {
            "overlay" => (int)Math.Round(OverlayRadiusPx * scale, MidpointRounding.ToEven),
            "textbar" => (int)Math.Round(TextbarRadiusPx * scale, MidpointRounding.ToEven),
            _ => 0,
        };
}
