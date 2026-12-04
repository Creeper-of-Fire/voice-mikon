# decisions —— 设计决策台账

> 这是**活文档**：当前实现为什么这么定、哪些是**已知缺口**。
>
> - 每条给出：**结论** / **为什么** / **现状代码在哪**。
> - 现状一律以**代码**为准；本文件只解释「为什么」，不解释「是什么」。
> - 业务规矩（用户拍板的）看 [`../AGENTS.md`](../AGENTS.md) 的「业务规矩」一节 ——
>   那里已有的结论本文件不重复，只标注指向。
> - UI 接口契约看 [`core-api.md`](core-api.md)。
>
> **来历**：本文由 k1–k7 各阶段的过程记录（k1–k5 的任务书 + 疑问清单）里
> 逐条提取出来。过程记录本身已归档到 `archive/tasks/`（那是历史快照，
> 里面的引用编号会随文件增删漂移，**不要拿它当依据**）。

---

## 1. Core / Audio 层

### D-01 设备索引口径：NAudio 的序号不是全局索引

- **结论**：`InputDevice.Index` 是**采集端点列表内**的序号。旧 `data/config.json` 里的
  `input_device` 数值**不能沿用** —— 首次要重选设备，或留 `null` 让程序自动挑。
- **为什么**：Python 版用 PortAudio 的**全局设备索引**（输出设备也占号），
  NAudio 根本没有"全局索引"这个概念，枚举顺序也不保证稳定 —— 硬凑一张
  「全局索引 ↔ 列表序号」的映射表反而更不可靠。字段名保持不变，JSON 仍然兼容。
- **现状**：`Audio/DevicePicker.cs`、`Audio/Recorder.cs`

### D-02 Core 不引用 Audio：靠窄接口隔开

- **结论**：`VoiceMikonCSharp.Core` **不引用** `VoiceMikonCSharp.Audio`。
  Core 只认 `IRecorder` / `IDrainableRecorder` / `ILevelSource`，
  由 `VoiceMikonCSharp.Audio.RecorderAdapter` 做适配。
- **为什么**：`Audio` 引用 `Core`（电平泵在 Core）。Core 反向引用 Audio 就是**项目环**，
  MSBuild 直接报错。窄接口还是"假录音器"在测试里可复现的前提。
- **现状**：`Core/Controller/IRecorder.cs`、`Audio/RecorderAdapter.cs`、`Core/Levels/LevelPump.cs`

### D-03 剪贴板「归还原内容」在部分环境会被系统拒绝（1418）

- **结论**：本机 `SetClipboardData` 可能返回 **1418（ERROR_NOT_ENOUGH_QUOTA）** ——
  剪贴板被"粘贴消费"后进入 OLE / 延迟渲染状态，普通写入被拒。
  `ClipboardService.SetTextVerified` 保留 **3 次写失败重试**（间隔 0.5 / 1.0 / 1.5 s）。
- **为什么**：用 Python 版做过对照实验（连写 4 次 ✓、读后再写 ✓、后台线程写 ✓ 全部成功），
  只有"粘贴消费 → 延迟写回"这条路被拒 —— 这是**平台/环境特性，不是移植引入的缺陷**。
- **现状**：`Core/Interop/ClipboardService.cs`

### D-04 注入能力只有一个出口

- **结论**：注入集中在 `VoiceMikonCSharp.Core.Inject.Injector` 一处，
  唯一调用方式是「剪贴板 + Ctrl+V」，且**必须读回校验**。
  `Shell/NativeMethods.cs` 只做查询与窗口样式/区域设置。
- **为什么**：`NativeMethods.cs` 原来的"绝不注入输入"约定是**重构骨架期**为了
  "本机验证期间不要劫持用户键鼠"而立的。现在注入有明确归属 ——
  产品本身就是"把文字注入当前光标"的语音输入工具，没有注入就没有产品。
- **现状**：`Core/Inject/Injector.cs`、`Shell/NativeMethods.cs`

### D-05 配置类型对不上 → warning + 用默认值顶上

- **结论**：`Config.FromDictionary` 对已知键类型不匹配时
  **warning + 用默认值顶上 + 不崩**；未知键 → warning + 忽略。
- **为什么**：与"忽略未知键，避免旧配置文件导致崩溃"的既定思路一致，但**不能静默** ——
  warning 里点名是哪个键，用户才知道要改哪里。
- **现状**：`Core/Config.cs`（业务规矩另见 `AGENTS.md`「不静默回落」）

### D-06 WASAPI 共享模式没有"选采样率"这回事

- **结论**：`DevicePicker.SupportedRate()` 直接取设备的 **mix format** 采样率，
  拿不到时兜底 **48000**（Python 那边兜底 16000）。
- **为什么**：共享模式下流格式由系统的共享格式决定，取到的**就是** Python 注释里说的
  "设备原生采样率" —— 少一层探测，也少一次失败的可能。
- **现状**：`Audio/DevicePicker.cs`

### D-07 剪贴板归还的顺序：先分配、后清板

- **结论**：多余的那次 `EmptyClipboard()` **已去掉**，归还走「先分配、后清板」。
- **为什么**：先清板再写，一旦写失败（就是 1418 那个场景），
  **用户剪贴板的内容就永久没了** —— "内容留着"的承诺就废了。
  多出来的那次清板是纯风险。
- **现状**：`Core/Interop/ClipboardService.cs`

### D-08 录音的回调模型：NAudio 事件驱动 → 凑块

- **结论**：NAudio 的 `WasapiCapture` 是**事件驱动**（`DataAvailable`）→
  事件里把数据混音成 int16 单声道入队 → 采集线程按 **1024 样本**凑块。
- **为什么**：目的是让喂进引擎的**音频粒度与 Python 版一致** —— 回放工具要按同样的粒度
  切音频喂引擎，否则复现不出真实的喂入节奏。NAudio 没有"指定 blocksize 的流回调"，
  所以在自己的事件模型里凑块。
- **现状**：`Audio/Recorder.cs`

### D-09 int16 缩放系数用 NAudio 口径

- **结论**：Python 的 `frames_to_int16` 支持 float 输入并按 `*32768` 缩放；
  C# 侧输入恒为 int16（WASAPI 混音后），缩放系数用 NAudio 口径（`*32767`）并 clamp。
- **为什么**：实现细节差异，**不改变行为**。同一批还有两条同性质的差异：
  底噪跟踪 Python 用无锁 `deque` / C# 用锁；剪贴板归还 Python 用 daemon thread /
  C# 用 `Task.Run`（线程池）—— 都在进程退出时被放弃，行为等价。
- **现状**：`Audio/Recorder.cs`

---

## 2. Engines 层（本地推理 IPC）

### D-10 Silero 的"有声段概率 > 0.5"在合成音频上达不到

- **结论**：测试断言已改成「**明显高于静音段**」（实测比值 ≈ 7 倍）；
  真正的"逐窗判定正确"由**与 Python 参考实现逐窗比对**保证（偏差 < 1e-4）。
  静音段概率 < 0.5 那条保留（实测 0.005 左右，稳定通过）。
- **为什么**：Silero 是在**真实语音**上训练的神经网络。合成信号实测概率：
  正弦 200Hz 峰值 **0.22**、120Hz 谐波 **0.47**、白噪声 0.04、脉冲串 0.05、
  共振峰合成（最像语音的一版）**0.39**、静音 0.009 —— **没有一种合成信号能过 0.5**。
  硬凑阈值只会写出一个必失败的测试。
- **现状**：`Engines/Vad/SileroVad.cs`、`python/asr_server/tools/vad_ref.py`

### D-11 词表文件被删掉后，旧词**继续生效**

- **结论**：`HotwordSource.RefreshFileWords()` 仍是「文件不存在就 return、保留旧缓存」。
- **为什么**：照搬 Python 的 `except OSError: pass` 语义 —— 那看着像 bug，
  但这一版的原则是"行为一致"，不是"顺手修好看着别扭的地方"。
  要改成"文件删了就清空词表"，得先改 Python 版。
- **现状**：`Engines/AsrBackend.cs`

### D-12 本地后端 `unload` 的语义被收紧了

- **结论**：C# 版的 `Unload()` 转发 `unload` 给 Python（那边照样释放显存），
  **然后把子进程一起结束**。需要再用本地后端时调 `Load()` 重新拉起。
- **为什么**：Python 的 `unload()` 只 `del model` + `empty_cache()`，**进程还留着**
  （torch 运行时本身还占几百 MB）。C# 版是进程外推理，留着一个空壳 Python 进程没意义，
  结束进程能把显存和内存整个还回去。
- **现状**：`Engines/Local/LocalBackend.cs`

### D-13 热词去重口径：config 列表内部**不去重**

- **结论**：config 里的重复词**原样保留**；去重只发生在「文件词 vs 已收集词」之间。
- **为什么**：Python 是 `words = [w.strip() for w in self.hotwords if w and w.strip()]`（只滤空）。
  任务书写"热词双来源合并去重"容易读成"全局去重" —— Python 实际不是那样，不顺手"改进"。
- **现状**：`Engines/AsrBackend.cs`

### D-14 多声道混音的溢出行为：C# 饱和 vs numpy 回绕（有意差异）

- **结论**：C# 侧用**饱和**（clamp 到 ±32767/32768）；Python 的 numpy 越界是**回绕**。
- **为什么**：回绕会产生负尖峰（一段正满幅音频突然变成负满幅），饱和更安全。
  差异只出现在"所有样本都是 int16 极值"这一个极端边界上。
- **现状**：`Engines/Streaming/StreamingEngine.cs`

### D-15 IPC 协议多出 `unloaded` / `bye` 两个响应和 `shutdown` 一个命令

- **结论**：协议**以 [`python/asr_server/README.md`](../python/asr_server/README.md) 为准**。
- **为什么**：`unload` 必须有应答 —— 否则 C# 侧无法确认"显存真的还回去了"
  （Python 的 `unload` 是同步函数有返回值，管道版没有返回值就得回一句）。
  `shutdown` 是"子进程退出后 C# 的 `Loaded` 变 false"这条测试的抓手。
- **现状**：`Engines/Local/PipeAsrClient.cs`

### D-16 `SwitchModel` 提到接口上，MiniMax 实现抛明确错误

- **结论**：`IAsrBackend.SwitchModel` 在接口上；MiniMax 的实现抛
  "MiniMax 后端不支持切换模型规格(没有本地权重可切)"。
- **为什么**：接口统一比"每个后端自己决定有没有这个方法"好；行为上没有任何损失。
  （Python 的 `ASREngine` 有 `switch_model`，但基类 `ASRBackend` 没有。）
- **现状**：`Engines/AsrBackend.cs`、`Engines/Minimax/MinimaxBackend.cs`

### D-17 预览引擎不用工厂函数

- **结论**：调用方直接 `new SentencePreviewEngine(...)` / `new FullPassEngine(...)`。
- **为什么**：`PreviewEngineKind` 本身是**代码内可切换、明确不做成用户配置项**的枚举
  （Python 注释原话），翻成两个具体构造器反而更直白。
- **现状**：`Engines/Streaming/SentencePreviewEngine.cs`、`Engines/Streaming/FullPassEngine.cs`

### D-18 识别接口收窄为「单声道 int16」，语种是后端构造参数

- **结论**：`IAsrBackend.Transcribe(short[] audio, int sampleRate)`，约定**单声道 int16**；
  多声道混音在 `StreamingEngine.AsAudio()` 里做；语种是**后端构造参数**（`LocalBackend(language:)`），
  不在每次识别时传。
- **为什么**：C# 的 `short[]` 没有维度信息，声道数必须显式给；接口收窄到"单声道 int16"
  最不容易用错。多声道混音是**流式层**的事（Python 版也在流式层做）。
- **现状**：`Engines/AsrBackend.cs`、`Engines/Streaming/StreamingEngine.cs`

### D-19 热词 context 传数组，两边各自合并

- **结论**：C# 侧合并好词表，把**词表数组**（`context[]`）发给 Python；
  Python 侧再与它自己那份词表文件合并去重，最后拼成官方格式 `"Vocabulary: a, b, c."`。
- **为什么**：脚本必须**自包含**（不 import `voice_mikon` 包），所以它自己也实现了一份合并；
  两边都合并 → 任一侧的词都不会丢。协议里传数组而不是最终字符串，也是为了这个。
- **现状**：`Engines/AsrBackend.cs`、`python/asr_server/asr_server.py`

### D-20 整数混音必须保留刻度

- **结论**：混音在 `StreamingEngine.AsAudio()` 里做**整数**混音（先求和再整除、保持 int16 刻度）。
- **为什么**：Python 的 `_to_float32` 先记住原始 dtype 再混音 —— mean 会把 int16 提升成
  float64，之后再判断"是不是整数"就永远判不到了，那样 int16 的刻度会被当成已归一化的浮点，
  直接 clip 成 ±1（全幅方波）。C# 的类型系统把那个坑提前消掉了，**但结果必须一样**，
  所以整数混音必须保留刻度。
- **现状**：`Engines/Streaming/StreamingEngine.cs`

---

## 3. Controller 层

### D-21 `config.max_duration`：Python 是死配置，C# 补了定时器

- **结论**：每轮录音起一个 `System.Threading.Timer`，到点自动 `StopRecording()`
  并发一条 `recording_timeout` 通知。
- **为什么**：Python 的 `config.py` 有 `max_duration: float = 120.0`，README 也写着
  "单次录音上限(秒)"，但**全仓库只有定义与校验，没有任何地方读它** —— 录音可以无限长。
  任务书要求"`max_duration` 超时自动 stop"，Python 那边是漏实现。
  这是**任务书授权的差异**，比 Python 版更"有上限"，写在这里以免以后有人当成移植 bug 报回来。
- **现状**：`Core/Controller/CoreController.Recording.cs`（`StartMaxDurationTimer`）

### D-22 UI 的复制走 `presenter.TryCopyResult()`

- **结论**：UI 侧复制走 `presenter.TryCopyResult()`（把 `CoreController.LastText` 写进剪贴板），
  **UI 不直接摸 `ClipboardService`**。
- **为什么**：UI 阶段的契约是"UI 只跟 core / presenter 打交道"。
  让 UI 直接摸 `ClipboardService` 就等于把 owner 窗口线程的规矩漏给 UI 层。
  代价：Python 的胶囊自己管复制的行为**没有**搬过来。
- **现状**：`Core/Presentation/VoiceBarPresenter.cs`

### D-23 热键单字符取大写码位

- **结论**：`HotkeyBinding.Parse` 用 `char.ToUpperInvariant`（键位按大写字母定义）。
- **为什么**：键位是按**大写字母**定义的（`VK_A` = 0x41 = 65）；小写 `'a'` 那个码位
  根本不是 A 键。C# 第一版照抄成了 `part[0]`（小写码位），被测试抓出来（`win+a` 解析出 97）。
- **现状**：`Core/Controller/HotkeyBinding.cs`

### D-24 `--mock` 开关

- **结论**：`--mock` 在 `AppOptions` 里：本地后端走 mock 模式，不加载真模型。
- **为什么**：自检/测试不能加载真模型 —— 一来用户的 voice-mikon 正占着显存，
  二来真模型加载要几十秒（自检会超时）。mock 模式只起一个空壳子进程，`load` 立刻返回 ready。
  **没有 mock 的话，`--headless` 在本机永远是退出码 2**（本地权重没配 ——
  这是正确的"不静默回落"行为，但没法当自检用）。
- **现状**：`App/AppOptions.cs`、`Engines/Local/PipeAsrClient.cs`

### D-25 设备探测落在后台线程

- **结论**：`InitMic()` 在 `mic-warmup` 线程；`ReloadMic()` 是**同步的**（用户主动点的托盘菜单项）。
- **为什么**：Python 的 `_init_mic()` 也在 `mic-warmup` 线程 —— 探测要 2 秒，
  放在热键路径上会把用户说话的开头吃掉。`ReloadMic()` 是用户主动点的，等 2 秒可以接受。
- **现状**：`Core/Controller/CoreController.cs`

---

## 4. UI 层（WebView2）

> ⚠ **Avalonia 时代的结论已随代码删除而失效**，不要照着做。
> 见本文末尾「已失效的结论」一节。

### D-26 UI 只认 mode，通知不直接绑到 UI

- **结论**：UI **不订阅** `NotificationPosted`；通知由 presenter 翻译成 mode
  （`error_terminal` / `rejected_bounce` / …）再推过来。
- **为什么**：同一件事在 UI 里再解释一遍 kind，等于有两套翻译，迟早对不上
  （kind → mode 的映射已经收进 presenter 了）。
- **现状**：`Core/Presentation/VoiceBarPresenter.cs`、`docs/core-api.md` §3

### D-27 WinExe 下先看标准输出句柄，再决定要不要附加父控制台

- **结论**：`Program.TryAttachParentConsole` 是「先看 `GetStdHandle(STD_OUTPUT_HANDLE)`
  是不是可用 —— **可用就不附加**，只有拿不到句柄（双击启动）才尝试附加」。
- **为什么**：从 cmd / PowerShell 启动时子进程**已经继承**了控制台，输出照常可见；
  这时候再 `AttachConsole` 会把输出改道到父控制台，**重定向的管道就空了**
  （`HeadlessCliTests` 正是靠管道读"引擎就绪"这几个字 —— 第一次改完就红了）。
- **现状**：`App/Program.cs`

### D-28 球的位置只做两档，不做「跟随光标」

- **结论**：只有 **默认右下角** + **用户拖动记忆**（`orb.geometry`）。
- **为什么**：Python 的 `config.py` 明确写"胶囊位置三档、悬浮球位置三档(follow/pinned/custom)
  **均已退役**"；`capsule.css` 里的 `.orb-follow` 只是**遗留样式**，正文里已经没有对应的
  class 切换。任务书写的"三种位置模式"是**新功能**，自己发明一套等于凭空加功能 ——
  要做就单独一轮做（新增 config 字段 + 定时跟随光标 + 与拖拽互斥）。
- **现状**：`WebView/Placement.cs`、`WebView/Static/capsule.js`

### D-29 `orb.geometry` 存的是**球**相对工作区的逻辑偏移

- **结论**：`orb.geometry` = 球相对工作区的逻辑偏移；还原时用 `OrbPositionFromGeometry`
  反推窗口位置。持久化格式与 Python 版**逐字兼容**。
- **为什么**：Python 的两条注释看着矛盾 —— `orb_position_from_geometry` 说存的是球的偏移，
  `encode_offset` 的入参却是窗口左上角。原因是 Python 的窗口固定 512×260 且球底边居中，
  球的偏移能唯一反推窗口位置。**持久化格式必须兼容** —— 用户拿旧 `config.json` 要能用。
- **现状**：`WebView/Placement.cs`（`EncodeOffset` / `DecodeOffset` / `OrbPositionFromGeometry`）

### D-30 托盘菜单保留「开始 / 停止录音」

- **结论**：托盘菜单第一项是"开始 / 停止录音"（也是双击托盘图标的默认动作）；
  "设置面板"文案改成"设置"。
- **为什么**：Python 的菜单（`__main__.py` L478-490）第一项就是"开始 / 停止录音"（默认项）。
  托盘是"程序还活着吗"的入口，没有录音开关会很奇怪 —— **照搬优先于任务书的简写**。
- **现状**：`Shell/` 的托盘实现、`App/Gui/GuiHost.cs`

### D-31 `prefers-reduced-motion` → `SPI_GETCLIENTAREAANIMATION`

- **结论**：用 `SPI_GETCLIENTAREAANIMATION`（"在显示中显示动画"）；
  **读不到时按「有动画」处理**。
- **为什么**：Windows 没有 per-element 的动效降级，只有一个全局开关；
  CSS 那边降级的是三条 transition + 一条 animation，我们对应的是
  **所有** `Transitions` 的时长归零（含收起时的 delay）—— 粒度比 CSS 粗一档，
  但比"什么都不做"强。读不到时宁可多播动画，也不要在用户没要求时把界面搞死板。
- **现状**：`Shell/SystemAnimation.cs`、`Shell/NativeMethods.cs`

---

### D-35 UI 层不换栈：WebView2 + 原始 CSS 是定案

- **结论**：UI 层维持 **WinForms 壳 + WebView2 + 原始 CSS/JS**。
  **WPF 不作为整体 UI 栈**；只有"必须原生框选复制"时，才把 WPF/原生控件当**局部**方案
  （文字条用原生控件，胶囊继续 CSS）。局部方案已实测可行。
- **为什么**：Avalonia 失败在"用自绘复刻 flex"（见 D-36）；WPF 虽然有真布局引擎，
  但要复刻 CSS 胶囊就必须**重新设计布局** —— 放弃 `fit-content` / `margin:0 auto`
  这些写法，那是"**重做**"不是"迁移"，而 CSS 那套是已经打磨好的资产。
  **除非确认"内存不可接受"（D-37 的实测否掉了这个前提），否则不要动胶囊。**
- **现状**：`VoiceMikonCSharp.WebView/`（`WebViewForm` 是壳，`Static/` 下是原样复制的
  `capsule.css` / `capsule.js` / `panel.css` / `panel.js`）

### D-36 不用自绘复刻 CSS flex 布局（Avalonia 废弃的根因）

- **结论**：**任何"用自绘复刻 CSS flex 布局"的做法都会重蹈 Avalonia 的覆辙。**
  要么用真布局引擎（Web UI / WPF 的 StackPanel），
  要么把胶囊改造成**不需要 flex 布局**的形态。
- **为什么**：`PillShape.cs`（52 KB）把 CSS `display:flex; gap:8px` 的自动排布
  翻译成**手算坐标**（`CancelCenterX = PillBorder + PillPadding + ButtonSize/2` 等）；
  宽度动画期间按钮位置靠"文字有多宽"**倒推**，而 CSS 的 flex 是按内容实际排布算。
  宽度不够时右半截被裁（`overflow:hidden` 的翻译），文字宽度一变按钮就错位 ——
  这就是"按钮叠在一起"和"点击效果差劲"的来源。
- **补充**：Avalonia 的**窗口层本身是验证通过的**（真透明、点击穿透、不激活/置顶/拖拽/动画
  全部实测过），唯一没达标的是内存 —— 那是 **Skia 渲染后端**的问题，不是窗口层的问题。
  废弃的是"自绘复刻 CSS"这条路，不是整个方案。
- **现状**：`VoiceMikonCSharp.Ui` 已整体删除（2026-12-02），UI 层现在是 `VoiceMikonCSharp.WebView`

### D-37 换栈省内存这件事不成立

- **结论**：**D4（为内存换栈）失去依据，维持 WebView2 不动。**
- **实测**（同机同口径，2026-12-02）：

  | 指标 | master（Python） | csharp（C#） |
  |---|---|---|
  | 进程数 | 8（1 + 7 WebView2） | 7（1 + 6 WebView2） |
  | 工作集 WS | 375.1 MB | **372.1 MB**（基本持平） |
  | └ 其中 WebView2 | 217.1 MB | **308.5 MB**（反而更大） |
  | 私有内存 | 1420.0 MB | **167.6 MB** |
  | └ 主进程 | 1173.1 MB（8 天累积，不宜直接对比） | **15.3 MB** |
  | 独占显存 | 20.8 MB | **15.9 MB** |
  | 启动到空闲 | — | 158 ms（`WaitForInputIdle`） |

- **为什么**：WebView2 的开销是 **Chromium 多进程模型的固有成本**，两个版本一样躲不掉。
  换栈的收益上限就是那 ~210 MB 内存 + ~20 MB 显存（当时用户跑的是网络后端，
  模型根本没加载；若切回 `local`，Qwen3-ASR 0.6B/1.7B 才是显存大头，UI 层的账依然无关紧要）。
  真正省下来的是主进程，但 master 那个 1173 MB 含 8 天累积，不能全算功劳。
- **注意**：复现内存统计时要**按 `--user-data-dir` 分组**，只统计本项目自己的进程 ——
  本机还有别的应用也在用 WebView2，不分组会数到别人的头上。

### D-38 窗口尺寸固定，不参与视觉

- **结论**：窗口只负责"**往哪摆**"和"**裁哪块**"，内容自己在里面排。
  球固定待在窗口**底边居中**。
- **为什么**：高度一变（文字条出现/变长），球就会在屏幕上跑位。
- **现状**：`WebView/Placement.cs`（`OrbWindowPosition` 收 `winW` / `winH` / `insetY` / `orbSize`）

### D-39 两条线同根：`master`（C#）与 `python` 的共同祖先是 `asr-base`

- **结论**：`master` 和 `python` 都从 `asr-base`（只有 `asr/` 的 init 提交）长出来。
  `git log python..master` / `git log master..python` **可以直接用**；
  `git diff python master -- asr/ src/voice_mikon/engines/ python/asr_server/`
  能看到同一份 ASR 在两边分道扬镳之后各自长成了什么样。
- **历史**：2026-12-02 之前两条线**无共同祖先**（各自独立 init），做功能差异对比
  不能依赖 `git log`。后来用 `git filter-repo` 重写了历史：造出 `asr-base`，
  把 `python` 分支的 `asr/` 路径在"改名 engines/"那一步搬进包、把 `master` 的
  `asr_server.py` 从手抄副本改成 import 共享 `asr/`。重写前的原样留在
  `backup/master` / `backup/csharp`（回滚锚点，确认无误后可删）。
- **`asr/` 在两边的去向**：
  - `python` 分支：`asr/` 在「asr/ 改名 engines/」那一步被搬进 `src/voice_mikon/engines/`，
    之后独立演进（加了 `base.py` / `streaming.py` / `vad.py` / `minimax.py` 等）。
  - `master`（C#）：`asr/` 一直在仓库根，`python/asr_server/asr_server.py` 直接 import；
    本分支在它上面多了两处演进（`load()` 先查本地权重目录、`transcribe()` 加 `context`），
    这两处 Python 版后来也长出来了，可以 merge 回去。
- **已完成**：原待核对的 4 条行为差异（`等键提示` 多层文案 / `注入改等松键策略` /
  `识别完成瞬间即用最终文本更新预览位` / `面板推送走 snake_case + 就绪时补推全量`）
  **已全部落地** —— 分别在 `Core/Presentation/VoiceBarPresenter.cs`、
  `Core/Inject/Injector.cs`、`Core/Controller/CoreController.Recording.cs`、
  `WebView/CapsuleWindow.cs`。

### D-40 自有代码 MIT、OpenType 衍生部分 AGPL、编译产物整体 AGPL

- **结论**：本仓库**按目录（MIT）与按文件（AGPL）两级**切授权：
  - **MIT**：`src/VoiceMikonCSharp.Core/` `Shell/` `Engines/` `Audio/`、`asr/`、
    `python/asr_server/`、`companions/QrScanner/` —— 零 OpenType 内容；
  - **AGPL-3.0**：`src/VoiceMikonCSharp.WebView/`（`Static/` 衍生自 OpenType）、
    `src/VoiceMikonCSharp.App/`、`docs/` `archive/`；
  - **编译产物**：`dotnet publish` 出来的 `VoiceMikon.exe` 及其全部依赖文件**整体 AGPL**
    （它含 `WebView/Static/`）；`QrScanner.exe` 是独立可执行文件，单独 MIT。
  - 切分边界是**文件级**的（`Static/` 下 5 个文件），**不是项目级**的 ——
    `WebView/*.cs` 自有，但因嵌入 Static，整个程序集按 AGPL。
- **为什么**：**用户决定**。再授权是**单向门** —— AGPL → MIT 可以（版权人自己持有版权，
  可以对自有部分另行授权），MIT → AGPL 不可以（已经发出去的授权收不回）。
  所以切之前必须把边界画精确，否则一次"顺手再授权"就把已发布的 MIT 变成违约。
  同时**尊重 OpenType**：它的衍生内容保持 AGPL，不因为"只是抄了几段 CSS"就当自有代码处理；
  为此在 5 个文件的头部**精确标注**搬了什么、自有什么 —— 含糊的"移植自 OpenType"
  既对上游不诚实，也对下游（想复用自有部分的人）没用。
- **现状**：[`NOTICE.md`](../NOTICE.md) §1 的授权表 + 「OpenType 衍生范围」清单；
  各 MIT 目录内有一份 `LICENSE`（首行说明该目录为何是 MIT）；根目录 `LICENSE`（AGPL 全文）
  与 `LICENSE-MIT`（MIT 全文）并存。

### D-41 日志与路径在 `Utils`，不在 Core：横切关注点住依赖图的最底层

- **结论**：`Log` / `Paths` 住在叶子项目 **`VoiceMikonCSharp.Utils`**
  （不引用任何 `VoiceMikonCSharp.*`，MIT），所有项目 `→ Utils`。
  下游**不许**用 `Trace.WriteLine` 自己打日志，也不许在 Core 留转发壳。
- **为什么**：`Core` 是业务层（状态机 / presenter / 注入 / 配置），但日志和路径是**横切关注面** ——
  每一层都要用，不该住在依赖图的中间。以前它们在 Core，而依赖方向是 `Core → Shell + Engines`，
  下游**碰不到**，只能各自 `Trace.WriteLine("[asr.xxx] …")`（Engines 15 处、Shell 3 处）——
  `Trace` 默认没有监听器，Release 下这些日志**哪都不去**。
  `Paths` 的错位还直接产生过一个 bug：`MinimaxBackend.ResolveDataDir()` 是 `Paths.DataDir` 的
  **残缺副本**（少了"向上找仓库根"那一步，开发目录下指向不同的 `data/`），
  `AppHost` 靠注入 `dataDir` 绕过它。搬家后副本和注入都删了。
- **重构的理由是架构位置，不是测试覆盖**。"有测试在用"只证明它能跑，不证明它放对了。
  搬家后没有为保住任何测试而保留对 Core 的反向依赖。
- **日志格式比 Python 多一段 logger 名**：`[HH:mm:ss] LEVEL [asr.net] message`。
  Python 版（和 K1 翻译的 C# 版）是 `[时间] 级别 消息`，logger 名收下但不输出 ——
  以前下游靠方括号前缀分来源，迁到统一 logger 后前缀没了，不输出名字就分不清是哪一层打的。
  只留 `voice_mikon.` 之后的最后一段，不让行太长。
- **级别按代码里原有的书面意图定**，不按通用规则硬套：
  `FullPassEngine` 的 partial 回调保持 Debug（原注释："升到 WARNING 只会刷屏"）；
  `SentencePreviewEngine` 的预览句保持 Info（原注释："真机日志里要能直接看到分句在出字"）。
- **现状**：`src/VoiceMikonCSharp.Utils/`（`Log.cs` / `Paths.cs` / `LICENSE`）；
  `AGENTS.md`「依赖方向」里的 `Utils` 行；`NOTICE.md` §1 表。

---

## 5. Panel 层

### D-32 提示语按级别配色（`NoticeLevel` 三档）

- **结论**：`PanelSnapshot.NoticeLevel` 三档（`info` / `warning` / `error`），
  UI 层只管上色：error → `--danger`、warning → `--warn`、info → `--text2`。
- **为什么**：Python 版的 `.notice` 只有 `--text2` 一个颜色，但"切后端失败"和"正在切换"
  用同一个颜色，用户分不出轻重。级别是通知本身带的（`Notification.Level`），
  翻译层顺手带过去 —— 跟"显示状态的唯一出口"是同一条原则。
  代价：与 Python 版有一处可见差异。
- **现状**：`Core/Presentation/PanelPresenter.cs`

### D-33 提示语的生命周期：两层各管一半

- **结论**：窗口（怎么呈现）起 8 秒计时器，淡掉后抛 `NoticeExpired`；
  装配层转给 presenter 的 `ClearNotice()`（事实归零），快照里的提示语才真正清空。
- **为什么**：如果只在窗口里清，下次 core 推快照时提示语又回来了（快照里还带着它），
  用户会看到"已经消失的提示语又冒出来"。反之如果只在 presenter 里清，
  就没有人管"什么时候淡" —— 那是呈现的事，不该进翻译层。
  这也是为什么 `ClearNotice()` 是 presenter 上**多出来的一个方法**。
- **现状**：`WebView/PanelWindow.cs`（`NoticeExpired`）、`Core/Presentation/PanelPresenter.cs`（`ClearNotice`）

### D-34 `panel_geometry` 只认 `"x,y,w,h"`，换算留在 UI 层

- **结论**：`PanelGeometry` 是纯函数，只认 `"x,y,w,h"` 四个整数；
  逻辑像素 ↔ 物理像素的换算放在窗口里（`RenderScaling`），
  读用 `GeometryProvider`、写用 `GeometrySaver`（UI 层不直接碰 `Config`）。
- **为什么**：Python 版存的是逻辑像素（"换一台缩放率不同的显示器时位置还能落在合理的地方"），
  格式不能改。而 Avalonia/Window 的 `Position` 是**物理**像素，边界上要换算 ——
  **换算属于"怎么摆"，留在 UI 层；格式属于"怎么存"，留在纯函数里**。
- **现状**：`WebView/PanelGeometry.cs`、`Core/Config.cs`

---

## 6. 已知缺口（**还没解决的问题**，改到那儿时注意）

### G-01 面板的 21 个 token 没有自动化测试守着

- **状态**：**仍未解决**。
- **缺口**：`panel.css` 的 21 个 token 抄进 `PanelTheme`，但**只手工核对过一遍**，
  没有变成测试。以后有人改 `panel.css` 而忘了改 `PanelTheme`，不会被自动发现。
  （胶囊那边有 `tests/VoiceMikonCSharp.TokenCheck` 兜着，面板这边没有。）
- **为什么还没做**：`TokenCheck` 是**胶囊专用**的（它硬编码了 `capsule.css` 的三块选择器与
  两张 palette 的键集合）。面板的 CSS 结构不同（`:root` 是浅色，深色在 `[data-theme]`
  与媒体查询两处），要复用得先把它改成"多一份 CSS + 多张表"的通用形态。
- **现状**：`WebView/` 下的面板主题、`tests/VoiceMikonCSharp.TokenCheck/`

### G-02 `Dpi.SetDpiAwareness()` 的退化分支返回档位不准

- **状态**：**仍未解决**（不影响实际生效的 DPI 模式，只是日志字样）。
- **缺口**：`Core/Interop/Dpi.cs` 里 `SetProcessDpiAwareness(2) == 0` 被当成"成功"，
  但 MSDN 说它失败时返回的也是 0（`DPI_AWARENESS_INVALID`）。
  主路径 `SetProcessDpiAwarenessContext(PER_MONITOR_AWARE_V2)` 成功时不会走到这里。
- **为什么还没改**：实际生效的 DPI 模式由 Windows 决定，返回字符串只是诊断信息；
  为了一个日志字样去动代码不值当 —— 但记在这里，免得以后看到 "system" 误判。
- **现状**：`Core/Interop/Dpi.cs`

### G-03 二维码工具的 5 条待决事项

- **状态**：**待决**（K7 当时列下、还没定的）。
- **待决清单**：
  1. **一次解几个码** —— Python 版能解多个，C# 版目前用 `MultiFormatReader.decode` **只解一个**。
     ZXing 有 `GenericMultipleBarcodeReader` / `BarcodeReaderGeneric.DecodeMultiple` 可补，
     但截图场景里一个框通常只有一个码，多码检测反而容易误报。（倾向先不补。）
  2. **发布形态** —— 现在复制的是 **framework-dependent** 的 `QrScanner.exe`，
     目标机器得装 .NET 10 runtime。要不要改成自包含发布？代价是往 App 输出目录多塞
     几十 MB runtime。
  3. **工具缺失时的提示方式** —— 现在是主程序发通知，Python 版是弹窗。
     通知会不会太轻（用户点完菜单没反应，容易以为程序卡住）？
  4. **要不要也加到托盘菜单** —— 现在「二维码扫描」只在**球菜单**里（与 Python 一致），
     但托盘是更"随手可点"的地方。
  5. **二维码菜单项的 hover 观感** —— 现在与"设置"项完全同色，要不要单独的 hover 配色？
- **现状**：`companions/QrScanner/`、`App/Gui/GuiHost.cs`

### G-04 `DragSession.OrbPlacement` 跨屏拖拽的夹取边界按错屏的缩放算

- **状态**：**已知，不修**（2026-12-04 用户拍板"那就算了"）。
- **缺口**：`OrbPlacement` 用 `CurrentScale()`（**窗口所在屏**的缩放）配
  `WorkAreaAt(ox, oy)`（**球所在屏**的工作区）。跨屏拖拽的**中间态**
  （窗口还在副屏、球已过界到主屏）两者不同屏，于是 `Placement.ClampOrbPosition`
  里的 `sizePhys` / `edge` / `head` 全按旧屏缩放算，夹取边界偏几个像素。
- **为什么还没修**：实测影响约 **2px**（夜间 T6：目标 (1500,1200)，实际 (1500,1198)），
  而且只在跨屏拖拽的中间态出现。修它要重新设计"拖拽中窗口尺寸会随系统
  WM_DPICHANGED 变化"这套语义，风险大于收益。
- **与已修的 M7 的区别**：同型的 `CapsuleWindow.PlaceOrb()` **已修** —— 它更严重，
  偏差达 **63×65 物理像素**（窗口在主屏创建、目标屏是副屏时，尺寸与 scale 不同屏）。
  两者根因相同，但 `PlaceOrb` 是"启动还原"（一次性、可复现），`OrbPlacement` 是
  "拖拽中"（瞬态、窗口尺寸还在变）。
- **现状**：`WebView/DragSession.cs`（`OrbPlacement`）

---

## 7. 已失效的结论（**别照着做**）

### X-01 Avalonia 时代的 UI 实现约定

- **状态**：**已随代码删除而失效**。
- **失效的内容**：Avalonia 版 UI 层的这些约定现在**没有对应代码**了 ——
  `CapsuleWindow.axaml` 的 `Padding="8,10,8,10"`（CSS 两值简写 vs Avalonia 的"左,上"顺序）、
  `Window.Width` / 根控件 `Width` 同设 512、`SetAllowActivation` 的按下临时激活、
  `OverlayWindow.HitRegions` 与 `CapsuleWindow.BuildHitRegions` 的命中区、
  `DragGeometry` 的拖拽换算链、`ToggleSwitch` 的自写模板与 `KnobTransitions`。
- **为什么失效**：`VoiceMikonCSharp.Ui`（Avalonia 11）整体删除，UI 层换成 **WebView2 + 现有 CSS**
  （CSS 一个数不改，视觉照搬原则见 `AGENTS.md` 原则 2）。
  废弃的**根因分析**见本文 **D-36**（原始记录在 `archive/tasks/handoff-ui-stack.md` §2.3）。
- **注意**：上面 D-28 ~ D-31 是**迁移到 WebView2 之后**重新确认过的结论，与本节不是一回事。
