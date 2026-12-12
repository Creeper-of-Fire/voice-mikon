//! 球菜单的快照场景。
//!
//! 移植自 henjicc/say-it（GPL-3.0-only）的 src-tauri/src/desktop/native_win/snapshot/orb_menu.rs，
//! 依 GPL-3.0 第 13 条并入 voice-mikon（AGPL-3.0-or-later）。
//! SPDX-License-Identifier: AGPL-3.0-or-later
//! SPDX-FileCopyrightText: 2024 痕继痕迹 (henjicc/say-it) — GPL-3.0-only

use super::{Driver, Snapshots};
use crate::geom::PxRect;
use crate::native_win::orb_menu::snapshot_driver::{self as driver, Command};

const DRIVER: Driver = Driver {
    create_window: driver::create_window,
    frame_timer: driver::FRAME_TIMER,
    frame_timer_active: driver::frame_timer_active,
    capture: driver::capture,
};

/// 淡入 .12s 落定后的时刻。
const SETTLE_MS: u64 = 320;
const ORB: PxRect = PxRect::new(100, 400, 56, 56);
const WORK: PxRect = PxRect::new(0, 0, 1920, 1040);

/// 渲染链路冒烟（不比对像素）：验的是帧是新渲染的、该透明的整窗透明、该有内容的有不透明
/// 像素且整窗 alpha≠0。像素回归需要先 `record` 再 `verify`，基准目录默认不存在，
/// 所以从未跑过。详见 `Snapshots::new`。
#[test]
fn native_smoke_orb_menu() {
    let mut snaps = Snapshots::new("orb-menu");
    for dpi in [96, 144] {
        let mut s = snaps.session(DRIVER, dpi);
        driver::apply(
            s.hwnd(),
            Command::Show {
                orb: ORB,
                work: WORK,
                dpi,
            },
        );
        s.advance(SETTLE_MS);
        s.shot("default");
        driver::apply(s.hwnd(), Command::Hide);
        s.advance(64);
        // 菜单收起是立刻隐藏窗口：这一帧的期望是"整窗透明"。
        s.shot_transparent("hide-exit-64ms");
    }
    snaps.finish();
}
