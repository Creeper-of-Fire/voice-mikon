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
| D2 | **UI 层继续用 WebView2 + 现有 CSS**，不重写胶囊 | ⏳ 待执行 |
| D3 | **Avalonia 残留整体删除**（`VoiceMikonCSharp.Ui` + demo + 其测试） | ⏳ 待执行 |
| D4 | WPF **不作为整体 UI 栈**引入；仅在需要原生框选复制时作局部选项 | ⏳ 待定（见 §5） |
| D5 | 托盘 / 热键 / 命中区 / 透明 / DPI 等 Win32 能力**复用现有 `Shell` 层** | ⏳ 待执行 |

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

### 4.1 第一步：删 Avalonia 残留（低风险，先做）

以下项目**已不被 `App` 引用**（`App.csproj` 只引用 `WebView`），可安全删除：

```
src/VoiceMikonCSharp.Ui/            ← Avalonia 自绘（18 文件，PillShape 52KB + CapsuleWindow.axaml.cs 64KB）
src/demos/Capsule.Demo/            ← Avalonia demo
tests/VoiceMikonCSharp.Ui.Tests/    ← Avalonia headless 测试
```

同时从 `VoiceMikonCSharp.sln` 移除这三个项目。

⚠ **注意**：`VoiceMikonCSharp.Ui.Tests` 里有 12 条 mode → 视觉状态断言，
`VoiceMikonCSharp.TokenCheck` 检查 `capsule.css` 色值与 palette 是否一致。
删 Avalonia 时要判断这两块能力是否需要在 WebView 版重建（**倾向重建**：
`TokenCheck` 校验的是 CSS 与调色板的一致性，这条护栏对 CSS 路线依然有价值）。

### 4.2 第二步：实测 csharp + WebView2 的运行指标（决策地基）

**在动 UI 之前必须先拿到这些数**，因为它们决定"要不要为了内存换栈"：

- [ ] 常驻内存（总工作集 + 私有内存），与 master 的 322.7 MB 对比
- [ ] 启动时间
- [ ] 进程数（是否还是 7 个 WebView2 + C# 主进程）
- [ ] 独占显存
- [ ] 胶囊实际观感（形状过渡、按钮位置、波形滚动）

跑法（**必须进项目目录**，`global.json` 的 MTP opt-in 在项目目录才生效）：

```powershell
cd src\VoiceMikonCSharp.App
dotnet run
```

### 4.3 第三步：逐项核对 master 的功能是否已同步

**不能用 `git log csharp..master`**（无共同祖先，会列出 master 全部历史）。
要逐项核对 —— 已确认 `Config.cs` 的字段与 master 的 `config.json` **完全一致**
（含 `restore_clipboard`、`ui_mode` 四档），说明 schema 已同步。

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

1. **`WS_EX_LAYERED` + 色键 = 黑边**（`c83d9ea` 提交）：
   `TransparencyKey` 走 WinForms 的 `UpdateLayeredWindow`，整窗被拍平成无 alpha 位图，
   Chromium 合成层边缘的半透明像素被压成纯黑 → 文字条四边长黑描边。
   修法：**保持 `WS_EX_LAYERED` 但不设任何分层属性**（不设 `TransparencyKey`、
   不调 `SetLayeredWindowAttributes`），让 WebView2 保留自己的逐像素 alpha。
   ⚠ 去掉 `WS_EX_LAYERED` 也不行 —— 父窗口会用 `BackColor` 填满客户区，合成层边缘会出洋红条带。
2. **`FormBorderStyle=None` 实测仍带 `WS_CAPTION`**（`WebViewForm` 注释）：
   24×64 的非客户区会让视口尺寸与裁形坐标全偏。
3. **pywebview 的 workaround 不要搬**：Python 版里"因为 pywebview / WebView2 限制才这么做"的，
   在新栈下用**最直接的方式**达成同样目的（`csharp` 分支 AGENTS.md 原则 3）。
4. **窗口尺寸固定不参与视觉**：窗口只负责"往哪摆"和"裁哪块"，内容自己在里面排。
   球固定待在窗口底边居中；高度一变（文字条出现/变长）球就会在屏幕上跑位。
5. **`WS_EX_NOACTIVATE` 的窗口收不到键盘事件** → 不临时放开激活就复制不了文本；
   放开又不立刻关回去，就会把用户正在打的字抢走。

---

## 7. 相关文件索引

| 想知道 | 看哪 |
|---|---|
| Avalonia 窗口层怎么做的（含自绘根因） | `archive/docs/feasibility.md`、`docs/k4a-ui.md`、`docs/k4b-shell.md` |
| presenter 契约（UI 层的权威接口） | `docs/core-api.md` |
| C# 各阶段过程记录 | `docs/k1-core-audio.md` … `docs/k7-qr-scanner.md` |
| 本仓库规矩（四条原则 + 业务规矩） | `AGENTS.md` |
| Python master 版的 UI 契约 | `../voice-mikon/AGENTS.md`（另一个分支） |
| WebView2 桥接契约 | `src/VoiceMikonCSharp.WebView/Static/bridge.js` |
| 本地推理子进程协议 | `python/asr_server/README.md` |

---

## 8. 一句话交接

> `csharp` 分支的 **Core / Audio / Engines / Shell / WebView 五层已经完整可用**，
> **`Ui`（Avalonia 自绘）是唯一该删的部分**。
> 胶囊的 CSS 是资产，别重写；先测 §4.2 的运行指标，再决定要不要动栈。
