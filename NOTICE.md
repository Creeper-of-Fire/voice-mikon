# NOTICE — voice-mikon（python 分支）

本文件是本仓库**按目录划分的授权**的唯一权威说明。
根目录 [`LICENSE`](LICENSE) 是 AGPL-3.0 全文（语音主程序整体），
[`LICENSE-MIT`](LICENSE-MIT) 是 MIT 全文（自有代码）。

一句话规则：**凡是搬过 OpenType（AGPL-3.0）代码的地方按 AGPL，没搬过的自有代码按 MIT，
两者在目录层面切开，打包产物整体仍是 AGPL。**

---

## §1 按目录划分的授权

| 目录 | 授权 | 为什么 |
|---|---|---|
| `src/voice_mikon/{core,audio,engines,apps,win32}/` + 根目录散文件（`config.py` `paths.py` `logging_setup.py` `notify.py` `__init__.py` `__main__.py`） | **MIT** | 自有代码，零 OpenType 内容（各包内有 LICENSE；`core/inject.py` 对 OpenType 只是方法论借鉴，不是代码移植） |
| `src/voice_mikon/host/` | **AGPL-3.0-or-later** | `static/` 衍生自 OpenType；`*.py` 自有但嵌入 static，整个包按 AGPL |
| `launcher/` `scripts/` | **MIT** | 自有工具代码 |
| `companions/qr_scanner/` | **MIT** | 独立工具，零 import，独立进程（见 §2） |
| `runtime/` | **AGPL-3.0-or-later** | 打包产物 |

补充说明：

- `src/voice_mikon/` 目录下**没有**放 LICENSE —— 因为它同时包含 MIT 的包和 AGPL 的
  `host/`。这一层由上表 + 各包内的 LICENSE 说明，不做单一目录授权。
- `src/voice_mikon/engines/` 里的 `silero_vad.onnx` 是第三方模型文件（Silero VAD，MIT），
  不受该目录 LICENSE 约束，见 §3。
- 仓库根的 `hotwords_user.example.tsv` 是自有数据模板，随 MIT 部分。

### 打包产物

pyinstaller / 发行包**整体按 AGPL-3.0-or-later 分发**（含 `host/static/` 的 OpenType 衍生内容）。
`companions/qr_scanner/` 若随包分发，是**并列的独立子目录**，其自身仍按 MIT 授权 —— 同一分发包里
两种许可证并存不矛盾，各自目录内附带的 LICENSE 就是各自的授权声明。

包元数据：`pyproject.toml` 的 `license` 字段是 **AGPL-3.0-or-later** —— 它的 wheel 打包了
`src/voice_mikon` 整体（含 AGPL 的 `host/`），按「发行包整体 AGPL」口径填写；
`launcher/Cargo.toml` 的 `license` 字段是 **MIT** —— 那个 crate 本身是自有薄壳，
不含任何 OpenType 内容（发行包整体仍按上段的 AGPL 口径）。

### OpenType 衍生范围

衍生只发生在 `src/voice_mikon/host/static/` 下的 5 个文件里（OpenType：
<https://github.com/ct-jyjntc/opentype-public>，AGPL-3.0）：

| 文件 | 搬自 OpenType 的部分 | 本项目自有的部分 |
|---|---|---|
| `capsule.css` | `.recording-pill` 结构与尺寸链（flex / gap 8px / height 40px / padding 4px / radius 999px）、`.bar-*` 尺寸与配色、`.done` / `.error` / `.warning` 阶段切换、`@keyframes bar-spin`、`:root` token 块（来自 `floating-bar.css` / `app.css`） | 文字条、悬浮球、球菜单与球操作提示、波形（MiniMax Code 规格）、计时、形变过渡、三档主题 |
| `capsule.html` | DOM 骨架搬自 `recording-pill` | 文字条 / 悬浮球 / 球菜单 / 球操作提示 / 波形容器 / 计时 / 按钮与内联 SVG 图标的 DOM |
| `capsule.js` | 阶段 class 切换逻辑与 OpenType 一致 | 其余全部（波形、计时、拖拽、桥接） |
| `panel.css` | `:root` 设计 token 整段、`kbd` 键帽、`.switch` 开关、按钮语言（底色 card / 描边 line / hover 走 hover 色，圆角本地调成 10px / 9px，OpenType 原版 7px）、分段控件沿用 `.tabs` 写法（轨道 nav 底色 / 选中项 card 底色，本项目叫 `.seg`）、状态点沿用 answer-card 标题栏写法（实心点 + 一圈 soft 色光晕）（以上均来自 `app.css`） | 面板布局、选项行的排布与间距（`.option-row`）、提示语级别配色 |
| `panel.html` | ——（结构自有，但 `kbd` 用了搬来的样式） | 整份 DOM 结构；因用到搬来的 `kbd` 样式，随 `panel.css` 走 AGPL |

### 为什么这样切

- **copyleft 沿衍生关系传播**：OpenType 是 AGPL-3.0，把它搬来的 CSS / HTML / JS 放进仓库，
  这一部分以及包含它的整体就是 AGPL。所以 `host/` 整包按 AGPL。
- **依赖方向是单向的**：`host/` 依赖 `core/`（不是反过来）。`core/` 没有引用任何 OpenType 内容，
  因此它**不是**衍生物，不吃 copyleft，可以单独 MIT。
- **方法论借鉴不是代码移植**：`core/inject.py` 的注释里写明「借鉴 OpenType 的做法」，
  并且是对比设计取舍（`RESTORE_SETTLE = 1.0` vs OpenType 的 1.2s）。思想、方法、设计对比
  不受版权保护，代码本身是自有的 → MIT。
- **版权人保留再授权权**：自有部分的著作权人是版权人本人，把这部分单独以 MIT 再授权，
  不触碰、不影响 AGPL 部分的义务；AGPL 部分继续按 AGPL 分发。

---

## §2 附属工具 companions/ — MIT

`companions/qr_scanner/`（悬浮球右键菜单「二维码扫描」拉起的小工具）单独按 **MIT** 授权，
理由是它与语音主程序之间**不构成衍生关系**：

1. **零 import**：双向都不 import 对方，代码上没有共享。
2. **subprocess 独立进程**：主程序侧唯一的连接是「菜单点击 → `subprocess` 拉起 `python -m qr_scanner`」，
   两个进程之间只有命令行参数和标准流，没有链接进主程序。
3. **不含 CSS / 任何 OpenType 衍生内容**：不碰 pywebview，UI 走 tkinter，
   AGPL 的传染源（`host/static/`）一点没沾。
4. **mere aggregation**：与主程序并列放在同一个仓库里，只是「同一作者的两个作品放在一起」，
   不是「合成一个作品」。

---

## §3 运行时依赖

第三方依赖按各自许可证授权，随发行包分发时需一并保留其声明（以各上游项目的最新说明为准；
标「见其 PyPI 页面」的项请以其页面为准）：

| 依赖 | 用途 | 许可证 |
|---|---|---|
| torch | 本地 ASR 推理 | BSD-3-Clause |
| transformers | Qwen3-ASR 模型加载 | Apache-2.0 |
| qwen-asr | Qwen3-ASR 封装 | 见其 PyPI 页面 |
| numpy | 音频数组运算 | BSD-3-Clause |
| scipy | 音频重采样 | BSD-3-Clause |
| soundfile | 音频读写 | BSD-2-Clause（libsndfile） |
| sounddevice | 录音（PortAudio） | MIT（PortAudio 为 BSD-3-Clause） |
| onnxruntime | Silero VAD 推理 | MIT |
| silero_vad.onnx（`engines/` 内置模型） | VAD 模型权重 | MIT |
| pywebview | 胶囊 / 面板窗口 | BSD-2-Clause |
| WebView2 Runtime（Windows 组件） | pywebview 的渲染内核 | 见 Microsoft EULA |
| pystray | 系统托盘 | MIT |
| pillow | 图像处理 | MIT-CMU（PIL License） |
| httpx | MiniMax 后端 HTTP | BSD-3-Clause |
| jieba | 热词分词（`[hotwords]` 可选组） | MIT |
| mss | 截屏（`[qr]` 可选组） | BSD-3-Clause |
| pyzbar | 二维码解码（`[qr]` 可选组） | MIT |
| winresource（Rust build 依赖，仅构建期） | 嵌 exe 图标 / 版本资源 | MIT |

---

## §4 一句话总结

**语音主程序 = MIT 的自有核心 + AGPL 的 OpenType 衍生 UI，整体打包按 AGPL 分发；
`companions/qr_scanner/` 是并列的另一个 MIT 作品，不继承 AGPL。**
