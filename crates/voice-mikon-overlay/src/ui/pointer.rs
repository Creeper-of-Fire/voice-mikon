// 派生自 henjicc/say-it（GPL-3.0，https://github.com/henjicc/say-it）
// 的 src-tauri/crates/overlay-core/src/ui/pointer.rs。
// 本 crate 整体按 AGPL-3.0-or-later 发布（GPL-3.0 第 13 条允许合并为一件）。

//! 通用指针层：按命中表处理悬停、按下、点击和拖动窗口。
use super::gesture::client_to_dip;
use super::hit::{HitKind, HitMap, Region};
use crate::geom::Point;
use crate::window::{CursorShape, PointerEvent, PointerModel, PointerStep, WindowOp};
use std::marker::PhantomData;

/// 交给模型的输入；编号是模型登记区域时用的 id。
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum UiInput {
    /// 指针下的按钮变化；None = 不在任何按钮上。
    Hover(Option<u16>),
    /// 按住的按钮变化；None = 已松开或取消。
    Press(Option<u16>),
    /// 在同一个按钮上按下并抬起。
    Click(u16),
    /// 在按钮上右键抬起。
    RightClick(u16),
    /// 在文字区域或滑块上按下；point 为布局坐标（DIP）。连击由模型按时间判断。
    PointPress { id: u16, point: Point },
    /// 按下后移动；指针可能已离开该区域（选中时拖到外面要继续滚动，滑块拖到外面停在端点）。
    PointDrag { id: u16, point: Point },
    /// 按下后抬起，或捕获丢失。
    PointRelease { id: u16, point: Point },
}

#[derive(Clone, Copy, Debug)]
struct Press {
    screen: (i32, i32),
    region: Option<Region>,
}

/// A 是所属模型的动作类型；指针层自己不产生动作，点击由模型换成动作。
pub struct UiPointer<A> {
    tracking: bool,
    /// 最近一次指针位置（客户区物理像素），决定光标形状。
    last: Option<(i32, i32)>,
    press: Option<Press>,
    dragging: bool,
    /// 这次按下收到过捕获丢失，但按下还没被裁决（见 [`Self::event`] 的 `CaptureLost`）。
    capture_lost: bool,
    action: PhantomData<fn() -> A>,
}

impl<A> Default for UiPointer<A> {
    fn default() -> Self {
        Self {
            tracking: false,
            last: None,
            press: None,
            dragging: false,
            capture_lost: false,
            action: PhantomData,
        }
    }
}

impl<A> UiPointer<A> {
    fn is_button_kind(kind: HitKind) -> bool {
        matches!(kind, HitKind::Button | HitKind::DraggableButton)
    }
    fn is_drag_kind(kind: HitKind) -> bool {
        matches!(kind, HitKind::Drag | HitKind::DraggableButton)
    }
    fn pressed_button(&self) -> Option<u16> {
        let region = self.press?.region?;
        Self::is_button_kind(region.kind).then_some(region.id)
    }
    fn pressed_point(&self) -> Option<u16> {
        let region = self.press?.region?;
        matches!(region.kind, HitKind::Text | HitKind::Slider).then_some(region.id)
    }
    fn cancel_press(&mut self, steps: &mut Vec<PointerStep<A, UiInput>>) {
        if self.pressed_button().is_some() {
            steps.push(PointerStep::Model(UiInput::Press(None)));
        }
        self.press = None;
        self.dragging = false;
        self.capture_lost = false;
    }
    /// 作废一次已经收不了尾的按下：文字 / 滑块补一条抬起，按钮补一条松开，拖拽会话补 `EndDrag`。
    ///
    /// 捕获真被别人抢走时收不到 `LeftUp`，按下只能这样作废 —— 留着一个悬着的按下，
    /// 下一次按下就会沿用旧按下点算位移，窗口会跟着跳一下。
    fn abandon_press(&mut self, steps: &mut Vec<PointerStep<A, UiInput>>, hit: &HitMap) {
        if let Some(id) = self.pressed_point() {
            let point = client_to_dip(self.last.unwrap_or_default(), hit.dpi());
            steps.push(PointerStep::Model(UiInput::PointRelease { id, point }));
        }
        let was_dragging = self.dragging;
        self.cancel_press(steps);
        if was_dragging {
            steps.push(PointerStep::Op(WindowOp::EndDrag));
        }
    }
}

impl<A: Send + 'static> PointerModel for UiPointer<A> {
    type Hit = HitMap;
    type Input = UiInput;
    type Action = A;
    fn event(&mut self, event: PointerEvent, hit: &HitMap) -> Vec<PointerStep<A, UiInput>> {
        let mut steps = Vec::new();
        match event {
            PointerEvent::Move { client, screen } => {
                self.last = Some(client);
                if self.capture_lost {
                    // 捕获丢失之后还收得到移动，说明这次按下已经收不了尾（真被别的窗口抢走了）——
                    // 此刻才作废，之前那次捕获丢失不取消按下（见 `CaptureLost`）。
                    self.abandon_press(&mut steps, hit);
                }
                if let Some(id) = self.pressed_point() {
                    let point = client_to_dip(client, hit.dpi());
                    steps.push(PointerStep::Model(UiInput::PointDrag { id, point }));
                }
                let region = hit.at(client);
                if !self.tracking {
                    self.tracking = true;
                    steps.push(PointerStep::Op(WindowOp::TrackMouseLeave));
                }
                let hover = region
                    .filter(|region| Self::is_button_kind(region.kind))
                    .map(|region| region.id);
                if hover != hit.hover() {
                    steps.push(PointerStep::Model(UiInput::Hover(hover)));
                }
                if let Some(press) = self.press {
                    let draggable = press
                        .region
                        .is_some_and(|region| Self::is_drag_kind(region.kind));
                    let dpr = f64::from(hit.dpi().max(96)) / 96.0;
                    let (dx, dy) = (screen.0 - press.screen.0, screen.1 - press.screen.1);
                    // 阈值取自命中表：球要 5px 判据，胶囊本体按下即拖（0）。
                    if draggable
                        && !self.dragging
                        && (f64::from(dx) / dpr).hypot(f64::from(dy) / dpr)
                            >= hit.drag_threshold()
                    {
                        if self.pressed_button().is_some() {
                            steps.push(PointerStep::Model(UiInput::Press(None)));
                        }
                        self.dragging = true;
                        steps.push(PointerStep::Op(WindowOp::BeginDrag));
                    }
                    // 越过阈值之后的每一次移动都要让窗口跟手：位移是相对**按下点**算的
                    // 绝对量，宿主拿"按下时的窗口原点 + 位移"摆窗口 —— 指针被捕获后移出
                    // 窗口也照样跟手，不会因为某一帧没到而丢掉一段。
                    if self.dragging {
                        steps.push(PointerStep::Op(WindowOp::DragBy { dx, dy }));
                    }
                }
            }
            PointerEvent::LeftDown { client, screen } => {
                if self.press.is_some() {
                    if self.capture_lost {
                        // 上一次按下丢过捕获却没等到抬起：先把它作废，再按这一下开新会话。
                        self.abandon_press(&mut steps, hit);
                    } else {
                        // 同一次按下的重复投递：窗口从未激活时，第一下会激活窗口并让系统把这次
                        // 按下重新投一遍（实测两次 `WM_LBUTTONDOWN` 相隔约 2ms）。按下点与命中
                        // 区域沿用第一次，模型也只收到一次按下。
                        return steps;
                    }
                }
                self.press = Some(Press {
                    screen,
                    region: hit.at(client),
                });
                self.dragging = false;
                if let Some(id) = self.pressed_button() {
                    steps.push(PointerStep::Model(UiInput::Press(Some(id))));
                }
                if let Some(id) = self.pressed_point() {
                    let point = client_to_dip(client, hit.dpi());
                    steps.push(PointerStep::Model(UiInput::PointPress { id, point }));
                }
            }
            PointerEvent::LeftUp { client } => {
                if let Some(id) = self.pressed_point() {
                    let point = client_to_dip(client, hit.dpi());
                    steps.push(PointerStep::Model(UiInput::PointRelease { id, point }));
                }
                let was_dragging = self.dragging;
                let pressed = self.pressed_button();
                self.cancel_press(&mut steps);
                if was_dragging {
                    steps.push(PointerStep::Op(WindowOp::EndDrag));
                }
                if !was_dragging {
                    if let Some(id) = pressed {
                        let released_on = hit.at(client);
                        if released_on.is_some_and(|r| r.id == id && Self::is_button_kind(r.kind)) {
                            steps.push(PointerStep::Model(UiInput::Click(id)));
                        }
                    }
                }
            }
            PointerEvent::RightUp { client } => {
                if let Some(region) = hit
                    .at(client)
                    .filter(|region| Self::is_button_kind(region.kind))
                {
                    steps.push(PointerStep::Model(UiInput::RightClick(region.id)));
                }
            }
            PointerEvent::Leave => {
                self.tracking = false;
                if hit.hover().is_some() {
                    steps.push(PointerStep::Model(UiInput::Hover(None)));
                }
            }
            PointerEvent::CaptureLost => {
                if self.dragging {
                    // 系统拖拽接管了指针：收不到抬起，照旧收掉这次拖拽会话。
                    self.abandon_press(&mut steps, hit);
                } else if self.press.is_some() {
                    // 还没拖起来就收到捕获丢失：这次按下未必真的结束了 —— 窗口从未激活时系统
                    // 会重发按下并夹一条捕获丢失，捕获始终在本窗口、抬起照常会到（实测）。
                    // 所以这里只记账，由下一个事件裁决：抬起照常算点击；移动 / 新的按下则说明
                    // 这次按下真的收不了尾，再作废（见 `Move` 与 `LeftDown`）。
                    self.capture_lost = true;
                }
            }
        }
        steps
    }
    fn cursor(&self, hit: &HitMap) -> CursorShape {
        if self.dragging {
            return CursorShape::Move;
        }
        if hit.hover().is_some() {
            return CursorShape::Hand;
        }
        let over_text = self
            .last
            .and_then(|client| hit.at(client))
            .is_some_and(|region| region.kind == HitKind::Text);
        let pressing_text = self
            .press
            .and_then(|press| press.region)
            .is_some_and(|region| region.kind == HitKind::Text);
        if over_text || pressing_text {
            CursorShape::Text
        } else {
            CursorShape::Arrow
        }
    }
    fn ime_rect(&self, hit: &HitMap) -> Option<crate::geom::Rect> {
        hit.caret()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geom::Rect;

    type Pointer = UiPointer<()>;
    type Step = PointerStep<(), UiInput>;
    const BODY: u16 = 1;
    const STOP: u16 = 2;

    fn hit() -> HitMap {
        hit_hovering(None)
    }
    fn hit_hovering(hover: Option<u16>) -> HitMap {
        let mut map = HitMap::new(96);
        map.set_hover(hover);
        map.push(BODY, Rect::new(0.0, 0.0, 200.0, 36.0), HitKind::Drag);
        map.push(STOP, Rect::new(168.0, 6.0, 192.0, 30.0), HitKind::Button);
        map
    }
    fn moved(pointer: &mut Pointer, x: i32, y: i32) -> Vec<Step> {
        pointer.event(
            PointerEvent::Move {
                client: (x, y),
                screen: (1000 + x, 500 + y),
            },
            &hit(),
        )
    }
    fn down(pointer: &mut Pointer, x: i32, y: i32) -> Vec<Step> {
        pointer.event(
            PointerEvent::LeftDown {
                client: (x, y),
                screen: (1000 + x, 500 + y),
            },
            &hit(),
        )
    }
    fn up(pointer: &mut Pointer, x: i32, y: i32) -> Vec<Step> {
        pointer.event(PointerEvent::LeftUp { client: (x, y) }, &hit())
    }

    #[test]
    fn hover_is_compared_with_the_models_view_and_leave_rearms_tracking() {
        let mut pointer = Pointer::default();
        assert_eq!(
            moved(&mut pointer, 20, 18),
            vec![PointerStep::Op(WindowOp::TrackMouseLeave)]
        );
        assert_eq!(
            moved(&mut pointer, 180, 18),
            vec![PointerStep::Model(UiInput::Hover(Some(STOP)))]
        );
        // 模型已经记下悬停后不再重复上报；模型自己清掉悬停（如重新显示）后会再报一次。
        let over_stop = PointerEvent::Move {
            client: (181, 18),
            screen: (1181, 518),
        };
        assert!(pointer.event(over_stop, &hit_hovering(Some(STOP))).is_empty());
        assert_eq!(pointer.cursor(&hit_hovering(Some(STOP))), CursorShape::Hand);
        assert_eq!(
            pointer.event(over_stop, &hit()),
            vec![PointerStep::Model(UiInput::Hover(Some(STOP)))]
        );
        assert_eq!(
            pointer.event(PointerEvent::Leave, &hit_hovering(Some(STOP))),
            vec![PointerStep::Model(UiInput::Hover(None))]
        );
        assert_eq!(pointer.cursor(&hit()), CursorShape::Arrow);
        assert_eq!(
            moved(&mut pointer, 20, 18),
            vec![PointerStep::Op(WindowOp::TrackMouseLeave)]
        );
    }

    #[test]
    fn click_needs_press_and_release_on_the_same_button() {
        let mut pointer = Pointer::default();
        assert_eq!(
            down(&mut pointer, 180, 18),
            vec![PointerStep::Model(UiInput::Press(Some(STOP)))]
        );
        assert_eq!(
            up(&mut pointer, 180, 18),
            vec![
                PointerStep::Model(UiInput::Press(None)),
                PointerStep::Model(UiInput::Click(STOP))
            ]
        );
        down(&mut pointer, 180, 18);
        assert_eq!(
            up(&mut pointer, 20, 18),
            vec![PointerStep::Model(UiInput::Press(None))]
        );
        down(&mut pointer, 20, 18);
        assert!(up(&mut pointer, 180, 18).is_empty());
    }

    #[test]
    fn text_regions_forward_press_drag_and_release_in_dip_and_show_text_cursor() {
        const TEXT: u16 = 3;
        let mut map = HitMap::new(192);
        map.push(TEXT, Rect::new(0.0, 40.0, 200.0, 140.0), HitKind::Text);
        let mut pointer = Pointer::default();
        let at = |x, y| PointerEvent::Move {
            client: (x, y),
            screen: (x, y),
        };
        pointer.event(at(20, 100), &map);
        assert_eq!(pointer.cursor(&map), CursorShape::Text);
        assert_eq!(
            pointer.event(
                PointerEvent::LeftDown {
                    client: (20, 100),
                    screen: (20, 100)
                },
                &map
            ),
            vec![PointerStep::Model(UiInput::PointPress {
                id: TEXT,
                point: Point::new(10.0, 50.0)
            })]
        );
        // 拖出区域仍算选中拖动，不会进入窗口拖拽。
        assert_eq!(
            pointer.event(at(20, 400), &map),
            vec![PointerStep::Model(UiInput::PointDrag {
                id: TEXT,
                point: Point::new(10.0, 200.0)
            })]
        );
        assert_eq!(pointer.cursor(&map), CursorShape::Text);
        assert_eq!(
            pointer.event(PointerEvent::LeftUp { client: (20, 400) }, &map),
            vec![PointerStep::Model(UiInput::PointRelease {
                id: TEXT,
                point: Point::new(10.0, 200.0)
            })]
        );
        assert_eq!(pointer.cursor(&map), CursorShape::Arrow);
    }

    #[test]
    fn drag_threshold_comes_from_the_hit_map() {
        // 胶囊本体：按下即拖（阈值 0），原地微动也算拖动。
        let mut map = hit();
        map.set_drag_threshold(0.0);
        let mut pointer = Pointer::default();
        down(&mut pointer, 20, 18);
        assert_eq!(
            pointer.event(
                PointerEvent::Move {
                    client: (20, 18),
                    screen: (1020, 518)
                },
                &map,
            ),
            vec![
                PointerStep::Op(WindowOp::TrackMouseLeave),
                PointerStep::Op(WindowOp::BeginDrag),
                PointerStep::Op(WindowOp::DragBy { dx: 0, dy: 0 })
            ]
        );
        // 默认阈值（5 逻辑像素）下同样的位移不算拖动。
        let mut pointer = Pointer::default();
        down(&mut pointer, 20, 18);
        let steps = pointer.event(
            PointerEvent::Move {
                client: (20, 18),
                screen: (1020, 518),
            },
            &hit(),
        );
        assert!(!steps.contains(&PointerStep::Op(WindowOp::BeginDrag)));
    }

    #[test]
    fn drag_starts_once_from_a_drag_region_and_never_from_a_button() {
        let mut pointer = Pointer::default();
        down(&mut pointer, 20, 18);
        moved(&mut pointer, 23, 18);
        assert_eq!(
            moved(&mut pointer, 26, 18),
            vec![
                PointerStep::Op(WindowOp::BeginDrag),
                PointerStep::Op(WindowOp::DragBy { dx: 6, dy: 0 })
            ]
        );
        // 拖拽中每次移动都报相对按下点的位移，窗口跟手；不会再开第二次会话。
        assert_eq!(
            moved(&mut pointer, 60, 18),
            vec![PointerStep::Op(WindowOp::DragBy { dx: 40, dy: 0 })]
        );
        // 捕获丢失收掉会话；之后的移动不再挪窗口。
        assert_eq!(
            pointer.event(PointerEvent::CaptureLost, &hit()),
            vec![PointerStep::Op(WindowOp::EndDrag)]
        );
        assert!(moved(&mut pointer, 90, 18).is_empty());

        down(&mut pointer, 180, 18);
        let steps = moved(&mut pointer, 100, 18);
        assert!(!steps.contains(&PointerStep::Op(WindowOp::BeginDrag)));
        // 没拖起来就收到捕获丢失：按下还在，抬起照常算点击。
        assert!(pointer.event(PointerEvent::CaptureLost, &hit()).is_empty());
        assert_eq!(
            up(&mut pointer, 180, 18),
            vec![
                PointerStep::Model(UiInput::Press(None)),
                PointerStep::Model(UiInput::Click(STOP))
            ]
        );
    }

    #[test]
    fn draggable_button_clicks_on_tap_and_drags_past_threshold() {
        const PILL: u16 = 10;
        let mut map = HitMap::new(96);
        map.push(PILL, Rect::new(0.0, 0.0, 180.0, 38.0), HitKind::DraggableButton);
        let mut pointer = Pointer::default();

        // 短按抬起 -> Click
        assert_eq!(
            pointer.event(
                PointerEvent::LeftDown { client: (40, 18), screen: (1040, 518) },
                &map,
            ),
            vec![PointerStep::Model(UiInput::Press(Some(PILL)))]
        );
        assert_eq!(
            pointer.event(PointerEvent::LeftUp { client: (41, 18) }, &map),
            vec![
                PointerStep::Model(UiInput::Press(None)),
                PointerStep::Model(UiInput::Click(PILL)),
            ]
        );

        // 按住拖动超阈值 -> 取消按下并进入系统拖拽，抬起不再触发 Click
        pointer.event(
            PointerEvent::LeftDown { client: (40, 18), screen: (1040, 518) },
            &map,
        );
        let drag_steps = pointer.event(
            PointerEvent::Move { client: (60, 18), screen: (1060, 518) },
            &map,
        );
        assert!(drag_steps.contains(&PointerStep::Model(UiInput::Press(None))));
        assert!(drag_steps.contains(&PointerStep::Op(WindowOp::BeginDrag)));
        assert!(drag_steps.contains(&PointerStep::Op(WindowOp::DragBy { dx: 20, dy: 0 })));
        assert_eq!(pointer.cursor(&map), CursorShape::Move);
        let up_steps = pointer.event(PointerEvent::LeftUp { client: (60, 18) }, &map);
        assert!(!up_steps.contains(&PointerStep::Model(UiInput::Click(PILL))));
        assert!(up_steps.contains(&PointerStep::Op(WindowOp::EndDrag)));
    }

    /// 拖拽会话只从按下点起算，位移一律相对按下时的屏幕位置 ——
    /// 所以第一下按住越过阈值就立即开始拖，不存在"先点一下才拖得动"的预备步骤。
    #[test]
    fn the_first_press_starts_dragging_as_soon_as_it_passes_the_threshold() {
        let mut pointer = Pointer::default();
        down(&mut pointer, 20, 18);
        // 第一次按下、第一次越过阈值：同一个会话里就开始拖。
        let steps = moved(&mut pointer, 26, 18);
        assert!(steps.contains(&PointerStep::Op(WindowOp::BeginDrag)));
        assert!(steps.contains(&PointerStep::Op(WindowOp::DragBy { dx: 6, dy: 0 })));
        // 抬起收掉会话，且因为拖过了不算点击。
        let up = pointer.event(PointerEvent::LeftUp { client: (26, 18) }, &hit());
        assert_eq!(up, vec![PointerStep::Op(WindowOp::EndDrag)]);
    }

    /// 窗口从未激活时，第一下点击会激活窗口并让系统把这次按下重新投一遍（实测两次
    /// `WM_LBUTTONDOWN` 相隔约 2ms），中间还夹一条捕获丢失 —— 这一下必须照常算点击。
    #[test]
    fn the_first_click_survives_the_redelivered_press_and_the_capture_lost_in_between() {
        const PILL: u16 = 10;
        let mut map = HitMap::new(96);
        map.push(PILL, Rect::new(0.0, 0.0, 180.0, 38.0), HitKind::DraggableButton);
        let mut pointer = Pointer::default();
        let press = |client: (i32, i32)| PointerEvent::LeftDown {
            client,
            screen: (1000 + client.0, 500 + client.1),
        };

        assert_eq!(
            pointer.event(press((40, 18)), &map),
            vec![PointerStep::Model(UiInput::Press(Some(PILL)))]
        );
        // 系统重发的那一次：同一次按下，不再报一遍。
        assert!(pointer.event(press((40, 18)), &map).is_empty());
        // 夹在中间的捕获丢失：按下还没结束，不能吞掉。
        assert!(pointer.event(PointerEvent::CaptureLost, &map).is_empty());
        assert_eq!(
            pointer.event(PointerEvent::LeftUp { client: (40, 18) }, &map),
            vec![
                PointerStep::Model(UiInput::Press(None)),
                PointerStep::Model(UiInput::Click(PILL))
            ]
        );
    }
}
