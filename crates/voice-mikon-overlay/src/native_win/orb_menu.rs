//! 球菜单的 Windows 宿主：窗口声明、对外命令与动作回传。
//!
//! 右键球弹出的一排小圆圈；模型在 crate::orb_menu，宿主只负责建窗、投递与回传动作。
//! say-it 把窗口声明放在 Tauri 侧；voice-mikon 没有 Tauri，声明并入宿主层。
//!
//! 移植自 henjicc/say-it（GPL-3.0-only）的 src-tauri/src/desktop/native_orb_menu.rs 与
//! src-tauri/src/desktop/native_win/orb_menu.rs，依 GPL-3.0 第 13 条并入 voice-mikon（AGPL-3.0-or-later）。
//! SPDX-License-Identifier: AGPL-3.0-or-later
//! SPDX-FileCopyrightText: 2024 痕继痕迹 (henjicc/say-it) — GPL-3.0-only

use super::host;
use crate::canvas::TextEngine;
use crate::geom::PxRect;
use crate::look::Look;
use crate::orb_menu::{Command, OrbMenu, OrbMenuAction};
use crate::spec::{OverlaySpec, Placement};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;

static VISIBLE: AtomicBool = AtomicBool::new(false);

type ActionHandler = Box<dyn Fn(OrbMenuAction) + Send + Sync + 'static>;
static ACTION_HANDLER: OnceLock<ActionHandler> = OnceLock::new();

pub struct OrbMenuWindow;

impl OverlaySpec for OrbMenuWindow {
    const NAME: &'static str = "voice-mikon-native-orb-menu";
    const TITLE: &'static str = "voice-mikon 球菜单";
    // 菜单自己算好了位置（crate::orb_menu::place），宿主不用给参考区。
    const PLACEMENT: Placement = Placement::Free;
    const CLICK_THROUGH: bool = false;
    // 菜单要靠失焦收起（模型在 WindowEvent::Focus(false) 时发 Close），所以必须能拿到焦点。
    const FOCUSABLE: bool = true;
    type Command = Command;
    type Action = OrbMenuAction;
    type Model<T: TextEngine + 'static> = OrbMenu;

    fn model<T: TextEngine + 'static>(dpi: u32, look: &Look) -> OrbMenu {
        OrbMenu::new(dpi, look)
    }

    fn dispatch(action: OrbMenuAction) {
        super::action::dispatch(move || {
            if let Some(handler) = ACTION_HANDLER.get() {
                handler(action);
            }
        });
    }
}

/// 应用层注册菜单动作处理器（打开设置、扫码、画板、退出、收起）；重复注册返回 false。
pub fn set_action_handler(handler: impl Fn(OrbMenuAction) + Send + Sync + 'static) -> bool {
    ACTION_HANDLER.set(Box::new(handler)).is_ok()
}

pub fn started() -> bool {
    host::started::<OrbMenuWindow>()
}

/// 弹出菜单；orb 为球的屏幕矩形，work 为球所在屏的工作区，`dpi` 为该屏的有效 DPI
/// （这组摆位的换算基准），模型据此选边摆放。
pub fn show(orb: PxRect, work: PxRect, dpi: u32) {
    VISIBLE.store(true, Ordering::Release);
    host::post::<OrbMenuWindow>(Command::Show { orb, work, dpi });
}

/// 菜单开着时把它重新摆到球的正上方（拖球跟随）；菜单没开就不建窗也不投递。
pub fn reposition(orb: PxRect, work: PxRect, dpi: u32) {
    if !is_visible() {
        return;
    }
    host::post_if_started::<OrbMenuWindow>(Command::Reposition { orb, work, dpi });
}

pub fn hide() {
    if VISIBLE.swap(false, Ordering::AcqRel) {
        host::post_if_started::<OrbMenuWindow>(Command::Hide);
    }
}

pub fn is_visible() -> bool {
    VISIBLE.load(Ordering::Acquire)
}

/// 离屏快照驱动：直接建窗、投递命令并截取 DIB，不经过共享 UI 线程。
#[cfg(test)]
pub(crate) mod snapshot_driver {
    use super::OrbMenuWindow as Window;
    use crate::native_win::host;
    pub(crate) use crate::orb_menu::Command;
    use windows::Win32::Foundation::HWND;

    pub(crate) const FRAME_TIMER: usize = host::FRAME_TIMER;

    pub(crate) fn create_window() -> HWND {
        host::create_window::<Window>().expect("创建原生球菜单窗口失败")
    }

    pub(crate) fn apply(hwnd: HWND, command: Command) {
        host::apply::<Window>(hwnd, command);
    }

    pub(crate) fn frame_timer_active(hwnd: HWND) -> bool {
        host::frame_timer_active::<Window>(hwnd)
    }

    pub(crate) fn capture(hwnd: HWND) -> Option<crate::native_win::test_seams::Capture> {
        host::capture::<Window>(hwnd)
    }
}
