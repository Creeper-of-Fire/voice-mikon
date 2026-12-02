# voice-mikon

Windows 全局语音输入。按一次全局热键（或点一下悬浮球）开始说话，识别出的文字
直接打进当前光标位置 —— 和手机输入法的语音键一样，但识别可以完全不出本机。

本仓库有两条线，**同根**：

| 分支 | 实现 | 说明 |
|---|---|---|
| `master`（本分支） | **C# / .NET 10 / WebView2** | 日常在用的那一版 |
| `python` | Python + pywebview | 上一代实现，仍是 `master` 的参照（视觉 / 配置 / 行为口径都以它为准） |
| `asr-base` | 只有 `asr/` | 两条线的**共同祖先**：Qwen3-ASR 引擎封装，零主程序依赖 |

`git log python..master` 能直接看两条线分道扬镳之后各自长成了什么 ——
`asr/` 在 `python` 那边被收进了 `src/voice_mikon/engines/`，在本分支里被
`python/asr_server/asr_server.py`（子进程管道壳）直接 import。

> **许可证（按目录划分，边界与理由见 [`NOTICE.md`](NOTICE.md)）**：
>
> - **自有代码 MIT**：`src/VoiceMikonCSharp.Utils/` `src/VoiceMikonCSharp.Core/` `Shell/`
>   `Engines/` `Audio/`、`asr/`、`python/asr_server/` —— 零 OpenType 内容，各目录内有一份
>   `LICENSE`（全文见 [`LICENSE-MIT`](LICENSE-MIT)）。
> - **AGPL-3.0-or-later**：`src/VoiceMikonCSharp.WebView/`（`Static/` 衍生自
>   [OpenType](https://github.com/ct-jyjntc/opentype-public)，同为 AGPL-3.0）与
>   `src/VoiceMikonCSharp.App/`；**编译产物 `VoiceMikon.exe` 整体按 AGPL-3.0 分发**
>   （全文见 [`LICENSE`](LICENSE)）。
> - **MIT**：`companions/QrScanner/` —— 独立进程工具，零 import（见其目录内 LICENSE）。
> - **不可商用**：托盘表情图标是 TYPE-MOON 的 IP。

## 这是什么

- **录音胶囊**：按热键后弹出一颗胶囊 —— 上方是实时识别文字，下方是真实电平
  驱动的波形条和计时；说完再按一次，文字自动贴进光标处。左边一颗 ✕，随时反悔。
- **悬浮球**：屏幕角落常驻一颗小球，点它原地展开成胶囊开始录音，拖它挪位置。
  右键菜单：设置 / 二维码扫描 / 退出。
- **两种识别后端**（互斥，面板一键切换）：
  - `local` 本地 [Qwen3-ASR](https://github.com/QwenLM/Qwen3-ASR)（0.6B / 1.7B，GPU，
    音频不出本机）—— **走 Python 子进程**，C# 主进程不背 torch
  - `minimax` MiniMax 网络接口（不占显存，音频会上传；需 `MINIMAX_API_KEY`）
- **界面形态四档**：`orb` / `resident` / `on_demand` / `headless`。
- 其它：热词（context biasing）、主题三档、剪贴板借还（面板「归还」开关可关掉）、
  焦点保护（识别那 1 秒里切了窗口，文字贴到**识别完成时**看着的窗口）。

## 目录结构

```
src/VoiceMikonCSharp.Utils/       横切：日志 / 运行时路径（叶子项目，所有项目都引用它）
src/VoiceMikonCSharp.Shell/       窗口层（WinForms 壳 + 全部 Win32 P/Invoke：透明 / 不激活 / 置顶 / 穿透 / 托盘 / DPI）
src/VoiceMikonCSharp.Core/        状态机 / 两个 presenter / 注入 / 剪贴板 / 配置 / 通知中心
src/VoiceMikonCSharp.Audio/       录音（NAudio WASAPI）/ 设备挑选 / 底噪估计 / 录音留存
src/VoiceMikonCSharp.Engines/     识别引擎：本地（拉 Python 子进程）/ MiniMax 网络 / VAD / DSP
src/VoiceMikonCSharp.WebView/     UI 层：WinForms 壳 + WebView2 + 原始 CSS/JS（Static/ 下一字不改）
src/VoiceMikonCSharp.App/         GUI 入口 + 托盘装配 + --headless 自检 + --mock 假后端
asr/                              共享 ASR（Qwen3-ASR 引擎封装；与 python 分支的共同祖先 asr-base 同源）
python/asr_server/                本地推理子进程（named pipe IPC；import asr/，协议见其 README）
companions/QrScanner/             二维码扫描（附属工具：独立进程，WinForms + ZXing.Net；见其 README）
tests/                            只留纯计算 / 无头的测试（见「测试」）
docs/                             core-api.md（presenter 契约）+ decisions.md（决策台账）
archive/                          可行性验证壳 + k1–k7 过程记录（冻结，不是设计参考）
assets/third-party/               第三方素材（玉藻前图标等，不可商用）
data/                             运行时数据：配置 / 日志 / 录音留存（portable，不进 git）
```

依赖方向：`Engines` 与 `Shell` 不引用本仓库任何项目；`Core → Shell + Engines`；
`Audio → Core`；`WebView → Core + Shell`；`App` 装配一切。详见 [`AGENTS.md`](AGENTS.md)。
`companions/` 下的附属工具**不在这个依赖图里**（零 import：主程序只经 `Process.Start`
拉起它）。`asr/` 是纯 Python 包，只被 `python/asr_server/asr_server.py` import。

## 运行方式

```powershell
# GUI（双击 src/VoiceMikonCSharp.App/bin/Release/net10.0-windows/VoiceMikon.exe 也一样）
dotnet run --project src/VoiceMikonCSharp.App

# 无头自检：装配 core，等引擎就绪后干净退出
dotnet run --project src/VoiceMikonCSharp.App -- --headless --mock --timeout 60

# 覆盖后端 / 配置文件（一次性覆盖，不写回 config.json）
dotnet run --project src/VoiceMikonCSharp.App -- --backend minimax
dotnet run --project src/VoiceMikonCSharp.App -- --config D:\path\to\config.json
```

| 参数 | 说明 |
|---|---|
| `--headless` | 无头**自检**：不起 GUI，等引擎就绪后退出。退出码 **0** = 就绪，**2** = 引擎加载失败 / 超时 |
| `--timeout <秒>` | 等引擎就绪的上限（默认 300） |
| `--backend local\|minimax` | 覆盖配置里的后端（**不写回配置文件**） |
| `--config <路径>` | 覆盖配置文件路径（优先级：`--config` > `data/config.json` > 内置默认值） |
| `--mock` | 本地后端走 mock 模式：**不加载真模型**，子进程不 import torch / qwen_asr |

- 未知参数**照旧忽略、不报错**（对齐 Python 版的 `parse_known_args`）。
- GUI 形态是 `WinExe`：双击运行时没有控制台窗口。从 cmd / PowerShell 启动时输出照常可见；
  用 PowerShell 的 `&` 直接跑 WinExe 时 **PowerShell 不会等它** ——
  要等退出码请用 `Start-Process -Wait -PassThru`。
- 配置里的 `ui_mode = "headless"` 也会走控制台路径。

## 配置

- 路径：`data/config.json`（`VOICE_MIKON_HOME` / `VOICE_MIKON_CONFIG` 可覆盖）。
- **JSON 字段名与 Python 版逐字一致**（`hotkey` / `model_root` / `save_recordings` …），
  `python` 分支的 `data/config.json` 直接能用。

### 唯一一处口径不同：`input_device`

| | Python 版 | 本版 |
|---|---|---|
| 记的是什么 | PortAudio 的**全局设备索引**（输出设备也占号） | NAudio 的**采集端点列表内序号** |

NAudio 没有"全局设备索引"这个概念，硬凑一张映射表反而更不可靠（枚举顺序也不保证稳定）。
**后果**：从 Python 版拷过来的 `input_device` 数值不能直接沿用 ——
**首次要重选一次设备，或者先留 `null`（= 自动挑选）**。详见 [`docs/decisions.md`](docs/decisions.md) D-01。

### 主要配置项

| 键 | 默认 | 说明 |
|---|---|---|
| `hotkey` | `ctrl+alt+space` | 全局热键 |
| `model` | `0.6B` | 本地模型规格（`0.6B` / `1.7B`） |
| `model_root` | 空 | 本地权重根目录；权重在 `<model_root>/Qwen3-ASR-<tag>` |
| `backend` | `local` | `local` / `minimax` |
| `minimax_model` / `minimax_base_url` | `asr-1.0` / `https://api.minimax.cn` | 网络后端 |
| `input_device` | `null` | 采集端点序号（见上）；`null` = 自动挑选 |
| `device_hints` | `["USB"]` | 自动挑麦克风时优先匹配的名称子串 |
| `sample_rate` | `16000` | 送进模型的采样率（重采样在引擎内部做） |
| `max_duration` | `120.0` | 单次录音上限（秒），到点自动停并发 `recording_timeout` 通知 |
| `save_recordings` | `true` | 每轮录音结束后把原始音频存成 WAV（调试用） |
| `language` | `null` | `null` = 自动检测语种 |
| `hotwords` | `[]` | 词表（与 `data/hotwords.txt` 合并） |
| `preview_vad` | `silero` | 预览断句的判定层（`silero` / `energy`）；**只影响预览** |
| `restore_clipboard` | `true` | 识别后要不要把原剪贴板内容还回去（面板「归还」开关） |
| `trailing_space` | `true` | 注入时补不补末尾空格 |
| `panel_geometry` | 空 | 面板位置记忆（`"x,y,w,h"`，逻辑像素，格式与 Python 版一致） |
| `show_tray` | `true` | 要不要显示托盘图标 |
| `theme` | `auto` | `auto` / `light` / `dark` |
| `ui_mode` | `orb` | `orb` / `resident` / `on_demand` / `headless` |
| `show_preview` | `true` | 录音时显示实时预览文字条 |
| `orb.geometry` / `orb.monitor` | 空 | 悬浮球位置记忆（拖球松手后写，格式与 Python 版一致） |
| `log_level` | `INFO` | 日志级别 |

- **API key 不进配置文件**：`MINIMAX_API_KEY` 环境变量优先，`data/.env` 兜底。
- 未知键 → warning + 忽略；已知键类型对不上 → warning + 用默认值顶上。**不崩**。
- 词表在 `data/hotwords.txt`（一行一词，`#` 开头是注释），实时热加载，改完立即生效。

## 本地推理

- **共享 ASR**：`asr/` 是 `asr-base` 分支的 Qwen3-ASR 引擎封装（`ASREngine`：加载 / 切换 /
  卸载 / 推理），**零主程序依赖**，`python` 分支与本分支都从它长出来。本分支在它上面
  多了两处演进（`load()` 先查本地权重目录、`transcribe()` 加 `context` 参数）。
- **子进程**：`python/asr_server/asr_server.py` 是一层**管道壳** —— 命名管道、行式 JSON 协议、
  int16 裸帧 → ndarray、热词合并（本分支独有）；模型加载与推理直接 `import asr`。
- **依赖**：系统 python + `torch` + `qwen-asr`（官方包）+ `numpy`。
  C# 侧默认用 `python`，可用环境变量 `VOICE_MIKON_CSHARP_PYTHON` 覆盖。
- **权重**：`<model_root>/Qwen3-ASR-<tag>`。**只认本地目录，绝不联网下载**；
  缺了就明确报错指路（下载命令，或把后端切成 `minimax`）。
- **IPC**：Windows 命名管道 `\\.\pipe\voice-mikon-csharp-asr-{进程ID}-{8 位随机}`，
  控制消息是一行 UTF-8 JSON，音频是紧随其后的 int16 小端裸帧。
  **协议定稿见 [`python/asr_server/README.md`](python/asr_server/README.md)**。

## 测试

**只留"有对错规范"的测试**：纯计算、协议编解码、无头控件断言。

| 项目 | 内容 |
|---|---|
| `tests/VoiceMikonCSharp.Core.Tests` | 配置读写 / 电平映射 / 面板 presenter / 附属工具路径定位 |
| `tests/VoiceMikonCSharp.Audio.Tests` | 底噪估计 / WAV 落盘 |
| `tests/VoiceMikonCSharp.Engines.Tests` | 重采样 / VAD / 分句状态机 / IPC 协议（会真的拉起 `asr_server.py`）/ 网络后端 |
| `tests/VoiceMikonCSharp.WebView.Tests` | 命中区几何 / 摆位 / 显示状态序列化 |
| `tests/VoiceMikonCSharp.Companions.Tests` | 附属工具（二维码扫描）的解码 / 框选几何 |
| `tests/VoiceMikonCSharp.TokenCheck` | `capsule.css` 的色值与 palette 逐个核对（不是测试项目，是个小程序；不一致时退出码非 0） |

共 **195 条**。**必须进项目目录跑**：

```powershell
cd tests/VoiceMikonCSharp.Core.Tests; dotnet test     # 其余同理
# 或者不进目录，直接跑 MTP 生成的可执行文件：
.\tests\VoiceMikonCSharp.Engines.Tests\bin\Release\net10.0\VoiceMikonCSharp.Engines.Tests.exe
```

> ⚠ MTP（Microsoft.Testing.Platform）项目在 .NET 10 SDK 上不能走 VSTest target，
> 官方 opt-in 是在**项目目录**放 `global.json`（`test.runner = Microsoft.Testing.Platform`）。
> 从仓库根跑 `dotnet test tests\...` 不会命中那份 `global.json`，会报
> "Testing with VSTest target is no longer supported by Microsoft.Testing.Platform"。

### 为什么不写碰桌面的测试

测试**不注入输入 / 不抢焦点 / 不写剪贴板 / 不注册热键 / 不弹窗 / 不占麦克风**。
这些行为**没有对错规范** —— 拖拽跟不跟手、托盘菜单弹出来焦点在不在、退出顺序
对不对，是"像不像"而不是"对不对"。用测试去锚定只会把当下的实现细节固化成标准。

碰桌面的集成测试（真麦克风、真剪贴板、真记事本注入）**已经删掉了**。
**真实使用就是端到端验证** —— 用户是唯一用户，天天在用。

## 与 Python 版的用户可感知差异

完整的"为什么这么定"看 [`docs/decisions.md`](docs/decisions.md)。这里只列用户能感知的：

| 方面 | Python 版 | 本版 | 为什么 |
|---|---|---|---|
| 麦克风设备号 | PortAudio 全局设备索引 | NAudio 采集端点序号 | NAudio 没有"全局索引"概念；旧 `input_device` 要重选一次 |
| `max_duration` | 死配置（录音可以无限长） | 到点自动停 + `recording_timeout` 通知 | Python 那边是漏实现 |
| 本地后端 `unload` | 只释放显存，Python 进程留着 | 连子进程一起结束 | 进程外推理下"空壳 Python 进程"没有意义 |
| 多声道混音越界 | 回绕（全幅 +32768 变成 -32768） | 饱和（clamp 到 ±32767/32768） | 回绕会产生负尖峰 |
| 复制按钮 | 胶囊自己写剪贴板 | 走 `presenter.TryCopyResult()` | UI 不直接摸剪贴板（owner 窗口那条规矩不能漏给 UI 层） |
| 托盘图标 | PIL 画 | GDI 画 + **表情图标资源**（按状态换表情） | 默认走 GDI 麦克风；资源在时改用表情图（⚠ 16px 下表情区分度低） |
| 二维码扫描 | Python tkinter 工具 | C# 独立进程（`companions/QrScanner/`） | 附属工具与主程序零 import |
| 面板关闭后 | **常驻隐藏**，再开还是同一个前端实例 | **关闭即销毁，再开重建** | Python 版必须常驻只是因为 pywebview 的 `start()` 之后不能建窗 |
| 面板提示语颜色 | `.notice` 只有一个颜色 | **按级别配色**（错误红 / 警告琥珀 / 常规灰） | "切后端失败"和"正在切换"不该同色 |
| 面板默认摆位 | 整块屏幕的右下角 | **工作区**右下角 | 任务栏在下面时面板不会被遮住 |
| 面板窗口高度 | 量内容高度再 resize | 固定 320×340 | 面板内容是固定布局，装得下 |
| 词表文件被删后 | 旧词**继续生效** | 同 Python 版（未改） | 行为一致优先；要改得两边一起改 |

两边默认热键相同（`ctrl+alt+space`），**同时跑的话后注册的那个会失败**。
要同时开，先给其中一个改 `data/config.json` 的 `hotkey`。

## `archive/` 是什么

- `archive/src/` + `archive/docs/feasibility.md`：2026-11-23 的**可行性验证壳**
  （C# + Avalonia + NativeAOT 能不能做到透明 / 不激活 / 穿透 / 拖拽）。
  **不是设计参考** —— 里面 demo 的尺寸 / 色值全是占位，视觉参数只认 `capsule.css` / `panel.css`。
  它的结论（Avalonia 窗口层可行但 Skia 内存不达标 → 后来整体废弃）见
  [`docs/decisions.md`](docs/decisions.md) D-36 / D-37。
- `archive/tasks/`：k1–k7 各阶段**过程记录** + UI 技术栈选型交接，冻结。
  想查"为什么这么定"去 [`docs/decisions.md`](docs/decisions.md)，不要去那里翻。
- 复现方法见 [`archive/README.md`](archive/README.md)。

## 构建

```powershell
dotnet build VoiceMikonCSharp.slnx -c Release
dotnet publish src/VoiceMikonCSharp.App -c Release -r win-x64
```

发布产物在 `runtime/csharp/`（`VoiceMikon.exe` + `companions/QrScanner/`），不进 git。
