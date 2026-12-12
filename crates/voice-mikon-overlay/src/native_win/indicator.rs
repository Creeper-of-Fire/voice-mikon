//! 提示气泡（球上方的一句话）的 Windows 宿主：窗口声明、对外命令与动作回传。
//!
//! 模型在 crate::indicator，宿主只负责建窗、投递与回传动作。
//! say-it 把窗口声明放在 Tauri 侧；voice-mikon 没有 Tauri，声明并入宿主层。
//!
//! 移植自 henjicc/say-it（GPL-3.0-only）的 src-tauri/src/desktop/native_indicator.rs 与
//! src-tauri/src/desktop/native_win/indicator.rs，依 GPL-3.0 第 13 条并入 voice-mikon（AGPL-3.0-or-later）。
//! SPDX-License-Identifier: AGPL-3.0-or-later
//! SPDX-FileCopyrightText: 2024 痕继痕迹 (henjicc/say-it) — GPL-3.0-only

use super::host;
use crate::canvas::TextEngine;
use crate::geom::PxRect;
use crate::indicator::{Command, Indicator, IndicatorAction};
use crate::look::Look;
use crate::spec::{OverlaySpec, Placement};
use std::sync::OnceLock;

type ActionHandler = Box<dyn Fn(IndicatorAction) + Send + Sync + 'static>;
static ACTION_HANDLER: OnceLock<ActionHandler> = OnceLock::new();

pub struct IndicatorWindow;

impl OverlaySpec for IndicatorWindow {
    const NAME: &'static str = "voice-mikon-native-indicator";
    const TITLE: &'static str = "voice-mikon 提示";
    const PLACEMENT: Placement = Placement::Free;
    // 气泡只是一句提示，点了不该挡住下面的窗口。
    const CLICK_THROUGH: bool = true;
    type Command = Command;
    type Action = IndicatorAction;
    type Model<T: TextEngine + 'static> = Indicator<T::Layout>;

    fn model<T: TextEngine + 'static>(dpi: u32, look: &Look) -> Indicator<T::Layout> {
        Indicator::new(dpi, look)
    }

    fn dispatch(action: IndicatorAction) {
        super::action::dispatch(move || {
            if let Some(handler) = ACTION_HANDLER.get() {
                handler(action);
            }
        });
    }
}

/// 应用层注册气泡动作处理器（气泡自己收掉了）；重复注册返回 false。
pub fn set_action_handler(handler: impl Fn(IndicatorAction) + Send + Sync + 'static) -> bool {
    ACTION_HANDLER.set(Box::new(handler)).is_ok()
}

pub fn started() -> bool {
    host::started::<IndicatorWindow>()
}

/// 冒出一句提示；空串等于不显示。orb 为球的屏幕矩形，work 为球所在屏的工作区，
/// `dpi` 为该屏的有效 DPI（这组摆位的换算基准）。
pub fn show(text: impl Into<String>, orb: PxRect, work: PxRect, dpi: u32) {
    host::post::<IndicatorWindow>(Command::Show {
        text: text.into(),
        orb,
        work,
        dpi,
    });
}

/// 气泡还在时把它重新摆到球的正上方（拖球跟随）；窗口还没建过就不投递。
pub fn reposition(orb: PxRect, work: PxRect, dpi: u32) {
    host::post_if_started::<IndicatorWindow>(Command::Reposition { orb, work, dpi });
}

pub fn hide() {
    host::post_if_started::<IndicatorWindow>(Command::Hide);
}

/// 离屏快照驱动：直接建窗、投递命令并截取 DIB，不经过共享 UI 线程。
#[cfg(test)]
pub(crate) mod snapshot_driver {
    use super::IndicatorWindow as Window;
    pub(crate) use crate::indicator::Command;
    use crate::native_win::host;
    use windows::Win32::Foundation::HWND;

    pub(crate) const FRAME_TIMER: usize = host::FRAME_TIMER;

    pub(crate) fn create_window() -> HWND {
        host::create_window::<Window>().expect("创建原生提示气泡窗口失败")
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
