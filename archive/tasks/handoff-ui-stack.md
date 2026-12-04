# Handoff —— UI 技术栈选型与重写方向（2026-12-02）

> 这是一份**交接文档**，不是设计文档。
> 记录截至 2026-12-02 的**已查证事实**、**已验证的实验结果**、**已废弃的方案及其根因**，
> 以及**下一步要做什么**。目标是让接手的人（人或 AI）不用重走一遍这轮调研。
>
> 结论先行：**主战场切到 `csharp` 分支；UI 层保留 WebView2（CSS 不动）；Avalonia 残留整体删除；
> WPF 只在"必须原生框选复制"时才作为局部选项引入。**

---

## 0. 当前分支状态

- 已在 `csharp` 分支（`git checkout csharp` 已完成，工作区干净）。
- `csharp` 与 `master` **无共同祖先**（`csharp` 是独立根提交 `f6795e1c`），
  所以 `git log csharp..master` 会列出 master 的**全部**历史 —— 做功能差异对比时
  **不能依赖 git log**，要逐项比对（方法见 §4.3）。
- ⚠ **master 的 Python 主体没有迁移到本分支**：
  `src/voice_mikon/`（1.1 MB）、`launcher/`（36.9 MB，含构建产物）、`scripts/`
  在 `csharp` 分支下显示为**未跟踪文件**。它们不是本分支的一部分，**不要提交**。
  本分支的 Python 只有 `python/asr_server/`（3 个文件，独立的推理子进程，
  **不 import `voice_mikon` 包**）。

---

## 1. 决策摘要

| # | 决策 | 状态 |
|---|---|---|
| D1 | 主战场切到 `csharp` 分支（master 保持不动，仍是日常在用的那版） | ✅ 已执行 |
| D2 | **UI 层继续用 WebView2 + 现有 CSS**，不重写胶囊 | ✅ 已执行 |
| D3 | **Avalonia 残留整体删除**（`VoiceMikonCSharp.Ui` + demo + 其测试 + Shell 里的 Avalonia 包） | ✅ 已执行（2026-12-02） |
| D4 | WPF **不作为整体 UI 栈**引入；仅在需要原生框选复制时作局部选项 | ⏳ 待定（见 §5） |
| D5 | 托盘 / 热键 / 命中区 / 透明 / DPI 等 Win32 能力**复用现有 `Shell` 层** | ✅ 已执行 |

> **2026-12-02 更新**：D2/D3/D5 已全部落地并经真机验证。
> 本轮同时修掉了三个**真机才发现**的缺陷（详见 §4.5），并把运行产物发布到
> `runtime\csharp\VoiceMikon.exe`（桌面快捷方式已指向它）。
> **新的接手人请直接看 §4.5 与 §9**，前面的选型调研（§2 / §3）可以当历史读。

---

## 2. 已查证的事实

### 2.1 三个候选框架的硬性能力边界（源码级确认）

**GPUI**（Zed 的框架）
- `crates/gpui_windows/` 里**没有** layered window / `UpdateLayeredWindow` / `SetWindowRgn`。
  透明走 `set_window_composition_attribute(hwnd, None, 2)`（DWM `ACCENT_ENABLE_TRANSPARENTGRADIENT`），
  **不是逐像素 alpha**，且会混入系统强调色渐变层。
  → `crates/gpui_windows/src/window.rs` 的 `set_background_appearance`。
- **鼠标穿透完全没有**：`WS_EX_TRANSPARENT` / `HTTRANSPARENT` 零命中，`WindowOptions` 无穿透字段。
- **HWND 全部 `pub(crate)`**，应用层拿不到原生句柄。
- crates.io 的 `gpui` 停在 **0.2.2（2025-10）**；实际可用的是 `gpui-pre`/`gpui-ce` fork。
- Windows 构建需 Windows SDK 的 `fxc.exe` 编译 8 个 HLSL 模块。

**CPUI**（DEEIX-AI，2026-11-28 新建）
- `Options` 结构体**没有** `transparent`、没有 `always_on_top`（0.1.2 未发布）、没有 `decorations`。
- Windows 渲染走 **GDI**（`CreateDIBSection` + `BitBlt`），不建 D3D 设备 —— 省显存属实，
  但 GDI 路径本身做不了逐像素 alpha。
- 托盘 / 热键 / 通知 / 单实例**全部不存在**（roadmap 列为未来项）。
- `Renderer::snapshot()` 对窗口目标返回 `None` → 帧缓冲无法回读。
- 平台层全是 `pub(crate)`，**不暴露 HWND**。
- 成熟度：crates.io 累计下载 **91 次**，无生产案例。

**结论：两者都不适合。** 能力缺口恰好集中在浮层的定义性特征上（透明 / 穿透 / 无边框）。

### 2.2 关于"省显存"这个前提（实测）

用户当前 `data/config.json` 是 `"backend": "minimax"`（网络后端），**模型根本没加载**。

| 项 | 实测值 |
|---|---|
| VoiceMikon 进程树总内存 | **322.7 MB** |
| 其中 WebView2 子进程 | **~210 MB**（7 个进程：browser 58.8 / gpu 42.2 / renderer 59.0 / renderer 26.9 / utility×2 / crashpad） |
| WebView2 独占显存 | **~20 MB** |
| 显卡 | RTX 4080 SUPER，16 GB 显存 |

> **换栈的收益上限就是这 210 MB 内存 + 20 MB 显存。**
> 若切回 `local` 后端，Qwen3-ASR 0.6B(bf16)≈1.2 GB / 1.7B≈3.4 GB 才是显存大头，UI 层的账依然无关紧要。

WebView2 的 7 个进程是 Chromium 多进程模型的固有开销（微软官方文档："每个控件会启动多个浏览器引擎进程"），
**不是配置失误**；两个 renderer 分别是胶囊窗口和面板窗口，共享 browser/gpu/utility。

**复现方法**（按 `--user-data-dir` 分组，只统计本项目自己的进程——
本机上还有 `com.ccswitch.desktop`、`GameViewer`、Apex 等其他应用也在用 WebView2，
不分组会数到别人的头上）：

```powershell
# 进程树归属（按 user-data-dir 分组，只统计本项目自己的进程——
# 本机上还有 com.ccswitch.desktop / GameViewer / Apex 等其他应用也在用 WebView2，
# 不分组会数到别人的头上）
Get-CimInstance Win32_Process -Filter "Name='msedgewebview2.exe'" |
  ForEach-Object {
    $cmd = $_.CommandLine
    $p = Get-Process -Id $_.ProcessId -ErrorAction SilentlyContinue
    [pscustomobject]@{
      Udd  = if ($cmd -match '--user-data-dir="?([^"\s]+)') { $matches[1] } else { '(none)' }
      Type = if ($cmd -match '--type=([a-z\-]+)') { $matches[1] } else { 'browser' }
      WS   = if ($p) { $p.WorkingSet64 } else { 0 }
    }
  } | Group-Object Udd | ForEach-Object {
    "{0} : {1} 进程, {2} MB" -f $_.Name, $_.Count,
      [math]::Round((($_.Group | Measure-Object WS -Sum).Sum)/1MB,1)
  }
```

实测输出（本项目那一行）：

```
D:\Dev\Workspace\small-tools\voice-mikon\data\webview\EBWebView : 7 进程, 222.2 MB
```

> ⚠ 坑：`Get-Process` 不能直接放进 `ForEach-Object` 的管道里取 `WorkingSet64`（拿到的是 0），
> 要先赋值到变量再读。
>
> 本项目的 user-data-dir 是 `voice-mikon\data\webview\EBWebView`（**在项目目录内**，不写 `%LOCALAPPDATA%`）。

### 2.3 Avalonia 版为什么被废弃（根因，已定位）

**不是小毛病，是架构选择的必然结果。**

`src/VoiceMikonCSharp.Ui/PillShape.cs`（52 KB）的类注释：

> **为什么自绘**：……用 Grid / Canvas / Measure 去"拟合" CSS 的结果一定是拟合不准
> （浏览器按内容排版，布局引擎按约束排版，两套规则）。所以这里在 `Render` 里按**自己定义的坐标**直接画。

于是 CSS 里 `display:flex; gap:8px` 自动排布的按钮，被翻译成手算坐标：

```csharp
CancelCenterX = PillBorder + PillPadding + (ButtonSize / 2);   // 20
double x = PillBorder + PillPadding + ButtonSize + PillGap;    // 43
double barContentRight = recording ? TimerTextLeft + MeasureTimerWidth() + ...
                                     : LabelTextLeft + MeasureLabelWidth() + ...;
```

**宽度动画期间按钮位置靠"文字有多宽"倒推**，而 CSS 的 flex 按内容实际排布算。
宽度不够时右半截被裁（`overflow:hidden` 的翻译），文字宽度一变按钮就错位。
→ 这就是"按钮叠在一起"和"点击效果差劲"的来源。

**判断原则（写给下一个人的）**：
> 任何"用自绘复刻 CSS flex 布局"的做法，都会重蹈这个覆辙。
> 要么用真布局引擎（Web UI / WPF 的 StackPanel），
> 要么把胶囊改造成**不需要 flex 布局**的形态。

### 2.4 Avalonia 版的窗口层其实是验证通过的

`archive/docs/feasibility.md` 的实测结论：

| 能力 | 结果 |
|---|---|
| 真透明（屏幕像素合成验证） | ✅ 通过（球心像素变了，四角最大差=0） |
| 点击穿透 | ✅ 通过（角外 2px 命中=0，球心命中=本窗口） |
| 不激活 / 置顶 / 拖拽 / 动画 | ✅ 通过 |

**唯一没达标的是内存**：

| | 工作集 |
|---|---|
| 目标 | 20–50 MB |
| Avalonia JIT | 117.0 MB |
| Avalonia NativeAOT | **76.5 MB** |

原文结论："这是**渲染后端**的问题，不是窗口层的问题"（Skia 常驻成本）。

### 2.5 WebView2 版已经在 `csharp` 分支里跑通了

提交 `e5a5457` 的说明：

> 把 UI 层从 Avalonia 自绘搬到 WinForms 壳 + WebView2：视觉完全由 Python master 版那套原始
> CSS/JS 负责（Static/ 下的 capsule.* / panel.* **原样复制，一个数没改**）

blob hash 验证（master vs csharp 的 `Static/`）：

```
capsule.css  deac4a746d65634bf968bcda1362c3f8ae747acc  （同一 blob）
capsule.js   2173391f6645ec79798c819da110a5cc2c936d4e
panel.css    1f374f9c1842cbb9e64c00bc5194991fb6932e78
panel.js     ceea77b48d010a7c69d40b98c1c99c8cbcff57b9
```

→ **CSS 资产在两个分支里是逐字相同的 blob。** "Web UI 路线"不是新方案，它已经存在。

### 2.6 现有 Win32 资产（重写时最值钱的东西）

`src/voice_mikon/win32/api.py`（Python 侧，**框架无关**）已实现：
`set_window_regions`（含圆角矩形）、`enable_layered_window`、`upload_transparent_surface`、
`set_no_activate_tree`、`show_window_no_activate`、`bring_to_top`、`restore_foreground`。

`csharp` 分支 `src/VoiceMikonCSharp.Shell/` 有 **102 个 `DllImport` 声明**，
其中 **9 个文件里有 6 个零 Avalonia 耦合**：

| 文件 | 大小 | Avalonia 引用 | 复用价值 |
|---|---|---|---|
| `NativeMethods.cs` | 53 KB | **0** | ⭐⭐⭐ `SetWindowRgn`/`CombineRgn`/`CreateRoundRectRgn`/DWM/焦点/DPI |
| `TrayIcon.cs` | 24 KB | **0** | ⭐⭐⭐ GDI 画托盘图标 |
| `HitRegion.cs` / `OverlayGeometry.cs` / `HotKeyWindow.cs` / `SystemAnimation.cs` | — | **0** | ⭐⭐ 纯几何 / 热键 |
| `OverlayWindow.cs` / `Theme.cs` / `AppShutdown.cs` | — | 2–4 | ⭐ 需改造 |

`VoiceMikonCSharp.Core` **零 Avalonia 类型**（注释明写"窗口层的类型不许渗进来"）→ 业务层可整体保留。

### 2.7 Avalonia 版的框选能力：其实**是有的**（修正一个常见误解）

`CapsuleWindow.axaml` 里文字条用的是 **`SelectableTextBlock`**（不是普通 `TextBlock`）：

```xml
<!-- 文字条是**Avalonia 文本引擎**（SelectableTextBlock）—— 框选、复制
     都走原生实现，不自己画。 -->
<SelectableTextBlock Name="TextBody" ... />
```

所以**"Avalonia 缺框选复制"是不准确的** —— 它有原生框选。
废弃 Avalonia 的真实原因是 §2.3 的**按钮布局 / 交互手感**，
不是控件能力缺失。

> 这条要写清楚，否则下一个人可能误以为"Avalonia 是因为缺框选才被弃"，
> 从而在选型时错误地把"框选"当成 Web UI 的独有价值 —— 其实 Web UI 也有（CSS `user-select: text`）。

### 2.8 托盘和热键与 UI 栈无关

- `csharp`：`Shell/TrayIcon.cs`（GDI 画图标）、`Shell/HotKeyWindow.cs`（`RegisterHotKey`）。
- `master`：`host/tray.py`（pystray）、`win32/hotkey.py`（ctypes `RegisterHotKey`）。

**两边都是纯 Win32 / 纯托管实现，换 UI 层时完全不用碰。**

---

## 3. 已在本机实测通过的实验（可复现）

### 3.1 WPF 透明窗口 + 原生框选（本机 `dotnet` 实跑，net8.0-windows + UseWPF）

```
HWND              = 0x3631F40
TextBox.Text     = 识别文字 hello
SelectedText     = '识别'          ← 原生框选
SelStart/Len     = 0/2
AllowsTransparency= True
Topmost          = True
ShowActivated    = False
GWL_EXSTYLE      = 0xC0108  (WS_EX_LAYERED 已挂)
```

结论：
- `AllowsTransparency=True` → 底层 `UpdateLayeredWindow`，**逐像素 alpha**，
  **alpha=0 的像素由 OS 自动穿透**（微软官方文档）。
  → **可以把 `SetWindowRgn` 命中区裁剪整个删掉**，也不用每帧重设 region。
- `TextBox` 的选区 / `Ctrl+C` / 右键菜单 / IME 全是**系统原生行为**。
- 命中判定由渲染结果的 alpha 决定 → **"为了命中区不错位而禁用 transform"的限制不复存在**，
  可以放心用 `RenderTransform` 做形变动画。

### 3.2 pythonnet + WinForms 原生控件（本机 venv 实跑）

```
pythonnet 3.2.1 / pywebview 6.2.1
System.Environment.Version = 4.0.30319.42000   ← .NET Framework 4.x
RichTextBox OK, Text= 测试文字 hello
SelectedText= 测试                              ← 原生框选
RichTextBox 作为子控件挂载 OK, IsHandleCreated=True
```

→ **pythonnet 已经装好**（pywebview 的 winforms 后端本来就依赖它），
**零新增依赖**就能拿到原生框选控件。

### 3.3 WPF 在 pythonnet 里加载失败（记录，避免后人重踩）

- `clr.AddReference("PresentationFramework")` 失败；
  改用绝对路径从 `Microsoft.WindowsDesktop.App\8.0.34\` 加载 → **程序集加载成功**；
  但随后 `Window()` 抛 `调用线程必须为 STA`（Python 线程无法设 STA）。
- → **WPF 只能走独立 C# 进程**，不能在 pythonnet 里用。
  （WinForms 走 .NET Framework 4.x，GAC 里有，可正常用。）

---

## 4. 下一步该做什么

### 4.1 第一步：删 Avalonia 残留 ✅ 已完成（2026-12-02）

删掉的项目（`git rm`，可从历史恢复）：

```
src/VoiceMikonCSharp.Ui/            ← Avalonia 自绘（18 文件）
src/demos/Capsule.Demo/            ← Avalonia demo
tests/VoiceMikonCSharp.Ui.Tests/    ← Avalonia headless 测试
src/VoiceMikonCSharp.Shell/OverlayWindow.cs   ← Avalonia 窗口封装（0 处引用）
src/VoiceMikonCSharp.Shell/Theme.cs           ← OverlayTheme（Avalonia 刷子动画，0 处引用）
src/VoiceMikonCSharp.Shell/AppShutdown.cs     ← Avalonia 退出路径（0 处引用）
```

**`Shell` 里的 Avalonia 包引用也摘掉了**（`Avalonia` / `Avalonia.Desktop` / `Avalonia.Themes.Fluent`）。
它们是 UI 层换 WebView2 之后的遗留 —— 留着会让发布产物白带 **~6 MB** 的
Avalonia / SkiaSharp DLL（实测发布体积 40.7 MB → **17.5 MB**）。

**测试层的重建**（原 `Ui.Tests` 的 35 条断言**全是几何类**，没有 §4.1 原以为的
"12 条 mode → 视觉状态断言" —— mode 断言其实在 `Core.Tests/PanelPresenterTests.cs`，
25 处，那部分本来就不在删除范围）：

| 原断言 | 处置 | 去处 |
|---|---|---|
| `PlacementTests`（19） | **平移**（`Placement` 是纯计算，两版逐字相同） | `WebView.Tests/PlacementTests.cs` |
| `PanelGeometryTests`（6） | **平移 + 改造**（语义从"绝对逻辑坐标"改成"工作区偏移"） | `WebView.Tests/PanelGeometryTests.cs` |
| `HitRegionTests`（4） | **作废**（测的是 Avalonia 的 `HitRegionBuilder`；WebView2 版的命中区由前端 `getBoundingClientRect()` 上报） | 换成 `RegionGeometryTests`（12 条） |
| `DragGeometryTests`（6） | **部分作废**（增量位移换算没了，前端发的是绝对位置） | 换成 `DragSessionTests`（8 条，只留"点 vs 拖"这条共有语义） |
| `TokenCheck` | **重建**（去掉 Avalonia palette 对照，改成校验 CSS 三处 token 块自洽） | `TokenCheck/Program.cs` |

新测试项目：`tests/VoiceMikonCSharp.WebView.Tests`（61 条断言，`net10.0-windows`——
**TFM 必须跟被测的 WebView 项目一致**，否则 NU1201）。

### 4.2 第二步：实测 csharp + WebView2 的运行指标 ✅ 已完成（2026-12-02）

同机同口径对比（master 那个实例从 11/24 就在跑，WebView2 部分 217 MB 与 §2.2 记的 ~210 MB 吻合，
说明基线可靠；master 主进程的 1420 MB 私有内存含 8 天累积，不宜直接对比）：

| 指标 | master（Python） | csharp（C#） | 说明 |
|---|---|---|---|
| 进程数 | 8（1 + 7 WebView2） | **7**（1 + 6 WebView2） | csharp 少一个 renderer |
| 工作集 WS | 375.1 MB | **372.1 MB** | 基本持平 |
| └ 其中 WebView2 | 217.1 MB | 308.5 MB | **csharp 的 WebView2 反而更大** |
| 私有内存 | 1420.0 MB | **167.6 MB** | csharp 大幅领先 |
| └ 主进程 | 1173.1 MB（8 天累积） | **15.3 MB** | |
| 独占显存 | 20.8 MB | **15.9 MB** | |
| 启动到空闲 | — | 158 ms | `WaitForInputIdle` |
| 胶囊观感 | — | ✅ 球真透明、无黑边、按钮位置正确 | PrintWindow 抓图 |

**结论：换栈省内存这件事不成立。** WebView2 的开销是 Chromium 多进程模型的固有成本
（两个版本都一样），UI 层已经换成 WebView2 了，这笔账躲不掉。
真正省下来的是**主进程**（15.3 MB vs 1173 MB，但后者含 8 天累积，不能全算功劳）。
→ **D4（为内存换栈）失去依据，维持 WebView2 不动。**

### 4.3 第三步：逐项核对 master 的功能是否已同步 ⏳ 未做

**不能用 `git log csharp..master`**（无共同祖先，会列出 master 全部历史）。
要逐项核对 —— 已确认 `Config.cs` 的字段与 master 的 `config.json` **完全一致**
（`restore_clipboard`、`ui_mode` 四档等），说明 schema 已同步。

> ⚠ 本轮给 `Config` 加了一个**新字段** `panel_monitor`（见 §4.5 之三）——
> 这是 C# 版独有的（master 的面板位置记忆没记显示器），所以**两边 config.json 的
> schema 现在不完全一致**了：master 读不懂 `panel_monitor`（按未知键忽略），
> C# 版读不懂 master 写的**绝对坐标**格式（见 §4.5 之三的取舍）。

仍需人工核对的是**行为**层面的差异，重点看 master 这几条：
`等键提示`（多层文案 + 实时提示松开修饰键）、`注入改等松键策略`、
`识别完成瞬间即用最终文本更新预览位`、`面板推送走 snake_case + 就绪时补推全量`。

### 4.4 第四步（可选）：解决框选复制的最后一块

当前 master 的框选靠 `host/webview_tweaks.py`：
文字条被按下 → `restore_foreground(hwnd)` + `focus_webview(window)`，
把键盘焦点送进 WebView2。**这个解法已经在 `csharp` 的 WebView2 版里有对应实现**
（`CapsuleWindow` 的焦点守卫）。

待验证：csharp 版的焦点守卫是否覆盖了"选文本期间不切回"这一条
（master 的注释提到 `PointerReleased` 之前不切回不激活）。

若验证不过，备选：**在 WebView2 窗口上叠一个 WinForms `RichTextBox` 子窗口**
承载识别文字（§3.2 已验证可行，零新增依赖），
或改用 WPF 独立进程承载文字条（§3.1 已验证）。

### 4.5 本轮（2026-12-02）真机验证才发现的三个缺陷

这三个都是**读代码看不出来、只有真机才会暴露**的问题。写给下一个人的重点：

#### 一、鼠标完全穿透：分层窗口没有 surface

**症状**：胶囊画得好好的，但**鼠标点不到、拖不动**，只能靠热键操作。

**根因**：Windows 对 layered 窗口是**逐像素**看 surface 的 alpha 决定命中的。
挂了 `WS_EX_LAYERED` 但**不传 surface** → surface 处处 alpha=0 →
系统认为整窗都透明 → 连 WebView2 画出来的那颗球也一起算成透明。

master 的 `win32/api.py` 里 `upload_transparent_surface` 早就处理了这事，
C# 版只抄了"挂 `WS_EX_LAYERED`"，**漏了传 surface**。

**修法**（`Shell/LayeredSurface.cs`，新增）：
上传一张整窗 alpha=1（1/255）的黑色 surface。命中上整窗都算"本窗口"
（形状交给 `SetWindowRgn` 表达），视觉上 1/255 的黑几乎看不出来。

**两个坑**（都踩过）：

1. ⚠ **`BLENDFUNCTION` 四个参数的位置不能搞反**。
   正确是 `BLENDFUNCTION(AC_SRC_OVER, 0, 255, AC_SRC_ALPHA)`；
   把 `AlphaFormat` 写成 255（非法值）→ 系统**忽略源位图的 alpha 通道** →
   整张 surface 被当成完全不透明 → **窗口变成一块纯黑**（用户原话："黑黢黢的，
   多出来一个黑色边框"）。这个 bug 让第一次修复看起来"更糟"。
2. ⚠ **上传时机**：必须在**显示之前**传（照 master 的 `_show()`）。
   传早了（WebView2 还没画）→ surface 是纯黑铺满，合成层没被正确裁剪 → 黑边。
   所以调用点放在 `ShowCapsule()` / `ShowOrb()` / 首次区域上报三处，**不在建窗时**。

**验证方式**（别只靠肉眼）：用 `WindowFromPoint` 扫一遍窗口区域，
看每个点命中的是不是本进程 —— 命中图应该正好是"球 + 胶囊"两块形状，其余穿透。

#### 二、托盘图标的两个交互 bug（悬停弹菜单 / 菜单不消失）

**症状一**：鼠标**碰到**托盘图标就弹菜单（应该右键才弹）。

**根因**：`uCallbackMessage` 被设成了 `WM_RBUTTONUP`（0x0205）。
Shell 把托盘区域的**各种**鼠标交互（移动 / 按下 / 抬起 / 双击）都用这个 ID 发过来，
**具体事件放在 lParam 里**。于是悬停（lParam = `WM_MOUSEMOVE`）也命中了那个 case，
而 case 里是**无条件** `ShowContextMenu()`。

顺带发现：`case WM_LBUTTONDBLCLK` **永远走不到**（Shell 发的是 `uCallbackMessage`）→ 双击默认动作也是坏的。

**修法**：自定义 callback message（`WM_APP + 4`）+ 按 lParam 分发：

| lParam 里的事件 | 动作 |
|---|---|
| `WM_RBUTTONUP` / `WM_CONTEXTMENU` | 弹菜单 |
| `WM_LBUTTONUP` / `WM_LBUTTONDBLCLK` | 默认项（开始 / 停止录音） |
| `WM_MOUSEMOVE`（悬停）等 | **什么都不做** |

**症状二**：菜单弹出后**失去焦点也不消失**，一直挂在屏幕上。

**根因**：Win32 的规矩是 **`TrackPopupMenu` 弹出的菜单，只有在调用它的窗口当时是前台窗口时，
用户点别处才会自动关掉它**。托盘窗口是后台的、从来不是前台 → Windows 没理由关菜单。

**修法**（两步，缺一不可）：
1. 弹之前 `SetForegroundWindow`（后台线程直接调会被「前台锁」拒绝 → 先 `AttachThreadInput`
   挂上前台线程的输入队列，**成对解绑**）
2. 弹之后 `PostMessage(WM_NULL)` 解掉菜单持有的前台锁（否则下次弹不动）

> **权威依据**：Python 版用的 pystray 就是这么做的 —— 它的源码注释原话：
> `# TrackPopupMenuEx does not behave unless our systray window is the foreground window`
> （见 `.venv\Lib\site-packages\pystray\_win32.py`，里面还有 `uCallbackMessage=WM_NOTIFY`
> + 按 lParam 分发的完整实现。）
>
> ⚠ **"用库"不等于"不踩坑"**：pystray 这个库**本身就是手写 Win32**。
> 这两个 bug 是 **Win32 API 层面的用法问题**，不是"少了某个库"。
> 换库只是换成"踩过坑的库不踩"。
>
> **C# 生态里确实有成熟的托盘库**（查过 NuGet，2026-12-02）：
> `H.NotifyIcon`（216 万下载）、`PeanutButter.TrayIcon`（101 万）、`TrayIcon`(nullsoftware，4.4 万)、
> `NativeTray`、`citelao.SystrayIcon`（纯 Win32 + 原生菜单 + AOT 兼容）、
> `SimpleTrayIcon`、`DotTray` —— 还有 WinForms 内置的 `NotifyIcon`。
>
> **为什么还是自己写**（⚠ **托盘菜单的外观不在一致性要求里** —— 用户明确说过
> 托盘菜单想长什么样都可以，所以"外观"**不是**理由）：
> 换库**省不掉最麻烦的那部分** —— 库管的是"把一个 HICON 放进托盘 + 弹菜单"，
> 但**不管这个图标怎么画**。而本项目的托盘图标是**按状态现画**的
> （GDI 画麦克风，idle 灰 / recording 红 / processing 黄），
> 这 300 行换任何库都省不掉，而且已经跟 Python 版逐像素对齐（IoU 0.968）。
> 换来的代价：Shell 层要引入 UI 框架依赖（刚删掉 Avalonia），
> 托盘线程要改跑框架的消息循环。而菜单那部分**已经修好了**。
> 详细的库清单与逐个评估见 `Shell/TrayIcon.cs` 的类注释。


#### 三、exe 图标缺失（桌面快捷方式改不了图标）

**症状**：桌面快捷方式的「更改图标」报"该文件不包含图标"。

**根因**：**.NET 生成的托管 exe 默认不带图标资源** —— 图标只在程序集清单里，
不在 PE 资源段。要嵌进去得用 `<ApplicationIcon>`。

**修法**（`src/VoiceMikonCSharp.App/Resources/app.ico`）：
图标取自 master 的 `src/voice_mikon/host/static/app.ico`
（Rust launcher 用的是同一个文件，见 `master:launcher/build.rs`）——
两个版本同产品同图标。csproj 里：

```xml
<ApplicationIcon>Resources\app.ico</ApplicationIcon>
```

⚠ **`.ico` 不能靠 `CopyToOutputDirectory` / `CopyToPublishDirectory` 复制**：
SDK 把 `.ico` 特殊处理了，声明成 `None` 或 `Content` 都不走。
要用**显式的 Copy 目标**（跟 `CopyCompanionQrScanner` 一个路子，见 App.csproj 的 `CopyAppIcon`）。

> 顺带一提：想把二进制文件从 git 里取出来时，**别用 `git show ... > file`** ——
> PowerShell 会把二进制当文本处理，文件直接损坏（实测写出来 0 字节）。
> 用 `git cat-file blob` 配 `Process` 的**原始字节流**重定向。

#### 四、托盘图标认不出是麦克风

**症状**：托盘图标只有"麦克风头 + 一根竖线"，U 形支架的弧**完全没画出来**。

**根因**：GDI 的 `PolyBezier` 把点数组当成若干条**互相独立**的三次曲线，
**不连接相邻段**。传 8 个点 = 2 条独立曲线，接缝处不补线 →
实测整条弧**一像素都没画出来**（非零像素数 = 0）。

**修法**：拆成**两次 4 点调用**（接缝落在弧的最底点，两段各自收口）。
另外 PIL 的 `rounded_rectangle` 是**闭区间**、GDI 的 `RoundRect` 是**排他边界**，
头的宽高各差一列 —— 用 `CreateRoundRectRgn` + `FillRgn`（只填不描）解决。

最终与 Python 版逐像素对比 **IoU = 0.968**（剩余差异是抗锯齿边缘，
16×16 托盘尺寸下看不出来）。

#### 五、面板位置记不住 / 每次打开都跑偏

**症状**：设置面板的位置"没保存" —— 每次打开都在别的地方。

**根因**（三个叠加）：

1. **`GeometryProvider` 是构造之后才赋值的** → 构造函数里读它永远是空串 →
   位置记忆整个失效。**修法：改成构造参数传进去。**
2. **关窗时不保存** —— 用户拖完直接点关闭，`DragSession` 的"松手才保存"不会触发。
   **修法：加 `OnFormClosing` 里存一次**（照 master 的 `hide()`）。
3. **存的是绝对逻辑坐标** —— 本机两块屏缩放不同（主屏 175% / 副屏 150%），
   同一个绝对坐标换块屏就跑到别处去了。
   **修法：改成与悬浮球同构 —— 存「相对那块屏工作区的偏移 + 显示器设备名」**
   （`panel_geometry` + 新增 `panel_monitor`）。

   > ⚠ **取舍**：这让 C# 版的 `panel_geometry` 语义与 master 不同
   > （master = 绝对逻辑坐标）。master 读 C# 版写的偏移会位置错，
   > C# 版读 master 写的绝对坐标会位置错。
   > **这是有意的**：绝对坐标在多缩放屏上本来就没意义，
   > master 那套是 bug，不该继续兼容。（C# 版是主线，master 保持不动。）

**还修了"打开时闪一下再瞬移"**：摆位原来在"前端就绪"回调里，
那时窗口**已经显示**了（WinForms 默认位置在屏幕中间）→ 先闪后瞬移。
**修法：构造函数里建完句柄就摆位**（窗口还没 Show，看不见）。

> ⚠ **DPI 探针的坑**：写探针程序查显示器缩放时，如果探针进程**没声明
> DPI awareness**，它拿到的缩放是 1.00（虚拟化坐标），
> 而真实 App（per-monitor-v2）里 `GetDpiForMonitor` **工作正常**（1.75 / 1.50）。
> 我一度以为 Core 层的 `Monitors` 坏了 —— 其实是探针环境不对。
> **别拿没声明 DPI awareness 的探针去判断 App 里的 DPI 行为。**

---

## 5. 为什么 WPF 不作为整体 UI 栈（重要，别推翻这条）

WPF 的能力在 §3.1 已实测确认。但**用它重写胶囊会重蹈 Avalonia 的覆辙**：

| | Web UI（CSS） | WPF |
|---|---|---|
| 胶囊按钮布局 | ✅ `display:flex` **浏览器原生排布** | ❌ 要用 `Grid`/`StackPanel` 重新设计，放弃 `fit-content`/`margin:0 auto` 等写法 |
| 形变动画 | ✅ CSS `max-width` + `border-radius` 过渡（已打磨） | ⚠️ `Storyboard` 驱动 `Width`，但布局要重新设计 |
| 框选复制 | ✅ CSS `user-select: text`（浏览器原生） | ✅ `TextBox`（更原生） |
| 透明穿透 | ⚠️ 踩过黑边坑（`c83d9ea`） | ✅ `AllowsTransparency` alpha 自动穿透 |

> **判断依据**：Avalonia 失败在"用自绘复刻 flex"。
> WPF 虽然有真布局引擎，但要复刻 CSS 胶囊就必须重新设计布局 —— 那不是"迁移"，是"重做"，
> 而 CSS 那套是已经打磨好的资产。
> **除非确认"内存不可接受"（§4.2 的数据），否则不要动胶囊。**

### WPF 真正值得用的地方

1. **只要框选复制** → 局部方案：文字条用 WPF/原生控件，胶囊继续 CSS。
2. **如果 §4.2 实测内存不可接受** → 考虑 **胶囊用 WebView2 + 文字条/面板用 WPF** 的混合，
   或者整体换 WPF 并接受重做布局的代价。

---

## 6. 已知的坑（别再踩一遍）

1. **（2026-12-04 删除）** 原条目"`WS_EX_LAYERED` + 色键 = 黑边"把"整窗拍平"
   归给了 `UpdateLayeredWindow` **API 本身** —— 实测不成立：手动调它传一张自带 alpha 的
   32 位 DIB（`Shell/LayeredSurface.Upload`，`ULW_ALPHA`）**不会**拍平，WebView2 的
   DirectComposition 内容仍叠加在 surface 之上（屏幕像素统计：窗口区平均 RGB
   236/238/239，周边 238–245，近黑仅 0.7%）。拍平的是 WinForms **色键路径**的
   GDI 抓屏（抓到的画面没有 alpha 通道）。
   现行结论见 `AGENTS.md`「WebView2 层的坑」与 `WebViewForm.EnsureTransparentSurface`。
2. **`FormBorderStyle=None` 实测仍带 `WS_CAPTION`**（`WebViewForm` 注释）：
   24×64 的非客户区会让视口尺寸与裁形坐标全偏。
3. **pywebview 的 workaround 不要搬**：Python 版里"因为 pywebview / WebView2 限制才这么做"的，
   在新栈下用**最直接的方式**达成同样目的（`csharp` 分支 AGENTS.md 原则 3）。
4. **窗口尺寸固定不参与视觉**：窗口只负责"往哪摆"和"裁哪块"，内容自己在里面排。
   球固定待在窗口底边居中；高度一变（文字条出现/变长）球就会在屏幕上跑位。
5. **`WS_EX_NOACTIVATE` 的窗口收不到键盘事件** → 不临时放开激活就复制不了文本；
   放开又不立刻关回去，就会把用户正在打的字抢走。
6. **layered 窗口不传 surface = 鼠标完全穿透**（本轮踩到）：
   见 §4.5 之一。`WS_EX_LAYERED` 只是"允许"逐像素 alpha，
   真正决定命中的是 surface 的 alpha —— 不传就等于整窗透明。
7. **`BLENDFUNCTION` 的 `AlphaFormat` 写错 = 整窗纯黑**（本轮踩到）：
   见 §4.5 之一。必须是 `AC_SRC_ALPHA`（1），写成 255 会让系统忽略 alpha 通道。
8. **`PolyBezier` 不连接相邻曲线段**（本轮踩到）：
   见 §4.5 之二。一次 8 点 = 2 条独立曲线，接缝不补线 → 弧整条画不出来。
   要画连续的弧就分多次 4 点调用。

---

## 7. 相关文件索引

| 想知道 | 看哪 |
|---|---|
| **本轮修掉的三个真机缺陷（鼠标穿透 / 托盘图标 / 面板位置）** | **§4.5** |
| 运行指标实测（同机对比） | §4.2 |
| Avalonia 窗口层怎么做的（含自绘根因） | `archive/docs/feasibility.md`、`archive/tasks/k4a-ui.md`、`archive/tasks/k4b-shell.md` |
| presenter 契约（UI 层的权威接口） | `docs/core-api.md` |
| C# 各阶段过程记录（冻结，**别当依据**） | `archive/tasks/k1-core-audio.md` … `archive/tasks/k7-qr-scanner.md` |
| 当前实现为什么这么定 | `docs/decisions.md` |
| 本仓库规矩（四条原则 + 业务规矩） | `AGENTS.md` |
| Python master 版的 UI 契约 | `../voice-mikon/AGENTS.md`（另一个分支） |
| WebView2 桥接契约 | `src/VoiceMikonCSharp.WebView/Static/bridge.js` |
| 命中区换算（纯计算，可测） | `src/VoiceMikonCSharp.WebView/RegionGeometry.cs` |
| 分层窗口 surface（鼠标能点的关键） | `src/VoiceMikonCSharp.Shell/LayeredSurface.cs` |
| 本地推理子进程协议 | `python/asr_server/README.md` |

---

## 8. 一句话交接（2026-12-02 更新）

> **`csharp` 分支现在是主线，桌面快捷方式已指向它**
> （`runtime\csharp\VoiceMikon.exe`，发布产物 17.5 MB）。
> UI 层是 **WebView2 + 原始 CSS**，Avalonia 全部删除（含 `Shell` 里的包引用）。
> 五层 Core / Audio / Engines / Shell / WebView 都可用，
> **195 条测试全绿**（2 条跳过）。
>
> **别再动 UI 栈**：实测证明换栈省不下内存（§4.2）——
> WebView2 的开销是 Chromium 的固有成本，两个版本一样躲不掉。
>
> 接手先看 **§4.5**（三个只有真机才暴露的坑），
> 再看 §4.3（master 功能逐项核对，**还没做**）。
