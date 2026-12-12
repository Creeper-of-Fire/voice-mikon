# voice-mikon（rust = Rust 重写版）

Windows 全局语音输入：按热键说话 → 文字注入光标处。本分支是 **Rust** 实现；
`master` 是 C# / .NET 10 / WebView2（日常在用）；`python` 是上一代 Python 实现；
`asr-base` 是三条线的共同祖先。

**重写动机不是换语言，是把覆盖层窗口从 WebView2 换成原生渲染。** 设置面板继续用 WebView。

本文件只写**从代码推导不出来的东西**：数据流动的约定、用户拍板的规矩、项目特有的取舍。
技术细节（Win32 用法、动画参数、C# 对照）去看代码注释与 `master` 分支的对应文件。

portable 约定见上级目录 `../AGENTS.md`。

## 数据流动（唯一不可妥协的部分）

**为什么这条最重要**：依赖写反、配置存两份、UI 绕过 presenter 直调 controller——
**编译器一个字都不会报**，但架构已经坏了。所以这些约定必须写死。

### 依赖方向（单向，不许反向 / 成环）

```
voice-mikon-utils     ← 叶子，不引用本仓库任何 crate（路径 / 日志）
voice-mikon-core      → voice-mikon-utils
voice-mikon-shell     → voice-mikon-core + voice-mikon-utils
voice-mikon-engines   → voice-mikon-core + voice-mikon-utils
voice-mikon-audio     → voice-mikon-core + voice-mikon-utils
voice-mikon-overlay   → voice-mikon-core + voice-mikon-utils
voice-mikon-panel     → voice-mikon-core + voice-mikon-utils
voice-mikon-app       → 全部
```

### `voice-mikon-core` 不认识任何具体实现（trait 倒置）

业务核心只定义窄接口（`AsrBackend` / `Recorder` / `LevelSource` / `DrainableRecorder`
/ `MicProbe` / `Clipboard` / `Injector`），实现由 `voice-mikon-shell` / `voice-mikon-audio` / `voice-mikon-engines`
注入。**`voice-mikon-core` 的 `Cargo.toml` 里只允许有 `voice-mikon-utils`。**

热键 / 托盘 / 覆盖层窗口 / 面板窗口**不在 trait 里** —— 它们不是业务核心的依赖，
由装配层 `voice-mikon-app` 直接驱动。

### 每种数据只有一个真相源

| 数据 | 唯一出处 |
|---|---|
| 配置 `Config` | 一个 `Arc<Mutex<Config>>`，全仓共用 |
| 显示 mode 字符串 | `voice-mikon-core/src/protocol.rs` |
| dwell 表（终态停多久） | `voice-mikon-core/src/protocol.rs` |
| 通知 kind | `voice-mikon-core/src/controller/kinds.rs` |
| 通知字段名 | `voice-mikon-core/src/notify.rs` 的 `FIELD_*` |
| 热键字符串解析 | `voice-mikon-core/src/hotkey_binding.rs` |
| 视觉数值 | `voice-mikon-overlay/src/look.rs` + `orb.rs`（取自 `capsule.css`） |

**新增一个 kind / mode / 配置项时，改那一份，不要在别处硬编码字符串。**

### UI 只经 presenter，UI 只"演"不"决策"

- **显示状态的唯一出口是 `VoiceBarPresenter` 的事件**；UI 不许自己判断业务状态。
- **"何时发生"归 presenter**（dwell 表）；**"如何呈现"归 UI**（动画）。
  UI **不许自己写收回定时器**。
- 录音 / 识别 / 注入归 `voice-mikon-core`；命中区 / 焦点 / 穿透归宿主层；配色 / 尺寸 / 动画时长归前端。
- **事件在触发它的那条线程上发出**，消费方自己负责跨线程派发；**不许在事件回调里同步等控制器**。
- 托盘 / 热键可以直接调 `CoreController` 的**公开方法**（它们是输入源不是展示层），
  但**不许读它的私有状态**。

### 装配顺序（每一步都不能换位置）

1. DPI 感知 —— 必须在**任何窗口**创建之前
2. 剪贴板 owner 窗口 —— **必须在主线程**（owner 窗口销毁时 Windows 连带清空剪贴板）
3. 配置 + 日志
4. 通知出口
5. controller
6. presenter（`install()`）
7. 覆盖层 / 面板窗口
8. 热键（独立线程；注册失败只发 warning）
9. 引擎启动（后台，主流程不阻塞）

### 退出顺序（同样不能换）

```
presenter.shutdown()            ← 先停"往界面推东西"
   ↓
hotkey.stop()                   ← 再注销热键（全局资源）
   ↓
controller.shutdown()           ← 预览线程 / 电平泵 / 录音器 / 后端卸载
   ↓
clipboard.release_ownership()   ← 归还所有权，内容留住
```

三条退出路（托盘 / 面板 / Ctrl+C）**汇到同一条**。

### 运行时形态三档

| 启动方式 | 窗口 | 托盘 | 热键 | 结局 |
|---|---|---|---|---|
| 默认 | ✅ | ✅ | ✅ | 消息循环，等退出信号 |
| `--headless` | ❌ | ❌ | ❌ | **自检**：就绪即退，退出码 0 / 2 |
| 配置 `ui_mode=headless` | ❌ | ❌ | ✅ | **常驻服务**，等 Ctrl+C |

自检档**不注册热键**（装配完就退，占全局资源会污染环境）。常驻档**必须有热键**
（否则无法触发录音）。

## 业务规矩（用户拍板的，不是实现细节）

1. **识别前不加本地预判**：音频**整段**丢给模型，不做静音门 / 时长门 / 音量门。
   该不该听、听成什么由模型说。
2. **预览层 VAD 只用于断句**，最终结果永远来自整段识别。
3. **注入落点 = 识别完成时的前台窗口**，不是开始录音时那个。焦点保护保护的是
   "取前台 → 粘贴落地"那几百毫秒，识别期间切过去的窗口**会**成为落点。
4. **退出先停推送、再注销热键**（热键是全局资源，占着不放会让"退出后马上重启"注册失败）。
5. **不静默回落**：本地权重缺失就明确报错指路。未知配置键 → warning + 忽略，不崩；
   已知键类型对不上 → warning + 用默认值；退役的后端名 → 回退 + **一条** warning。
6. **API key 不进 config**（`MINIMAX_API_KEY` 环境变量优先，`data/.env` 兜底）。
7. **词表以用户在 `data/hotwords.txt` 的编辑为准**，自动打分只是排序建议。
8. **剪贴板归还要有开关**（`restore_clipboard`），关掉后识别文本留在剪贴板里，
   且**不再有"还原"那一次写入**。

### 数据落盘的两类（隐私级别不同，物理分开）

- **通知** → `data/notify.log`：系统事件流，不含识别原文（值写成 `<不记录原文>` 作指路标记）
- **识别结果** → `data/transcripts/transcripts.jsonl`：每轮一条，含原文 / 是否注入成功 /
  失败原因 / 关联录音，**用于复盘**

## 项目特有的取舍

- **热键默认 `ctrl+alt+v`**（不是 C# 版的 `ctrl+alt+space`）：两条线会同时跑，
  同一个热键后注册的那个会失败。
- **后端默认 `minimax`**（不是 `local`）：本地后端要求 `model_root` 指到已下载的权重，
  没配就每次启动都报错指路；默认远程则装完就能用。
- **MSRV 1.92**：被 `ort 2.0.0-rc.14+` 顶上去，本机默认 stable 是 1.89，
  **构建要用 `cargo +1.99.1`**。
- **视觉参数取自 `capsule.css` / `panel.css`，一个数不改**。say-it 的 `look.rs` /
  `orb.rs` 里的数值是 say-it 自己的 —— 只借结构，不借数值。
- **注释写"为什么这么定"，不写"这里踩过坑"** —— 技术坑 AI 能自己踩，
  注释的价值在于传达从代码推导不出来的意图与约定。
- **测试只能锁已确认的行为**（实测 / C# 基准 / 明确需求）。锁推理结论的测试比没测试更糟。
- **标识符一律写全称，不许缩写**（本仓库 8 个 crate 一律是 `voice-mikon-*`）。
  缩写省下的只是作者敲键盘的那几个字符，代价却是**每个后来者 —— 包括每一次读这段
  代码的 AI —— 在每个文件里都要在脑子里把它展开一遍**。这份认知成本按「读者数 ×
  阅读次数」累积，远大于写全称多出来的那几个 token；而写全称几乎不花代价，
  所以没有任何理由缩写。
  **对新增标识符同样适用**：新加的 crate / 模块 / 配置项 / 环境变量 / 管道名 /
  线程名 / 窗口类名 / 文件名，一律写全称。
  唯一的例外是**约定俗成的领域术语**（`dpi` / `hwnd` / `rms` / `vad` / `asr` / `dsp` /
  `http`）—— 它们不是本项目自造的缩写，展开反而没人认得。

## 许可证边界

按目录划分三类授权，边界与理由见 [`NOTICE.md`](NOTICE.md)：

- **MIT**：`voice-mikon-utils` `voice-mikon-core` `voice-mikon-shell` `voice-mikon-engines` `voice-mikon-audio` `asr/`
  `python/asr_server/` `companions/`
- **AGPL-3.0-or-later**：`voice-mikon-overlay`（say-it 衍生）、`voice-mikon-panel`（OpenType 衍生）、
  `voice-mikon-app`、编译产物整体
- **不可商用**：托盘表情图标是 TYPE-MOON 的 IP

⚠ **say-it（GPL-3.0）衍生内容只能落在 AGPL 区，不能进 MIT 区**。
say-it 的代码只可以读思路，不可以复制进 MIT 区。

## portable

运行时数据只进项目内的 `data/`，不写 `%APPDATA%` / `%LOCALAPPDATA%` / 注册表 / 用户主目录。
Rust 生态默认就是系统目录（`dirs` / `ProjectDirs` / `platformdirs` / WebView2），**必须显式覆盖**。

覆盖环境变量：`VOICE_MIKON_HOME` / `VOICE_MIKON_CONFIG` / `VOICE_MIKON_LOG`。

## 文档

| 文件 | 内容 |
|---|---|
| [`NOTICE.md`](NOTICE.md) | 三类授权的边界与理由 |
| [`README.md`](README.md) | 是什么 / 目录结构 / 运行方式 / 与 master 的口径差异 |
| [`python/asr_server/README.md`](python/asr_server/README.md) | 本地推理子进程的 IPC 协议定稿 |
| master `docs/core-api.md` | presenter 契约（事件 / mode / payload / dwell / 动作 / 线程模型） |
| master `docs/decisions.md` | 决策台账（某个设计当初为什么这么定） |
