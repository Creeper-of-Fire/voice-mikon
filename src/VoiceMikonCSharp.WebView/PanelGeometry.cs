using System;
using System.Globalization;

namespace VoiceMikonCSharp.WebView;

/// <summary>
/// 面板窗口的位置记忆（**纯函数**）。
///
/// <para>格式 <c>"dx,dy,w,h"</c>：<b>dx/dy 是相对所在显示器工作区的逻辑偏移</b>
/// （不是屏幕绝对坐标），与悬浮球的 <c>orb.geometry</c> 同一套约定。</para>
///
/// <para><b>为什么不用绝对坐标</b>：绝对坐标只在"哪一块屏、哪种缩放"都固定时才有意义。
/// 本机是两块缩放率不同的屏（主屏 175%、副屏 150%），同一个绝对坐标换块屏就跑到别处去了 ——
/// 面板每次打开都在漂，看着像"位置没保存"。
/// 存"相对那块屏工作区的偏移 + 设备名"，换屏换缩放都能还原到同一个相对位置。</para>
/// </summary>
public static class PanelGeometry
{
    /// <summary>
    /// 面板宽度（逻辑像素）。来源：voice-mikon 的 <c>host/panel.py</c> <c>BASE_W = 320</c>。
    ///
    /// <para>为什么固定 320：配置行的分段控件（"本地/网络""0.6B/1.7B""自动/白天/黑夜"）
    /// 加上标签，320 刚好不挤。</para>
    /// </summary>
    public const int BaseWidth = 320;

    /// <summary>
    /// 面板高度（逻辑像素）。来源：voice-mikon 的 <c>host/panel.py</c> <c>BASE_H = 340</c>。
    ///
    /// <para>Python 那边是**下限**（内容装不下时窗口自己长高）；Avalonia 侧内容是
    /// 固定布局，用不着量高度，固定 340 即可。</para>
    /// </summary>
    public const int BaseHeight = 340;

    /// <summary>
    /// 解析保存过的窗口位置。
    ///
    /// <para>格式 <c>"dx,dy,w,h"</c>，四个整数，dx/dy 是**相对工作区的逻辑偏移**。
    /// 解析不出来（空串 / 段数不对 / 某段不是整数）就返回 false —— 调用方退回默认摆位，<b>不崩</b>。</para>
    /// </summary>
    /// <param name="geometry">配置里的 <c>panel_geometry</c> 原串。</param>
    /// <param name="dx">解析出来的 x 偏移（逻辑像素，相对工作区左上角）。</param>
    /// <param name="dy">解析出来的 y 偏移（逻辑像素，相对工作区左上角）。</param>
    public static bool TryParse(string? geometry, out int dx, out int dy)
    {
        dx = 0;
        dy = 0;

        if (string.IsNullOrWhiteSpace(geometry))
        {
            return false;
        }

        string[] parts = geometry.Split(',');
        if (parts.Length != 4)
        {
            return false;
        }

        if (!int.TryParse(parts[0].Trim(), NumberStyles.Integer, CultureInfo.InvariantCulture, out int px)
            || !int.TryParse(parts[1].Trim(), NumberStyles.Integer, CultureInfo.InvariantCulture, out int py))
        {
            return false;
        }

        // 宽高两段只做格式校验（写的是基准尺寸，不是当次窗口的实际尺寸）。
        if (!int.TryParse(parts[2].Trim(), NumberStyles.Integer, CultureInfo.InvariantCulture, out _)
            || !int.TryParse(parts[3].Trim(), NumberStyles.Integer, CultureInfo.InvariantCulture, out _))
        {
            return false;
        }

        dx = px;
        dy = py;
        return true;
    }

    /// <summary>
    /// 编码窗口位置（相对工作区的逻辑偏移）成配置里的 <c>"dx,dy,w,h"</c>。
    ///
    /// <para>宽高写的是**基准尺寸**，不是当次窗口的实际尺寸
    /// （面板高度会随内容长高，位置记忆只管位置）。</para>
    /// </summary>
    /// <param name="dx">相对工作区左上角的 x 偏移（逻辑像素）。</param>
    /// <param name="dy">相对工作区左上角的 y 偏移（逻辑像素）。</param>
    /// <param name="width">宽度（默认 <see cref="BaseWidth"/>）。</param>
    /// <param name="height">高度（默认 <see cref="BaseHeight"/>）。</param>
    public static string Format(int dx, int dy, int width = BaseWidth, int height = BaseHeight)
        => string.Create(CultureInfo.InvariantCulture, $"{dx},{dy},{width},{height}");

    /// <summary>
    /// 物理窗口左上角 → 相对所在工作区的逻辑偏移。
    /// </summary>
    /// <param name="left">窗口左上角 x（物理像素）。</param>
    /// <param name="top">窗口左上角 y（物理像素）。</param>
    /// <param name="workAreaLeft">工作区左上角 x（物理像素）。</param>
    /// <param name="workAreaTop">工作区左上角 y（物理像素）。</param>
    /// <param name="scale">那块屏的缩放系数。</param>
    public static (int Dx, int Dy) ToOffset(
        int left,
        int top,
        int workAreaLeft,
        int workAreaTop,
        double scale)
    {
        double s = scale <= 0 ? 1.0 : scale;
        return (
            (int)Math.Round((left - workAreaLeft) / s, MidpointRounding.ToEven),
            (int)Math.Round((top - workAreaTop) / s, MidpointRounding.ToEven));
    }

    /// <summary>
    /// 相对工作区的逻辑偏移 → 物理窗口左上角。
    /// </summary>
    /// <param name="dx">相对工作区左上角的 x 偏移（逻辑像素）。</param>
    /// <param name="dy">相对工作区左上角的 y 偏移（逻辑像素）。</param>
    /// <param name="workAreaLeft">工作区左上角 x（物理像素）。</param>
    /// <param name="workAreaTop">工作区左上角 y（物理像素）。</param>
    /// <param name="scale">那块屏的缩放系数。</param>
    public static (int X, int Y) ToPhysical(
        int dx,
        int dy,
        int workAreaLeft,
        int workAreaTop,
        double scale)
    {
        double s = scale <= 0 ? 1.0 : scale;
        return (
            workAreaLeft + (int)Math.Round(dx * s, MidpointRounding.ToEven),
            workAreaTop + (int)Math.Round(dy * s, MidpointRounding.ToEven));
    }
}
