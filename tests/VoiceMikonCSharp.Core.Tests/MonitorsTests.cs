using System.Collections.Generic;
using System.Linq;
using VoiceMikonCSharp.Core.Interop;
using VoiceMikonCSharp.Shell;
using Xunit;

// 隐式 using 里有 System.Threading —— 它也有个 Monitor，这里点名要哪一个。
using Monitor = VoiceMikonCSharp.Core.Interop.Monitor;

namespace VoiceMikonCSharp.Core.Tests;

/// <summary>
/// 显示器枚举的单元测试。
///
/// <para>**只读查询**（枚举显示器 + 读 <c>MONITORINFOEX.dwFlags</c>）：
/// 不注入输入、不抢焦点、不写剪贴板、不注册热键、不弹窗、不占麦克风，符合 AGENTS.md 原则 4。</para>
///
/// <para>⚠ <see cref="Monitors.PrimaryMonitor"/> 依赖**真实**显示器拓扑，
/// 所以断言要容忍"枚举不到屏"（无头 / 远程会话）与"系统没给 PRIMARY 标志"的机器 ——
/// 只在信息足够时才断言，不写成会偶发失败的测试。</para>
/// </summary>
public class MonitorsTests
{
    /// <summary>
    /// <see cref="Monitors.PrimaryMonitor"/> 返回的屏带 <c>MONITORINFOF_PRIMARY</c> 标志
    /// （而不是靠"虚拟桌面左上角 (0, 0)"猜）。
    /// </summary>
    [Fact]
    public void 主显示器_带PRIMARY标志()
    {
        IReadOnlyList<Monitor> all = Monitors.ListMonitors();
        Monitor? primary = Monitors.PrimaryMonitor();

        if (all.Count == 0)
        {
            // 枚举不到显示器（无头 / 远程会话）：没有可断言的东西，别硬失败。
            Assert.Null(primary);
            return;
        }

        Assert.NotNull(primary);

        List<Monitor> flagged = all.Where(m => m.IsPrimary).ToList();
        if (flagged.Count > 0)
        {
            // 正常情况：Windows 会给主屏打上 MONITORINFOF_PRIMARY —— PrimaryMonitor 必须就是它。
            Assert.True(primary!.IsPrimary);
            Assert.Equal(flagged[0].Device, primary.Device);
        }
        else
        {
            // 兜底路径（系统没给标志）：至少不能崩，且返回的屏必须在枚举结果里。
            Assert.Contains(primary!.Device, all.Select(m => m.Device));
        }
    }

    /// <summary>
    /// <c>IsPrimary</c> 是带默认值的可选参数 —— 旧的四参构造照旧能用（默认 false）。
    /// </summary>
    [Fact]
    public void 显示器_主屏标志默认false()
    {
        var area = new NativeMethods.RECT { Left = 0, Top = 0, Right = 1920, Bottom = 1080 };
        var mon = new Monitor("\\\\.\\DISPLAY1", area, area, 1.0);

        Assert.False(mon.IsPrimary);
    }
}
