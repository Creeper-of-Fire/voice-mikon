# 玉藻前图标素材（第三方 IP · 不可商用）

> ⚠ **这里的图标是 TYPE-MOON / Fate/Grand Order 角色的二次创作。**
> **不可商用**，不适用本仓库的 AGPL-3.0 授权。
> 详见仓库根的 [`NOTICE.md`](../../NOTICE.md)。

---

## 素材内容

Q 版化的**玉藻前（Tamamo-no-Mae，Saber 职阶）**圆形徽章图标。

| 文件 | 用途 |
|---|---|
| `g5-flat-bust-5.png` | **基准图**（用户手绘修订版）。透明通道、均匀细黑圈、奶白底 —— 所有状态图都由它的 alpha 通道做遮罩，保证轮廓逐像素一致 |
| `README.md` | 本文件 |

**已采用**（打包进程序）：

| 文件 | 表情 | 对应托盘状态 |
|---|---|---|
| `src/VoiceMikonCSharp.App/Resources/tray/idle.ico` | 平静倾听（闭口微笑） | Idle 待机 |
| `src/VoiceMikonCSharp.App/Resources/tray/recording.ico` | 张嘴说话 | Recording 录音中 |
| `src/VoiceMikonCSharp.App/Resources/tray/processing.ico` | 思考（眼神上移） | Processing 识别中 |
| `src/VoiceMikonCSharp.App/Resources/tray/warn.ico` | 惊讶睁大眼 | Warn / Starting 启动中 |
| `src/VoiceMikonCSharp.App/Resources/tray/error.ico` | 难过委屈 | Error 错误 |

每个 `.ico` 含 **12 档尺寸**：`16 / 20 / 24 / 28 / 32 / 36 / 40 / 48 / 64 / 96 / 128 / 256`。

这 12 档不是随便凑的 —— 它正好覆盖 Windows 各档 DPI 下
`SM_CXSMICON` 会取到的值（`16 * dpi/96`）：

| 显示缩放 | 100% | 125% | 150% | 175% | 200% | 225% | 250% | 300% | 400% |
|---|---|---|---|---|---|---|---|---|---|
| 托盘图标边长 | 16 | 20 | 24 | 28 | 32 | 36 | 40 | 48 | 64 |

**每一档都精确存在** → Windows 命中即原样使用，**不缩放就不糊**。
（后三档 96/128/256 给 exe 图标及其它用途。）

### 状态图标怎么挑尺寸

程序**按任务栏所在显示器的 DPI** 取那一档 —— 见
`Shell/TrayIcon.cs` 的 `TrayIconPixelSize()`：

```
FindWindow("Shell_TrayWnd") → MonitorFromWindow → GetDpiForMonitor
  → GetSystemMetricsForDpi(SM_CXSMICON, dpi)
```

⚠ **不能直接用 `GetSystemMetrics(SM_CXSMICON)`** —— 它返回的是
**系统 DPI**（主显示器）的值。多屏且各屏缩放不同时，托盘在另一块屏上，
尺寸就会挑错档。

另外，程序每 2 秒复查一次 DPI：任务栏拖到别的屏、或改了显示设置，
就按新尺寸重载图标。

---

## 来源与生成过程

### 参考图（仅官方素材）

角色造型参考**FGO 游戏内官方立绘**（Saber 玉藻前 ascension 立绘，
经 gacha.gg 镜像的官方资源文件下载）。

**刻意避开了画师同人作品。** 早期版本曾误用画师的同人图作为参考，
那样会同时牵涉 TYPE-MOON 与该画师两方版权；改用官方素材后
版权链条只剩 TYPE-MOON / Aniplex 一方。

### 生成方式

1. 以官方立绘为参考，生成 Q 版半身像（扁平矢量风）
2. 由用户手动修订为基准图（统一圆形徽章 + 细黑圈 + 透明通道）
3. 以基准图为参考，分别生成各表情的状态图
4. **用基准图的 alpha 通道作为遮罩**套用到所有状态图
   —— 保证五个状态的轮廓、圈粗细、底色逐像素一致
   （这一步是程序做的，不靠模型自觉）
5. 打包成多尺寸 `.ico`（16/24/32/48/64/128/256）

### 已知限制

- 托盘图标平时收在**折叠区**（点托盘箭头才展开），平时并看不到；
  状态区分主要靠**鼠标悬停的 tooltip 文字**。
- 角色头像在 16px（100% 缩放）下细节有限 —— 表情看不太清。
  这是"角色头像当托盘图标"的固有取舍，不是资源规格问题
  （规格已按各档 DPI 做到精确命中，见上面的尺寸阶梯）。

---

## 授权

| 项 | 内容 |
|---|---|
| 角色著作权 | © TYPE-MOON |
| Saber 职阶角色设计原作 | wold wada |
| 游戏版权 | © Aniplex Inc. |
| 二次创作 guidelines | TYPE-MOON / Aniplex 官方 guidelines（非许可，仅为宽容政策） |

- **允许**：个人非商业使用；本仓库自身使用；非营利前提下分享。
- **禁止**：商业使用、销售、并入付费产品、商业场景分发。
- 本目录不主张任何 IP 权利，也不授予任何许可。
- 使用者自行承担侵权风险。

**要商用？** 换掉它们 —— 程序的托盘图标支持从 `Resources/tray/` 目录加载，
删掉该目录下的 `.ico` 即自动回落到程序自绘的公共领域麦克风图标。
