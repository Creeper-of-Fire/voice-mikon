# NOTICE — VoiceMikon（rust 分支）

本仓库包含**三类授权不同的内容**。使用前请分别确认。

---

## 1. 按目录划分的授权

| 目录 | 授权 | 为什么 |
|---|---|---|
| `crates/voice-mikon-utils/` | **MIT** | 横切关注点（日志 / 路径），叶子 crate |
| `crates/voice-mikon-core/` | **MIT** | 业务核心：状态机 / presenter / 配置 / 通知 / 电平；零第三方内容 |
| `crates/voice-mikon-shell/` | **MIT** | Win32 原生：热键 / 托盘 / DPI / 显示器 / 剪贴板 / 注入；零第三方内容 |
| `crates/voice-mikon-engines/` | **MIT** | 识别引擎：本地管道 / MiniMax / VAD / DSP |
| `crates/voice-mikon-audio/` | **MIT** | 录音：WASAPI / 设备挑选 / 底噪 / WAV 落盘 |
| `asr/` | **MIT** | 共享 ASR 引擎封装，纯 Python，零主程序依赖 |
| `python/asr_server/` | **MIT** | 管道壳，自有 |
| `companions/` | **MIT** | 附属工具，与主程序零 import（见 §2） |
| `crates/voice-mikon-overlay/` | **AGPL-3.0-or-later** | 原生覆盖层，**衍生自 say-it（GPL-3.0）**，见 §1.2 |
| `crates/voice-mikon-panel/` | **AGPL-3.0-or-later** | 设置面板，`static/` 衍生自 OpenType，见 §1.1 |
| `crates/voice-mikon-app/` | **AGPL-3.0-or-later** | 装配一切，产物 AGPL |
| `docs/` | **AGPL-3.0-or-later** | 文档 |
| `tests/` | 随被测 crate | — |

MIT 许可证全文见 [`LICENSE-MIT`](LICENSE-MIT)，AGPL-3.0 全文见 [`LICENSE`](LICENSE)。

### 编译产物

`cargo build --release` 出来的 `voice-mikon.exe` 及其全部依赖文件**整体按
AGPL-3.0-or-later 分发**，因为它包含 `voice-mikon-overlay`（say-it 衍生）与
`voice-mikon-panel/static/`（OpenType 衍生）。

### 1.1 OpenType 衍生范围

OpenType（AGPL-3.0）衍生内容只在 `crates/voice-mikon-panel/static/` 下：

| 文件 | 搬自 OpenType | 本项目自有 |
|---|---|---|
| `panel.css` | `:root` 设计 token 整段（深浅两套约 36 个色值 + `--shadow` 两条）、`kbd` 键帽样式、`.switch` 开关（34×20 / 14px 圆钮 / translateX(14px)）、按钮语言、分段控件 `.tabs` 写法、状态点 | 面板布局、选项行排布、设置区 |
| `panel.html` | `kbd` 用了 panel.css 搬来的键帽样式 → 随 panel.css 走 AGPL | 面板 DOM 结构 |
| `panel.js` | — | 桥接与交互（本项目自有） |
| `bridge.js` | — | JS 通信层（`window.pywebview.api.*` → `chrome.webview.postMessage`；本项目自有） |

OpenType 原文：<https://github.com/ct-jyjntc/opentype-public>（AGPL-3.0）。

### 1.2 say-it 衍生范围

原生覆盖层 `crates/voice-mikon-overlay/` **衍生自 [say-it](https://github.com/henjicc/say-it)
（GPL-3.0）**。

**为什么许可证上成立**：voice-mikon 主程序是 **AGPL-3.0-or-later**。
GPL-3.0 第 13 条明确允许 GPL-3.0 作品与 AGPL-3.0 作品合并成一件，
合并后按 AGPL-3.0 分发。

**但必须守住目录边界**：say-it 衍生内容**只能落在已经是 AGPL 的区**
（`crates/voice-mikon-overlay/` / `crates/voice-mikon-panel/` / `crates/voice-mikon-app/`），
**不能进 MIT 区**（`voice-mikon-utils` / `voice-mikon-core` / `voice-mikon-shell` / `voice-mikon-engines` /
`voice-mikon-audio` / `asr/` / `python/asr_server/` / `companions/`），
否则那些目录的 MIT 身份就没了。

> ⚠ 具体红线：**say-it 的代码只可以读思路，不可以复制进 MIT 区。**
> 例如 say-it 的 `windows_native.rs` 有一套更精细的剪贴板注入方案（延迟渲染、
> 三个瞬态标记等），MIT 区的 `voice-mikon-shell` 只能参照它的**思路**自行实现。

| say-it 源 | 本仓库落点 | 说明 |
|---|---|---|
| `src-tauri/crates/overlay-core/` | `crates/voice-mikon-overlay/src/`（数据层） | 裁剪掉 answer / assistant_dock / ime_candidate / subtitle / recorder / markdown |
| `src-tauri/src/desktop/native_win/` | `crates/voice-mikon-overlay/src/native_win/` | 裁剪掉 answer / candidate / subtitle；剥离 Tauri |

**视觉参数不取自 say-it**：say-it 的 `look.rs` / `orb.rs` 里的尺寸与色值是
say-it 自己的，本项目只借结构，数值一律来自 master 分支的 `capsule.css` /
`panel.css`。

### 为什么这样切

copyleft 沿**衍生关系**传播，不沿"住在同一个仓库"或"谁拉起谁"传播。

- `voice-mikon-core` / `voice-mikon-shell` / `voice-mikon-engines` / `voice-mikon-audio` / `asr` / `asr_server`
  都不依赖覆盖层或面板（依赖方向见 `AGENTS.md`），也不含 OpenType / say-it 的
  任何内容 —— 所以它们**不是** AGPL 衍生作品。
- 版权人保留对自有部分**单独再授权**的权利（AGPL → MIT 可以，见 §1 表）。

### AGPL 的义务（适用于 voice-mikon-overlay / voice-mikon-panel / voice-mikon-app / 编译产物）

AGPL-3.0 是 **copyleft（传染性）**授权，不是 MIT：

- **网络服务条款**：如果你把本程序改成**通过网络提供服务**（含内网部署），
  必须向使用者提供**完整的对应源码**。
- **分发条款**：分发二进制 / 衍生作品时，必须附带本许可证，并**公开你的修改源码**。
- **声明保留**：不得附加额外限制（如"禁止二次分发"）。

---

## 2. 附属工具 `companions/` —— MIT

附属工具与语音主程序**零 import**（双向）—— 不引用主程序的任何类型；
不含 OpenType / say-it 的任何内容；主程序只经 `Process.Start` 把它们当
**独立进程**拉起 —— 独立进程的 exec 通信不构成衍生作品。

**你可以**：单独取用、修改、商用、闭源 —— 只要保留 MIT 的版权声明与许可声明。

---

## 3. 第三方素材 —— 不可商用

### 3.1 玉藻前（Fate/Grand Order）角色图标

| 项 | 内容 |
|---|---|
| **位置** | `assets/third-party/tamamo-icons/`、`crates/voice-mikon-app/resources/tray/` |
| **角色** | 玉藻前（Tamamo-no-Mae），Saber 职阶 |
| **著作权** | © TYPE-MOON. 角色设计原作：wold wada（Saber 职阶）<br>© Aniplex Inc. / Fate/Grand Order 项目 |
| **生成方式** | 以官方立绘为参考，由 AI 图像模型生成 Q 版化变体 |
| **授权** | **无独立授权，不可商用** |

**⚠ 明确声明**：

- 这些图标**不适用**本仓库的 AGPL-3.0 授权，也**不适用**任何开源许可证。
- 它们是 TYPE-MOON 角色的**二次创作（fan work）**，依据 TYPE-MOON / Aniplex 的
  二次创作 guidelines 仅限**非商业、个人用途**。
- **禁止**：任何形式的商业使用、销售、作为付费产品的一部分分发、
  用于需要授权的商业场景。
- **允许**：个人非商业使用、本仓库自用、公开分享（非营利前提下）。

**如需商用**：必须自行向 TYPE-MOON / Aniplex 取得授权，
或改用无 IP 限制的自制图标（程序内置的 GDI 麦克风图标即为公共领域自绘）。

---

## 4. 运行时依赖

| 依赖 | 用在 | 授权 |
|---|---|---|
| Rust 标准库 / tokio | 全部 crate | MIT / Apache-2.0 |
| `windows` / `windows-sys` | Win32 绑定 | MIT / Apache-2.0 |
| `cpal` | 录音（WASAPI） | MIT |
| `rubato` / `hound` | 重采样 / WAV | MIT |
| `reqwest` | MiniMax HTTP | MIT / Apache-2.0 |
| `ort`（ONNX Runtime） | Silero VAD | MIT / Apache-2.0 |
| `serde` / `serde_json` | 配置与 IPC | MIT / Apache-2.0 |
| Microsoft WebView2 | 设置面板 | BSD-3-Clause |
| ONNX Runtime / torch / transformers | 本地 ASR 子进程 | MIT / BSD-3-Clause / Apache-2.0 |
| Qwen3-ASR 模型权重 | 本地 ASR（自备权重，本仓库不分发） | Apache-2.0 |

第三方依赖**不随本仓库源码分发**，按各自许可证使用。

---

## 5. 一句话总结

> **自有代码 MIT（voice-mikon-utils / voice-mikon-core / voice-mikon-shell /
> voice-mikon-engines / voice-mikon-audio / asr / asr_server / companions）；
> voice-mikon-overlay（say-it 衍生）、voice-mikon-panel（OpenType 衍生）与
> voice-mikon-app 是 AGPL，编译产物整体 AGPL；玉藻前图标不可商用。**
