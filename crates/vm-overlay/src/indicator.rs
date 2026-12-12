//! 球的操作提示（气泡）："点球时模型还在加载"这类一句话反馈。
//!
//! 球上方冒出、几秒后自己淡掉（capsule.js 的 showOrbHint / .orb-hint）。
//! 尺寸、配色、淡入时长、自动消失时间全部来自 capsule.css / capsule.js。
//!
//! 独立窗口，位置由 [`crate::orb_menu::place`] 同一套规则给出（球正上方 8px、水平居中）。

use crate::anim::ease;
use crate::canvas::{Canvas, FontFamily, ParagraphAlign, TextAlign, TextEngine, TextStyle};
use crate::geom::{Color, Point, PxRect, Rect};
use crate::look::Look;
use crate::orb_menu::{place, ORB_GAP};
use crate::ui::{paint, UiInput, UiPointer};
use crate::window::*;
use std::time::{Duration, Instant};

/// 左右内边距。来源：.orb-hint { padding: 6px 12px }。
const PAD_X: f32 = 12.0;
/// 上下内边距。
const PAD_Y: f32 = 6.0;
/// 字号。来源：.orb-hint { font-size: 12px }。
const TEXT_SIZE: f32 = 12.0;
/// 行高倍数。来源：.orb-hint { line-height: 1.4 }。
const LINE_HEIGHT: f32 = 1.4;
/// 边框宽（border 1px）。
const BORDER: f32 = 1.0;
/// 淡入 / 淡出时长。来源：.orb-hint { transition: opacity .18s ease }。
const FADE_S: f32 = 0.18;
/// 冒出后多久自己淡掉。来源：capsule.js 的 hintTimer（2200ms）。
const AUTO_HIDE: Duration = Duration::from_millis(2200);

#[derive(Clone, Debug, PartialEq)]
pub enum Command {
    /// 冒出一句提示。orb 为球的屏幕矩形，work 为它所在屏的工作区（都是 DesktopPx）；
    /// `dpi` 是这组摆位的换算基准（球所在屏的有效 DPI）。
    /// 空串 = 不显示（capsule.js 的 showOrbHint 对空文本直接 hideOrbHint）。
    Show {
        text: String,
        orb: PxRect,
        work: PxRect,
        dpi: u32,
    },
    /// 气泡还在时把它重新摆到球的正上方（拖球时跟随）。
    ///
    /// 只挪位置：不重排文字、不重置自动消失的计时 —— 拖一下不等于这句提示重新说了一遍。
    Reposition { orb: PxRect, work: PxRect, dpi: u32 },
    Hide,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IndicatorAction {
    /// 气泡自己收掉了（定时到 / 被新的提示顶掉）。
    Dismissed,
}

pub struct Indicator<L> {
    text: String,
    layout: Option<(L, f32, f32)>,
    visible: bool,
    fade: f32,
    fade_from: f32,
    fade_to: f32,
    fade_elapsed: f32,
    /// 自动消失的截止时刻；None = 没有在计时。
    deadline: Option<Instant>,
    dpi: u32,
    bounds: PxRect,
    /// `bounds` 的换算基准：窗口物理尺寸是按哪块屏的缩放算出来的。
    bounds_dpi: u32,
    look: Look,
}

impl<L: Clone> Indicator<L> {
    pub fn new(dpi: u32, look: &Look) -> Self {
        Self {
            text: String::new(),
            layout: None,
            visible: false,
            fade: 0.0,
            fade_from: 0.0,
            fade_to: 0.0,
            fade_elapsed: 0.0,
            deadline: None,
            dpi,
            bounds: PxRect::new(0, 0, 1, 1),
            bounds_dpi: dpi,
            look: *look,
        }
    }

    pub fn bounds(&self) -> PxRect {
        self.bounds
    }

    fn style() -> TextStyle<'static> {
        TextStyle {
            family: FontFamily::SystemUi,
            size: TEXT_SIZE,
            weight: 400,
            // 排版框远大于文字本身（`measure` 靠它拿到 fit-content 尺寸），所以对齐必须是
            // leading / near：写成 center 的话文字会落到排版框正中 —— 也就是气泡外面去。
            // CSS 的 `.orb-hint` 是 `width: fit-content`，文字本来就贴着盒子的左上角。
            align: TextAlign::Leading,
            paragraph: ParagraphAlign::Near,
            // white-space: nowrap —— 气泡是一句话，不换行。
            wrap: false,
            line_spacing: None,
        }
    }

    fn logical_size(&self) -> (f32, f32) {
        let (text_w, text_h) = self
            .layout
            .as_ref()
            .map(|(_, width, height)| (*width, *height))
            .unwrap_or((0.0, TEXT_SIZE * LINE_HEIGHT));
        (
            text_w + PAD_X * 2.0 + BORDER * 2.0,
            text_h + PAD_Y * 2.0 + BORDER * 2.0,
        )
    }

    fn measure<T: TextEngine<Layout = L>>(&mut self, text: &T) {
        // 单行不换行：给一个足够宽的排版框，宽度跟着文字走（width: fit-content）。
        self.layout = text
            .layout(&self.text, &Self::style(), 2000.0, 200.0)
            .map(|layout| {
                let metrics = text.metrics(&layout);
                (layout, metrics.width, metrics.height)
            });
    }

    /// 按球所在屏的缩放算出气泡窗口的矩形（`dpi` 是那块屏的有效 DPI）。
    ///
    /// 冒出与拖拽跟随共用这一套：气泡的摆位规则只有一份，两条路径不会各算各的。
    fn placed(&self, orb: PxRect, work: PxRect, dpi: u32) -> PxRect {
        let (width, height) = self.logical_size();
        let scale = f64::from(dpi.max(96)) / 96.0;
        let size = (
            (f64::from(width) * scale).round() as i32,
            (f64::from(height) * scale).round() as i32,
        );
        let gap = (f64::from(ORB_GAP) * scale).round() as i32;
        let (x, y) = place(orb, size, gap, work);
        PxRect::new(x, y, size.0, size.1)
    }

    fn set_fade(&mut self, to: f32) {
        self.fade_from = self.fade;
        self.fade_to = to;
        self.fade_elapsed = 0.0;
    }
}

impl<T: TextEngine> OverlayModel<T> for Indicator<T::Layout> {
    type Command = Command;
    type Action = IndicatorAction;
    type Pointer = UiPointer<IndicatorAction>;

    fn apply(&mut self, command: Command, cx: &Cx<'_, T>) -> Ops<IndicatorAction> {
        match command {
            Command::Show {
                text,
                orb,
                work,
                dpi,
            } => {
                if text.trim().is_empty() {
                    return self.apply(Command::Hide, cx);
                }
                self.text = text;
                self.measure(cx.text);
                self.bounds = self.placed(orb, work, dpi);
                self.bounds_dpi = dpi;
                self.visible = true;
                self.set_fade(1.0);
                self.deadline = Some(cx.now + AUTO_HIDE);
                vec![
                    WindowOp::SetBounds(self.bounds),
                    WindowOp::Redraw,
                    WindowOp::RaiseTopmost,
                ]
            }
            Command::Reposition { orb, work, dpi } => {
                if !self.visible {
                    return Vec::new();
                }
                let bounds = self.placed(orb, work, dpi);
                // 摆位没变就不必再动窗口：拖拽每一步都会报一次，原地踏步的那几次不该刷屏。
                if bounds == self.bounds && dpi == self.bounds_dpi {
                    return Vec::new();
                }
                self.bounds = bounds;
                self.bounds_dpi = dpi;
                vec![WindowOp::SetBounds(bounds), WindowOp::Redraw]
            }
            Command::Hide => {
                self.deadline = None;
                self.set_fade(0.0);
                // 纯视觉的提示气泡：自己不拦点击（点它等于点在底下的应用上）。
                vec![WindowOp::SetInteractive(false)]
            }
        }
    }

    fn input(&mut self, _input: UiInput, _cx: &Cx<'_, T>) -> Ops<IndicatorAction> {
        Vec::new()
    }

    fn window_event(&mut self, event: WindowEvent, _cx: &Cx<'_, T>) -> Ops<IndicatorAction> {
        match event {
            WindowEvent::DpiChanged { dpi, suggested } => {
                if dpi != 0 {
                    self.dpi = dpi;
                }
                // 系统建议矩形是「窗口在**旧 DPI** 下的物理矩形 × 新旧 DPI 之比」。
                //
                // bounds 已经按这个 dpi 算好时（应用层按球所在屏的缩放推过来的），再折算一遍
                // 窗口就比内容矮、内容被裁掉一截；bounds 还是旧 DPI 下的尺寸时（窗口被挪到了
                // 另一块屏），建议矩形才是把它折算到新屏的答案，必须采纳。
                if self.bounds_dpi == dpi {
                    return vec![WindowOp::Redraw];
                }
                self.bounds = suggested;
                self.bounds_dpi = dpi;
                vec![WindowOp::SetBounds(suggested), WindowOp::Redraw]
            }
            _ => Vec::new(),
        }
    }

    fn set_look(&mut self, look: &Look) -> Ops<IndicatorAction> {
        self.look = *look;
        vec![WindowOp::Redraw]
    }

    fn on_frame(&mut self, dt: f32, cx: &Cx<'_, T>) -> Ops<IndicatorAction> {
        let mut ops = Vec::new();
        if self.deadline.is_some_and(|deadline| deadline <= cx.now) {
            self.deadline = None;
            self.set_fade(0.0);
        }
        self.fade_elapsed += dt.clamp(0.0, 0.1);
        let t = (self.fade_elapsed / FADE_S).clamp(0.0, 1.0);
        self.fade = self.fade_from + (self.fade_to - self.fade_from) * ease(t);
        if self.fade <= 0.0 && self.fade_to == 0.0 && self.visible {
            self.visible = false;
            self.text.clear();
            self.layout = None;
            ops.push(WindowOp::Action(IndicatorAction::Dismissed));
            ops.push(WindowOp::Hide);
        }
        ops.push(WindowOp::Redraw);
        ops
    }

    /// 淡入淡出期间要帧；静止倒计时交给 next_wakeup 一次性唤醒，不在等待期间空转。
    fn wants_frames(&self, _now: Instant) -> bool {
        self.visible && (self.fade - self.fade_to).abs() > 1e-4
    }

    fn next_wakeup(&self, _now: Instant) -> Option<Instant> {
        self.deadline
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
            alpha: 1.0,
        })
    }

    fn hit(&self) -> <Self::Pointer as PointerModel>::Hit {
        // 气泡不拦点击：命中表为空，指针层什么都不会触发。
        crate::ui::HitMap::new(self.dpi)
    }

    fn draw<C: Canvas<Text = T>>(&self, canvas: &mut C, _now: Instant) {
        let alpha = self.fade;
        if alpha <= 0.004 {
            return;
        }
        let palette = self.look.palette();
        let (width, height) = self.logical_size();
        let with_alpha = |color: Color| Color::new(color.r, color.g, color.b, color.a * alpha);
        // 圆角是 999px（= 半高）：气泡是一句话，pill 形。
        paint::panel(
            canvas,
            Rect::new(0.0, 0.0, width, height),
            height / 2.0,
            with_alpha(palette.deep),
            with_alpha(palette.stroke),
        );
        if let Some((layout, _, _)) = &self.layout {
            canvas.draw_text(
                layout,
                Point::new(BORDER + PAD_X, BORDER + PAD_Y),
                with_alpha(palette.fg),
                None,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::FakeText;

    #[test]
    fn hint_fades_in_and_auto_hides_after_the_dwell() {
        let now = Instant::now();
        let text = FakeText;
        let cx = |now: Instant| Cx {
            now,
            dpi: 96,
            area: PxRect::default(),
            text: &text,
        };
        let mut model = Indicator::new(96, &Look::WINDOWS_LEGACY);
        let ops = OverlayModel::<FakeText>::apply(
            &mut model,
            Command::Show {
                text: "模型还在加载".into(),
                orb: PxRect::new(100, 400, 40, 40),
                work: PxRect::new(0, 0, 1920, 1040),
                dpi: 96,
            },
            &cx(now),
        );
        assert!(ops.iter().any(|op| matches!(op, WindowOp::SetBounds(_))));
        assert!(model.visible);
        assert_eq!(model.deadline, Some(now + AUTO_HIDE));
        // 淡入：0.18s 走完。
        model.on_frame(0.09, &cx(now + Duration::from_millis(90)));
        assert!(model.fade > 0.0 && model.fade < 1.0);
        model.on_frame(0.09, &cx(now + Duration::from_millis(180)));
        assert!((model.fade - 1.0).abs() < 1e-4);
        // 到点自动淡出；淡完之后隐藏并通知宿主。
        let later = now + AUTO_HIDE;
        let ops = model.on_frame(0.016, &cx(later));
        assert_eq!(model.fade_to, 0.0);
        // 淡出 0.18s；每帧 dt 被夹在 0.1 以内，所以要推够帧数。
        let mut ops2 = Vec::new();
        for step in 1..=4 {
            ops2.extend(model.on_frame(0.1, &cx(later + Duration::from_millis(step * 100))));
        }
        assert!(!model.visible);
        assert!(ops.iter().chain(ops2.iter()).any(|op| matches!(
            op,
            WindowOp::Action(IndicatorAction::Dismissed)
        )));
    }

    #[test]
    fn empty_text_never_shows() {
        let now = Instant::now();
        let text = FakeText;
        let cx = Cx {
            now,
            dpi: 96,
            area: PxRect::default(),
            text: &text,
        };
        let mut model = Indicator::<std::rc::Rc<crate::testing::FakeLayout>>::new(96, &Look::WINDOWS_LEGACY);
        OverlayModel::<FakeText>::apply(
            &mut model,
            Command::Show {
                text: "   ".into(),
                orb: PxRect::new(0, 0, 40, 40),
                work: PxRect::new(0, 0, 1920, 1040),
                dpi: 96,
            },
            &cx,
        );
        assert!(!model.visible);
    }

    /// 应用层按球所在屏的缩放推过来的摆位已经是目标屏尺寸；窗口因此跨屏时系统给的建议矩形
    /// 是拿建窗屏的 DPI 再折算一遍，采纳它窗口就比内容矮。
    #[test]
    fn a_hint_already_placed_for_the_target_monitor_survives_a_dpi_change() {
        let now = Instant::now();
        let text = FakeText;
        let cx = Cx {
            now,
            dpi: 168,
            area: PxRect::default(),
            text: &text,
        };
        let mut model =
            Indicator::<std::rc::Rc<crate::testing::FakeLayout>>::new(168, &Look::WINDOWS_LEGACY);
        OverlayModel::<FakeText>::apply(
            &mut model,
            Command::Show {
                text: "模型还在加载".into(),
                orb: PxRect::new(100, 400, 40, 40),
                work: PxRect::new(0, 0, 1920, 1040),
                dpi: 144,
            },
            &cx,
        );
        let placed = model.bounds;
        let suggested = PxRect::new(placed.x, placed.y, placed.width - 40, placed.height - 12);
        let ops = OverlayModel::<FakeText>::window_event(
            &mut model,
            WindowEvent::DpiChanged {
                dpi: 144,
                suggested,
            },
            &cx,
        );

        assert_eq!(model.bounds, placed, "已经是目标屏尺寸的气泡窗口不该被建议矩形覆盖");
        assert!(!ops.iter().any(|op| matches!(op, WindowOp::SetBounds(_))));
    }

    /// 气泡挂在球上，拖球时同样要重新摆位；但摆位不等于把这句话重新说一遍 ——
    /// 2200ms 的自动消失计时不能跟着被重置。
    #[test]
    fn dragging_the_orb_re_places_the_hint_without_restarting_its_dwell() {
        let now = Instant::now();
        let text = FakeText;
        let cx = Cx {
            now,
            dpi: 96,
            area: PxRect::default(),
            text: &text,
        };
        let mut model =
            Indicator::<std::rc::Rc<crate::testing::FakeLayout>>::new(96, &Look::WINDOWS_LEGACY);
        OverlayModel::<FakeText>::apply(
            &mut model,
            Command::Show {
                text: "模型还在加载".into(),
                orb: PxRect::new(100, 400, 40, 40),
                work: PxRect::new(0, 0, 1920, 1040),
                dpi: 96,
            },
            &cx,
        );
        let before = model.bounds;
        let deadline = model.deadline;

        let orb = PxRect::new(3400, 1000, 40, 40);
        let work = PxRect::new(1920, 0, 1920, 1040);
        let ops = OverlayModel::<FakeText>::apply(
            &mut model,
            Command::Reposition {
                orb,
                work,
                dpi: 96,
            },
            &cx,
        );

        assert_ne!(model.bounds, before, "气泡要跟着球挪");
        assert!(
            model.bounds.x >= work.x
                && model.bounds.right() <= work.right()
                && model.bounds.y >= work.y
                && model.bounds.bottom() <= work.bottom(),
            "气泡必须夹在新屏的工作区里"
        );
        assert_eq!(model.deadline, deadline, "重新摆位不该重置自动消失的计时");
        assert!(ops.contains(&WindowOp::SetBounds(model.bounds)));
    }
}
