# voice-mikon（master = C# 版）

Windows 全局语音输入：按热键说话 → 文字注入光标处。本分支是 **C# / .NET 10 / WebView2** 实现；
`python` 分支是上一代 Python 实现（视觉 / 配置 / 行为口径的参照）；`asr-base` 是两条线的共同祖先。

功能已经做完了。本文件是**这个仓库的规矩** —— 每轮 AI 开工前先读它。
要改 UI 先看 [`docs/core-api.md`](docs/core-api.md)（presenter 契约）；
想知道某个设计当初为什么这么定，看 [`docs/decisions.md`](docs/decisions.md)（决策台账）。

portable 约定（运行时数据只进项目内的 `data/`）见上级目录 `../AGENTS.md`。

## 四条原则

1. **架构保留**：UI 只认 presenter 的快照 / display mode，不碰 controller；
   Win32 P/Invoke 只进 `Shell/NativeMethods.cs`；本地推理走 Python 子进程。
   （为什么：这些边界都是踩坑踩出来的，破坏它们要付的代价比重写还大。
   详见下面的「架构约束」。）
2. **视觉照搬**：UI 的尺寸 / 色值 / 动画参数来自
   `voice-mikon/src/voice_mikon/host/static/capsule.css` 与 `panel.css`，
   **一个数不改**。
   （为什么：那些 CSS 里每个值旁边都注着"为什么"，是用户天天在用的界面；
   自己另定一套就是凭感觉改用户的东西。拿不准的值去查 CSS，不是凭感觉写。）
3. **pywebview 的 workaround 不搬**：Python 版里"因为 pywebview / WebView2 限制才这么做"的，
   在 WinForms 壳 + WebView2 下用**最直接的方式**达成同样的目的。
   （为什么：那些 workaround 是为 pywebview 的 `start()` 生命周期服务的，搬过来只会变成没用的复杂度。）
4. **不碰桌面**：测试不注入输入 / 不抢焦点 / 不写剪贴板 / 不注册热键 / 不弹窗 /
   不占麦克风。**只为有对错规范的逻辑写测试，不用测试锚定行为。**
   （为什么：用户是唯一用户，天天在用 —— 真实使用就是端到端验证。）

## 业务规矩

这些是从 `voice-mikon/AGENTS.md` 搬过来的**仍然适用**的部分 —— 每条都是用户拍板的。

- **识别前不加本地预判**：录到的音频**整段**丢给模型，不做静音门、时长门、
  音量门这类本地阈值判定 —— 该不该听、听成什么，由模型说。用户识别错了
  自己会删，不需要程序替他决定"这段算不算说话"。
  (踩过的坑:曾用"整段平均 RMS < silence_rms"判静音报「没有检测到声音」,
  静音占比越高越容易被误杀 —— 说得越久反而越容易中招;同一处还有
  "录音太短"那道门。两道门都已删除,别再加回来。)
- **预览层的 VAD（`VoiceMikonCSharp.Engines/Vad/`）只用于断句**，不是判定用 ——
  它只影响实时预览的出字节奏，最终结果永远来自整段识别。它可以留着调。
- **剪贴板写入必须带 owner**（`Core/Interop/ClipboardService.cs`）：
  `OpenClipboard(NULL)` 写入的话，第三方剪贴板管理器(Ditto 一类)查不到
  来源，只能把识别文本标注成"用户正聚焦的那个应用" —— 带上我们自己的
  owner 窗口，来源标注才归位。别改回 `OpenClipboard(NULL)`。
  **owner 窗口必须在主线程创建**：它属于创建它的线程，线程退出窗口就没了，
  而 Windows 在 owner 窗口销毁时**连带清空剪贴板** —— 建在别的线程上会让
  "识别结果留在剪贴板"这个兜底直接失效，还会让后续 `OpenClipboard(死句柄)`
  全线失败。进程退出前要 `ReleaseOwnership()`（把所有权转给 NULL，内容留住）。
  C# 没有 `main_thread` 概念，但**规矩本身必须保留**：`ClipboardService`
  构造时记录 owner 线程，`EnsureOwnerWindow()` 只在 owner 线程建窗口，
  别的线程只复用（拿不到就返回 0 → 降级为无 owner，功能不受影响）。
  **"归还原内容"是有开关的**（面板「归还」/ `config.restore_clipboard`）：
  关掉后识别文本一直留在剪贴板里，而且**不再有还原那一次写入** —— 那次写入
  带着我们的 owner 窗口，剪贴板管理器会把"原内容"这条记录的来源标成我们，
  原本的来源(chrome/word…)就被冲掉了。
- **退出先停推送、再注销热键**：完整顺序见 [`docs/core-api.md`](docs/core-api.md) §1。
  先停"往界面推东西"（推给一个没人看的界面没有意义），再注销热键（全局资源！
  占着不放，"退出后马上重启"会注册失败）。
- **不静默回落**：本地权重缺失就明确报错指路（下载命令或切网络后端），
  不偷偷换后端。未知配置键 → warning + 忽略，不崩；已知键类型对不上 →
  warning + 用默认值顶上。退役的后端名 → 回退 + **一条** warning。
- **API key 不进 config**：`MINIMAX_API_KEY` 环境变量优先，`data/.env` 兜底；
  绝不进 `config.json`、绝不进日志（只报长度）。
- **portable 数据在项目内的 `data/`**：配置、日志、录音留存全在 `data/`
  （`Utils/Paths.cs` 的 `Paths.DataDir`）。不要写 `%APPDATA%` /
  `%LOCALAPPDATA%` / 注册表 —— 那些地方删项目删不掉，`git status` 也看不见，
  状态跟代码脱节就复现不了。
  （可用的覆盖环境变量：`VOICE_MIKON_HOME` / `VOICE_MIKON_CONFIG` /
  `VOICE_MIKON_LOG`。）
- **词表以用户在 `data/hotwords.txt` 的编辑为准**，自动打分只是排序建议 ——
  这个分工是用户明确认可的，别改回"自动筛选"。
  词表形态还在演化（用户对多词表等有想法但需求未定），
  动手前先问用户，不要预设方案。
- **注入落点 = 识别完成时的前台窗口**：文字贴到**识别完成那一刻用户看着的窗口**，
  不是"开始录音时"那个窗口 —— 说一两分钟、中途干别的事，用户早就忘了开始时在哪个窗口，
  结束那一刻看着的才是意图所在。
  焦点保护保护的是"取前台 → 粘贴落地"这几百毫秒（这段里焦点又变了就还回去），
  **不是**识别那 1 秒 —— 识别期间切过去的窗口**会**成为落点。
  （这跟"点悬浮球那一下别抢焦点"是两件事：那条规矩在 UI 层，见 `UiBinder` 的 `GiveBackFocus`。）

## WebView2 层的坑（都踩过，别重踩）

> Avalonia 时代的坑（`Transition.Property` 返回 null、自定义类不能叫 `Theme`、
> `Avalonia.Rect` 的语义、`Thickness` 的顺序…）已随 `VoiceMikonCSharp.Ui` 一起删掉，
> 历史记录在 `archive/docs/feasibility.md`。**下面这些是现在还生效的。**

- **layered 窗口不传 surface = 鼠标完全穿透**：
  Windows 对 layered 窗口是**逐像素**看 surface 的 alpha 决定命中的。
  只挂 `WS_EX_LAYERED` 而不传 surface → surface 处处 alpha=0 → 系统认为整窗透明 →
  连 WebView2 画出来的球也一起算成透明 → **点不到、拖不动**（只剩热键能用）。
  修法见 `Shell/LayeredSurface.cs`：**手动调 `UpdateLayeredWindow`（`ULW_ALPHA`）**
  传一张自己造的 32 位 DIB（`CreateDIBSection`，整窗 alpha=1 的黑色 surface）。
  ⚠ 注意别把这和下面「色键」那条搞混：**手调 `UpdateLayeredWindow` 传自带 alpha 的
  DIB 不会拍平 alpha**，WebView2 的 DirectComposition 内容仍然叠加在 surface 之上
  —— 真正会拍平 alpha 的是 WinForms 的**色键路径**（GDI 抓屏）。
- **`BLENDFUNCTION` 的 `AlphaFormat` 写错 = 整窗纯黑**：
  必须 `BLENDFUNCTION(AC_SRC_OVER, 0, 255, AC_SRC_ALPHA)`。
  `AlphaFormat` 写成 255（非法值）→ 系统**忽略源位图的 alpha 通道** →
  surface 被当成完全不透明 → 窗口一块纯黑。
- **surface 的上传时机**：必须在**显示之前**传。传早了（WebView2 还没画）→
  纯黑铺满、合成层没被正确裁剪 → 黑边。调用点在 `ShowCapsule` / `ShowOrb` /
  首次区域上报，**不在建窗时**。
- **`PolyBezier` 不连接相邻曲线段**：一次传 8 个点 = 2 条独立曲线，接缝不补线 →
  整条弧**一像素都画不出来**。要画连续的弧就分多次 4 点调用。
- **托盘的 `uCallbackMessage` 必须是自定义消息**：Shell 把托盘区域的**各种**鼠标交互
  （移动 / 按下 / 抬起 / 双击）都用这个 ID 发过来，**具体事件放在 lParam 里**。
  用系统鼠标消息 ID（如 `WM_RBUTTONUP`）当载体，就必须按 lParam 分发 ——
  否则**鼠标碰到图标就弹菜单**（悬停的 lParam = `WM_MOUSEMOVE` 也命中了那个 case）。
  照 pystray 的做法：自定义消息 + 按 lParam 分发（见 `.venv\Lib\site-packages\pystray\_win32.py`）。
- **托盘菜单必须先 `SetForegroundWindow` 再 `TrackPopupMenu`**：Win32 的规矩是
  **只有调用菜单的窗口当时是前台窗口**，用户点别处才会自动关掉菜单。
  不设前台 → 菜单失去焦点也不消失，一直挂在屏幕上（只能手动点它或按 ESC）。
  弹完还要 `PostMessage(WM_NULL)` 解锁，否则下次弹不动。
  pystray 的注释原话："TrackPopupMenuEx does not behave unless our systray window
  is the foreground window"。
  ⚠ 后台线程调 `SetForegroundWindow` 会被「前台锁」拒绝 → 要先
  `AttachThreadInput` 挂上前台线程的输入队列（**必须成对解绑**）。
- **PIL 闭区间 vs GDI 排他边界**：`rounded_rectangle([28,12,36,34])` 是闭区间，
  `RoundRect(28,12,36,34)` 是排他边界 → 形状差一列。用 `CreateRoundRectRgn` +
  `FillRgn`（只填不描）才对得上。
- **`FormBorderStyle=None` 实测仍带 `WS_CAPTION`**：
  标题栏 + 边框吃掉了 24×64 的**非客户区** —— 客户区只剩 872×391，
  而窗口矩形是 896×455。⚠ **这不是缩放造成的**：896×455 = 逻辑 512×260 × 1.75，
  正是 175% 缩放下的**正确物理尺寸**；偏掉的是"客户区比窗口小了 24×64"，
  即**非客户区的存在**，与缩放率无关（任何缩放下都会这么偏）。
  后果：视口尺寸与裁形坐标全偏。`WebViewForm.CreateParams` 里显式清掉。
  ✅ 当前实测（`CreateParams` 清掉 CAPTION 之后）：窗口 768×390 = 客户区 768×390，
  **非客户区为 0**。
- **验证工具必须声明 DPI 感知**：不声明的进程拿到的是**虚拟化坐标**
  （3840×2160 被当成 2194×1234），`GetClientRect`、屏幕抓取、"窗口位置对不对"
  会一起看错。
  ⚠ **两种取证手段按用途分工，不要混用**：
  - 坐标 / 尺寸 / 样式位 / 客户区 → 信 `PrintWindow` 与 Win32 查询
    （屏幕抓取在未声明 DPI 感知时坐标会被虚拟化）。
  - **透明观感（有没有黑边、是否真透出桌面）→ 必须看屏幕合成结果**，
    `PrintWindow` 做不到。实测证据：对运行中的 768×390 胶囊窗口，
    `PrintWindow(hwnd, hdc, PW_RENDERFULLCONTENT=2)` 抓到的是**整窗纯黑 + 一颗球**
    —— 它抓的是**未合成**的窗口内容（layered 窗口的 surface 是 alpha=1/255 的黑 +
    WebView2 画出来的球），看不到 DWM 合成结果与 alpha 混合；
    而屏幕抓取同一区域与周边亮度一致，**没有黑块**
    （窗口区平均 RGB (236, 238, 239)，周边环带 238–245，近黑像素仅 0.7%，即球上的深色描边）。
  ⚠ **反过来也要注意**：没声明 DPI awareness 的**探针程序**查到的缩放是 1.00，
  而真实 App（per-monitor-v2）里 `GetDpiForMonitor` 是正常的（1.75 / 1.50）。
  **别拿探针环境的 DPI 值去判断 App 里的行为。**
  （来源：K4a §2 根因 C + 2026-12-02 实测）
- **不激活的窗口收不到键盘事件**：`WS_EX_NOACTIVATE` 的窗口收不到键盘输入，
  所有按键都走全局热键（`RegisterHotKey`）。而且"不激活"与"文字可选中/可复制"
  互斥 —— 文字条按下时临时放开激活。
  ⚠ **不是"松手切回"**（旧记述写的是松手切回，与实现不符）：
  `GuardTick`（150ms 一拍）的条件是 `if (_textbarFocused && fg != hwnd)` ——
  只有**前台离开胶囊**之后才把 `WS_EX_NOACTIVATE` 加回去；**光松手不会切回**
  （焦点得留在胶囊里才能选字 / 复制）。
  实测（2026-12-04，夜间 T7）：按下文字条时 exstyle `0x00090088`（NOACTIVATE 已摘），
  前台移开后 `0x08090088`（已加回）。
  （来源：意外发现 #5、#6 + 2026-12-04 实测）
- **真透明靠 WebView2 自己的 alpha + `SetWindowRgn`**：
  `DefaultBackgroundColor = Color.Transparent`（不渲染背景）+ 分层窗口不绘制背景
  → alpha=0 处真透出桌面；点击穿透靠 `SetWindowRgn` 的窗口区域，**不是**靠透明像素。
  ⚠ **绝不能叠色键**（`TransparencyKey` / `SetLayeredWindowAttributes`）：
  色键那条路径每次重绘都用 **GDI 抓屏**把整窗拍平成一张位图再交给 DWM，
  而**抓到的画面没有 alpha 通道** → Chromium 合成层边缘的半透明像素被压成不透明色 →
  合成层的 alpha 被拍没 → 文字条四边长黑边。
  （锅在**色键这条路径**，不在 `UpdateLayeredWindow` 这个 API 本身：
  手动传一张自带 alpha 的 32 位 DIB 用 `ULW_ALPHA` 混合，是**不会**拍平的。）
  实机证据：对运行中的胶囊窗口做屏幕像素统计，窗口区平均 RGB (236, 238, 239)，
  周边环带 238–245，近黑像素仅 0.7%（就是球上的深色描边）—— 屏幕上**没有黑块**。

## 架构约束

### 依赖方向（别改）

```
VoiceMikonCSharp.Utils      ← 不引用本仓库任何项目（日志 / 路径，横切）
VoiceMikonCSharp.Engines    → Utils（引擎层的输入就是 short[] + 采样率）
VoiceMikonCSharp.Shell      → Utils（窗口层 + 全部 Win32 P/Invoke）
VoiceMikonCSharp.Core       → Utils + Shell + Engines
VoiceMikonCSharp.Audio      → Core + Utils
VoiceMikonCSharp.WebView    → Core + Shell + Utils（UI 层：WinForms 壳 + WebView2 + 原始 CSS）
VoiceMikonCSharp.App        → Core + Audio + Engines + Shell + WebView + Utils   ← 装配都在这一层
```

> ⚠ **`VoiceMikonCSharp.Ui`（Avalonia 自绘层）已删除**（2026-12-02）。
> UI 层现在是 `VoiceMikonCSharp.WebView` —— 视觉由 WebView2 里的原始 CSS/JS 负责，
> 宿主只是 WinForms 壳。`Shell` 里的 Avalonia 包引用也一并摘掉了。
> 依赖方向见上（`Ui → Core + Shell` 那行已作废）。

- **`Core` 只认 `IRecorder` / `IDrainableRecorder` 窄接口，不引用 `Audio`**：
  `Audio` 引用 `Core`（电平泵在 Core），反过来会成环，MSBuild 直接报错。
  适配在 `VoiceMikonCSharp.Audio/RecorderAdapter.cs`。
- **日志和路径在 Utils，不在 Core**：Log / Paths 是横切关注面，每层都要用，
  所以住在依赖图的最底层。别把它们搬回 Core，也别在下游用 Trace.WriteLine
  自己打日志（Release 下哪都不去）。
- **UI 层不直接摸 `Config` / `ClipboardService` / `CoreController`**：
  配置读写走 `PanelPresenter` + `IPanelConfig`，剪贴板走
  `presenter.TryCopyResult()`，业务走 presenter 事件。
  （为什么：owner 窗口必须在主线程 —— 让 UI 直接摸剪贴板等于把那条规矩漏给 UI 层。）
- **Win32 P/Invoke 集中在 `src/VoiceMikonCSharp.Shell/NativeMethods.cs`**：
  唯一例外是 `src/VoiceMikonCSharp.App/Program.cs` 里的 `AttachConsole` / `GetStdHandle`
  （进程入口自己要的）。别的项目里出现 `[DllImport]` 就是走偏了。
- **托盘表情图标走 `LoadImage` 加载 `.ico`，不用 System.Drawing**：
  Shell 是 `net10.0`（不是 `-windows`），解 PNG 要 System.Drawing / WIC，
  都会破坏依赖方向。Win32 的 `LoadImage(LR_LOADFROMFILE)` 原生吃 `.ico`，
  还会自己从多尺寸 ico 里挑最接近的那一档。
  资源在 `src/VoiceMikonCSharp.App/Resources/tray/<状态>.ico`，
  build 时由 `CopyTrayIcons` 目标拷到输出目录的 `tray\` 下；
  **文件缺失就回落到 GDI 画的麦克风图标**（不会让托盘空着）。
  ⚠ 这些图标是 TYPE-MOON 的 IP，**不可商用** —— 见仓库根 `NOTICE.md`。

- **托盘图标的尺寸阶梯必须做全，代码要按任务栏的 DPI 取那一档**：
  Windows 各档 DPI 下 `SM_CXSMICON` 的取值是 `16 * dpi/96` ——
  100%=16 / 125%=20 / 150%=24 / 175%=28 / 200%=32 / 225%=36 /
  250%=40 / 300%=48 / 400%=64。
  **ico 里每一档都要有**，这样 Windows 命中即原样使用，**不缩放就不糊**。
  ⚠ 取尺寸**不能直接用 `GetSystemMetrics(SM_CXSMICON)`** ——
  它返回的是**系统 DPI**（主显示器）的值；托盘图标实际画在**任务栏所在显示器**上，
  多屏且各屏 DPI 不同时会挑错档。
  正确做法（见 `TrayIcon.TrayIconPixelSize`）：
  `FindWindow("Shell_TrayWnd")` → `MonitorFromWindow` → `GetDpiForMonitor`
  → `GetSystemMetricsForDpi(SM_CXSMICON, dpi)`。
  还要定时（2s）复查：任务栏拖到别的屏 / 改了显示设置后要按新尺寸重载
  （见 `TrayIcon.CheckDpiChanged`）。
- **本地推理走 Python 子进程**（`python/asr_server/`），C# 侧用命名管道通信。
  不要为了"少一个进程"把 torch 拉回主进程 —— 那样几百 MB 常驻内存就回来了。

### 附属工具（companions/）

附属工具（当前：二维码扫描 `companions/QrScanner/`）住在 `companions/` 下，
**与主程序零 import**：双向都不认识对方。

- **"零 import" 在 C# 里的含义**：
  - 工具项目**不 ProjectReference 任何 `VoiceMikonCSharp.*` 项目**；
  - `VoiceMikonCSharp.*` 也**不 Reference** 工具的程序集（工具的产物不参与主程序的依赖图）。
  - **构建期把工具的产物复制到输出目录不算引用** —— 那是"把一个独立 exe 放在旁边"，
    不是代码依赖。`VoiceMikonCSharp.App.csproj` 里那个 build-only 的 `ProjectReference`
    （`ReferenceOutputAssembly="false"`）只用来**定构建顺序 + 复制产物**，
    工具的类型不参与主程序的编译。
- **主程序只经 `Process.Start` 拉起独立进程**：不等它、不看它的输出、不管它的死活；
  工具崩了不相干。工具缺失 → 发一条通知报路径（不静默、不崩）。
- **工具自己的 UI 技术栈自选**（当前：WinForms）—— 不碰 Avalonia，不与主程序的
  透明 / 裁形那套纠缠。附属工具坏也只坏自己。
- **工具不继承主程序的"规矩"**：比如剪贴板 owner 窗口那条（`ClipboardService`）是
  主程序的需要；工具是独立进程，`Clipboard.SetText` 就够。
- **附属工具在 `VoiceMikonCSharp.slnx` 的 `companions` solution folder 里**（它不是主程序的一部分，
  但**要在同一个 sln 里** —— sln 外的项目拿不到 sln 的配置映射，
  `dotnet build VoiceMikonCSharp.slnx -c Release` 会拿 Debug 产物去复制）。
  它的测试项目也在 sln 里（`tests/VoiceMikonCSharp.Companions.Tests`）。

### presenter 契约（改 UI 先看这个）

**[`docs/core-api.md`](docs/core-api.md) 是 UI 的唯一接口依据。**
不要去翻 `src/VoiceMikonCSharp.Core/` 的实现来猜用法 —— 那是"怎么实现"，不是"怎么用"。

要点（细节看 core-api.md）：

- **显示状态的唯一出口是 `VoiceBarPresenter.DisplayModeChanged`**：
  mode 字符串 + `DisplayPayload`。通知**不要**再在 UI 里翻译一遍 kind ——
  同一件事解释两遍迟早对不上（K3 已经把 kind → mode 收进 presenter 了）。
- **dwell 表只有一份**：`DisplayProtocol.DwellSeconds`。终态停多久、到点回哪都查它；
  前端不再有自己的收回定时器。
- **UI 只"演"，不做"决策"**：停多久、到点回哪归 presenter；
  配色 / 尺寸 / 动画时长归 CSS；命中区 / 焦点 / 置顶 / 穿透归 Shell；
  业务（录音 / 识别 / 注入）归 Core。
- **UI 侧所有事件都要 `Dispatcher.UIThread.Post`**：事件在触发它的那条线程上发出。
- **电平绝不能按窗口内最大值归一化**：归一化之后电平条永远是满的，
  用户就没法从条的高低看出"我说话声音大不大"，那条条就只剩装饰作用。

## 文档

| 文件 | 内容 |
|---|---|
| [`docs/core-api.md`](docs/core-api.md) | **presenter 契约**：事件 / mode 枚举 / payload / dwell 表 / 动作 / 线程模型 |
| [`docs/decisions.md`](docs/decisions.md) | **决策台账**：当前实现为什么这么定 / 已知缺口 / 已失效的结论 |
| [`python/asr_server/README.md`](python/asr_server/README.md) | 本地推理子进程的 IPC 协议定稿 |
| [`archive/tasks/`](archive/tasks/) | k1–k7 各阶段**过程记录** + UI 技术栈选型交接（冻结） |
| [`archive/`](archive/) | 2026-11-23 的可行性验证（**冻结**，不是设计参考） |

**现状以代码和本文件为准**；「为什么这么定」查 `docs/decisions.md`。
不要去 `archive/tasks/` 翻过程记录找依据 —— 那里的疑问编号会随文件增删漂移
（代码注释曾因此指错条目，现已改成指向 `decisions.md`）。
