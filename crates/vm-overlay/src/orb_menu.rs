//! 球的右键菜单：一个展示框，里面一排小圆圈（用户定的形态，以后加新功能都往这里放）。
//!
//! 现在四项：打开设置面板 / 二维码扫描（附属工具，独立进程）/ 屏幕画板（附属工具，
//! 独立进程）/ 退出程序。尺寸、配色、淡入时长全部来自 capsule.css 的 .orb-menu 一节。
//!
//! 菜单是**独立窗口**（与 say-it 同构）：位置由 [`place`] 按 C# 的几何算出 ——
//! 球顶再留 8px 间隙、水平居中于球、最后夹进工作区。原生渲染下不需要 SetWindowRgn，
//! 窗口自己的 alpha 就是它的命中区。

use crate::anim::ease;
use crate::canvas::{Canvas, SvgIcon, TextEngine};
use crate::geom::{Color, Point, PxRect, Rect, Stroke, Transform};
use crate::look::Look;
use crate::orb;
use crate::ui::{paint, HitKind, HitMap, UiInput, UiPointer};
use crate::window::*;
use std::time::Instant;

/// 菜单框内边距。来源：.orb-menu { padding: 8px }。
const PAD: f32 = 8.0;
/// 小圆圈之间的间隙。来源：.orb-menu { gap: 8px }。
const GAP: f32 = 8.0;
/// 小圆圈边长。来源：.orb-menu-btn { width: 34px; height: 34px }。
const BTN: f32 = 34.0;
/// 菜单框圆角。来源：.orb-menu { border-radius: 12px }。
const RADIUS: f32 = 12.0;
/// 边框宽（border 1px）。
const BORDER: f32 = 1.0;
/// 图标边长。来源：capsule.html 的 <svg width="17" height="17">。
const ICON: f32 = 17.0;
/// 菜单框与球顶的间隙（逻辑像素）。来源：.orb-menu { bottom: 58px } —— 球顶距窗底 50px 再留 8px。
pub const ORB_GAP: f32 = 8.0;
/// 淡入时长。来源：.orb-menu { transition: opacity .12s ease }。
const FADE_S: f32 = 0.12;
/// 按钮底色过渡时长。来源：.orb-menu-btn { transition: background-color .12s ease }。
const BTN_FADE_S: f32 = 0.12;

/// 菜单里的小圆圈个数。
const COUNT: usize = 4;

/// 菜单窗口的逻辑尺寸：边框 + 内边距 + 四个圆圈 + 三个间隙。
pub fn menu_size() -> (f32, f32) {
    let width = BORDER * 2.0 + PAD * 2.0 + COUNT as f32 * BTN + (COUNT - 1) as f32 * GAP;
    let height = BORDER * 2.0 + PAD * 2.0 + BTN;
    (width, height)
}

/// 设置（齿轮）。来源：capsule.html 的 #menuSettings；circle 换成等价的 path。
const SETTINGS_ICON: SvgIcon = SvgIcon {
    key: "orb-menu-settings",
    d: "M12.22 2h-.44a2 2 0 0 0-2 2v.18a2 2 0 0 1-1 1.73l-.43.25a2 2 0 0 1-2 0l-.15-.08a2 2 0 0 0-2.73.73l-.22.38a2 2 0 0 0 .73 2.73l.15.1a2 2 0 0 1 1 1.72v.51a2 2 0 0 1-1 1.74l-.15.09a2 2 0 0 0-.73 2.73l.22.38a2 2 0 0 0 2.73.73l.15-.08a2 2 0 0 1 2 0l.43.25a2 2 0 0 1 1 1.73V20a2 2 0 0 0 2 2h.44a2 2 0 0 0 2-2v-.18a2 2 0 0 1 1-1.73l.43-.25a2 2 0 0 1 2 0l.15.08a2 2 0 0 0 2.73-.73l.22-.39a2 2 0 0 0-.73-2.73l-.15-.08a2 2 0 0 1-1-1.74v-.5a2 2 0 0 1 1-1.74l.15-.09a2 2 0 0 0 .73-2.73l-.22-.38a2 2 0 0 0-2.73-.73l-.15.08a2 2 0 0 1-2 0l-.43-.25a2 2 0 0 1-1-1.73V4a2 2 0 0 0-2-2zM15 12a3 3 0 1 1-6 0 3 3 0 0 1 6 0z",
};

/// 二维码扫描。来源：capsule.html 的 #menuQr；三个 rect 换成等价的 path。
const QR_ICON: SvgIcon = SvgIcon {
    key: "orb-menu-qr",
    d: "M4 3h3a1 1 0 0 1 1 1v3a1 1 0 0 1-1 1H4a1 1 0 0 1-1-1V4a1 1 0 0 1 1-1zM17 3h3a1 1 0 0 1 1 1v3a1 1 0 0 1-1 1h-3a1 1 0 0 1-1-1V4a1 1 0 0 1 1-1zM4 16h3a1 1 0 0 1 1 1v3a1 1 0 0 1-1 1H4a1 1 0 0 1-1-1v-3a1 1 0 0 1 1-1zM21 16h-3a2 2 0 0 0-2 2v3M21 21v.01M12 7v3a2 2 0 0 1-2 2H7M3 12h.01M12 3h.01M12 16v.01M16 12h1M21 12v.01M12 21v-1",
};

/// 屏幕画板。来源：capsule.html 的 #menuPen。
const PEN_ICON: SvgIcon = SvgIcon {
    key: "orb-menu-pen",
    d: "M21.174 6.812a1 1 0 0 0-3.986-3.987L3.842 16.174a2 2 0 0 0-.5.83l-1.321 4.352a.5.5 0 0 0 .623.622l4.353-1.32a2 2 0 0 0 .83-.497zM15 5l4 4",
};

/// 退出（电源）。来源：capsule.html 的 #menuQuit；line 换成等价的 path。
const QUIT_ICON: SvgIcon = SvgIcon {
    key: "orb-menu-quit",
    d: "M18.36 6.64a9 9 0 1 1-12.73 0M12 2V12",
};

/// 菜单项（顺序即视觉顺序）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Item {
    Settings,
    QrScanner,
    ScreenPen,
    Quit,
}

impl Item {
    const ALL: [Item; COUNT] = [Self::Settings, Self::QrScanner, Self::ScreenPen, Self::Quit];
    fn id(self) -> u16 {
        match self {
            Self::Settings => 0,
            Self::QrScanner => 1,
            Self::ScreenPen => 2,
            Self::Quit => 3,
        }
    }
    fn icon(self) -> &'static SvgIcon {
        match self {
            Self::Settings => &SETTINGS_ICON,
            Self::QrScanner => &QR_ICON,
            Self::ScreenPen => &PEN_ICON,
            Self::Quit => &QUIT_ICON,
        }
    }
    fn action(self) -> OrbMenuAction {
        match self {
            Self::Settings => OrbMenuAction::OpenPanel,
            Self::QrScanner => OrbMenuAction::LaunchQrScanner,
            Self::ScreenPen => OrbMenuAction::LaunchScreenPen,
            Self::Quit => OrbMenuAction::QuitApp,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    /// 弹出菜单。orb 为球的屏幕矩形，work 为它所在屏的工作区（都是 DesktopPx）；
    /// `dpi` 是这组摆位的换算基准（球所在屏的有效 DPI）。
    Show { orb: PxRect, work: PxRect, dpi: u32 },
    /// 菜单开着时把窗口重新摆到球的正上方（拖球时跟随）。
    ///
    /// 只挪位置：不重开淡入、不清悬停。球动的时候菜单要**重新摆位**而不是平移 —— 摆位是
    /// 相对球算的（球顶留 8px、水平居中、夹进所在屏的工作区），球跨屏后工作区与缩放都换了。
    Reposition { orb: PxRect, work: PxRect, dpi: u32 },
    Hide,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OrbMenuAction {
    OpenPanel,
    LaunchQrScanner,
    LaunchScreenPen,
    /// 和托盘「退出」同一条清理路径。
    QuitApp,
    /// 菜单自己收起（点了某一项 / 失去焦点）。
    Close,
}

/// 菜单窗口左上角（DesktopPx）：球顶再留 8px、水平居中于球，最后夹进工作区。
/// size 为菜单窗口的物理像素尺寸。
pub fn place(orb: PxRect, size: (i32, i32), gap: i32, work: PxRect) -> (i32, i32) {
    let x = orb.x + orb.width / 2 - size.0 / 2;
    let y = orb.y - gap - size.1;
    if work.width <= 0 || work.height <= 0 {
        return (x, y);
    }
    let max_x = (work.right() - size.0).max(work.x);
    let max_y = (work.bottom() - size.1).max(work.y);
    (x.clamp(work.x, max_x), y.clamp(work.y, max_y))
}

pub struct OrbMenu {
    visible: bool,
    /// 0 = 透明，1 = 完全显示（.12s ease）。
    fade: f32,
    fade_from: f32,
    fade_to: f32,
    fade_elapsed: f32,
    hover: Option<u16>,
    press: Option<u16>,
    /// 每个按钮的悬停底色过渡（0 = 平时，1 = 悬停底色）。
    hover_mix: [f32; COUNT],
    hover_from: [f32; COUNT],
    hover_to: [f32; COUNT],
    hover_elapsed: [f32; COUNT],
    dpi: u32,
    bounds: PxRect,
    /// `bounds` 的换算基准：窗口物理尺寸是按哪块屏的缩放算出来的。
    bounds_dpi: u32,
    look: Look,
}

impl OrbMenu {
    pub fn new(dpi: u32, look: &Look) -> Self {
        let (width, height) = menu_size();
        let scale = f64::from(dpi.max(96)) / 96.0;
        Self {
            visible: false,
            fade: 0.0,
            fade_from: 0.0,
            fade_to: 0.0,
            fade_elapsed: 0.0,
            hover: None,
            press: None,
            hover_mix: [0.0; COUNT],
            hover_from: [0.0; COUNT],
            hover_to: [0.0; COUNT],
            hover_elapsed: [0.0; COUNT],
            dpi,
            bounds: PxRect::new(
                0,
                0,
                (f64::from(width) * scale).round() as i32,
                (f64::from(height) * scale).round() as i32,
            ),
            bounds_dpi: dpi,
            look: *look,
        }
    }

    pub fn bounds(&self) -> PxRect {
        self.bounds
    }

    fn logical_size(&self) -> (f32, f32) {
        menu_size()
    }

    fn button_rect(&self, index: usize) -> Rect {
        let (width, height) = self.logical_size();
        let left = BORDER + PAD + index as f32 * (BTN + GAP);
        let top = BORDER + PAD;
        let _ = (width, height);
        Rect::new(left, top, left + BTN, top + BTN)
    }

    /// 按球所在屏的缩放算出菜单窗口的矩形（`dpi` 是那块屏的有效 DPI）。
    ///
    /// 弹出与拖拽跟随共用这一套：菜单的摆位规则只有一份，两条路径不会各算各的。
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

impl<T: TextEngine> OverlayModel<T> for OrbMenu {
    type Command = Command;
    type Action = OrbMenuAction;
    type Pointer = UiPointer<OrbMenuAction>;

    fn apply(&mut self, command: Command, _cx: &Cx<'_, T>) -> Ops<OrbMenuAction> {
        match command {
            Command::Show { orb, work, dpi } => {
                self.bounds = self.placed(orb, work, dpi);
                self.bounds_dpi = dpi;
                self.visible = true;
                self.hover = None;
                self.press = None;
                self.hover_mix = [0.0; COUNT];
                self.hover_to = [0.0; COUNT];
                self.set_fade(1.0);
                vec![
                    WindowOp::SetBounds(self.bounds),
                    WindowOp::SetInteractive(true),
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
                self.visible = false;
                self.hover = None;
                self.press = None;
                vec![WindowOp::SetInteractive(false), WindowOp::Hide]
            }
        }
    }

    fn input(&mut self, input: UiInput, _cx: &Cx<'_, T>) -> Ops<OrbMenuAction> {
        match input {
            UiInput::Hover(id) => {
                self.hover = id;
                for (index, item) in Item::ALL.iter().enumerate() {
                    let to = if id == Some(item.id()) { 1.0 } else { 0.0 };
                    if (self.hover_to[index] - to).abs() > 1e-6 {
                        self.hover_from[index] = self.hover_mix[index];
                        self.hover_to[index] = to;
                        self.hover_elapsed[index] = 0.0;
                    }
                }
                vec![WindowOp::Redraw]
            }
            UiInput::Press(id) => {
                self.press = id;
                vec![WindowOp::Redraw]
            }
            UiInput::Click(id) => {
                self.press = None;
                match Item::ALL.iter().find(|item| item.id() == id) {
                    // 点击后宿主侧才真正执行；菜单自己收起。
                    Some(item) => vec![
                        WindowOp::Action(item.action()),
                        WindowOp::Action(OrbMenuAction::Close),
                    ],
                    None => Vec::new(),
                }
            }
            _ => Vec::new(),
        }
    }

    fn window_event(&mut self, event: WindowEvent, _cx: &Cx<'_, T>) -> Ops<OrbMenuAction> {
        match event {
            // 点别处（失去焦点）收起。
            WindowEvent::Focus(false) => {
                self.visible = false;
                vec![WindowOp::Action(OrbMenuAction::Close), WindowOp::Hide]
            }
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

    fn set_look(&mut self, look: &Look) -> Ops<OrbMenuAction> {
        self.look = *look;
        vec![WindowOp::Redraw]
    }

    fn on_frame(&mut self, dt: f32, _cx: &Cx<'_, T>) -> Ops<OrbMenuAction> {
        let dt = dt.clamp(0.0, 0.1);
        self.fade_elapsed += dt;
        let t = (self.fade_elapsed / FADE_S).clamp(0.0, 1.0);
        self.fade = self.fade_from + (self.fade_to - self.fade_from) * ease(t);
        for index in 0..COUNT {
            self.hover_elapsed[index] += dt;
            let t = (self.hover_elapsed[index] / BTN_FADE_S).clamp(0.0, 1.0);
            self.hover_mix[index] =
                self.hover_from[index] + (self.hover_to[index] - self.hover_from[index]) * ease(t);
        }
        vec![WindowOp::Redraw]
    }

    fn wants_frames(&self, _now: Instant) -> bool {
        self.visible
            && ((self.fade - self.fade_to).abs() > 1e-4
                || self
                    .hover_mix
                    .iter()
                    .zip(self.hover_to)
                    .any(|(current, to)| (current - to).abs() > 1e-4))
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

    fn hit(&self) -> HitMap {
        let mut map = HitMap::new(self.dpi);
        if !self.visible {
            return map;
        }
        map.set_hover(self.hover);
        for (index, item) in Item::ALL.iter().enumerate() {
            map.push(item.id(), self.button_rect(index), HitKind::Button);
        }
        map
    }

    fn draw<C: Canvas<Text = T>>(&self, canvas: &mut C, _now: Instant) {
        let palette = self.look.palette();
        let (width, height) = self.logical_size();
        let alpha = self.fade;
        if alpha <= 0.004 {
            return;
        }
        let with_alpha = |color: Color| Color::new(color.r, color.g, color.b, color.a * alpha);
        // 层次只靠"深底 + 半透明描边"：透明窗口上不许有阴影 / 毛玻璃。
        paint::panel(
            canvas,
            Rect::new(0.0, 0.0, width, height),
            RADIUS,
            with_alpha(palette.deep),
            with_alpha(palette.stroke),
        );
        for (index, item) in Item::ALL.iter().enumerate() {
            let rect = self.button_rect(index);
            let center = Point::new(rect.left + BTN / 2.0, rect.top + BTN / 2.0);
            // 退出是重操作：悬停给警示色，平时和设置长得一样（低调）。
            let (rest, hovered) = match item {
                Item::Quit => (palette.state_bg, palette.err_bg),
                _ => (palette.state_bg, palette.cancel_btn),
            };
            let mix = self.hover_mix[index];
            let fill = Color::new(
                rest.r + (hovered.r - rest.r) * mix,
                rest.g + (hovered.g - rest.g) * mix,
                rest.b + (hovered.b - rest.b) * mix,
                rest.a + (hovered.a - rest.a) * mix,
            );
            let fg = match item {
                Item::Quit => Color::new(
                    palette.fg.r + (palette.err_fg.r - palette.fg.r) * mix,
                    palette.fg.g + (palette.err_fg.g - palette.fg.g) * mix,
                    palette.fg.b + (palette.err_fg.b - palette.fg.b) * mix,
                    palette.fg.a + (palette.err_fg.a - palette.fg.a) * mix,
                ),
                _ => palette.fg,
            };
            let pressed = self.press == Some(item.id());
            let fill = if pressed {
                Color::new(fill.r * 0.92, fill.g * 0.92, fill.b * 0.92, fill.a)
            } else {
                fill
            };
            canvas.fill_circle(center, BTN / 2.0, with_alpha(fill));
            let half = ICON / 2.0;
            canvas.save();
            canvas.concat_transform(Transform {
                scale: ICON / orb::ICON_VIEWBOX,
                dx: center.x - half,
                dy: center.y - half,
            });
            // 变换内：线宽随缩放走，传视框单位。lucide 是 stroke 风格，开放路径不能按填充语义闭合。
            canvas.stroke_icon(item.icon(), with_alpha(fg), Stroke::round(orb::ICON_STROKE));
            canvas.restore();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WORK: PxRect = PxRect::new(0, 0, 1920, 1040);
    const ORB: PxRect = PxRect::new(100, 400, 40, 40);

    fn cx<'a>(now: Instant, text: &'a crate::testing::FakeText, dpi: u32) -> Cx<'a, crate::testing::FakeText> {
        Cx {
            now,
            dpi,
            area: PxRect::default(),
            text,
        }
    }

    #[test]
    fn menu_sits_centered_above_the_orb_with_an_eight_pixel_gap() {
        // 178×52 的菜单，球 40×40 位于 (100, 400)：水平居中、球顶再留 8px。
        let (width, height) = menu_size();
        assert_eq!((width, height), (178.0, 52.0));
        assert_eq!(place(PxRect::new(100, 400, 40, 40), (178, 52), 8, WORK), (31, 340));
        // 球贴着顶边：整体夹进工作区，不跑到屏幕外。
        assert_eq!(place(PxRect::new(100, 0, 40, 40), (178, 52), 8, WORK), (31, 0));
        // 球贴着右边：菜单右边缘不出屏。
        assert_eq!(place(PxRect::new(1880, 400, 40, 40), (178, 52), 8, WORK), (1742, 340));
    }

    #[test]
    fn buttons_are_laid_out_in_a_row_with_the_css_gap() {
        let menu = OrbMenu::new(96, &Look::WINDOWS_LEGACY);
        let first = menu.button_rect(0);
        let second = menu.button_rect(1);
        assert_eq!((first.width(), first.height()), (BTN, BTN));
        assert_eq!(second.left - first.right, GAP);
        assert_eq!(first.left, BORDER + PAD);
        assert_eq!(first.top, BORDER + PAD);
    }

    /// 应用层按球所在屏的缩放推过来的摆位**已经是目标屏尺寸**；窗口因此跨屏时，系统给的
    /// 建议矩形是拿建窗屏的 DPI 再折算一遍，采纳它窗口就比内容矮，菜单被裁掉一截。
    #[test]
    fn a_menu_already_placed_for_the_target_monitor_survives_a_dpi_change() {
        use crate::testing::FakeText;

        let now = Instant::now();
        let text = FakeText;
        let mut model = OrbMenu::new(168, &Look::WINDOWS_LEGACY);
        OverlayModel::<FakeText>::apply(
            &mut model,
            Command::Show {
                orb: ORB,
                work: WORK,
                dpi: 144,
            },
            &cx(now, &text, 168),
        );
        let placed = model.bounds;
        // 建议矩形 = 菜单在 168 屏上的尺寸 × 144/168，比已经算好的目标屏尺寸矮一截。
        let suggested = PxRect::new(placed.x, placed.y, placed.width - 44, placed.height - 13);
        let ops = OverlayModel::<FakeText>::window_event(
            &mut model,
            WindowEvent::DpiChanged {
                dpi: 144,
                suggested,
            },
            &cx(now, &text, 168),
        );

        assert_eq!(model.bounds, placed, "已经是目标屏尺寸的菜单窗口不该被建议矩形覆盖");
        assert!(
            !ops.iter().any(|op| matches!(op, WindowOp::SetBounds(_))),
            "不该再让宿主按建议矩形挪窗口"
        );
    }

    /// 反过来：菜单窗口尺寸还是**旧屏** DPI 下的物理尺寸时（窗口被挪到了另一块屏），
    /// 系统建议矩形正是把它折算到新屏的答案，必须采纳 —— 否则内容按新 DPI 画进旧尺寸的窗口。
    #[test]
    fn a_menu_moved_to_another_monitor_takes_the_suggested_rect() {
        use crate::testing::FakeText;

        let now = Instant::now();
        let text = FakeText;
        let mut model = OrbMenu::new(96, &Look::WINDOWS_LEGACY);
        OverlayModel::<FakeText>::apply(
            &mut model,
            Command::Show {
                orb: ORB,
                work: WORK,
                dpi: 96,
            },
            &cx(now, &text, 96),
        );
        let suggested = PxRect::new(2400, 300, 267, 78);
        let ops = OverlayModel::<FakeText>::window_event(
            &mut model,
            WindowEvent::DpiChanged {
                dpi: 144,
                suggested,
            },
            &cx(now, &text, 144),
        );

        assert_eq!(model.bounds, suggested, "旧屏尺寸的菜单窗口必须按建议矩形折算到新屏");
        assert!(ops.contains(&WindowOp::SetBounds(suggested)));
    }

    /// 用户实测：菜单开着时拖球，菜单留在原地不跟着动。
    ///
    /// 菜单的位置是**相对球**算的（球顶留 8px、水平居中、夹进所在屏的工作区），所以跟随要
    /// 重新摆位而不是把旧位置平移过去 —— 球被拖到另一块屏的工作区边上时，菜单必须夹在
    /// 新工作区里。
    #[test]
    fn dragging_the_orb_re_places_the_menu_inside_the_new_work_area() {
        use crate::testing::FakeText;

        let now = Instant::now();
        let text = FakeText;
        let mut model = OrbMenu::new(96, &Look::WINDOWS_LEGACY);
        OverlayModel::<FakeText>::apply(
            &mut model,
            Command::Show {
                orb: ORB,
                work: WORK,
                dpi: 96,
            },
            &cx(now, &text, 96),
        );
        // 球被拖到右边那块屏的右下角。
        let orb = PxRect::new(3400, 1000, 40, 40);
        let work = PxRect::new(1920, 0, 1920, 1040);
        let ops = OverlayModel::<FakeText>::apply(
            &mut model,
            Command::Reposition {
                orb,
                work,
                dpi: 96,
            },
            &cx(now, &text, 96),
        );

        let (width, height) = menu_size();
        assert_eq!(
            (model.bounds.x, model.bounds.y),
            place(orb, (width as i32, height as i32), 8, work),
            "菜单要按球在新位置重新摆位"
        );
        assert!(
            model.bounds.x >= work.x
                && model.bounds.right() <= work.right()
                && model.bounds.y >= work.y
                && model.bounds.bottom() <= work.bottom(),
            "菜单必须夹在新屏的工作区里"
        );
        assert!(ops.contains(&WindowOp::SetBounds(model.bounds)));
    }

    #[test]
    fn repositioning_a_menu_that_is_not_open_does_nothing() {
        use crate::testing::FakeText;

        let now = Instant::now();
        let text = FakeText;
        let mut model = OrbMenu::new(96, &Look::WINDOWS_LEGACY);
        let ops = OverlayModel::<FakeText>::apply(
            &mut model,
            Command::Reposition {
                orb: ORB,
                work: WORK,
                dpi: 96,
            },
            &cx(now, &text, 96),
        );
        assert!(ops.is_empty());
        assert!(!model.visible);
    }
}
