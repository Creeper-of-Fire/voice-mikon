# NOTICE — VoiceMikon (C# / Avalonia-WebView2 重写)

本仓库包含**两类授权完全不同的内容**。使用前请分别确认。

---

## 1. 本项目代码 —— GNU AGPL-3.0

除下节列出的第三方素材外，本仓库的**全部源代码、文档、构建脚本**均以
**GNU Affero General Public License v3.0** 授权，许可证全文见 [`LICENSE`](LICENSE)。

### 你可以做什么

- 自由使用、修改、运行，包括**商业用途**。
- 自由分发衍生作品。

### 你必须做什么

AGPL-3.0 是 **copyleft（传染性）** 授权，不是 MIT：

- **网络服务条款**：如果你把本程序改成**通过网络提供服务**（含内网部署），
  必须向使用者提供**完整的对应源码**。
- **分发条款**：分发二进制 / 衍生作品时，必须附带本许可证，并**公开你的修改源码**。
- **声明保留**：不得附加额外限制（如"禁止二次分发"）。

本仓库的两条线（`master` = C# 版、`python` = Python 版）适用同一授权。

---

## 2. 第三方素材 —— 不可商用

### 2.1 玉藻前（Fate/Grand Order）角色图标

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

### 2.2 程序自带图标（公共领域）

- `src/VoiceMikonCSharp.App/Resources/app.ico` —— **当前内容为玉藻前图标，
  适用上节的限制**。历史版本是本项目自绘的麦克风图标（公共领域）。

---

## 3. 运行时依赖

| 依赖 | 授权 |
|---|---|
| .NET 10 (Microsoft) | MIT |
| Microsoft.Web.WebView2 | BSD-3-Clause |
| ZXing.Net（二维码扫描附属工具） | Apache-2.0 |
| ONNX Runtime / torch / transformers（本地 ASR 子进程，见 `python/asr_server/`） | MIT / BSD-3-Clause / Apache-2.0 |
| Qwen3-ASR 模型权重 | Apache-2.0（自备权重，本仓库不分发） |

第三方依赖**不随本仓库源码分发**，按各自许可证使用。

---

## 4. 一句话总结

> **代码随便用（遵守 AGPL-3.0 的开源义务）；玉藻前图标只能自用，不能商用。**
