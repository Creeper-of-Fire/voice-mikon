//! 录音胶囊的 Windows 宿主：窗口声明、对外命令与动作回传。
//!
//! voice-mikon 的悬浮球与胶囊是**同一个窗口**：球就是胶囊收窄成的 40px 正圆，
//! 唯一持有窗口几何的模型是 crate::capsule::Capsule（见 crate::orb 的说明）。
//! 所以宿主层只有一个悬浮窗，而不是 say-it 那样的 orb + indicator 两个窗口。
//!
//! say-it 把窗口声明放在 Tauri 侧的 desktop/native_indicator.rs；voice-mikon 没有 Tauri，
//! 声明并入宿主层。绘制内容与指针交互都在模型里，宿主只负责建窗、投递与回传动作。
//!
//! 移植自 henjicc/say-it（GPL-3.0-only）的 src-tauri/src/desktop/native_indicator.rs 与
//! src-tauri/src/desktop/native_win/indicator.rs，依 GPL-3.0 第 13 条并入 voice-mikon（AGPL-3.0-or-later）。
//! SPDX-License-Identifier: AGPL-3.0-or-later
//! SPDX-FileCopyrightText: 2024 痕继痕迹 (henjicc/say-it) — GPL-3.0-only

use super::host;
use crate::canvas::TextEngine;
use crate::capsule::{Capsule, CapsuleAction, Command, Mode, Payload};
use crate::geom::PxRect;
use crate::look::{Look, Tone};
use crate::spec::{OverlaySpec, Placement};
use std::sync::OnceLock;

type ActionHandler = Box<dyn Fn(CapsuleAction) + Send + Sync + 'static>;
static ACTION_HANDLER: OnceLock<ActionHandler> = OnceLock::new();

type DragHandler = Box<dyn Fn(PxRect) + Send + Sync + 'static>;
static DRAG_HANDLER: OnceLock<DragHandler> = OnceLock::new();

pub struct CapsuleWindow;

impl OverlaySpec for CapsuleWindow {
    const NAME: &'static str = "voice-mikon-native-capsule";
    const TITLE: &'static str = "voice-mikon 语音输入";
    // 位置完全由命令决定：应用层按 crate::orb 的摆位函数算好，再用 SetBounds 推给模型。
    const PLACEMENT: Placement = Placement::Free;
    // 球和胶囊都要可点；圆形可点区域靠按像素 alpha 命中测试得到，不裁窗口形状。
    const CLICK_THROUGH: bool = false;
    // 文字条要能选中并复制（Ctrl+C），所以需要键盘焦点；模型用 WindowOp::Focus 主动要焦点。
    const FOCUSABLE: bool = true;
    // 球形态下窗口 512×260 大部分是透明像素，必须让点击穿到下面的窗口，
    // 所以不能用 DirectComposition（那要求整窗填满卡片）。
    const GPU_COMPOSITION: bool = false;
    type Command = Command;
    type Action = CapsuleAction;
    type Model<T: TextEngine + 'static> = Capsule<T::Layout>;

    fn model<T: TextEngine + 'static>(dpi: u32, look: &Look) -> Capsule<T::Layout> {
        // 模型以构造时刻为动画相位基准（球图标呼吸、加载圈），走宿主统一时钟入口，
        // 离屏测试才能注入固定时刻。
        Capsule::new(dpi, look, super::overlay_now())
    }

    fn dispatch(action: CapsuleAction) {
        // 动作出自窗口自己的线程：转给应用层的运行时，窗口线程立即返回。
        super::action::dispatch(move || {
            if let Some(handler) = ACTION_HANDLER.get() {
                handler(action);
            }
        });
    }

    fn drag_moved(bounds: PxRect) {
        if let Some(handler) = DRAG_HANDLER.get() {
            handler(bounds);
        }
    }
}

/// 应用层注册胶囊动作处理器（开始/停止/取消录音、复制、打开球菜单、拖拽结束）；重复注册返回 false。
/// 必须在创建窗口之前注册，否则最早一批动作会被丢弃。
pub fn set_action_handler(handler: impl Fn(CapsuleAction) + Send + Sync + 'static) -> bool {
    ACTION_HANDLER.set(Box::new(handler)).is_ok()
}

/// 应用层注册拖拽跟随处理器：拖球期间窗口每挪一步，宿主都会在**窗口线程上**同步调用一次，
/// `bounds` 是窗口此刻的物理矩形。重复注册返回 false。
///
/// 同步回调（而不是走动作回传）是跟随不拖泥带水的关键：动作回传要绕应用层的 blocking 池，
/// 菜单会明显落后于球。
pub fn set_drag_observer(handler: impl Fn(PxRect) + Send + Sync + 'static) -> bool {
    DRAG_HANDLER.set(Box::new(handler)).is_ok()
}

/// 原生胶囊窗口是否已经创建。
pub fn started() -> bool {
    host::started::<CapsuleWindow>()
}

/// 显示状态的唯一入口：宿主推什么，前端就演什么。
pub fn set_mode(mode: Mode, payload: Payload) {
    host::post::<CapsuleWindow>(Command::SetMode { mode, payload });
}

/// 实时预览：每次都是整体替换（后端每次重新识别全部音频）。
pub fn set_preview(text: impl Into<String>) {
    host::post::<CapsuleWindow>(Command::SetPreview(text.into()));
}

/// 一串滑动窗口电平；模型只取最新的一个喂给平滑器。
pub fn set_levels(levels: Vec<f32>) {
    host::post::<CapsuleWindow>(Command::SetLevels(levels));
}

/// 录音计时（秒）。
pub fn set_elapsed(seconds: u64) {
    host::post::<CapsuleWindow>(Command::SetElapsed(seconds));
}

pub fn set_theme(tone: Tone) {
    host::post::<CapsuleWindow>(Command::SetTheme(tone));
}

pub fn set_preview_enabled(enabled: bool) {
    host::post::<CapsuleWindow>(Command::SetPreviewEnabled(enabled));
}

/// 文字条保留期：球收回了，框再留一会儿（留多久由 presenter 的文字条保留表定）。
pub fn set_textbar_held(held: bool) {
    host::post::<CapsuleWindow>(Command::SetTextbarHeld(held));
}

/// 常驻悬浮球模式：关掉就是「按热键才弹胶囊」的老样子。
pub fn set_orb_mode(enabled: bool) {
    host::post::<CapsuleWindow>(Command::SetOrbMode(enabled));
}

/// 宿主把窗口摆到新位置（应用层按 crate::orb 的摆位函数算出的窗口左上角与尺寸）。
///
/// `dpi` 是换算这组 bounds 用的目标屏有效 DPI —— 模型靠它区分「bounds 已经是新屏尺寸」
/// 与「bounds 还是旧屏尺寸」，前者不能被系统的跨屏建议矩形再折算一遍。
pub fn set_bounds(bounds: PxRect, dpi: u32) {
    host::post::<CapsuleWindow>(Command::SetBounds { bounds, dpi });
}

pub fn show() {
    host::post::<CapsuleWindow>(Command::Show);
}

pub fn hide() {
    host::post_if_started::<CapsuleWindow>(Command::Hide);
}

/// 把键盘焦点给窗口（文字条要选中 / 复制）。
///
/// ⚠ 只能走宿主层的命令队列：`SetFocus` 只对**调用线程**消息队列里的窗口生效，
/// 而动作回传跑在应用层的 blocking 线程上 —— 在那边直接调必然失败。
/// 投进去之后由 `voice-mikon-native-overlay` 线程自己在 `WindowOp::Focus` 里取焦点。
pub fn focus() {
    host::post::<CapsuleWindow>(Command::Focus);
}

/// 离屏快照驱动：直接建窗、投递命令并截取 DIB，不经过共享 UI 线程。
#[cfg(test)]
pub(crate) mod snapshot_driver {
    use super::CapsuleWindow as Window;
    use crate::capsule::Command;
    use crate::native_win::host;
    use windows::Win32::Foundation::HWND;

    pub(crate) const FRAME_TIMER: usize = host::FRAME_TIMER;

    pub(crate) fn create_window() -> HWND {
        host::create_window::<Window>().expect("创建原生胶囊窗口失败")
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
