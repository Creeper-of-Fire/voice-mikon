# voice-mikon（rust = Rust 重写版）

Windows 全局语音输入：按热键说话 → 文字注入光标处。本分支是 **Rust** 实现；
`master` 是 C# / .NET 10 / WebView2（日常在用）；`python` 是上一代 Python 实现
（视觉 / 配置 / 行为口径的参照）；`asr-base` 是三条线的共同祖先。

**这次重写的核心动机不是换语言，而是把覆盖层窗口从 WebView2 换成原生渲染。**
设置面板继续用 WebView。

功能还没有全部移植完。本文件是**这个分支的规矩** —— 每轮 AI 开工前先读它。

portable 约定（运行时数据只进项目内的 `data/`）见上级目录 `../AGENTS.md`。

## 四条原则

1. **架构保留**：业务核心只认窄接口，不认识具体实现；Win32 只进 `vm-shell` /
   `vm-overlay` / `vm-panel`；本地推理走 Python 子进程。
   （为什么：这些边界都是踩坑踩出来的，破坏它们要付的代价比重写还大。）

2. **视觉照搬**：覆盖层的尺寸 / 色值 / 动画参数来自 master 分支的
   `src/VoiceMikonCSharp.WebView/Static/capsule.css` 与 `panel.css`，
   **一个数不改**。
   （为什么：那些 CSS 里每个值旁边都注着"为什么"，是用户天天在用的界面；
   自己另定一套就是凭感觉改用户的东西。拿不准的值去查 CSS，不是凭感觉写。
   ⚠ say-it 的 `look.rs` / `orb.rs` 里的数值是 **say-it 自己的** —— 只借结构，不借数值。）

3. **不碰桌面**：测试不注入输入 / 不抢焦点 / 不写剪贴板 / 不注册热键 / 不弹窗 /
   不占麦克风。**只为有对错规范的逻辑写测试，不用测试锚定行为。**
   （为什么：用户是唯一用户，天天在用 —— 真实使用就是端到端验证。）

4. **可回退**：每一步都保留"回退到旧实现"的开关，直到整体稳定。
   先迁胶囊和球，面板不动，出问题一键退回。

## 业务规矩

这些是从 master 分支搬过来的**仍然适用**的部分 —— 每条都是用户拍板的，不是实现细节。

1. **识别前不加本地预判**：录到的音频**整段**丢给模型，不做静音门、时长门、
   音量门。该不该听、听成什么由模型说。
   （踩过的坑：曾用"整段平均 RMS < 阈值"判静音报「没有检测到声音」，
   静音占比越高越容易被误杀 —— 说得越久反而越容易中招。**别加回来。**）

2. **预览层 VAD 只用于断句**，只影响实时预览的出字节奏，最终结果永远来自整段识别。

3. **注入落点 = 识别完成时的前台窗口**，不是开始录音时那个。焦点保护保护的是
   "取前台 → 粘贴落地"那几百毫秒，**不是**识别那 1 秒 —— 识别期间切过去的窗口
   **会**成为落点。

4. **退出先停推送、再注销热键**（先停往界面推东西，再注销全局热键 —— 热键是全局
   资源，占着不放会让"退出后马上重启"注册失败）。

5. **不静默回落**：本地权重缺失就明确报错指路，不偷偷换后端。未知配置键 → warning
   + 忽略，不崩；已知键类型对不上 → warning + 用默认值顶上。退役的后端名 → 回退
   + **一条** warning。

6. **API key 不进 config**：`MINIMAX_API_KEY` 环境变量优先，`data/.env` 兜底；
   绝不进配置文件、绝不进日志（**只报长度**）。

7. **词表以用户在 `data/hotwords.txt` 的编辑为准**，自动打分只是排序建议。

8. **剪贴板归还要有开关**（`restore_clipboard`），关掉后识别文本一直留在剪贴板里，
   而且**不再有"还原"那一次写入** —— 那次写入带着我们的 owner 窗口，剪贴板管理器
   会把"原内容"这条记录的来源标成我们，原本的来源（chrome/word…）就被冲掉了。

### ⚠ 本分支与 master 的热键不同

master（C# 版）默认热键是 `ctrl+alt+space`，**本分支默认 `ctrl+alt+v`**。

为什么：两条线会同时跑（渐进迁移 + 回退开关），同一个热键后注册的那个会失败。
要改热键就改 `data/config.json` 的 `hotkey`。

## 架构约束

### 依赖方向（别改）

```
vm-utils    ← 叶子，不引用本仓库任何 crate（日志 / 路径，横切）
vm-core     → vm-utils                     业务核心：状态机 / presenter / 配置 / 通知 / 电平
vm-shell    → vm-core + vm-utils           Win32：热键 / 托盘 / DPI / 显示器 / 剪贴板 / 注入
vm-engines  → vm-core + vm-utils           识别：本地 Python 管道 / MiniMax / VAD / DSP
vm-audio    → vm-core + vm-utils           录音：WASAPI / 设备挑选 / 底噪 / WAV 落盘
vm-overlay  → vm-core + vm-utils           原生覆盖层（AGPL，say-it 衍生）
vm-panel    → vm-core + vm-utils           设置面板 WebView2（AGPL）
vm-app      → 全部                         装配 + 入口（AGPL）
```

**`vm-core` 用 trait 倒置**：它只定义窄接口（`AsrBackend` / `Recorder` /
`LevelSource` / `DrainableRecorder` / `MicProbe` / `Clipboard` / `Injector`），
由 `vm-shell` / `vm-engines` / `vm-audio` 各自实现，**不认识任何具体实现**。

为什么不像 C# 那样 `Core → Shell + Engines`：Rust 侧没有"项目引用"，直接依赖
会把业务核心绑死 Win32 细节；倒置之后业务核心可以脱离音频层 / 窗口层单测，
也让各实现 crate 的开发真正并行。

（**热键 / 托盘 / 覆盖层窗口 / 面板窗口不在 trait 里** —— 它们不是业务核心的依赖，
由装配层 `vm-app` 直接驱动。）

### 装配顺序（每一步都不能换位置）

1. **DPI 感知**（per-monitor-v2）—— 必须在**任何窗口**创建之前。
2. **剪贴板 owner 窗口** —— owner 窗口属于创建它的线程；线程退出窗口就没了，
   而 Windows 在 owner 窗口销毁时**连带清空剪贴板**。
3. **配置 + 日志** —— 之后才有地方写日志。
4. **通知出口**。
5. **controller**。
6. **presenter**（`install()`）。
7. 覆盖层窗口 / 面板窗口。
8. **热键**（独立线程；注册失败只发 warning，不影响程序）。
9. **引擎启动**（后台加载模型，主流程不阻塞）。

### 退出顺序（同样不能换）

```
presenter.shutdown()          ← 先停"往界面推东西"
   ↓
hotkey.stop()                 ← 再注销热键（全局资源！）
   ↓
controller.shutdown()         ← 预览线程 / 电平泵 / 录音器 / 后端卸载
   ↓
clipboard.release_ownership() ← 退出前把所有权还给系统，内容留住
```

### 本地推理走 Python 子进程

`python/asr_server/`（IPC 协议见其 README）。**不要为了"少一个进程"把 torch
拉回主进程** —— 那几百 MB 常驻内存就回来了。

本地推理有两条路：先走 **A**（Rust 主进程 + Python 子进程，沿用已验证的识别质量），
架构里本来就有后端抽象这一层，稳定后可换 **B**（Rust 内直接推理，
`sherpa-onnx` / `transcribe-cpp`）—— **换后端不需要额外抽象层**。

## 原生覆盖层的机制（say-it 已踩通，注释里都写了原因）

| 机制 | 做法 |
|---|---|
| 透明 | 预乘 alpha、顶向下 DIB（`biHeight` 取负，与 D2D 坐标一致）+ `BLENDFUNCTION(AC_SRC_OVER, 0, alpha, AC_SRC_ALPHA)` + `ULW_ALPHA` |
| 命中区 | **按像素 alpha 命中测试**，圆形可点区域自然成立（不是 `SetWindowRgn`） |
| 线程 | 全部悬浮窗共用**唯一一条高优先级 Win32 UI 线程** + 一套共享 D2D/DirectWrite 资源；绘制线程提到 `THREAD_PRIORITY_HIGHEST`（听写时后台在跑 ASR，要保证每帧 <1ms 不被线程池挤掉） |
| 帧节拍 | 自定义消息（`WM_USER+0x0102`），**不用 `WM_TIMER`**（最低优先级，会被连续 `WM_MOUSEMOVE` / `WM_MOUSEWHEEL` 饿死掉帧） |
| 上屏顺序 | **`ShowWindow` 必须在 `UpdateLayeredWindow` 之前** —— 对 `SW_HIDE` 过的窗口直接调 ULW 可能失败，顺序反了会卡在"窗口仍隐藏、shown 未置位、每次渲染都失败"的死循环 |
| 零拷贝 | 像素未变时传 `hdcSrc = NULL`，只更新坐标和整窗透明度（移动 / 淡出这类静态过渡帧） |
| 脏区 | 记上一帧绘制矩形，两帧并集面积 >80% 退回全窗，否则 `PushAxisAlignedClip` + `UpdateLayeredWindowIndirect` 的 `prcDirty` 只传局部 |
| 内存 | 已上传 DWM 的静止窗口释放本地 DIB（`trim_idle`）；隐藏时立即释放 |
| 设备丢失 | `EndDraw` 返回 `0x8899000C`（`D2DERR_RECREATE_TARGET`）就丢弃渲染目标，下一帧重建 |
| GPU | 整窗填满卡片、无需外围透明点击穿透的窗口用 DirectComposition（`WS_EX_NOREDIRECTIONBITMAP`）；硬件初始化失败自动回退分层软件表面 |
| 焦点 | 不可聚焦的窗口加 `WS_EX_NOACTIVATE`；可聚焦的能主动 `WindowOp::Focus` |
| 图标 | lucide 是 stroke 风格，按填充语义闭合图形会让 X、箭头这类开放路径多出首尾相连的回连线 —— 所以有专门的 `svg_path_geometry_stroke` |

## 仍然适用的坑（覆盖层改原生后这些还在）

- **托盘的 `uCallbackMessage` 必须是自定义消息**：Shell 把托盘区域的各种鼠标交互
  （移动 / 按下 / 抬起 / 双击）都用这个 ID 发过来，**具体事件放在 lParam**。
  用系统鼠标消息 ID 当载体就必须按 lParam 分发，否则鼠标碰到图标就弹菜单
  （悬停的 lParam = `WM_MOUSEMOVE` 也命中）。

- **托盘菜单必须先 `SetForegroundWindow` 再 `TrackPopupMenu`**：只有调用菜单的
  窗口当时是前台窗口，用户点别处才会自动关掉菜单。弹完还要 `PostMessage(WM_NULL)`
  解锁。后台线程调 `SetForegroundWindow` 会被前台锁拒绝，要先 `AttachThreadInput`
  （**必须成对解绑**）。

- **剪贴板 owner 窗口必须在创建它的线程**：owner 窗口销毁时 Windows 连带清空剪贴板；
  建在别的线程上会让"识别结果留在剪贴板"这个兜底失效。进程退出前要
  `release_ownership()`。

- **验证工具必须声明 DPI 感知**：不声明的进程拿到虚拟化坐标（3840×2160 被当成
  2194×1234）。⚠ 两种取证手段分工：坐标 / 尺寸 / 样式位 / 客户区信 `PrintWindow`
  与 Win32 查询；**透明观感必须看屏幕合成结果**（layered 窗口 `PrintWindow` 抓到的是
  未合成内容）。

- **多屏 DPI**：用户机器是 **1.75 / 1.50 混搭**。托盘图标取尺寸不能直接用
  `GetSystemMetrics(SM_CXSMICON)`（返回系统 DPI），要 `FindWindow("Shell_TrayWnd")`
  → `MonitorFromWindow` → `GetDpiForMonitor` → `GetSystemMetricsForDpi`，
  并且**定时复查**（任务栏拖到别的屏后要重载）。

- **电平绝不能按窗口内最大值归一化**：归一化之后电平条永远是满的，用户就没法从条的
  高低看出"我说话声音大不大"，那条条就只剩装饰作用。

- **写入剪贴板：先分配，后清板**。`EmptyClipboard` 一执行，用户原来那份内容就没了
  （不可撤销）；而 `GlobalAlloc` 是会失败的。顺序反了，在分配失败那个分支上就是
  "把用户剪贴板清空了，新内容却没写进去"。

- **没送达就不还**：注入只认"事件确实送出去了"这一个信号。送出去了 → 归还原内容；
  没送出去 → **不还**，把识别结果留在剪贴板里。宁可丢一份旧的，也不能丢刚说出口的。

- **粘贴已触发就绝不重试** —— 那会造成重复文本，比失败更糟。

## 许可证边界

本仓库按目录划分三类授权，见 [`NOTICE.md`](NOTICE.md)。**要点**：

- **MIT**（自有代码）：`crates/vm-utils` `crates/vm-core` `crates/vm-shell`
  `crates/vm-engines` `crates/vm-audio` `asr/` `python/asr_server/` `companions/`
- **AGPL-3.0-or-later**：`crates/vm-overlay` `crates/vm-panel` `crates/vm-app`、
  `docs/`、以及**编译产物整体**
- **不可商用**：托盘表情图标是 TYPE-MOON 的 IP

⚠ **say-it（GPL-3.0）衍生内容只能落在已经是 AGPL 的区**
（`crates/vm-overlay` / `crates/vm-panel` / `crates/vm-app`），
**不能进 MIT 区**，否则那些目录的 MIT 身份就没了。

## portable 约定

**运行时数据只进项目内的 `data/`** —— 配置、日志、录音留存全在里面，
不写 `%APPDATA%` / `%LOCALAPPDATA%` / 注册表 / 用户主目录。

Rust 生态默认就是系统目录，**必须显式覆盖**：`dirs::data_dir()` /
`directories::ProjectDirs` / `platformdirs` 都是 `%APPDATA%`，
WebView2 默认也写 `%LOCALAPPDATA%`（要指到 `Paths::webview_dir()`）。

**依赖 self-contained 不要求**（依赖装在通用环境里没问题），判断口径只有一个：
**这个程序运行时会不会往系统目录里写属于它自己的东西？**

可用的覆盖环境变量：`VOICE_MIKON_HOME` / `VOICE_MIKON_CONFIG` / `VOICE_MIKON_LOG`。

## 文档

| 文件 | 内容 |
|---|---|
| [`NOTICE.md`](NOTICE.md) | 三类授权的边界与理由 |
| [`README.md`](README.md) | 是什么 / 目录结构 / 运行方式 |
| [`python/asr_server/README.md`](python/asr_server/README.md) | 本地推理子进程的 IPC 协议定稿 |
| master 分支 `docs/core-api.md` | presenter 契约（事件 / mode / payload / dwell / 动作 / 线程模型） |
| master 分支 `docs/decisions.md` | 决策台账（某个设计当初为什么这么定） |

**现状以代码和本文件为准**；「为什么这么定」查 master 的 `docs/decisions.md`。
