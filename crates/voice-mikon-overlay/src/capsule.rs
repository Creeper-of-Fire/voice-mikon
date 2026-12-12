//! 悬浮球 ↔ 胶囊：一个窗口、一个元素、两种形态。
//!
//! 球**不是**另一个元素 —— 它就是这颗胶囊收窄到 40px 的正圆（capsule.css
//! 「常驻悬浮球」一节）。早先球是独立元素、尺寸与胶囊不一致（56 vs 40），
//! 展开那一瞬间命中区把球的上半截切掉一条，看起来就是"球冠上多了一道白线"。
//! 现在只有一个形状：横向长开时轨迹严丝合缝，也不存在两个形状互相裁切。
//!
//! 所有尺寸 / 色值 / 动画时长都来自 capsule.css 与 capsule.js，**一个数不改**；
//! 每个常量旁边注着出处。原生渲染没有 SetWindowRgn 的坑，窗口整窗都是自己的，
//! 圆形可点区域靠宿主的**像素 alpha 命中测试**成立（见 [`crate::orb::orb_shape`]）。

use crate::anim::{cubic_bezier, ease, Transition};
use crate::canvas::{
    Canvas, FontFamily, FontMetrics, ParagraphAlign, SvgIcon, TextAlign, TextEngine, TextStyle,
    UniformLineSpacing,
};
use crate::geom::{Color, Point, PxRect, Rect, Stroke, Transform};
use crate::look::{Look, Palette};
use crate::orb;
use crate::ui::{paint, HitKind, HitMap, UiInput, UiPointer};
use crate::window::*;
use std::time::Instant;

// ---- 窗口与内容贴底（capsule.css 的 .stack：padding 10px 8px；justify-content: flex-end）----

/// 内容区左右内边距（.stack 的 padding 左右 8px）。文字条与胶囊都夹在窗口里：
/// 它们的 max-width（480）比这个上限（512 − 16 = 496）小，正常不会碰到，但窗口改窄时由它兜底。
const STACK_PAD_X: f32 = 8.0;
/// 内容区可用宽度上限。
const CONTENT_MAX_W: f32 = orb::WINDOW_W - STACK_PAD_X * 2.0;
/// 内容区下内边距（.stack 的 padding-bottom 10px = 球的下边到窗口下边）。
const STACK_PAD_BOTTOM: f32 = 10.0;

// ---- 文字条（.textbar）----

/// 文字条最大宽度。来源：`.textbar { max-width: 480px }`。
const TEXT_MAX_W: f32 = 480.0;
/// 文字条最小宽度。来源：`.textbar { min-width: 96px }`。
const TEXT_MIN_W: f32 = 96.0;
/// 文字条左右内边距。来源：`.textbar { padding: 10px 14px }`。
const TEXT_PAD_X: f32 = 14.0;
/// 文字条上下内边距。
const TEXT_PAD_Y: f32 = 10.0;
/// 文字条与胶囊的间隙。来源：`.textbar { margin: 0 auto 10px }`。
const TEXT_GAP: f32 = 10.0;
/// 文字条圆角。来源：`.textbar { border-radius: 14px }`。
const TEXT_RADIUS: f32 = 14.0;
/// 文字条字号。来源：`.textbar { font-size: 14px }`。
const TEXT_SIZE: f32 = 14.0;
/// 文字条行高倍数。来源：`.textbar { line-height: 1.8 }`。
const TEXT_LINE_HEIGHT: f32 = 1.8;
/// 文字条最大高度，超出就在它自己内部滚动。
/// 120 不是随手定的：窗口尺寸是定值（不 resize），"底部留白 10 + 胶囊 40 + 间隙 10
/// + 文字条 122 + 顶部留白"≈192，在客户区里装得下，长文顶部不会被裁。
const TEXT_MAX_H: f32 = 120.0;
/// 文字条淡入淡出时长。来源：`.textbar { transition: opacity .2s ease }`。
const TEXT_FADE_S: f32 = 0.2;
/// 失败报告与正文之间的分隔：报告的 padding-bottom。来源：`.textbar.has-report .textbar-report { padding-bottom: 6px }`。
const REPORT_PAD_BOTTOM: f32 = 6.0;
/// 报告的 margin-bottom。
const REPORT_MARGIN_BOTTOM: f32 = 8.0;
/// 报告与正文之间的分隔线宽（border-bottom 1px）。
const REPORT_DIVIDER: f32 = 1.0;
/// 拿不到字体度量时基线的兜底：把 em 框按升部 / 降部平分。
/// 只在 `TextEngine::font_metrics` 返回 `None` 时用。
const FALLBACK_ASCENT: f32 = 0.8;
/// 同上，兜底的降部占比。
const FALLBACK_DESCENT: f32 = 0.2;
/// 还没识别出内容时的占位。来源：capsule.js 的 `PLACEHOLDER`。
const PLACEHOLDER: &str = "正在聆听…";

// ---- 胶囊（.recording-pill）----

/// 胶囊高度 = 球的直径。来源：`.recording-pill { height: 40px }`。
const PILL_H: f32 = orb::ORB_SIZE;
/// 胶囊最大宽度。来源：`.recording-pill { max-width: 480px }`。
const PILL_MAX_W: f32 = 480.0;
/// 胶囊最小宽度 = 球形态的宽度下限：内容全隐藏时 fit-content 可能比球还窄，
/// 那样收出来的就不是个球了。
const PILL_MIN_W: f32 = orb::ORB_SIZE;
/// 胶囊内边距。来源：`.recording-pill { padding: 4px }`。
const PILL_PAD: f32 = 4.0;
/// 胶囊内相邻子项的间隙。来源：`.recording-pill { gap: 8px }`。
const PILL_GAP: f32 = 8.0;
/// 胶囊边框宽（border 1px，画在 border-box 内侧）。
const PILL_BORDER: f32 = 1.0;
/// 胶囊内容区的高度（`.bar-content` 那一行：40 去掉上下边框与内边距）。
///
/// 状态文字与计时的**排版框**必须和绘制框一样高：两者都靠 `paragraph: Center`
/// 垂直居中，排版框比绘制框高时文字会按排版框居中、相对胶囊整体偏下。
const PILL_INNER_H: f32 = PILL_H - (PILL_BORDER + PILL_PAD) * 2.0;
/// 胶囊里的按钮边长。来源：`.recording-pill button { width: 30px; height: 30px }`。
const BTN: f32 = 30.0;
/// .bar-content 的左右内边距。来源：`.bar-content { padding: 0 2px }`。
const CONTENT_PAD_X: f32 = 2.0;
/// 状态文字最大宽度。来源：`.bar-label { max-width: 180px }`。
const LABEL_MAX_W: f32 = 180.0;
/// 状态文字左右内边距。来源：`.bar-label { padding: 0 4px }`。
const LABEL_PAD_X: f32 = 4.0;
/// 状态文字字号。来源：`.bar-label { font-size: 13px }`。
const LABEL_SIZE: f32 = 13.0;
/// 状态文字字重。来源：`.bar-label { font-weight: 500 }`。
const LABEL_WEIGHT: u16 = 500;
/// 计时字号。来源：`.bar-timer { font-size: 12px }`。
const TIMER_SIZE: f32 = 12.0;
/// 计时左右内边距。来源：`.bar-timer { padding: 0 4px }`。
const TIMER_PAD_X: f32 = 4.0;
/// 计时字体的数字宽度占比（等宽字体，Cascadia Mono / Consolas 的常见值）。
/// 只在拿不到 TextEngine 度量时兜底，正常路径一律用引擎量出来的宽度。
const TIMER_CHAR_RATIO: f32 = 0.6;

// ---- 波形（MiniMax Code 的 asr-volume-bars 规格，13 根滚动电平条）----

/// 波形区宽：13×3px(条宽) + 12×3px(间隙) = 75px。
const WAVE_W: f32 = 75.0;
/// 波形区高。来源：`.waveform { height: 24px }`。
const WAVE_H: f32 = 24.0;
/// 同时显示的条数。来源：capsule.js 的 `BAR_COUNT = 13`。
const WAVE_BARS: usize = 13;
/// 条宽。来源：`.waveform i { width: 3px }`。
const WAVE_BAR_W: f32 = 3.0;
/// 条间隙。来源：capsule.js 的 `BAR_GAP = 3`。
const WAVE_GAP: f32 = 3.0;
/// 步进 = 宽 + 间距 = 6px。
const WAVE_STEP: f32 = WAVE_BAR_W + WAVE_GAP;
/// 元素池 = 可见条数 + 1：多出来的那根已经滑出视口左侧，用来回收复用。
const WAVE_POOL: usize = WAVE_BARS + 1;
/// 每推进一根条的周期：140ms ≈ 7 根/秒，13 根可见 → 1.8s 滚一圈。
/// 原先 80ms 用户嫌"动得很快"，底噪那几条还在动，整条看着像一直有反应。
const WAVE_TICK_S: f32 = 0.140;
/// 条的位置过渡时长。来源：`.waveform i { transition: transform 140ms linear }`。
const WAVE_SHIFT_S: f32 = 0.140;
/// 条的高度过渡时长。来源：`transition: height 75ms ease-out`。
const WAVE_GROW_S: f32 = 0.075;
/// 静音条高度。来源：capsule.js 的 `SILENT_HEIGHT = 2`。
const WAVE_SILENT_H: f32 = 2.0;
/// 最响条高。来源：capsule.js 的 `MAX_HEIGHT = 20`。
const WAVE_MAX_H: f32 = 20.0;
/// 不高于它就算静音条，画灰色。来源：capsule.js 的 `SILENT_MAX_PX = 4`。
const WAVE_SILENT_MAX_PX: f32 = 4.0;
/// 左侧渐隐宽度。来源：`.waveform { mask-image: linear-gradient(90deg, transparent 0%, #000 10px) }`。
/// mask 改的是条子**自己的 alpha**，底色怎么变都跟它无关 —— 拿底色盖的话，
/// 球展开成胶囊时底色正从红褪成深，红底上会凭空多出一块深色渐变块。
const WAVE_FADE_W: f32 = 10.0;
/// 静音死区：响度 ≤ 0.05 视为"没有可显示的声音"。
/// 静音判定的大头在后端（底噪估计），推过来的电平已经按"底噪×1.5"归过零。
const DEAD_ZONE: f32 = 0.05;
/// 展开后等形变落定再启动波形条的延迟。来源：capsule.js 的 `WAVEFORM_START_DELAY_MS = 620`。
/// 形变期间胶囊在变宽、条子也在动，两件事叠在一起容易糊成一片残影。
const WAVE_START_DELAY_S: f32 = 0.620;

// ---- 球 ↔ 胶囊的形变（.recording-pill 的 transition）----

/// 形变时长。来源：`max-width .8s cubic-bezier(.25, .85, .3, 1)`。
/// 刻意拉得很长：它只是"录音开始了"的一个视觉提示，慢慢长开比"啪"地弹出来舒服。
const MORPH_S: f32 = 0.8;
/// 底色 / 描边 / 字色的褪色时长。来源：`background-color .18s ease-out`（border-color、color 同）。
/// 颜色快褪、形状慢拉：0~180ms 红色迅速褪成深色，0~800ms 深色胶囊慢慢横向长开。
const COLOR_FADE_S: f32 = 0.18;
/// 收起时颜色**晚一点**变回红的延迟。来源：`body.orb-mode.orb-idle .recording-pill { transition-delay: .58s }`。
const COLOR_BACK_DELAY_S: f32 = 0.58;
/// 展开态内容淡入时长。来源：`body.orb-mode.orb-expanded .recording-pill > * { transition-duration: .1s }`。
const CONTENT_IN_S: f32 = 0.1;
/// 收起态内容淡出时长。来源：`body.orb-mode.orb-idle .recording-pill > * { transition-duration: .12s }`。
const CONTENT_OUT_S: f32 = 0.12;
/// 球图标让位给控件的淡出时长（.bar-orb transition: opacity .07s）。
const ICON_OUT_S: f32 = orb::ICON_EXIT_S;
/// 收起时球图标晚一点出现的延迟（.76s）。
const ICON_IN_DELAY_S: f32 = orb::ICON_ENTER_DELAY_S;

// ---- 图标（capsule.html 内联 SVG，24×24 视框、stroke-width 2、圆头圆角）----

/// 取消 ✕。来源：`.bar-cancel` 的两条 path。
const CANCEL_ICON: SvgIcon = SvgIcon {
    key: "pill-cancel",
    d: "M18 6 6 18M6 6l12 12",
};
/// 结束 ✓。来源：`.bar-stop`。
const STOP_ICON: SvgIcon = SvgIcon {
    key: "pill-stop",
    d: "M20 6 9 17l-5-5",
};
/// 出错提示（圆 + 叹号）。来源：`.icon-info`；circle 换成等价的 path。
const INFO_ICON: SvgIcon = SvgIcon {
    key: "pill-info",
    d: "M22 12a10 10 0 1 1-20 0 10 10 0 0 1 20 0zM12 16v-4M12 8h.01",
};
/// 复制。来源：`.bar-copy`；rect 换成等价的 path。
const COPY_ICON: SvgIcon = SvgIcon {
    key: "pill-copy",
    d: "M11 9h9a2 2 0 0 1 2 2v9a2 2 0 0 1-2 2h-9a2 2 0 0 1-2-2v-9a2 2 0 0 1 2-2zM5 15H4a2 2 0 0 1-2-2V4a2 2 0 0 1 2-2h9a2 2 0 0 1 2 2v1",
};

/// 命中表里的编号。
const ID_ORB: u16 = 0;
const ID_PILL: u16 = 1;
const ID_CANCEL: u16 = 2;
const ID_STOP: u16 = 3;
const ID_COPY: u16 = 4;
const ID_TEXT: u16 = 5;

/// 显示状态（capsule.js 的 setMode）。**唯一入口**：宿主推什么，前端就演什么 ——
/// "什么时候到哪个状态"归 presenter 的 dwell 表，覆盖层里一个收回定时器都不留。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// 待机：收回成球。
    Orb,
    /// 模型加载中：球上转圈，形态不动。
    Starting,
    Recording,
    Processing,
    ResultTerminal,
    ErrorTerminal,
    CancelledTerminal,
    /// 这轮被拒：球上方冒一句提示（气泡由 indicator 模型演），胶囊形态不动。
    RejectedBounce,
}

/// 显示状态带的载荷（capsule.js 的 payload 字段）。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Payload {
    /// 提示文案（错误原因 / 识别中 / 已输入 / 已取消 / 被拒原因）。
    pub message: String,
    /// 识别正文（结果态是识别结果；带原文的错误态是可复制的原文）。
    pub text: String,
    /// 有没有可复制的原文（带原文的错误态 = 注入失败，可反复重试）。
    pub can_copy: bool,
    /// 处理中的瞬态警告覆盖（等修饰键）：状态位仍是 processing。
    pub warn: bool,
    /// 警告覆盖时的正文（识别出的文字，不能丢）。
    pub body: String,
    /// 机器可读的原因码（暂不参与渲染）。
    pub reason: String,
}

/// 胶囊阶段（capsule.css 挂在 .recording-pill 上的 class）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Recording,
    Processing,
    Done,
    Error,
    Warning,
    Cancelled,
}

impl Phase {
    /// 胶囊里的默认状态文字（capsule.js 的 PHASE_TEXT）。
    /// 预览关着时提示就显示在这里（而不是文字条上）。
    pub fn label(self) -> &'static str {
        match self {
            Self::Recording => "",
            Self::Processing => "识别中…",
            Self::Done => "已输入",
            Self::Error => "出错了",
            // 警告态：识别是成功的、内容也在（剪贴板里），只是没送进目标窗口 ——
            // 胶囊里只放这么一句短的，详细报告在上面的文字条里。
            Self::Warning => "没送出去",
            Self::Cancelled => "已取消",
        }
    }
}

/// 文字条的配色分支（capsule.js 的 writeText kind）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextKind {
    Normal,
    Error,
    Warning,
    Cancelled,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Command {
    /// 显示状态的唯一入口。
    SetMode { mode: Mode, payload: Payload },
    /// 实时预览：每次都是整体替换（后端每次重新识别全部音频）。
    SetPreview(String),
    /// 一串滑动窗口电平，只取最新的一个喂给平滑器。
    SetLevels(Vec<f32>),
    /// 录音计时（秒）。
    SetElapsed(u64),
    SetTheme(crate::look::Tone),
    /// 实时预览文字条是否显示。
    SetPreviewEnabled(bool),
    /// 文字条保留期：球已经收回，框再留一会儿（false = 保留期结束）。
    ///
    /// 留多久由 presenter 的文字条保留表说了算，这里只演。
    SetTextbarHeld(bool),
    /// 常驻悬浮球模式：关掉就是"按热键才弹胶囊"的老样子。
    SetOrbMode(bool),
    /// 宿主把窗口摆到了新位置。
    ///
    /// `dpi` 是**这组 bounds 的换算基准**（目标屏的有效 DPI）：bounds 已经是按它算好的
    /// 物理尺寸。窗口因此跨屏时，系统给的建议矩形是拿旧 DPI 下的窗口矩形再折算一遍，
    /// 采纳它窗口会比内容矮一截 —— 见 [`Capsule::window_event`] 的 `DpiChanged` 分支。
    SetBounds { bounds: PxRect, dpi: u32 },
    Show,
    Hide,
    /// 把键盘焦点给窗口（文字条要选中 / 复制）。
    ///
    /// ⚠ 只能经宿主层的命令队列走：`SetFocus` 只对**调用线程**消息队列里的窗口生效，
    /// 而动作回传跑在应用层的 blocking 线程上 —— 那边直接调必然失败。
    Focus,
}

/// 胶囊发给宿主 / 应用的动作。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CapsuleAction {
    /// 点球开始录音。
    StartRecording,
    /// ✓：等同再按一次热键。
    StopRecording,
    /// ✕：放弃这一轮。
    CancelRecording,
    /// 带原文的错误常驻态里 ✕ 的语义是"关掉提示"，不是"取消这一轮"。
    Dismiss,
    /// 复制按钮：把识别结果手动写进剪贴板。
    CopyResult,
    /// 球形态右键：弹出功能菜单。球的屏幕矩形一并给出，宿主据此摆菜单窗口。
    OpenOrbMenu { orb: PxRect },
    /// 文字条里选中了 [start, start+len)（UTF-16），宿主可据此提供复制。
    TextSelected { start: u32, len: u32 },
    /// 文字条按下：宿主应把键盘焦点给窗口，否则选完 Ctrl+C 使不上劲。
    FocusTextbar,
    DragStarted,
    DragFinished,
}

/// 一段 CSS transition：从**当前计算值**出发，按（延迟 + 时长 + 曲线）走到新目标。
///
/// CSS 的语义是"属性值变了就从当前值开始过渡"，不是从旧目标出发 —— 中途反向时
/// 必须从半路接着走，否则会跳变。延迟也是跟着**新方向**走的（展开时颜色 0 延迟，
/// 收起时 0.58s），所以 go() 把时长 / 延迟 / 曲线一起换成新方向的。
///
/// 进度由 on_frame 的 dt 推进而不是读系统时钟：命中快照（`hit()`）和内容外接矩形
/// 都要在没有 `now` 的地方取当前形状，读时钟会让同一帧里的两处形状对不上。
#[derive(Clone, Copy, Debug)]
struct Tween {
    from: f32,
    to: f32,
    /// 已经过的时间（秒），含延迟。
    elapsed_s: f32,
    duration_s: f32,
    delay_s: f32,
    curve: Curve,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Curve {
    /// CSS 关键字 ease = cubic-bezier(.25, .1, .25, 1)。
    Ease,
    /// ease-out = cubic-bezier(0, 0, .58, 1)（颜色褪变）。
    EaseOut,
    /// 球 → 胶囊的形变曲线 cubic-bezier(.25, .85, .3, 1)。
    Morph,
}

impl Curve {
    fn apply(self, t: f32) -> f32 {
        match self {
            Self::Ease => ease(t),
            Self::EaseOut => cubic_bezier(0.0, 0.0, 0.58, 1.0, t),
            Self::Morph => cubic_bezier(0.25, 0.85, 0.3, 1.0, t),
        }
    }
}

impl Tween {
    fn at(value: f32) -> Self {
        Self {
            from: value,
            to: value,
            elapsed_s: 0.0,
            duration_s: 0.0,
            delay_s: 0.0,
            curve: Curve::Ease,
        }
    }
    fn value(&self) -> f32 {
        let t = ((self.elapsed_s - self.delay_s) / self.duration_s.max(1e-3)).clamp(0.0, 1.0);
        self.from + (self.to - self.from) * self.curve.apply(t)
    }
    fn settled(&self) -> bool {
        self.elapsed_s >= self.delay_s + self.duration_s
    }
    /// 目标变了：从**当前计算值**（用旧方向的时长 / 延迟 / 曲线算）出发，开始新方向的过渡。
    fn go(&mut self, to: f32, duration_s: f32, delay_s: f32, curve: Curve) {
        if (to - self.to).abs() < 1e-6 {
            return;
        }
        let current = self.value();
        self.from = current;
        self.to = to;
        self.elapsed_s = 0.0;
        self.duration_s = duration_s;
        self.delay_s = delay_s;
        self.curve = curve;
    }
    fn snap(&mut self, value: f32) {
        *self = Self::at(value);
    }
    fn advance(&mut self, dt: f32) {
        self.elapsed_s += dt.clamp(0.0, 0.1);
    }
}

/// 文字条的量测结果：盒子的宽与高（内容超出 max-height 的部分由绘制时的裁剪负责）。
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct TextBox {
    width: f32,
    height: f32,
}

/// 胶囊当前的配色（底 / 描边 / 字）。
#[derive(Clone, Copy, Debug, PartialEq)]
struct PillColors {
    fill: Color,
    stroke: Color,
    fg: Color,
}

fn mix_color(a: Color, b: Color, t: f32) -> Color {
    let t = t.clamp(0.0, 1.0);
    Color::new(
        a.r + (b.r - a.r) * t,
        a.g + (b.g - a.g) * t,
        a.b + (b.b - a.b) * t,
        a.a + (b.a - a.a) * t,
    )
}

/// 胶囊模型。L 是文本引擎的布局句柄类型（跨帧缓存用）。
pub struct Capsule<L> {
    mode: Mode,
    phase: Phase,
    /// 常驻悬浮球模式：关掉时胶囊一直就是胶囊，没有"球形态"。
    orb_mode: bool,
    /// 球有没有展开成胶囊（目标值；动画进度在 morph 里）。
    expanded: bool,
    /// 模型加载中：球上转圈。
    loading: bool,
    preview_enabled: bool,
    /// 文字条保留期：球已经收回，框按 presenter 的保留表再留一会儿。
    textbar_held: bool,

    /// 文字条正文（空 = 显示占位符）。
    text: String,
    /// 失败报告：显示在正文**上方**，与正文之间有一道明确的分隔。
    report: String,
    text_kind: TextKind,
    text_layout: Option<L>,
    report_layout: Option<L>,
    text_box: TextBox,
    /// 失败报告块的高度（文字 + padding-bottom）；0 = 没有报告。
    report_height: f32,
    /// 文字条里的选区 [start, start+len)，UTF-16。空选区 = None。
    selection: Option<(u32, u32)>,
    selecting: bool,

    /// 胶囊里的状态文字（覆盖文案优先，否则用 Phase::label）。
    label: Option<String>,
    label_layout: Option<(L, f32)>,
    elapsed: u64,
    timer_layout: Option<(L, f32)>,

    /// 带原文的错误常驻态：✕ = 关掉提示；复制按钮亮出来。
    dismissable: bool,
    can_copy: bool,

    // 波形（13 根滚动电平条）。
    bars: Vec<f32>,
    /// 每根条的目标高度（tick 时写入，绘制时按 75ms 过渡插值）。
    bar_targets: Vec<f32>,
    /// 每根条的年龄：0 = 最新。
    bar_ages: Vec<usize>,
    /// 上一根条的像素高度（三槽轮转用）。
    last_bar_height: f32,
    slot_index: usize,
    /// 电平滑器的当前值。
    smoother: f32,
    /// 当前（平滑后）的响度。
    level: f32,
    /// 距上一个 tick 已经过的秒数（位置 / 高度过渡的基准）。
    bar_tick_elapsed: f32,
    /// 距下一个 tick 还剩的秒数；None = 波形没在跑。
    bar_countdown: Option<f32>,

    // 动画进度。
    /// 0 = 球形态，1 = 胶囊形态（宽度按它插值）。
    morph: Tween,
    /// 0 = 球的红色，1 = 胶囊配色。
    color: Tween,
    /// 胶囊内容（波形 / 计时 / 按钮 / 状态文字）的不透明度。
    content: Tween,
    /// 球图标的不透明度。
    icon: Tween,
    /// 文字条的不透明度。
    textbar: Tween,
    /// 窗口级淡入淡出（非常驻模式下胶囊按热键出现 / 消失）。
    transition: Transition,
    /// 展开后已经过的秒数：波形条要等形变落定（620ms）才启动。
    expanded_elapsed: f32,

    hover: Option<u16>,
    press: Option<u16>,
    visible: bool,
    requested_visible: bool,
    dpi: u32,
    bounds: PxRect,
    /// `bounds` 的换算基准：窗口物理尺寸是按哪块屏的缩放算出来的。
    bounds_dpi: u32,
    look: Look,
    /// 动画起点：模型构造时刻（球图标的呼吸 / 加载圈的相位基准）。
    born: Instant,
}

/// 窗口的物理尺寸：逻辑 512×260 × 该窗口的缩放。
///
/// ⚠ 内容一律按 512×260 **DIP** 画（pill_rect / text_rect 只认 orb::WINDOW_*），
/// D2D 再乘 dpi/96 落到物理像素。窗口缓冲要是只有 512×260 **物理**像素，1.5 倍屏上
/// 球和胶囊整块落在窗口外面，屏幕上就是一片空白 —— 非球模式从不经 SetBounds
/// （只有 place_orb 推物理尺寸），这条初始值就是那条路径的全部尺寸来源。
/// 换算与 binding::window_physical_size / OrbMenu::new 一致。
fn window_bounds(dpi: u32) -> PxRect {
    let scale = f64::from(dpi.max(96)) / 96.0;
    PxRect::new(
        0,
        0,
        (f64::from(orb::WINDOW_W) * scale).round() as i32,
        (f64::from(orb::WINDOW_H) * scale).round() as i32,
    )
}

impl<L> Capsule<L> {
    pub fn new(dpi: u32, look: &Look, now: Instant) -> Self {
        Self {
            mode: Mode::Orb,
            phase: Phase::Recording,
            orb_mode: false,
            expanded: false,
            loading: false,
            preview_enabled: true,
            textbar_held: false,
            text: String::new(),
            report: String::new(),
            text_kind: TextKind::Normal,
            text_layout: None,
            report_layout: None,
            text_box: TextBox::default(),
            report_height: 0.0,
            selection: None,
            selecting: false,
            label: None,
            label_layout: None,
            elapsed: 0,
            timer_layout: None,
            dismissable: false,
            can_copy: false,
            bars: vec![WAVE_SILENT_H; WAVE_POOL],
            bar_targets: vec![WAVE_SILENT_H; WAVE_POOL],
            bar_ages: (0..WAVE_POOL).collect(),
            last_bar_height: 0.0,
            slot_index: 0,
            smoother: 0.0,
            level: 0.0,
            bar_tick_elapsed: 0.0,
            bar_countdown: None,
            morph: Tween::at(0.0),
            color: Tween::at(0.0),
            content: Tween::at(0.0),
            icon: Tween::at(1.0),
            textbar: Tween::at(0.0),
            transition: Transition::new(false),
            expanded_elapsed: 0.0,
            hover: None,
            press: None,
            visible: false,
            requested_visible: false,
            dpi,
            bounds: window_bounds(dpi),
            bounds_dpi: dpi,
            look: *look,
            born: now,
        }
    }

    pub fn is_expanded(&self) -> bool {
        self.expanded
    }

    /// 球形态的屏幕矩形（DesktopPx）。宿主用它摆菜单 / 提示气泡窗口。
    pub fn orb_bounds(&self) -> PxRect {
        let scale = f64::from(self.dpi.max(96)) / 96.0;
        let (x, y) = orb::orb_screen_position(
            self.bounds.x,
            self.bounds.y,
            self.bounds.width,
            self.bounds.height,
            scale,
        );
        let size = (f64::from(orb::ORB_SIZE) * scale).round() as i32;
        PxRect::new(x, y, size, size)
    }

    fn palette(&self) -> Palette {
        self.look.palette()
    }

    // ---- 形态 ----

    /// 球形态的目标配色（红底 + 半透明白边 + 深色图标）。
    fn orb_colors(&self, palette: &Palette) -> PillColors {
        PillColors {
            fill: if self.hover == Some(ID_ORB) {
                palette.orb_hover
            } else {
                palette.wave
            },
            stroke: palette.orb_stroke,
            fg: palette.wave_fg,
        }
    }

    /// 胶囊形态的目标配色（按阶段换底色 / 描边 / 字色）。
    fn pill_colors(&self, palette: &Palette) -> PillColors {
        match self.phase {
            Phase::Error => PillColors {
                fill: palette.err_bg,
                stroke: palette.err_stroke,
                fg: palette.err_fg,
            },
            Phase::Warning => PillColors {
                fill: palette.warn_bg,
                stroke: palette.warn_stroke,
                fg: palette.warn_fg,
            },
            _ => PillColors {
                fill: palette.deep,
                stroke: palette.stroke,
                fg: palette.fg,
            },
        }
    }

    fn set_expanded(&mut self, expanded: bool) {
        if self.expanded == expanded {
            return;
        }
        self.expanded = expanded;
        self.expanded_elapsed = 0.0;
        if !expanded {
            // 收起时波形立刻停（看不见，白烧 CPU）。
            self.bar_countdown = None;
        }
        // 形状慢拉（.8s）、颜色快褪（.18s）、内容与图标各自淡入淡出 —— 四条曲线各管各的阶段：
        // 0~100ms 控件就位，0~180ms 红色迅速褪成深色，0~800ms 深色胶囊慢慢横向长开。
        self.morph.go(
            if expanded { 1.0 } else { 0.0 },
            MORPH_S,
            0.0,
            Curve::Morph,
        );
        self.color.go(
            if expanded { 1.0 } else { 0.0 },
            COLOR_FADE_S,
            if expanded { 0.0 } else { COLOR_BACK_DELAY_S },
            Curve::EaseOut,
        );
        self.content.go(
            if expanded { 1.0 } else { 0.0 },
            if expanded { CONTENT_IN_S } else { CONTENT_OUT_S },
            0.0,
            Curve::Ease,
        );
        self.icon.go(
            if expanded { 0.0 } else { 1.0 },
            if expanded { ICON_OUT_S } else { 0.0 },
            if expanded { 0.0 } else { ICON_IN_DELAY_S },
            Curve::Ease,
        );
        // 文字条跟着"展不展开"走，但保留期里球收回它不动（见 textbar_target）。
        self.textbar.go(self.textbar_target(), TEXT_FADE_S, 0.0, Curve::Ease);
        if !expanded {
            self.selection = None;
            self.selecting = false;
        }
    }

    fn shows_textbar(&self) -> bool {
        self.preview_enabled && (self.expanded || self.textbar_held)
    }

    /// 文字条不透明度的目标值：与 shows_textbar 同一个判据。
    fn textbar_target(&self) -> f32 {
        if self.shows_textbar() {
            1.0
        } else {
            0.0
        }
    }

    // ---- 布局 ----

    /// 胶囊的内容宽度（fit-content）：边框 + 内边距 + 各子项 + 间隙。
    fn pill_content_width(&self) -> f32 {
        let inner = PILL_BORDER * 2.0 + PILL_PAD * 2.0;
        match self.phase {
            Phase::Recording => {
                let timer = self.timer_width();
                inner + BTN + PILL_GAP + (CONTENT_PAD_X * 2.0 + WAVE_W + timer) + PILL_GAP + BTN
            }
            _ => {
                let label = self.label_width();
                inner + BTN + PILL_GAP + (CONTENT_PAD_X * 2.0 + label) + PILL_GAP + BTN
            }
        }
    }

    fn timer_width(&self) -> f32 {
        let text = paint::format_elapsed(self.elapsed);
        self.timer_layout
            .as_ref()
            .map(|(_, width)| *width)
            .unwrap_or(text.chars().count() as f32 * TIMER_SIZE * TIMER_CHAR_RATIO)
            + TIMER_PAD_X * 2.0
    }

    fn label_width(&self) -> f32 {
        self.label_layout
            .as_ref()
            .map(|(_, width)| *width)
            .unwrap_or(0.0)
            .min(LABEL_MAX_W)
            + LABEL_PAD_X * 2.0
    }

    /// 当前帧的胶囊矩形（DIP，布局坐标）。
    ///
    /// 形变期间宽度 = min(fit-content, max-width)，max-width 从 40px 过渡到 480px ——
    /// 每一帧的布局尺寸就是那一帧的视觉尺寸，命中区永远和看到的一致（C# 版靠这条躲开
    /// "用 transform 会让上报的命中区和视觉形状错位"的坑；原生渲染里没有裁形，但形状
    /// 仍按布局尺寸走，动画中途不会抖）。
    fn pill_rect(&self) -> Rect {
        let max_w = PILL_MIN_W + (PILL_MAX_W - PILL_MIN_W) * self.morph.value();
        let width = if self.orb_mode {
            self.pill_content_width().clamp(PILL_MIN_W, max_w)
        } else {
            self.pill_content_width().clamp(PILL_MIN_W, PILL_MAX_W)
        };
        let bottom = orb::WINDOW_H - STACK_PAD_BOTTOM;
        let left = (orb::WINDOW_W - width) / 2.0;
        Rect::new(left, bottom - PILL_H, left + width, bottom)
    }

    /// 当前帧的文字条矩形（DIP，布局坐标）：在胶囊上方，水平居中。
    fn text_rect(&self) -> Rect {
        let pill = self.pill_rect();
        let width = self.text_box.width.clamp(TEXT_MIN_W, TEXT_MAX_W.min(CONTENT_MAX_W));
        let left = (orb::WINDOW_W - width) / 2.0;
        let bottom = pill.top - TEXT_GAP;
        Rect::new(left, bottom - self.text_box.height, left + width, bottom)
    }

    /// 文字条的排版样式（不含行距）。行距要按字体度量推，见 `text_style`。
    fn text_style_base() -> TextStyle<'static> {
        TextStyle {
            family: FontFamily::SystemUi,
            size: TEXT_SIZE,
            weight: 400,
            align: TextAlign::Leading,
            paragraph: ParagraphAlign::Near,
            wrap: true,
            line_spacing: None,
        }
    }

    /// 文字条的排版样式：CSS 的 `line-height: 1.8` → 每行 25.2 DIP。
    ///
    /// 基线落在行框的哪里由 CSS2.1 §10.8.1 的 half-leading 规则定：
    /// `half-leading = (line-height − (ascent + descent)) / 2`，基线距行框顶 = `half-leading + ascent`。
    /// ascent / descent 必须问排版要用的那个字体要（`TextEngine::font_metrics`）——
    /// 按字号拍一个比例会把这个和当成常数，而它随字体变。
    fn text_style(metrics: Option<FontMetrics>) -> TextStyle<'static> {
        let line_height = TEXT_SIZE * TEXT_LINE_HEIGHT;
        let (ascent, descent) = match metrics {
            Some(metrics) => (metrics.ascent, metrics.descent),
            None => (TEXT_SIZE * FALLBACK_ASCENT, TEXT_SIZE * FALLBACK_DESCENT),
        };
        TextStyle {
            line_spacing: Some(UniformLineSpacing {
                height: line_height,
                baseline: (line_height - (ascent + descent)) / 2.0 + ascent,
            }),
            ..Self::text_style_base()
        }
    }

    /// 量文字条：宽度贴合最长一行（`width: fit-content`），高度最多 TEXT_MAX_H。
    ///
    /// 超出 max-height 的部分不在这里滚动：CSS 的 `.textbar { overflow-y: auto }` 初始停在
    /// **顶部**，失败报告靠 `position: sticky; top: 0` 钉在上面，正文从它下面开始往下排。
    fn measure_text<T: TextEngine<Layout = L>>(&mut self, text: &T) {
        let style = Self::text_style(text.font_metrics(&Self::text_style_base()));
        let inner_max = TEXT_MAX_W - TEXT_PAD_X * 2.0 - PILL_BORDER * 2.0;
        let shown = if self.text.trim().is_empty() && self.report.trim().is_empty() {
            PLACEHOLDER
        } else {
            self.text.as_str()
        };
        let mut content_w: f32 = 0.0;
        let mut content_h: f32 = 0.0;
        self.report_layout = None;
        self.report_height = 0.0;
        if !self.report.trim().is_empty() {
            if let Some(layout) = text.layout(&self.report, &style, inner_max, 10_000.0) {
                let metrics = text.metrics(&layout);
                content_w = content_w.max(metrics.width);
                self.report_height = metrics.height + REPORT_PAD_BOTTOM;
                content_h += self.report_height + REPORT_MARGIN_BOTTOM + REPORT_DIVIDER;
                self.report_layout = Some(layout);
            }
        }
        self.text_layout = text.layout(shown, &style, inner_max, 10_000.0);
        if let Some(layout) = &self.text_layout {
            let metrics = text.metrics(layout);
            content_w = content_w.max(metrics.width);
            content_h += metrics.height;
        }
        let height = (content_h + TEXT_PAD_Y * 2.0 + PILL_BORDER * 2.0).min(TEXT_MAX_H);
        self.text_box = TextBox {
            width: (content_w + TEXT_PAD_X * 2.0 + PILL_BORDER * 2.0)
                .clamp(TEXT_MIN_W, TEXT_MAX_W.min(CONTENT_MAX_W)),
            height,
        };
    }

    fn measure_label<T: TextEngine<Layout = L>>(&mut self, text: &T) {
        let Some(label) = self.label.clone() else {
            self.label_layout = None;
            return;
        };
        let style = paint::label_style(LABEL_SIZE, LABEL_WEIGHT);
        let layout = paint::layout_label(text, &label, &style, LABEL_MAX_W, PILL_INNER_H);
        self.label_layout = layout.map(|layout| {
            let width = text.metrics(&layout).width;
            (layout, width)
        });
    }

    fn measure_timer<T: TextEngine<Layout = L>>(&mut self, text: &T) {
        let style = TextStyle {
            family: FontFamily::Monospace,
            size: TIMER_SIZE,
            weight: 400,
            align: TextAlign::Leading,
            paragraph: ParagraphAlign::Center,
            wrap: false,
            line_spacing: None,
        };
        let value = paint::format_elapsed(self.elapsed);
        self.timer_layout = text
            .layout(&value, &style, 200.0, PILL_INNER_H)
            .map(|layout| {
                let width = text.metrics(&layout).width;
                (layout, width)
            });
    }

    // ---- 波形 ----

    /// 进入录音：重来一遍，不保留上一次的残留高度。
    fn reset_bars(&mut self) {
        self.bars = vec![WAVE_SILENT_H; WAVE_POOL];
        self.bar_targets = vec![WAVE_SILENT_H; WAVE_POOL];
        self.bar_ages = (0..WAVE_POOL).collect();
        self.last_bar_height = 0.0;
        self.slot_index = 0;
        self.smoother = 0.0;
        self.level = 0.0;
        self.bar_tick_elapsed = 0.0;
        self.bar_countdown = None;
    }

    /// 响度（0..1）→ 条高（px）。4 段非线性，这是"对比度明显"的来源。
    ///
    /// ⚠ 输入是**绝对电平**（后端 dbfs_to_unit 的 dBFS 对数映射值），绝不按窗口内最大值
    /// 归一化 —— 归一化之后条子永远看起来是满的，用户就没法从条的高低看出声音大小。
    /// 分段边界跟 DEAD_ZONE 联动：死区一改，第一段的起点跟着走。
    fn map_height(level: f32) -> f32 {
        if level <= DEAD_ZONE {
            return WAVE_SILENT_H;
        }
        if level <= 0.5 {
            return 4.0 + (level - DEAD_ZONE) / (0.5 - DEAD_ZONE) * 8.0;
        }
        if level <= 0.75 {
            return 12.0 + (level - 0.5) / 0.25 * 6.0;
        }
        (18.0 + (level - 0.75) / 0.25 * 2.0).min(WAVE_MAX_H)
    }

    /// 电平滑：升快降慢（上升 0.7、下降 0.5），再叠一层自适应增益 ——
    /// 电平越低增益越大，底噪附近的小起伏也能看出来。
    fn smooth_level(&mut self, target: f32) {
        let current = self.smoother;
        let next = current + (target - current) * if target > current { 0.7 } else { 0.5 };
        self.smoother = next;
        let out = next + (target - next) * (0.3 + 0.5 * next);
        self.level = out.clamp(0.0, 1.0);
    }

    /// 三槽轮转：每次算出三个高度（过渡 / 当前 / 衰减）轮流用，相邻条因此天然错开，
    /// 不会是一排单调的长短 —— "流动感"的来源。
    fn next_bar_height(&mut self, current_px: f32, level: f32) -> f32 {
        let previous = self.last_bar_height;
        // 过渡条：与上一根做 65% 插值 → 缓升 / 缓降。
        let trans = previous + (current_px - previous) * 0.65;
        // 衰减条：回声感，越响掉得越多。
        let decay = if current_px <= WAVE_SILENT_MAX_PX {
            current_px
        } else {
            (current_px - (0.75 + 3.75 * level)).max(WAVE_SILENT_MAX_PX)
        };
        let slots = [trans, current_px, decay];
        let height = slots[self.slot_index % 3];
        self.slot_index += 1;
        self.last_bar_height = height;
        height.clamp(WAVE_SILENT_H, WAVE_MAX_H)
    }

    /// 推进一根新条：新条从右侧进，旧的从左侧出（滑出视口即被裁掉）。
    fn advance_bar(&mut self) {
        let current_px = Self::map_height(self.level);
        let height = self.next_bar_height(current_px, self.level);
        // 回收最老的一根（它已经在视口左侧外，回收时不会被人看见）。
        self.bars.remove(0);
        self.bar_targets.remove(0);
        self.bar_ages.remove(0);
        for age in self.bar_ages.iter_mut() {
            *age += 1;
        }
        // 新条从右侧进（年龄 0）；其余各根整体左移一个步距。
        self.bars.push(WAVE_SILENT_H);
        self.bar_targets.push(height);
        self.bar_ages.push(0);
        self.bar_tick_elapsed = 0.0;
    }

    /// 波形该不该跑：只在录音阶段，且形变落定之后（球展开成胶囊时延后 620ms）。
    fn bars_running(&self) -> bool {
        self.phase == Phase::Recording && self.expanded && self.expanded_elapsed >= WAVE_START_DELAY_S
    }

    fn tick_bars(&mut self, dt: f32) {
        self.bar_tick_elapsed += dt.clamp(0.0, 0.1);
        if !self.bars_running() {
            self.bar_countdown = None;
            return;
        }
        let Some(remaining) = self.bar_countdown else {
            self.bar_countdown = Some(WAVE_TICK_S);
            return;
        };
        let mut remaining = remaining - dt;
        if remaining <= 0.0 {
            self.advance_bar();
            // 固定周期推进，不随帧间隔漂移；落后太多时重新对齐，别一次补一长串。
            remaining += WAVE_TICK_S;
            if remaining <= 0.0 {
                remaining = WAVE_TICK_S;
            }
        }
        self.bar_countdown = Some(remaining);
    }

    // ---- 状态切换 ----

    fn set_phase(&mut self, phase: Phase, label: Option<String>) {
        self.phase = phase;
        self.label = label;
        if phase != Phase::Recording {
            // 滚动条只在录音阶段跑；别的阶段胶囊里换状态文字，条子停在那儿不动。
            self.bar_countdown = None;
        }
    }

    /// 清掉上一轮错误态留下的东西（原文、复制按钮、✕ 的语义）。
    fn reset_error_flags(&mut self) {
        self.dismissable = false;
        self.can_copy = false;
        self.text_kind = TextKind::Normal;
        self.report.clear();
    }

    fn apply_mode<T: TextEngine<Layout = L>>(&mut self, mode: Mode, payload: Payload, cx: &Cx<'_, T>) {
        self.mode = mode;
        self.loading = mode == Mode::Starting;
        match mode {
            Mode::Orb => {
                self.bar_countdown = None;
                // 胶囊收回了，按钮与 ✕ 的语义跟着没；框若还在保留期，它的内容与配色
                // 原样留着（球没了、框还在），新一轮录音才清场。
                self.dismissable = false;
                self.can_copy = false;
                if !self.textbar_held {
                    self.reset_error_flags();
                }
                self.label = None;
                self.set_expanded(false);
            }
            Mode::Starting => {
                // 球在转圈（等模型就绪）：胶囊形态不动。
            }
            Mode::RejectedBounce => {
                // 气泡的淡出是纯视觉，由 indicator 模型演；胶囊形态不动。
            }
            Mode::Recording => {
                // 新一轮录音：清场 —— 上一轮的文案、配色、波形、错误残留全清。
                self.text.clear();
                self.selection = None;
                self.selecting = false;
                self.reset_error_flags();
                self.reset_bars();
                self.elapsed = 0;
                self.measure_timer(cx.text);
                self.set_phase(Phase::Recording, None);
                self.measure_text(cx.text);
                self.measure_label(cx.text);
                if self.orb_mode {
                    self.set_expanded(true);
                }
            }
            Mode::Processing => {
                if payload.warn {
                    // 等修饰键的瞬态警告覆盖：正文（识别出的文字，不能丢）+ 警告样式
                    // + 报告位放规则说明。中段短词与"没送出去"同一警告家族。
                    if self.preview_enabled {
                        self.text = payload.body.clone();
                        self.report = payload.message.clone();
                        self.text_kind = TextKind::Warning;
                    }
                    let label = if payload.text.is_empty() {
                        "等你松键".to_string()
                    } else {
                        payload.text.clone()
                    };
                    self.set_phase(Phase::Warning, Some(label));
                } else {
                    let label = if payload.message.is_empty() {
                        None
                    } else {
                        Some(payload.message.clone())
                    };
                    self.set_phase(Phase::Processing, label);
                }
                self.measure_text(cx.text);
                self.measure_label(cx.text);
            }
            Mode::ResultTerminal => {
                if self.preview_enabled {
                    self.text = payload.text.clone();
                    self.report.clear();
                    self.text_kind = TextKind::Normal;
                }
                self.set_phase(Phase::Done, None);
                self.measure_text(cx.text);
                self.measure_label(cx.text);
            }
            Mode::ErrorTerminal => {
                // 错误**可能带着识别原文**（注入失败时）：带原文是警告态
                // （识别是成功的，内容也拿到了，只是没送进目标窗口），
                // 没有原文才是真的失败（错误色）。
                self.can_copy = payload.can_copy;
                self.dismissable = payload.can_copy;
                if payload.can_copy {
                    if self.preview_enabled {
                        self.text = payload.text.clone();
                        self.report = payload.message.clone();
                        self.text_kind = TextKind::Warning;
                        self.set_phase(Phase::Warning, None);
                    } else {
                        // 预览关着：文字条整块不显示，报告只能进胶囊的 label 位（一行截断即可）。
                        self.set_phase(Phase::Warning, Some(payload.message.clone()));
                    }
                } else if self.preview_enabled {
                    self.text = payload.message.clone();
                    self.report.clear();
                    self.text_kind = TextKind::Error;
                    self.set_phase(Phase::Error, None);
                } else {
                    self.set_phase(Phase::Error, Some(payload.message.clone()));
                }
                self.measure_text(cx.text);
                self.measure_label(cx.text);
            }
            Mode::CancelledTerminal => {
                if self.preview_enabled {
                    let message = if payload.message.is_empty() {
                        "已取消".to_string()
                    } else {
                        payload.message.clone()
                    };
                    self.text = message;
                    self.report.clear();
                    self.text_kind = TextKind::Cancelled;
                }
                self.set_phase(Phase::Cancelled, None);
                self.measure_text(cx.text);
                self.measure_label(cx.text);
            }
        }
    }

    /// 胶囊里各子项的矩形（布局坐标）：取消钮 / 内容区 / 右侧钮。
    fn pill_parts(&self) -> (Rect, Rect, Rect) {
        let pill = self.pill_rect();
        let inner = Rect::new(
            pill.left + PILL_BORDER + PILL_PAD,
            pill.top + PILL_BORDER + PILL_PAD,
            pill.right - PILL_BORDER - PILL_PAD,
            pill.bottom - PILL_BORDER - PILL_PAD,
        );
        let cancel = Rect::new(inner.left, inner.top, inner.left + BTN, inner.top + BTN);
        let right = Rect::new(inner.right - BTN, inner.top, inner.right, inner.top + BTN);
        let content = Rect::new(
            cancel.right + PILL_GAP,
            inner.top,
            right.left - PILL_GAP,
            inner.bottom,
        );
        (cancel, content, right)
    }

    fn animations_active(&self) -> bool {
        !self.morph.settled()
            || !self.color.settled()
            || !self.content.settled()
            || !self.icon.settled()
            || !self.textbar.settled()
            || self.transition.is_animating()
    }

    /// 胶囊右侧的状态图标正在转圈（识别中）。
    ///
    /// 这是一条**常驻**动画：它不随任何过渡落定而停，帧节拍必须跟着它走。
    /// 少了这一条，转圈只在状态切换与预览文字刷新时顺带画一帧，角度跟着预览的
    /// 刷新节奏跳 —— 看上去就是"没真的转起来、一卡一卡"。
    ///
    /// CSS 只给 `processing` 挂 `bar-spin`：
    /// `.recording-pill:not(.recording):not(.done):not(.error):not(.warning):not(.cancelled) .bar-state svg`
    /// —— 被排除的正是其余五个阶段，`cancelled` 显示同一个 loader 图标但静止。
    /// 有复制按钮时状态图标整块让位（`.error.can-copy .bar-state { display: none }`），
    /// 那里没有可转的图标。
    fn state_icon_spinning(&self) -> bool {
        self.phase == Phase::Processing && !self.can_copy && self.content.value() > 0.004
    }
}

impl<T: TextEngine> OverlayModel<T> for Capsule<T::Layout> {
    type Command = Command;
    type Action = CapsuleAction;
    type Pointer = UiPointer<CapsuleAction>;

    fn apply(&mut self, command: Command, cx: &Cx<'_, T>) -> Ops<CapsuleAction> {
        match command {
            Command::SetMode { mode, payload } => {
                self.apply_mode(mode, payload, cx);
                vec![WindowOp::Redraw]
            }
            Command::SetPreview(text) => {
                // 终态（done/error/warning/cancelled）之后控制器还会紧跟一对 preview("")
                // 用来清预览 —— 那一下会把刚定格的结果抹回占位符。终态的清场只认新一轮录音。
                if matches!(
                    self.phase,
                    Phase::Done | Phase::Error | Phase::Warning | Phase::Cancelled
                ) || !self.preview_enabled
                {
                    return Vec::new();
                }
                self.text = text;
                self.report.clear();
                self.text_kind = TextKind::Normal;
                self.selection = None;
                self.measure_text(cx.text);
                vec![WindowOp::Redraw]
            }
            Command::SetLevels(values) => {
                // 后端 30fps 推一串滑动窗口，而条子 140ms 才出一根，所以只取最新的一个值喂给平滑器，
                // **不做窗口内归一化** —— 归一化之后条子永远看起来是满的。
                if let Some(last) = values.last() {
                    self.smooth_level(*last);
                }
                Vec::new()
            }
            Command::SetElapsed(seconds) => {
                if self.elapsed != seconds {
                    self.elapsed = seconds;
                    self.measure_timer(cx.text);
                    return vec![WindowOp::Redraw];
                }
                Vec::new()
            }
            Command::SetTheme(tone) => {
                self.look.theme.tone = tone;
                vec![WindowOp::Redraw]
            }
            Command::SetPreviewEnabled(enabled) => {
                self.preview_enabled = enabled;
                // 两种情况都要把文字条清空：留着上一轮的旧内容，切回"开"的时候会闪一下。
                self.text.clear();
                self.report.clear();
                self.text_kind = TextKind::Normal;
                self.selection = None;
                self.measure_text(cx.text);
                self.textbar.go(self.textbar_target(), TEXT_FADE_S, 0.0, Curve::Ease);
                vec![WindowOp::Redraw]
            }
            Command::SetTextbarHeld(held) => {
                self.textbar_held = held;
                if !held {
                    self.selection = None;
                    self.selecting = false;
                }
                self.textbar.go(self.textbar_target(), TEXT_FADE_S, 0.0, Curve::Ease);
                vec![WindowOp::Redraw]
            }
            Command::SetOrbMode(enabled) => {
                self.orb_mode = enabled;
                if !enabled {
                    // 关掉常驻模式：回到"按热键才弹胶囊"的老样子。
                    self.set_expanded(false);
                    self.morph.snap(0.0);
                    self.color.snap(1.0);
                    self.content.snap(1.0);
                    self.icon.snap(0.0);
                    self.textbar.snap(self.textbar_target());
                } else {
                    self.set_expanded(self.mode == Mode::Recording);
                }
                vec![WindowOp::Redraw]
            }
            Command::SetBounds { bounds, dpi } => {
                self.bounds = bounds;
                self.bounds_dpi = dpi;
                vec![WindowOp::SetBounds(bounds)]
            }
            Command::Show => {
                self.visible = true;
                self.requested_visible = true;
                self.transition.show();
                // `Hide` 在退场开始时发 `SetInteractive(false)`（窗口变成 `WS_EX_TRANSPARENT`），
                // 交互态只能由 Show/Hide 成对维护：漏掉这一条，一次 Hide 之后窗口就永久穿透。
                // 宿主的命中测试判据就是 ex-style，不是另存的布尔量。
                vec![
                    WindowOp::SetInteractive(true),
                    WindowOp::Redraw,
                    WindowOp::RaiseTopmost,
                ]
            }
            Command::Hide => {
                self.requested_visible = false;
                if self.transition.hide() {
                    vec![WindowOp::SetInteractive(false)]
                } else {
                    self.visible = false;
                    vec![WindowOp::Hide]
                }
            }
            // 模型不改状态：焦点是宿主层的事，这里只把"要焦点"这个意图交回去，
            // 由窗口自己的 UI 线程在 execute 里兑现。
            Command::Focus => vec![WindowOp::Focus],
        }
    }

    fn input(&mut self, input: UiInput, cx: &Cx<'_, T>) -> Ops<CapsuleAction> {
        match input {
            UiInput::Hover(id) => {
                self.hover = id;
                vec![WindowOp::Redraw]
            }
            UiInput::Press(id) => {
                self.press = id;
                vec![WindowOp::Redraw]
            }
            UiInput::Click(id) => {
                self.press = None;
                match id {
                    // 点球 → 开始录音（球形态；展开后球图标已经让位，命中区也换成了胶囊）。
                    ID_ORB if !self.expanded => vec![WindowOp::Action(CapsuleAction::StartRecording)],
                    ID_CANCEL => {
                        if self.dismissable {
                            vec![WindowOp::Action(CapsuleAction::Dismiss)]
                        } else {
                            vec![WindowOp::Action(CapsuleAction::CancelRecording)]
                        }
                    }
                    ID_STOP => vec![WindowOp::Action(CapsuleAction::StopRecording)],
                    ID_COPY => vec![WindowOp::Action(CapsuleAction::CopyResult)],
                    _ => Vec::new(),
                }
            }
            UiInput::RightClick(id) => {
                // 只在球形态响应：展开成胶囊后右键没有菜单（那是录音操作区）。
                if id == ID_ORB && !self.expanded {
                    vec![WindowOp::Action(CapsuleAction::OpenOrbMenu {
                        orb: self.orb_bounds(),
                    })]
                } else {
                    Vec::new()
                }
            }
            UiInput::PointPress { id, point } if id == ID_TEXT => {
                let Some(layout) = &self.text_layout else {
                    return Vec::new();
                };
                let origin = self.body_origin();
                let index = cx
                    .text
                    .hit_test(layout, Point::new(point.x - origin.x, point.y - origin.y));
                self.selection = Some((index, 0));
                self.selecting = true;
                vec![
                    WindowOp::Action(CapsuleAction::FocusTextbar),
                    WindowOp::Redraw,
                ]
            }
            UiInput::PointDrag { id, point } if id == ID_TEXT => {
                let Some(layout) = &self.text_layout else {
                    return Vec::new();
                };
                let Some((start, _)) = self.selection else {
                    return Vec::new();
                };
                let origin = self.body_origin();
                let index = cx
                    .text
                    .hit_test(layout, Point::new(point.x - origin.x, point.y - origin.y));
                self.selection = Some((start.min(index), start.abs_diff(index)));
                vec![WindowOp::Redraw]
            }
            UiInput::PointRelease { id, .. } if id == ID_TEXT => {
                self.selecting = false;
                match self.selection {
                    Some((start, len)) if len > 0 => {
                        vec![WindowOp::Action(CapsuleAction::TextSelected { start, len })]
                    }
                    _ => {
                        self.selection = None;
                        vec![WindowOp::Redraw]
                    }
                }
            }
            _ => Vec::new(),
        }
    }

    fn window_event(&mut self, event: WindowEvent, _cx: &Cx<'_, T>) -> Ops<CapsuleAction> {
        match event {
            WindowEvent::Moved { x, y } => {
                self.bounds.x = x;
                self.bounds.y = y;
                Vec::new()
            }
            WindowEvent::SystemDragEnded { bounds } => {
                self.bounds = bounds;
                // 松手时窗口矩形就是它此刻所在屏的物理尺寸。
                self.bounds_dpi = self.dpi;
                vec![WindowOp::Action(CapsuleAction::DragFinished)]
            }
            WindowEvent::DpiChanged { dpi, suggested } => {
                if dpi != 0 {
                    self.dpi = dpi;
                }
                // 系统建议矩形是「窗口在**旧 DPI** 下的物理矩形 × 新旧 DPI 之比」。
                //
                // bounds 还是旧 DPI 下的尺寸时（拖球跨屏），它正是把窗口折算到新屏的答案，
                // 必须采纳；bounds 已经按这个 dpi 算好时（`place_orb` 按目标屏缩放推过来的），
                // 再折算一遍窗口就比内容矮：球底边居中，下半截落在窗口外被裁掉。
                if self.bounds_dpi == dpi {
                    return vec![WindowOp::Redraw];
                }
                self.bounds = suggested;
                self.bounds_dpi = dpi;
                vec![WindowOp::SetBounds(suggested), WindowOp::Redraw]
            }
            WindowEvent::AreaChanged | WindowEvent::Focus(_) => Vec::new(),
        }
    }

    fn set_look(&mut self, look: &Look) -> Ops<CapsuleAction> {
        self.look = *look;
        vec![WindowOp::Redraw]
    }

    fn on_frame(&mut self, dt: f32, cx: &Cx<'_, T>) -> Ops<CapsuleAction> {
        self.morph.advance(dt);
        self.color.advance(dt);
        self.content.advance(dt);
        self.icon.advance(dt);
        self.textbar.advance(dt);
        if self.expanded {
            self.expanded_elapsed += dt.clamp(0.0, 0.1);
        }
        self.tick_bars(dt);
        let (_, finished) = self.transition.tick(cx.now);
        let mut ops = Vec::new();
        if finished && self.transition.is_fully_hidden() {
            self.visible = false;
            ops.push(WindowOp::Hide);
        }
        ops.push(WindowOp::Redraw);
        ops
    }

    fn wants_frames(&self, _now: Instant) -> bool {
        if !self.visible {
            return false;
        }
        // 球图标的呼吸与加载圈是常驻动画：只要球露着脸就要帧。
        let orb_animating = self.orb_mode && !self.expanded;
        self.animations_active()
            || self.bar_countdown.is_some()
            || orb_animating
            || self.bars_running()
            || self.state_icon_spinning()
    }

    fn prepare_frame(&mut self, cx: &Cx<'_, T>) -> Option<FrameSpec> {
        if !self.visible {
            return None;
        }
        if cx.dpi != 0 {
            self.dpi = cx.dpi;
        }
        Some(FrameSpec {
            bounds: self.bounds,
            dpi: self.dpi,
            alpha: self.transition.visual(),
        })
    }

    fn hit(&self) -> HitMap {
        let mut map = HitMap::new(self.dpi);
        if !self.visible {
            return map;
        }
        map.set_hover(self.hover);
        if !self.expanded {
            // 球形态：只有球那一小块可交互。圆形靠宿主的像素 alpha 命中测试成立，
            // 这里给的是它的外接矩形（宿主把圆外的透明像素挡掉）。
            // 文字条若还在保留期（球收回了、框还在），它照样可选中复制。
            if self.shows_textbar() {
                map.push(ID_TEXT, self.text_rect(), HitKind::Text);
            }
            if self.orb_mode {
                let center = orb::orb_center();
                let half = orb::ORB_SIZE / 2.0;
                map.push(
                    ID_ORB,
                    Rect::new(
                        center.x - half,
                        center.y - half,
                        center.x + half,
                        center.y + half,
                    ),
                    HitKind::DraggableButton,
                );
                // 5px 判据：区分"点球录音"和"拖球挪位置"。
                map.set_drag_threshold(orb::ORB_DRAG_THRESHOLD);
            }
            return map;
        }
        let (cancel, content, right) = self.pill_parts();
        let pill = self.pill_rect();
        // 文字条：可选文本（按下 / 拖动 / 抬起原样交给模型）。
        if self.shows_textbar() {
            map.push(ID_TEXT, self.text_rect(), HitKind::Text);
        }
        // 胶囊本体：按下即拖（阈值 0）——"看到把手就能拖"。
        map.push(ID_PILL, pill, HitKind::Drag);
        map.push(ID_CANCEL, cancel, HitKind::Button);
        let _ = content;
        match self.phase {
            Phase::Recording => map.push(ID_STOP, right, HitKind::Button),
            // 有复制按钮时状态图标让位：文案已经说明了出错，两个图标并排反而挤。
            _ if self.can_copy => map.push(ID_COPY, right, HitKind::Button),
            _ => {}
        }
        map.set_drag_threshold(0.0);
        map
    }

    fn draw<C: Canvas<Text = T>>(&self, canvas: &mut C, now: Instant) {
        let palette = self.palette();
        if self.shows_textbar() {
            let alpha = self.textbar.value();
            if alpha > 0.004 {
                self.draw_textbar(canvas, &palette, alpha);
            }
        }
        self.draw_pill(canvas, now, &palette);
    }

    /// 当前帧实际有内容的紧凑外接矩形（DIP）：文字条 + 胶囊。宿主可只重绘这一块。
    fn content_bounds(&self) -> Option<Rect> {
        let pill = self.pill_rect();
        if self.shows_textbar() {
            Some(pill.union(&self.text_rect()))
        } else {
            Some(pill)
        }
    }
}

fn with_alpha(color: Color, alpha: f32) -> Color {
    Color::new(color.r, color.g, color.b, color.a * alpha)
}

/// CSS 的 brightness(0.92)：只压暗 RGB，不动 alpha。
fn scale_rgb(color: Color, k: f32) -> Color {
    Color::new(color.r * k, color.g * k, color.b * k, color.a)
}

/// 把图标路径（24×24 视框）旋转 + 缩放 + 平移到 rect 里。
///
/// 旋转必须在这里做：Canvas 的变换只有"等比缩放 + 平移"，没有旋转 ——
/// 转圈图标（loader）每帧都要一个新角度，只能逐帧生成路径走 stroke_path。
fn transformed_path(d: &str, rect: Rect, rotation_deg: f32) -> Option<Vec<crate::svg::SvgSeg>> {
    use crate::svg::{parse_svg_path, SvgSeg};
    let segments = parse_svg_path(d).ok()?;
    let scale = rect.width() / orb::ICON_VIEWBOX;
    let cx = rect.left + rect.width() / 2.0;
    let cy = rect.top + rect.height() / 2.0;
    let (sin, cos) = rotation_deg.to_radians().sin_cos();
    let half = orb::ICON_VIEWBOX / 2.0;
    let map = |x: f32, y: f32| {
        let (vx, vy) = (x - half, y - half);
        Point::new(cx + (vx * cos - vy * sin) * scale, cy + (vx * sin + vy * cos) * scale)
    };
    Some(
        segments
            .into_iter()
            .map(|segment| match segment {
                SvgSeg::Move(x, y) => {
                    let p = map(x, y);
                    SvgSeg::Move(p.x, p.y)
                }
                SvgSeg::Line(x, y) => {
                    let p = map(x, y);
                    SvgSeg::Line(p.x, p.y)
                }
                SvgSeg::Bezier(c1x, c1y, c2x, c2y, x, y) => {
                    let (a, b, c) = (map(c1x, c1y), map(c2x, c2y), map(x, y));
                    SvgSeg::Bezier(a.x, a.y, b.x, b.y, c.x, c.y)
                }
                SvgSeg::Arc {
                    x,
                    y,
                    rx,
                    ry,
                    rotation,
                    large,
                    sweep,
                } => {
                    let p = map(x, y);
                    SvgSeg::Arc {
                        x: p.x,
                        y: p.y,
                        rx: rx * scale,
                        ry: ry * scale,
                        rotation: rotation + rotation_deg,
                        large,
                        sweep,
                    }
                }
                SvgSeg::Close => SvgSeg::Close,
            })
            .collect(),
    )
}

impl<L: Clone> Capsule<L> {
    /// 文字条的内框（去掉边框与内边距）。
    fn text_inner(&self) -> Rect {
        let rect = self.text_rect();
        Rect::new(
            rect.left + PILL_BORDER + TEXT_PAD_X,
            rect.top + PILL_BORDER + TEXT_PAD_Y,
            rect.right - PILL_BORDER - TEXT_PAD_X,
            rect.bottom - PILL_BORDER - TEXT_PAD_Y,
        )
    }

    /// 正文的绘制原点：报告块之下（文字条从顶部往下排，见 `measure_text` 的说明）。
    fn body_origin(&self) -> Point {
        let inner = self.text_inner();
        let report_block = if self.report_height > 0.0 {
            self.report_height + REPORT_MARGIN_BOTTOM + REPORT_DIVIDER
        } else {
            0.0
        };
        Point::new(inner.left, inner.top + report_block)
    }

    /// 画一个 lucide 描边图标：stroke-width 2、圆头圆角（capsule.html 的 svg 属性）。
    /// 不旋转的图标走 stroke_icon（后端能按 key 缓存平台路径），旋转的走 stroke_path。
    fn draw_icon<C: Canvas>(
        canvas: &mut C,
        icon: &SvgIcon,
        rect: Rect,
        color: Color,
        rotation_deg: f32,
    ) {
        if color.a <= 0.004 {
            return;
        }
        let scale = rect.width() / orb::ICON_VIEWBOX;
        if rotation_deg == 0.0 {
            canvas.save();
            canvas.concat_transform(Transform {
                scale,
                dx: rect.left,
                dy: rect.top,
            });
            // 变换内：线宽随缩放走，传视框单位。
            canvas.stroke_icon(icon, color, Stroke::round(orb::ICON_STROKE));
            canvas.restore();
        } else if let Some(path) = transformed_path(icon.d, rect, rotation_deg) {
            canvas.stroke_path(&path, color, Stroke::round(orb::ICON_STROKE * scale));
        }
    }

    /// 画一个圆形按钮（底色 + 居中图标）。
    fn draw_button<C: Canvas>(
        canvas: &mut C,
        rect: Rect,
        fill: Color,
        fg: Color,
        icon: &SvgIcon,
        icon_size: f32,
        alpha: f32,
    ) {
        let center = Point::new(rect.left + rect.width() / 2.0, rect.top + rect.height() / 2.0);
        canvas.fill_circle(center, rect.width() / 2.0, with_alpha(fill, alpha));
        let half = icon_size / 2.0;
        Self::draw_icon(
            canvas,
            icon,
            Rect::new(center.x - half, center.y - half, center.x + half, center.y + half),
            with_alpha(fg, alpha),
            0.0,
        );
    }

    /// 13 根滚动电平条：新条从右侧进，旧的从左侧出（滑出视口即被裁掉）。
    fn draw_wave<C: Canvas>(&self, canvas: &mut C, rect: Rect, palette: &Palette, alpha: f32) {
        // 位置过渡 140ms linear；高度过渡 75ms ease-out（略短，避免拖尾）。
        let shift = (self.bar_tick_elapsed / WAVE_SHIFT_S).clamp(0.0, 1.0);
        let grow = Curve::EaseOut.apply((self.bar_tick_elapsed / WAVE_GROW_S).clamp(0.0, 1.0));
        for (index, age) in self.bar_ages.iter().enumerate() {
            // 年龄 ≥1 的条从上一步的位置滑过来；最新的那根瞬移到位（CSS 里先关掉过渡再放开）。
            let age_display = if *age == 0 {
                0.0
            } else {
                *age as f32 - 1.0 + shift
            };
            let right = rect.right - age_display * WAVE_STEP;
            let left = right - WAVE_BAR_W;
            if left <= rect.left - WAVE_BAR_W {
                continue;
            }
            let target = self.bar_targets[index];
            // **只有最新的那根条**（年龄 0）从静音高度长到目标 —— 对应 capsule.js 里
            // 「先 `transition: none` 设成静音高度，再恢复过渡让它长上去」那一段。
            //
            // 其余条的高度在出生时（`advance_bar`）就定好了，之后**只平移**。
            // ⚠ 要是让它们也吃这个 `grow`，而 `bar_tick_elapsed` 每 tick 都归零，
            // 整排条就会在每个 tick 重新「展开」一次 —— 看上去就是边挪边上下跳、
            // 展开又收起（实测反馈）。位置过渡（`shift`）才该归全体条。
            let height = if *age == 0 {
                WAVE_SILENT_H + (target - WAVE_SILENT_H) * grow
            } else {
                target
            };
            // 左侧渐隐改的是条子**自己的 alpha**，底色怎么变都跟它无关。
            let fade = ((left - rect.left) / WAVE_FADE_W).clamp(0.0, 1.0);
            // 静音条画灰色，别让人以为一直在响。
            let color = if target <= WAVE_SILENT_MAX_PX {
                palette.wave_dim
            } else {
                palette.wave
            };
            canvas.fill_rounded_rect(
                Rect::new(left, rect.bottom - height, right, rect.bottom),
                WAVE_BAR_W / 2.0,
                with_alpha(color, alpha * fade),
            );
        }
    }

    fn draw_textbar<C>(&self, canvas: &mut C, palette: &Palette, alpha: f32)
    where
        C: Canvas,
        C::Text: TextEngine<Layout = L>,
    {
        let rect = self.text_rect();
        let (fill, stroke, fg) = match self.text_kind {
            TextKind::Normal => (palette.deep, palette.stroke, palette.fg),
            TextKind::Error => (palette.err_bg, palette.err_stroke, palette.err_fg),
            TextKind::Warning => (palette.warn_bg, palette.warn_stroke, palette.warn_fg),
            // 取消态：中性灰，不惊动用户。
            TextKind::Cancelled => (palette.deep, palette.stroke, palette.dim3),
        };
        paint::panel(
            canvas,
            rect,
            TEXT_RADIUS,
            with_alpha(fill, alpha),
            with_alpha(stroke, alpha),
        );
        let inner = self.text_inner();
        if inner.width() <= 0.0 || inner.height() <= 0.0 {
            return;
        }
        canvas.save();
        canvas.clip_rect(inner);

        let empty = self.text.trim().is_empty() && self.report.trim().is_empty();
        let body_color = with_alpha(if empty { palette.dim } else { fg }, alpha);
        if let Some(layout) = &self.text_layout {
            let origin = self.body_origin();
            // 选区底色：画在文字下面。
            if let Some((start, len)) = self.selection.filter(|(_, len)| *len > 0) {
                for range in canvas.text().range_rects(layout, start, len) {
                    canvas.fill_rounded_rect(
                        Rect::new(
                            origin.x + range.left,
                            origin.y + range.top,
                            origin.x + range.right,
                            origin.y + range.bottom,
                        ),
                        0.0,
                        with_alpha(palette.state_bg, alpha),
                    );
                }
            }
            canvas.draw_text(layout, origin, body_color, None);
        }

        if let Some(layout) = &self.report_layout {
            // 报告钉在顶部（sticky）：正文再长，失败原因也一直看得见。
            // 先铺底色 —— 钉住的内容从底下滚过时，不铺底色会透出下面的正文。
            let divider_top = inner.top + self.report_height + REPORT_MARGIN_BOTTOM;
            canvas.fill_rounded_rect(
                Rect::new(inner.left, inner.top, inner.right, divider_top + REPORT_DIVIDER),
                0.0,
                with_alpha(fill, alpha),
            );
            canvas.draw_text(layout, Point::new(inner.left, inner.top), with_alpha(fg, alpha), None);
            canvas.fill_rounded_rect(
                Rect::new(inner.left, divider_top, inner.right, divider_top + REPORT_DIVIDER),
                0.0,
                with_alpha(stroke, alpha),
            );
        }
        canvas.restore();
    }

    fn draw_pill<C>(&self, canvas: &mut C, now: Instant, palette: &Palette)
    where
        C: Canvas,
        C::Text: TextEngine<Layout = L>,
    {
        let rect = self.pill_rect();
        let t = self.color.value();
        let orb_colors = self.orb_colors(palette);
        let pill_colors = self.pill_colors(palette);
        let colors = PillColors {
            fill: mix_color(orb_colors.fill, pill_colors.fill, t),
            stroke: mix_color(orb_colors.stroke, pill_colors.stroke, t),
            fg: mix_color(orb_colors.fg, pill_colors.fg, t),
        };
        // 球形态的 20px 圆角与胶囊的 999px（= 半高）相等 —— 半径不需要单独过渡。
        paint::panel(canvas, rect, PILL_H / 2.0, colors.fill, colors.stroke);
        // 内容一律裁在胶囊里：形变期间宽度还没长开时，里面淡入的波形/按钮不能溢出到胶囊外面。
        canvas.save();
        canvas.clip_rect(rect);

        let elapsed = now.saturating_duration_since(self.born).as_secs_f32();
        let icon_alpha = self.icon.value();
        if self.orb_mode && icon_alpha > 0.004 {
            let center = orb::orb_center();
            let half = orb::ICON_SIZE / 2.0;
            let icon_rect = Rect::new(
                center.x - half,
                center.y - half,
                center.x + half,
                center.y + half,
            );
            if self.loading {
                // 模型加载中：麦克风退场，loader 顶上并旋转 —— "这个球暂时不能用"一眼可读。
                Self::draw_icon(
                    canvas,
                    &orb::LOADER_ICON,
                    icon_rect,
                    with_alpha(colors.fg, icon_alpha),
                    orb::spin_angle(elapsed),
                );
            } else {
                // 麦克风极轻的呼吸，示意"随时能说话"；只动 opacity。
                Self::draw_icon(
                    canvas,
                    &orb::MIC_ICON,
                    icon_rect,
                    with_alpha(colors.fg, icon_alpha * orb::breathe_alpha(elapsed)),
                    0.0,
                );
            }
        }

        let content_alpha = self.content.value();
        if content_alpha > 0.004 {
            let (cancel, content, right) = self.pill_parts();
            let cancel_fill = if self.hover == Some(ID_CANCEL) || self.press == Some(ID_CANCEL) {
                palette.cancel_btn_hover
            } else {
                palette.cancel_btn
            };
            Self::draw_button(
                canvas,
                cancel,
                cancel_fill,
                palette.fg,
                &CANCEL_ICON,
                16.0,
                content_alpha,
            );
            match self.phase {
                Phase::Recording => {
                    // 形变期间胶囊还没长到 fit-content 宽度，内容区比内容窄：
                    // CSS 的 `.bar-content { justify-content: center }` 让内容在内容区里
                    // 居中 —— 内容区窄于内容时两侧**等量溢出**（左半被胶囊的 overflow 裁掉），
                    // 不是靠左排。落定后内容区宽 = fit 宽，偏移归零。
                    let fit = CONTENT_PAD_X * 2.0 + WAVE_W + self.timer_width();
                    let row_left = content.left + (content.width() - fit) / 2.0;
                    let wave_top = content.top + (content.height() - WAVE_H) / 2.0;
                    let wave = Rect::new(
                        row_left + CONTENT_PAD_X,
                        wave_top,
                        row_left + CONTENT_PAD_X + WAVE_W,
                        wave_top + WAVE_H,
                    );
                    self.draw_wave(canvas, wave, palette, content_alpha);
                    if let Some((layout, width)) = &self.timer_layout {
                        let timer_rect = Rect::new(
                            wave.right,
                            content.top,
                            wave.right + TIMER_PAD_X * 2.0 + width,
                            content.bottom,
                        );
                        canvas.save();
                        canvas.clip_rect(timer_rect);
                        canvas.draw_text(
                            layout,
                            Point::new(wave.right + TIMER_PAD_X, content.top),
                            with_alpha(palette.dim2, content_alpha),
                            None,
                        );
                        canvas.restore();
                    }
                    // 结束钮：红底 + 深色对勾；悬停压暗到 0.92。
                    let stop_fill = if self.hover == Some(ID_STOP) {
                        scale_rgb(palette.wave, 0.92)
                    } else {
                        palette.wave
                    };
                    Self::draw_button(
                        canvas,
                        right,
                        stop_fill,
                        palette.wave_fg,
                        &STOP_ICON,
                        17.0,
                        content_alpha,
                    );
                }
                _ => {
                    if let Some((layout, width)) = &self.label_layout {
                        // 同录音态：内容在内容区里居中（见上面 `.bar-content` 的说明）。
                        let fit = CONTENT_PAD_X * 2.0 + LABEL_PAD_X * 2.0 + width;
                        let row_left = content.left + (content.width() - fit) / 2.0;
                        let label_rect = Rect::new(
                            row_left + CONTENT_PAD_X,
                            content.top,
                            row_left + CONTENT_PAD_X + LABEL_PAD_X * 2.0 + width,
                            content.bottom,
                        );
                        paint::draw_label_layout(
                            canvas,
                            layout,
                            label_rect,
                            with_alpha(colors.fg, content_alpha),
                        );
                    }
                    if self.can_copy {
                        // 有复制按钮时状态图标让位：文案已经说明了出错，两个图标并排反而挤。
                        let fill = if self.hover == Some(ID_COPY) {
                            palette.cancel_btn_hover
                        } else {
                            palette.state_bg
                        };
                        Self::draw_button(
                            canvas,
                            right,
                            fill,
                            palette.fg,
                            &COPY_ICON,
                            16.0,
                            content_alpha,
                        );
                    } else {
                        // processing 与 cancelled 共用 loader 图标，但只有 processing 在转
                        // （CSS 的 bar-spin 选择器把 cancelled 排除在外，见 `state_icon_spinning`）。
                        let (bg, fg, icon, spin) = match self.phase {
                            Phase::Done => (palette.wave, palette.wave_fg, &STOP_ICON, 0.0),
                            Phase::Error => (palette.state_bg, palette.err_icon, &INFO_ICON, 0.0),
                            Phase::Warning => (palette.state_bg, palette.warn_icon, &INFO_ICON, 0.0),
                            _ => (
                                palette.state_bg,
                                palette.wave,
                                &orb::LOADER_ICON,
                                if self.state_icon_spinning() {
                                    orb::spin_angle(elapsed)
                                } else {
                                    0.0
                                },
                            ),
                        };
                        let center = Point::new(
                            right.left + right.width() / 2.0,
                            right.top + right.height() / 2.0,
                        );
                        canvas.fill_circle(center, BTN / 2.0, with_alpha(bg, content_alpha));
                        let half = 8.0;
                        Self::draw_icon(
                            canvas,
                            icon,
                            Rect::new(
                                center.x - half,
                                center.y - half,
                                center.x + half,
                                center.y + half,
                            ),
                            with_alpha(fg, content_alpha),
                            spin,
                        );
                    }
                }
            }
        }
        canvas.restore();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `place_orb` 推的窗口矩形**已经是按目标屏的缩放算好的**；窗口因此跨屏时，系统给的
    /// 建议矩形是拿建窗屏的 DPI 再折算一遍，采纳它窗口就比内容矮 —— 球底边居中，下半截
    /// 落在窗口外，屏幕上只剩最上面那一小条球冠。
    ///
    /// 数字取自实测（1.75 屏 → 1.5 屏）：`place_orb` 给 768×390，系统建议 658×334
    /// （= 768×390 × 144/168），内容按 144 画时球占 y∈[315,375)，334 的窗口只装得下 19px。
    #[test]
    fn bounds_already_scaled_for_the_target_monitor_survive_a_dpi_change() {
        use crate::testing::{FakeLayout, FakeText};
        use std::rc::Rc;

        let now = Instant::now();
        let text = FakeText;
        let cx = |at: Instant| Cx {
            now: at,
            dpi: 168,
            area: PxRect::default(),
            text: &text,
        };
        let mut model = Capsule::<Rc<FakeLayout>>::new(168, &Look::WINDOWS_LEGACY, now);
        let bounds = PxRect::new(-588, 1530, 768, 390);
        OverlayModel::<FakeText>::apply(
            &mut model,
            Command::SetBounds { bounds, dpi: 144 },
            &cx(now),
        );
        let suggested = PxRect::new(-588, 1530, 658, 334);
        let ops = OverlayModel::<FakeText>::window_event(
            &mut model,
            WindowEvent::DpiChanged { dpi: 144, suggested },
            &cx(now),
        );

        assert_eq!(model.bounds, bounds, "已经是目标屏尺寸的窗口矩形不该被建议矩形覆盖");
        assert!(
            !ops.iter().any(|op| matches!(op, WindowOp::SetBounds(_))),
            "不该再让宿主按建议矩形挪窗口"
        );

        // 内容一律按 DIP 画再乘 dpi：球的物理下沿必须还在窗口里。
        let scale = f64::from(model.dpi) / 96.0;
        let orb_bottom =
            (f64::from(orb::orb_center().y) * scale + f64::from(orb::ORB_SIZE) / 2.0 * scale).ceil();
        assert!(
            orb_bottom <= f64::from(model.bounds.height),
            "球的下沿 {orb_bottom} 落在 {h} 高的窗口外面",
            h = model.bounds.height
        );
    }

    /// 反过来：窗口尺寸还是**旧屏** DPI 下的物理尺寸时（拖球跨屏），系统建议矩形正是把它
    /// 折算到新屏的答案，必须采纳 —— 否则内容按新 DPI 画进旧尺寸的窗口，球照样被裁。
    #[test]
    fn a_window_moved_to_another_monitor_takes_the_suggested_rect() {
        use crate::testing::{FakeLayout, FakeText};
        use std::rc::Rc;

        let now = Instant::now();
        let text = FakeText;
        let cx = |at: Instant| Cx {
            now: at,
            dpi: 168,
            area: PxRect::default(),
            text: &text,
        };
        // 建窗在 1.75 屏：896×455，bounds 的换算基准也是 168。
        let mut model = Capsule::<Rc<FakeLayout>>::new(168, &Look::WINDOWS_LEGACY, now);
        let suggested = PxRect::new(100, 200, 768, 390);
        let ops = OverlayModel::<FakeText>::window_event(
            &mut model,
            WindowEvent::DpiChanged { dpi: 144, suggested },
            &cx(now),
        );

        assert_eq!(model.bounds, suggested, "旧屏尺寸的窗口必须按建议矩形折算到新屏");
        assert!(ops.contains(&WindowOp::SetBounds(suggested)));
    }

    #[test]
    fn initial_window_size_scales_with_the_window_dpi() {
        // 非球模式从不推 SetBounds（只有 place_orb 推物理尺寸），窗口缓冲的尺寸全靠这条
        // 初始值 —— 漏乘缩放的话高 DPI 下内容整块画到窗口外面，屏幕上是一片空白。
        let look = Look::WINDOWS_LEGACY;
        assert_eq!(
            Capsule::<()>::new(96, &look, Instant::now()).bounds,
            PxRect::new(0, 0, 512, 260)
        );
        assert_eq!(
            Capsule::<()>::new(144, &look, Instant::now()).bounds,
            PxRect::new(0, 0, 768, 390)
        );
    }

    #[test]
    fn bar_height_mapping_matches_the_four_segments() {
        assert_eq!(Capsule::<()>::map_height(0.0), WAVE_SILENT_H);
        assert_eq!(Capsule::<()>::map_height(DEAD_ZONE), WAVE_SILENT_H);
        // 死区上界对应 4px（静音条的上限）。
        assert!((Capsule::<()>::map_height(DEAD_ZONE + 1e-6) - 4.0).abs() < 1e-4);
        assert!((Capsule::<()>::map_height(0.5) - 12.0).abs() < 1e-4);
        assert!((Capsule::<()>::map_height(0.75) - 18.0).abs() < 1e-4);
        assert!((Capsule::<()>::map_height(1.0) - 20.0).abs() < 1e-4);
        assert_eq!(Capsule::<()>::map_height(2.0), WAVE_MAX_H);
    }

    /// 行距的基线按 CSS2.1 §10.8.1 的 half-leading 规则从**字体度量**推出：
    /// `half-leading = (line-height − (ascent + descent)) / 2`，基线距行框顶 = `half-leading + ascent`。
    ///
    /// 行高是定值（`line-height: 1.8` → 25.2 DIP），变的是 content area 在行框里的位置 ——
    /// 所以基线必须跟着度量走。这条只锁公式关系，不锁任何具体字体的度量值，
    /// 也不锁"文字看起来在不在正中"：后者取决于墨迹在 em 框里的位置，不是行距能决定的。
    #[test]
    fn the_line_baseline_follows_the_font_metrics() {
        let line_height = TEXT_SIZE * TEXT_LINE_HEIGHT;
        let metrics = [
            FontMetrics {
                ascent: TEXT_SIZE,
                descent: TEXT_SIZE * 0.25,
            },
            FontMetrics {
                ascent: TEXT_SIZE * 1.0156,
                descent: TEXT_SIZE * 0.2544,
            },
        ];
        let baselines: Vec<f32> = metrics
            .iter()
            .map(|metrics| {
                let style = Capsule::<()>::text_style(Some(*metrics));
                let spacing = style.line_spacing.expect("文字条一定设行距");
                assert!((spacing.height - line_height).abs() < 1e-4);
                let expected =
                    (line_height - (metrics.ascent + metrics.descent)) / 2.0 + metrics.ascent;
                assert!(
                    (spacing.baseline - expected).abs() < 1e-4,
                    "基线 {} 应为 {expected}",
                    spacing.baseline
                );
                spacing.baseline
            })
            .collect();
        assert!(
            baselines[0] != baselines[1],
            "基线必须随字体度量变化，不能是常数"
        );
    }

    #[test]
    fn 球收回后文字条在保留期里照常显示也照常能选中() {
        use crate::testing::{FakeLayout, FakeText};
        use std::rc::Rc;

        let now = Instant::now();
        let text = FakeText;
        let cx = |at: Instant| Cx {
            now: at,
            dpi: 96,
            area: PxRect::default(),
            text: &text,
        };
        let mut model = Capsule::<Rc<FakeLayout>>::new(96, &Look::WINDOWS_LEGACY, now);
        OverlayModel::<FakeText>::apply(&mut model, Command::SetOrbMode(true), &cx(now));
        OverlayModel::<FakeText>::apply(&mut model, Command::Show, &cx(now));
        OverlayModel::<FakeText>::apply(
            &mut model,
            Command::SetMode {
                mode: Mode::Recording,
                payload: Payload::default(),
            },
            &cx(now),
        );
        OverlayModel::<FakeText>::apply(
            &mut model,
            Command::SetMode {
                mode: Mode::ResultTerminal,
                payload: Payload {
                    text: "你好".into(),
                    ..Payload::default()
                },
            },
            &cx(now),
        );
        assert!(model.is_expanded());

        // 先说"框留着"再推 orb —— 与 presenter 收回球时的推送顺序一致。
        OverlayModel::<FakeText>::apply(&mut model, Command::SetTextbarHeld(true), &cx(now));
        OverlayModel::<FakeText>::apply(
            &mut model,
            Command::SetMode {
                mode: Mode::Orb,
                payload: Payload::default(),
            },
            &cx(now),
        );

        assert!(!model.is_expanded(), "球照常收回");
        assert!(model.shows_textbar(), "框还在保留期");
        assert_eq!(model.text, "你好", "框上还是这一轮的内容");

        // 命中：框可选中，球照常可点。
        let hit = OverlayModel::<FakeText>::hit(&model);
        let bar = model.text_rect();
        assert_eq!(
            hit.at((
                (bar.left + bar.right) as i32 / 2,
                (bar.top + bar.bottom) as i32 / 2
            ))
            .map(|region| region.id),
            Some(ID_TEXT),
        );
        let center = orb::orb_center();
        assert_eq!(
            hit.at((center.x as i32, center.y as i32)).map(|region| region.id),
            Some(ID_ORB),
        );

        // 保留期结束：框消失。
        OverlayModel::<FakeText>::apply(&mut model, Command::SetTextbarHeld(false), &cx(now));
        assert!(!model.shows_textbar());
    }

    /// 识别中的转圈是常驻动画：过渡全部落定之后仍必须要帧。
    ///
    /// 少了这一条，转圈只在状态切换与预览文字刷新时顺带画一帧 —— 角度跟着预览的
    /// 刷新节奏跳，看上去就是"没真的转起来、一卡一卡"。
    #[test]
    fn the_processing_loader_keeps_requesting_frames_after_every_transition_settles() {
        use crate::testing::{FakeLayout, FakeText};
        use std::rc::Rc;
        use std::time::Duration;

        let now = Instant::now();
        let text = FakeText;
        let cx = |at: Instant| Cx {
            now: at,
            dpi: 96,
            area: PxRect::default(),
            text: &text,
        };
        let mut model = Capsule::<Rc<FakeLayout>>::new(96, &Look::WINDOWS_LEGACY, now);
        OverlayModel::<FakeText>::apply(&mut model, Command::SetOrbMode(false), &cx(now));
        OverlayModel::<FakeText>::apply(&mut model, Command::Show, &cx(now));
        // 推够帧，让窗口淡入与各条过渡全部落定。
        let settle = |model: &mut Capsule<Rc<FakeLayout>>| {
            for step in 1..=40 {
                let at = now + Duration::from_millis(step * 16);
                OverlayModel::<FakeText>::on_frame(model, 0.016, &cx(at));
            }
        };
        let settled = now + Duration::from_millis(640);

        OverlayModel::<FakeText>::apply(
            &mut model,
            Command::SetMode {
                mode: Mode::Processing,
                payload: Payload::default(),
            },
            &cx(now),
        );
        settle(&mut model);
        assert!(model.state_icon_spinning());
        assert!(
            OverlayModel::<FakeText>::wants_frames(&model, settled),
            "识别中的转圈必须持续要帧，否则它只在预览文字刷新时顺带画一帧"
        );

        for mode in [
            Mode::ResultTerminal,
            Mode::ErrorTerminal,
            Mode::CancelledTerminal,
        ] {
            OverlayModel::<FakeText>::apply(
                &mut model,
                Command::SetMode {
                    mode,
                    payload: Payload::default(),
                },
                &cx(now),
            );
            settle(&mut model);
            assert!(!model.state_icon_spinning(), "{mode:?} 的状态图标是静止的");
            assert!(
                !OverlayModel::<FakeText>::wants_frames(&model, settled),
                "{mode:?} 不该空转帧"
            );
        }
    }

    /// 退场把窗口切成穿透态，重新露脸必须把它摘掉。
    ///
    /// 宿主的命中测试判据是 ex-style（`WS_EX_TRANSPARENT`），不是另存的布尔量 —— 所以
    /// 交互态只能由 Show / Hide 成对维护，漏掉 Show 这一条，一次 Hide 之后窗口就永久点不动。
    #[test]
    fn showing_again_restores_interactivity() {
        use crate::testing::{FakeLayout, FakeText};
        use std::rc::Rc;
        use std::time::Duration;

        let now = Instant::now();
        let text = FakeText;
        let cx = |at: Instant| Cx {
            now: at,
            dpi: 96,
            area: PxRect::default(),
            text: &text,
        };
        let mut model = Capsule::<Rc<FakeLayout>>::new(96, &Look::WINDOWS_LEGACY, now);
        OverlayModel::<FakeText>::apply(&mut model, Command::Show, &cx(now));
        // 推够帧让窗口淡入落定：退场要有可见内容可退，才会走穿透那条路。
        for step in 1..=40 {
            let at = now + Duration::from_millis(step * 16);
            OverlayModel::<FakeText>::on_frame(&mut model, 0.016, &cx(at));
        }

        let hiding = OverlayModel::<FakeText>::apply(&mut model, Command::Hide, &cx(now));
        assert!(
            hiding.contains(&WindowOp::SetInteractive(false)),
            "退场开始时窗口必须切成穿透"
        );

        let showing = OverlayModel::<FakeText>::apply(&mut model, Command::Show, &cx(now));
        assert!(
            showing.contains(&WindowOp::SetInteractive(true)),
            "重新露脸必须把穿透摘掉"
        );
    }
}
