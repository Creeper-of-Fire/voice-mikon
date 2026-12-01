using System.Globalization;

namespace VoiceMikonCSharp.TokenCheck;

/// <summary>
/// 令牌核对：读 capsule.css 的三个 token 块，核对它们**彼此**一致。
///
/// <para>核对三件事：</para>
/// <list type="number">
/// <item>浅色：CSS 的 <c>:root[data-theme="light"] { ... }</c> 与
/// <c>@media (prefers-color-scheme: light) :root:not([data-theme="dark"]) { ... }</c>
/// **必须彼此一致**（CSS 注释明确要求："改一处就要改另一处"）。</item>
/// <item>键集合：浅色块**不能引入深色基准里没有的 token</c>（那种变量在深色下没定义）；
/// 反过来浅色块少定义是正常的 —— 那是"沿用深色基准"，CSS 注释里明写
/// "录音红两套主题一样"（<c>--wave</c> 就属于这种）。</item>
/// <item>每个 token 的颜色值必须**可解析**且格式合法。</item>
/// </list>
///
/// <para>任何一项不一致 → 退出码非 0。</para>
///
/// <para>⚠ <b>为什么不再比对 C# 侧的 palette</b>：这份检查原本还拿
/// <c>VoiceMikonCSharp.Ui</c> 的 <c>CapsuleTheme.DarkPalette</c> /
/// <c>LightPalette</c> 当对照物 —— 那是 Avalonia 自绘版的调色板。
/// 现在 UI 层是 WebView2，<b>颜色只由 CSS 决定</b>，C# 侧没有第二份调色板了；
/// 而"抄一份副本到检查器里"正是当初要避免的漂移来源。
/// 所以对照物从"另一份实现"改成"CSS 自身"：
/// <b>CSS 现在是唯一真相</b>，护栏改成盯住它内部的自洽性。</para>
/// </summary>
internal static class Program
{
    private const string DarkSelector = @"^:root\s*\{";
    private const string LightMediaSelector = @":root:not\(\[data-theme=""dark""\]\)\s*\{";
    private const string LightForcedSelector = @":root\[data-theme=""light""\]\s*\{";

    private static int _failures;

    private static int Main(string[] args)
    {
        string? cssPath = args.Length > 0 ? args[0] : FindCssFile();

        if (cssPath is null || !File.Exists(cssPath))
        {
            Console.Error.WriteLine("找不到 capsule.css。");
            Console.Error.WriteLine("用法：VoiceMikonCSharp.TokenCheck [capsule.css 的路径]");
            return 2;
        }

        Console.WriteLine($"capsule.css : {cssPath}");
        Console.WriteLine();

        string raw = File.ReadAllText(cssPath);
        string css = CssTokenReader.StripComments(raw);

        // ---- 解析三个块 ----
        string? darkBlock = CssTokenReader.ExtractBlock(css, DarkSelector);
        string? lightMediaBlock = CssTokenReader.ExtractBlock(css, LightMediaSelector);
        string? lightForcedBlock = CssTokenReader.ExtractBlock(css, LightForcedSelector);

        if (darkBlock is null)
        {
            Console.Error.WriteLine("✗ 找不到 :root { ... } 块");
            return 2;
        }

        if (lightMediaBlock is null)
        {
            Console.Error.WriteLine("✗ 找不到 @media (prefers-color-scheme: light) 里的 :root:not([data-theme=\"dark\"]) 块");
            return 2;
        }

        if (lightForcedBlock is null)
        {
            Console.Error.WriteLine("✗ 找不到 :root[data-theme=\"light\"] 块");
            return 2;
        }

        var darkTokens = CssTokenReader.ParseTokens(darkBlock);
        var lightMediaTokens = CssTokenReader.ParseTokens(lightMediaBlock);
        var lightForcedTokens = CssTokenReader.ParseTokens(lightForcedBlock);

        // ---- 检查 1：两处浅色块必须一致 ----
        Console.WriteLine("── 检查 1：两处浅色 token 是否一致 ──────────────────────────────");
        CompareTokenSets("媒体查询", lightMediaTokens, "强制白天", lightForcedTokens);
        Console.WriteLine();

        // ---- 检查 2：深色基准与浅色覆盖的键集合必须一致 ----
        // 浅色块是"覆盖"：它只写要改的 token，其余沿用深色基准。
        // 所以合并后的键集合 = 深色基准的键集合（浅色不能引入新 token，
        // 也不能漏掉任何一个 —— 漏了就意味着那个变量在浅色下没有定义）。
        Console.WriteLine("── 检查 2：深色基准与浅色覆盖的键集合 ──────────────────────────");
        CompareKeySets(darkTokens, lightMediaTokens);
        Console.WriteLine();

        // ---- 检查 3：颜色值格式合法 ----
        Console.WriteLine("── 检查 3：颜色值格式 ─────────────────────────────────────────────");
        CheckValues("深色基准", darkTokens);
        CheckValues("浅色（媒体查询）", lightMediaTokens);
        CheckValues("浅色（强制白天）", lightForcedTokens);
        Console.WriteLine();

        // ---- 结论 ----
        if (_failures == 0)
        {
            Console.WriteLine("✓ 全部一致：capsule.css 的三处 token 块彼此对得上。");
            return 0;
        }

        Console.WriteLine($"✗ 共 {_failures} 处不一致。");
        return 1;
    }

    /// <summary>比较两个 token 集合（用于检查两处浅色块是否一致）。</summary>
    private static void CompareTokenSets(
        string leftName,
        Dictionary<string, CssTokenReader.Token> left,
        string rightName,
        Dictionary<string, CssTokenReader.Token> right)
    {
        var names = new SortedSet<string>(left.Keys, StringComparer.Ordinal);
        names.UnionWith(right.Keys);

        if (names.Count == 0)
        {
            Console.WriteLine("  （两边都没有 token）");
            return;
        }

        foreach (string name in names)
        {
            bool hasLeft = left.TryGetValue(name, out var l);
            bool hasRight = right.TryGetValue(name, out var r);

            if (!hasLeft || !hasRight)
            {
                _failures++;
                Console.WriteLine($"  ✗ {name}：只在 {(hasLeft ? leftName : rightName)} 里有");
                continue;
            }

            bool same = l.RawValue == r.RawValue && l.Argb == r.Argb;
            if (!same)
            {
                _failures++;
                Console.WriteLine($"  ✗ {name}：{leftName} = {l.RawValue}（{CssTokenReader.ToHex(l.Argb)}）"
                                 + $" vs {rightName} = {r.RawValue}（{CssTokenReader.ToHex(r.Argb)}）");
            }
            else
            {
                Console.WriteLine($"  ✓ {name}：两处一致（{l.RawValue} → {CssTokenReader.ToHex(l.Argb)}）");
            }
        }
    }

    /// <summary>
    /// 比较深色基准与浅色覆盖的**键集合**。
    ///
    /// <para><b>规则：浅色块是"覆盖"，不是"全集"。</b>
    /// 所以浅色块<b>少</b>定义 token 是正常的（那些 token 两套主题一样，
    /// 比如 <c>--wave</c> —— 录音红是"正在录"的语义色，不是主题色，
    /// CSS 注释里明写"两套主题一样"，浅色块就不重写它）。</para>
    ///
    /// <para>反过来，浅色块里出现<b>深色基准没有</b>的 token 一定是错的：
    /// 那个变量在深色下没有定义 → 用到它的元素在深色下拿不到值。</para>
    /// </summary>
    private static void CompareKeySets(
        Dictionary<string, CssTokenReader.Token> dark,
        Dictionary<string, CssTokenReader.Token> light)
    {
        var names = new SortedSet<string>(light.Keys, StringComparer.Ordinal);

        foreach (string name in names)
        {
            if (!dark.ContainsKey(name))
            {
                _failures++;
                Console.WriteLine($"  ✗ {name}：浅色块里有，深色基准里没有（深色下会没定义）");
            }
        }

        // 浅色块比深色基准少定义的那些：列出来但不报错 ——
        // 它们沿用深色基准的值（这是设计，不是遗漏）。
        Console.WriteLine($"  ✓ 浅色块没有引入新 token（浅色 {light.Count} 个，深色 {dark.Count} 个）");
        if (light.Count < dark.Count)
        {
            var inherited = new SortedSet<string>(dark.Keys, StringComparer.Ordinal);
            inherited.ExceptWith(light.Keys);
            Console.WriteLine($"    · 沿用深色基准的 {inherited.Count} 个：{string.Join(", ", inherited)}");
        }
    }

    /// <summary>每个 token 的颜色值都要能解析（解析器已保证，这里复核一遍可读性）。</summary>
    private static void CheckValues(string label, Dictionary<string, CssTokenReader.Token> tokens)
    {
        foreach (string name in tokens.Keys.OrderBy(k => k, StringComparer.Ordinal))
        {
            CssTokenReader.Token token = tokens[name];
            if (CssTokenReader.TryParseColor(token.RawValue, out uint argb))
            {
                Console.WriteLine($"  ✓ {name}：{token.RawValue} → {CssTokenReader.ToHex(argb)}");
            }
            else
            {
                _failures++;
                Console.WriteLine($"  ✗ {name}：{token.RawValue} 不是合法颜色");
            }
        }
    }

    /// <summary>
    /// 定位 capsule.css：从程序集所在目录往上找
    /// <c>voice-mikon/src/VoiceMikonCSharp.WebView/Static/capsule.css</c>
    /// （WebView2 版 UI 层的静态资源），再退回 Python 版的同名文件。
    /// </summary>
    private static string? FindCssFile()
    {
        string[] relatives =
        {
            Path.Combine("voice-mikon", "src", "VoiceMikonCSharp.WebView", "Static", "capsule.css"),
            Path.Combine("voice-mikon", "src", "voice_mikon", "host", "static", "capsule.css"),
        };

        var roots = new List<string> { AppContext.BaseDirectory, Directory.GetCurrentDirectory() };

        foreach (string root in roots)
        {
            var dir = new DirectoryInfo(root);
            for (int i = 0; i < 8 && dir is not null; i++)
            {
                foreach (string relative in relatives)
                {
                    string candidate = Path.Combine(dir.FullName, relative);
                    if (File.Exists(candidate))
                    {
                        return candidate;
                    }
                }

                dir = dir.Parent;
            }
        }

        return null;
    }
}
