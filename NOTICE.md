# NOTICE — VoiceMikon

本仓库包含**三类授权不同的内容**。使用前请分别确认。

---

## 1. 按目录划分的授权

| 目录 | 授权 | 为什么 |
|---|---|---|
| `src/VoiceMikonCSharp.Utils/` | **MIT** | 横切关注点（日志 / 路径），叶子项目（内有 LICENSE） |
| `src/VoiceMikonCSharp.Core/` `Shell/` `Engines/` `Audio/` | **MIT** | 自有代码，零 OpenType 内容（各目录内有 LICENSE） |
| `asr/` | **MIT** | 共享 ASR 引擎封装，纯 Python，零主程序依赖 |
| `python/asr_server/` | **MIT** | 管道壳，自有 |
| `companions/QrScanner/` | **MIT** | 独立工具，零 import，独立进程（见 §2） |
| `src/VoiceMikonCSharp.WebView/` | **AGPL-3.0** | `Static/` 衍生自 OpenType；`*.cs` 自有但嵌入 Static，整个程序集按 AGPL |
| `src/VoiceMikonCSharp.App/` | **AGPL-3.0** | 装配一切，产物 AGPL |
| `tests/` | 随被测项目 | — |
| `docs/` `archive/` | **AGPL-3.0** | 文档与历史快照 |

MIT 许可证全文见 [`LICENSE-MIT`](LICENSE-MIT)，AGPL-3.0 全文见 [`LICENSE`](LICENSE)。
每个 MIT 目录内另有一份 `LICENSE`（内容与 `LICENSE-MIT` 一字不差，首行标注该目录为何是 MIT）。

### 编译产物

`dotnet publish` 出来的 `VoiceMikon.exe` 及其全部依赖文件**整体按 AGPL-3.0 分发**，
因为它包含 `WebView/Static/`（AGPL 衍生内容）。
`companions/QrScanner/QrScanner.exe` 是独立可执行文件，**单独 MIT**。

### OpenType 衍生范围

OpenType 衍生内容只在这 5 个文件里（`src/VoiceMikonCSharp.WebView/Static/`）：

| 文件 | 搬自 OpenType（AGPL-3.0） | 本项目自有 |
|---|---|---|
| `capsule.css` | `.recording-pill` 结构与尺寸链、`.bar-*` 尺寸与配色、`.done`/`.error`/`.warning` 阶段切换、`@keyframes bar-spin`、`:root` token 块（约 20 个色值） | 文字条、悬浮球、球菜单、波形（MiniMax Code 规格）、计时、球↔胶囊形变过渡、三档主题切换 |
| `capsule.html` | DOM 骨架（`recording-pill`） | 其余 DOM（文字条、悬浮球、球菜单） |
| `capsule.js` | 阶段 class 切换逻辑（`applyMode`） | 桥接、拖拽、主题、位置记忆 |
| `panel.css` | `:root` 设计 token 整段（深浅两套约 36 个色值 + `--shadow` 两条）、`kbd` 键帽样式、`.switch` 开关（34×20 / 14px 圆钮 / translateX(14px)）、按钮语言（底色 card / 描边 line / hover 色；圆角本地调成 10px/9px）、分段控件 `.tabs` 写法（本项目叫 `.seg`）、状态点（实心点 + soft 色光晕） | 面板布局、选项行排布、设置区、提示语级别配色 |
| `panel.html` | `kbd` 用了 panel.css 搬来的键帽样式 → 随 panel.css 走 AGPL | 面板 DOM 结构 |

OpenType 原文：<https://github.com/ct-jyjntc/opentype-public>（AGPL-3.0）。

### 为什么这样切

copyleft 沿**衍生关系**传播，不沿"住在同一个仓库"或"谁拉起谁"传播。

- `Core` / `Shell` / `Engines` / `Audio` / `asr` / `asr_server` 都不依赖 WebView 层
  （依赖方向是 `WebView → Core + Shell`），也不含 OpenType 的任何内容 ——
  所以它们**不是** AGPL 衍生作品。
- 版权人保留对自有部分**单独再授权**的权利（AGPL → MIT 可以，见 §1 表）。

### AGPL 的义务（适用于 WebView / App / 编译产物）

AGPL-3.0 是 **copyleft（传染性）** 授权，不是 MIT：

- **网络服务条款**：如果你把本程序改成**通过网络提供服务**（含内网部署），
  必须向使用者提供**完整的对应源码**。
- **分发条款**：分发二进制 / 衍生作品时，必须附带本许可证，并**公开你的修改源码**。
- **声明保留**：不得附加额外限制（如"禁止二次分发"）。

---

## 2. 附属工具 `companions/` —— MIT

| 工具 | 位置 | 实现 | 授权 |
|---|---|---|---|
| 二维码扫描（C#） | `companions/QrScanner/` | WinForms + ZXing.Net | **MIT**，见其目录内 [`LICENSE`](companions/QrScanner/LICENSE) |
| 二维码扫描（Python） | `python` 分支 `companions/qr_scanner/` | tkinter + pyzbar | **MIT**（python 分支 README 同此声明） |

**为什么它们不继承 AGPL**：copyleft 沿**衍生关系**传播（见 §1「为什么这样切」），不沿"住在同一个仓库"传播。

- 与语音主程序**零 import**（双向）—— 不引用 `VoiceMikonCSharp.*` / `voice_mikon` 的任何类型；
- 不含 OpenType 移植的任何 CSS / 波形代码（传染源只在 WebView 层）；
- 主程序只经 `Process.Start` / `subprocess` 把它们当**独立进程**拉起 ——
  独立进程的 exec 通信不构成衍生作品；
- 发布时与主程序**打包在同一目录**属于 **mere aggregation**（GPL 明确允许聚合里各部件用不同许可证）。

C# 版翻译自 Python 版（两者都是本仓库自有代码，版权人相同，可分别再授权）。

**你可以**：单独取用、修改、商用、闭源 —— 只要保留 MIT 的版权声明与许可声明。

---

## 3. 第三方素材 —— 不可商用

### 3.1 玉藻前（Fate/Grand Order）角色图标

| 项 | 内容 |
|---|---|
| **位置** | [`assets/third-party/tamamo-icons/`](assets/third-party/tamamo-icons/)<br>[`src/VoiceMikonCSharp.App/Resources/tray/`](src/VoiceMikonCSharp.App/Resources/tray/) |
| **角色** | 玉藻前（Tamamo-no-Mae），Saber 职阶 |
| **著作权** | © TYPE-MOON. 角色设计原作：wold wada（Saber 职阶）<br>© Aniplex Inc. / Fate/Grand Order 项目 |
| **参考图来源** | FGO 游戏内官方立绘资源（Saber 玉藻前 ascension 立绘） |
| **生成方式** | 以官方立绘为参考，由 AI 图像模型生成 Q 版化变体 |
| **授权** | **无独立授权，不可商用** |

**⚠ 明确声明：**

- 这些图标**不适用**本仓库的 AGPL-3.0 授权，也**不适用**任何开源许可证。
- 它们是 TYPE-MOON 角色的**二次创作（fan work）**，
  依据 TYPE-MOON / Aniplex 的二次创作 guidelines 仅限**非商业、个人用途**。
- **禁止**：任何形式的商业使用、销售、作为付费产品的一部分分发、
  用于需要授权的商业场景。
- **允许**：个人非商业使用、本仓库自用、公开分享（非营利前提下）。
- TYPE-MOON 与 Aniplex 对二次创作持**相对宽容但非许可**的立场 ——
  本仓库不对其授权状态作任何担保；是否构成侵权由使用者自行判断并承担风险。

**如需商用**：必须自行向 TYPE-MOON / Aniplex 取得授权，
或改用无 IP 限制的自制图标（程序内置的 GDI 麦克风图标即为公共领域自绘）。

### 3.2 程序自带图标（公共领域）

- `src/VoiceMikonCSharp.App/Resources/app.ico` —— **当前内容为玉藻前图标，
  适用上节的限制**。历史版本是本项目自绘的麦克风图标（公共领域）。

---

## 4. 运行时依赖

| 依赖 | 用在 | 授权 |
|---|---|---|
| .NET 10 (Microsoft) | 全部 C# 项目 | MIT |
| Microsoft.Web.WebView2 | 主程序 UI 层 | BSD-3-Clause |
| NAudio | 主程序音频层 | MIT |
| ZXing.Net | 二维码扫描工具（MIT 工件的依赖，Apache-2.0 与 MIT 兼容） | Apache-2.0 |
| ONNX Runtime / torch / transformers | 本地 ASR 子进程（`python/asr_server/`） | MIT / BSD-3-Clause / Apache-2.0 |
| Qwen3-ASR 模型权重 | 本地 ASR（自备权重，本仓库不分发） | Apache-2.0 |

第三方依赖**不随本仓库源码分发**，按各自许可证使用。

---

## 5. 一句话总结

> **自有代码 MIT（Core / Shell / Engines / Audio / asr / asr_server / QrScanner）；
> WebView 与 App 是 AGPL，编译产物整体 AGPL；玉藻前图标不可商用。**
