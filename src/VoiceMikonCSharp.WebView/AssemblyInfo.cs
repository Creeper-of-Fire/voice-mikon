using System.Runtime.CompilerServices;

// 测试项目要能直接覆盖 internal 的纯计算类（RegionGeometry 等）。
[assembly: InternalsVisibleTo("VoiceMikonCSharp.WebView.Tests")]
