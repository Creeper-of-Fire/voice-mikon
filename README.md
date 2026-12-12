# voice-mikon（rust 分支）

Windows 全局语音输入。按一次全局热键（或点一下悬浮球）开始说话，识别出的文字
直接打进当前光标位置 —— 和手机输入法的语音键一样，但识别可以完全不出本机。

**本分支是把 master（C# / .NET 10 / WebView2）重写为 Rust 的那条线。**
核心动机不是换语言，而是**把覆盖层窗口从 WebView2 换成原生渲染**。

## 三条线，同根

| 分支 | 实现 | 说明 |
|---|---|---|
| `master` | **C# / .NET 10 / WebView2** | 日常在用的那一版 |
| `rust`（本分支） | **Rust** | 覆盖层改原生 Direct2D；设置面板继续 WebView |
| `python` | Python + pywebview | 上一代实现，仍是视觉 / 配置 / 行为口径的参照 |
| `asr-base` | 只有 `asr/` | 三条线的**共同祖先**：Qwen3-ASR 引擎封装，零主程序依赖 |

## 这次重写要解决什么

覆盖层用 WebView2 踩的坑（都记在 master 的 `AGENTS.md` 里，实测踩过）：

- layered 窗口不传 surface = 鼠标完全穿透：Windows 对 layered 窗口**逐像素**看 alpha
  决定命中，只挂 `WS_EX_LAYERED` 不传 surface，整窗被当成透明，球也点不到。
- **绝不能叠色键**：色键路径每次重绘都用 GDI 抓屏拍平整窗，抓到的画面没有 alpha，
  Chromium 合成层边缘的半透明像素被压成不透明色，文字条四边长黑边。
- 真透明靠 WebView2 自己的 alpha + `SetWindowRgn` 裁命中区（不是靠透明像素）。
- `WS_EX_NOACTIVATE` 的窗口收不到键盘，所有按键只能走全局热键。
- 性能：WebView2 进程常驻。

**改原生后这些全部消失**，因为不再有 WebView 合成层。原生覆盖层的机制见
[`AGENTS.md`](AGENTS.md) 的「原生覆盖层的机制」一节。

## 目录结构

```
crates/voice-mikon-utils/     横切：日志 / 运行时路径（叶子 crate，所有 crate 都引用它）
crates/voice-mikon-core/      业务核心：状态机 / presenter / 配置 / 通知 / 电平（只定义窄接口）
crates/voice-mikon-shell/     Win32 原生：热键 / 托盘 / DPI / 显示器 / 剪贴板 / 注入
crates/voice-mikon-engines/   识别：本地（拉 Python 子进程）/ MiniMax 网络 / VAD / DSP
crates/voice-mikon-audio/     录音（WASAPI）/ 设备挑选 / 底噪估计 / 录音留存
crates/voice-mikon-overlay/   原生覆盖层：分层窗口 + Direct2D（AGPL，say-it 衍生）
crates/voice-mikon-panel/     设置面板：WebView2 + 原始 CSS/JS（AGPL，OpenType 衍生）
crates/voice-mikon-app/       装配 + 入口 + --headless 自检（AGPL）
asr/                          共享 ASR（Qwen3-ASR 引擎封装；三条线的共同祖先）
python/asr_server/            本地推理子进程（named pipe IPC；import asr/，协议见其 README）
companions/                   附属工具（与主程序零 import，独立进程）
data/                         运行时数据：配置 / 日志 / 录音留存（portable，不进 git）
```

依赖方向：`voice-mikon-utils` 是叶子；`voice-mikon-core → voice-mikon-utils`；`voice-mikon-shell` / `voice-mikon-engines` /
`voice-mikon-audio` / `voice-mikon-overlay` / `voice-mikon-panel` 各自 → `voice-mikon-core + voice-mikon-utils`；
`voice-mikon-app` 装配一切。详见 [`AGENTS.md`](AGENTS.md)。

## 运行方式

```powershell
# GUI
cargo run -p voice-mikon-app

# 无头自检：装配 core，等引擎就绪后干净退出
cargo run -p voice-mikon-app -- --headless --mock --timeout 60

# 覆盖后端 / 配置文件（一次性覆盖，不写回 config.json）
cargo run -p voice-mikon-app -- --backend minimax
cargo run -p voice-mikon-app -- --config D:\path\to\config.json
```

| 参数 | 说明 |
|---|---|
| `--headless` | 无头**自检**：不起 GUI，等引擎就绪后退出。退出码 **0** = 就绪，**2** = 引擎加载失败 / 超时 |
| `--timeout <秒>` | 等引擎就绪的上限（默认 300） |
| `--backend local\|minimax` | 覆盖配置里的后端（**不写回配置文件**） |
| `--config <路径>` | 覆盖配置文件路径（优先级：`--config` > `data/config.json` > 内置默认值） |
| `--mock` | 本地后端走 mock 模式：**不加载真模型**，子进程不 import torch / qwen_asr |
| `--replay <wav>` | 用 WAV 文件代替麦克风 |

- 未知参数**照旧忽略、不报错**（对齐 Python 版的 `parse_known_args`）。
- 配置里的 `ui_mode = "headless"`（且没给 `--headless`）是**无界面常驻服务**：不建窗口 / 托盘，
  **照常注册全局热键**（否则没法触发录音），等 Ctrl+C 后按顺序收尾 —— 它不是自检，不会"就绪即退出"。

## 配置

- 路径：`data/config.json`（`VOICE_MIKON_HOME` / `VOICE_MIKON_CONFIG` 可覆盖）。
- **JSON 字段名与 Python / C# 版逐字一致**（`hotkey` / `model_root` / `save_recordings` …），
  master 分支的 `data/config.json` 直接能用。
- **API key 不进配置文件**：`MINIMAX_API_KEY` 环境变量优先，`data/.env` 兜底。
- 未知键 → warning + 忽略；已知键类型对不上 → warning + 用默认值顶上。**不崩**。
- 词表在 `data/hotwords.txt`（一行一词，`#` 开头是注释），实时热加载，改完立即生效。

### ⚠ 与 master 的三处口径差异

| | master（C# 版） | 本分支 |
|---|---|---|
| `hotkey` 默认值 | `ctrl+alt+space` | **`ctrl+alt+v`** |
| `backend` 默认值 | `local` | **`minimax`** |
| 管道名前缀 | `voice-mikon-csharp-asr-…` | `voice-mikon-rust-asr-…` |

热键不同是因为**两条线会同时跑**（渐进迁移 + 回退开关），同一个热键后注册的那个会失败。
要同时开，先给其中一个改 `data/config.json` 的 `hotkey`。

后端默认走远程是用户拍板的：本地后端要求 `model_root` 指到已下载的 Qwen3-ASR 权重，
没配就每次启动都报错指路；默认远程的话装完就能用，不会总被「没下载模型」提醒。
要用本地模型把 `backend` 改成 `local` 并配好 `model_root` 即可。

## 本地推理

- **共享 ASR**：`asr/` 是 `asr-base` 分支的 Qwen3-ASR 引擎封装（`ASREngine`：
  加载 / 切换 / 卸载 / 推理），**零主程序依赖**。
- **子进程**：`python/asr_server/asr_server.py` 是一层**管道壳** —— 命名管道、行式 JSON
  协议、int16 裸帧 → ndarray、热词合并；模型加载与推理直接 `import asr`。
- **依赖**：系统 python + `torch` + `qwen-asr`（官方包）+ `numpy`。
  Rust 侧默认用系统 `python`，可用环境变量 `VOICE_MIKON_RUST_PYTHON` 覆盖。
- **权重**：`<model_root>/Qwen3-ASR-<tag>`。**只认本地目录，绝不联网下载**；
  缺了就明确报错指路（下载命令，或把后端切成 `minimax`）。
- **IPC**：Windows 命名管道 `\\.\pipe\voice-mikon-rust-asr-{进程ID}-{8 位随机}`，
  控制消息是一行 UTF-8 JSON，音频是紧随其后的 int16 小端裸帧。
  **协议定稿见 [`python/asr_server/README.md`](python/asr_server/README.md)**。

## 许可证

按目录划分，边界与理由见 [`NOTICE.md`](NOTICE.md)：

- **自有代码 MIT**：`voice-mikon-utils` `voice-mikon-core` `voice-mikon-shell` `voice-mikon-engines` `voice-mikon-audio`、
  `asr/`、`python/asr_server/`、`companions/`
- **AGPL-3.0-or-later**：`voice-mikon-overlay`（say-it 衍生）、`voice-mikon-panel`（OpenType 衍生）、
  `voice-mikon-app`；**编译产物整体按 AGPL-3.0-or-later 分发**
- **不可商用**：托盘表情图标是 TYPE-MOON 的 IP
