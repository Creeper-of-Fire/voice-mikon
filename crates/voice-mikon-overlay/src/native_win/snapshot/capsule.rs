//! 胶囊（球与胶囊合一的窗口）的快照场景。
//!
//! 移植自 henjicc/say-it（GPL-3.0-only）的 src-tauri/src/desktop/native_win/snapshot/indicator.rs，
//! 依 GPL-3.0 第 13 条并入 voice-mikon（AGPL-3.0-or-later）。
//! SPDX-License-Identifier: AGPL-3.0-or-later
//! SPDX-FileCopyrightText: 2024 痕继痕迹 (henjicc/say-it) — GPL-3.0-only

use super::{Driver, Session, Snapshots};
use crate::capsule::{Command, Mode, Payload};
use crate::geom::PxRect;
use crate::orb;
use crate::native_win::capsule::snapshot_driver::{self as driver};

const DRIVER: Driver = Driver {
    create_window: driver::create_window,
    frame_timer: driver::FRAME_TIMER,
    frame_timer_active: driver::frame_timer_active,
    capture: driver::capture,
};

/// 窗口左上角（物理像素）。尺寸不写死：Command::SetBounds 收的是**物理**像素，
/// 得按窗口 DPI 乘出 512×260 逻辑对应的物理尺寸 —— 与生产 binding::place_orb 推的
/// 是同一套单位。传逻辑尺寸的话，1.5 倍屏上窗口只有 512×260 物理像素，内容全画在
/// 窗口外面，截出来就是整窗透明。
const ORIGIN: (i32, i32) = (100, 100);
/// 展开形变（620ms）加内容淡入都落定后的时刻。
const SETTLE_MS: u64 = 900;
const LEVELS: [f32; 6] = [0.1, 0.4, 0.8, 0.2, 0.6, 0.05];

/// 渲染链路冒烟：驱动胶囊窗口过一遍关键状态，逐帧断言"帧是新渲染的、DIB 尺寸与上屏尺寸
/// 一致、该透明的整窗透明、该有内容的有不透明像素且整窗 alpha≠0"。
///
/// **不比对像素内容**：像素回归要先 `VOICE_MIKON_OVERLAY_SNAPSHOTS=record` 录基准、再 `verify` 比对，
/// 而基准目录默认不存在，所以 verify 从未跑过。默认 `cargo test` 跑的只是这条冒烟。
#[test]
fn native_smoke_capsule() {
    let mut snaps = Snapshots::new("capsule");
    for dpi in [96, 144] {
        scenes(&mut snaps, dpi);
    }
    snaps.finish();
}

fn send(s: &Session, command: Command) {
    driver::apply(s.hwnd(), command);
}

/// 建窗、定矩形并显示；场景在此基础上推显示状态。
fn shown(snaps: &mut Snapshots, dpi: u32) -> Session<'_> {
    let s = snaps.session(DRIVER, dpi);
    let scale = f64::from(dpi.max(96)) / 96.0;
    let bounds = PxRect::new(
        ORIGIN.0,
        ORIGIN.1,
        (f64::from(orb::WINDOW_W) * scale).round() as i32,
        (f64::from(orb::WINDOW_H) * scale).round() as i32,
    );
    send(&s, Command::SetBounds { bounds, dpi });
    send(&s, Command::Show);
    s
}

fn scenes(snaps: &mut Snapshots, dpi: u32) {
    {
        // 常驻悬浮球形态：窗口 512×260，绝大部分是透明像素。
        let mut s = shown(snaps, dpi);
        send(&s, Command::SetOrbMode(true));
        s.advance(SETTLE_MS);
        s.shot("orb-idle");
    }
    {
        // 录音：文字条 + 波形 + 计时。
        let mut s = shown(snaps, dpi);
        send(&s, Command::SetOrbMode(true));
        send(
            &s,
            Command::SetMode {
                mode: Mode::Recording,
                payload: Payload::default(),
            },
        );
        send(&s, Command::SetPreview("今天下午三点开会".into()));
        send(&s, Command::SetLevels(LEVELS.to_vec()));
        send(&s, Command::SetElapsed(5));
        s.advance(SETTLE_MS);
        s.shot("recording");
    }
    {
        let mut s = shown(snaps, dpi);
        send(
            &s,
            Command::SetMode {
                mode: Mode::Processing,
                payload: Payload::default(),
            },
        );
        send(&s, Command::SetPreview("今天下午三点开会，记得带电脑".into()));
        s.advance(SETTLE_MS);
        s.shot("processing");
    }
    {
        let mut s = shown(snaps, dpi);
        send(
            &s,
            Command::SetMode {
                mode: Mode::ResultTerminal,
                payload: Payload {
                    message: "已输入".into(),
                    text: "今天下午三点开会".into(),
                    ..Payload::default()
                },
            },
        );
        s.advance(SETTLE_MS);
        s.shot("result");
    }
    {
        // 带原文的错误常驻态：✕ 是「关掉提示」，复制按钮亮出来。
        let mut s = shown(snaps, dpi);
        send(
            &s,
            Command::SetMode {
                mode: Mode::ErrorTerminal,
                payload: Payload {
                    message: "没送出去".into(),
                    text: "今天下午三点开会".into(),
                    can_copy: true,
                    ..Payload::default()
                },
            },
        );
        s.advance(SETTLE_MS);
        s.shot("error-copyable");
    }
    {
        let mut s = shown(snaps, dpi);
        send(
            &s,
            Command::SetMode {
                mode: Mode::CancelledTerminal,
                payload: Payload::default(),
            },
        );
        s.advance(SETTLE_MS);
        s.shot("cancelled");
    }
    {
        let mut s = shown(snaps, dpi);
        send(&s, Command::SetOrbMode(true));
        send(
            &s,
            Command::SetMode {
                mode: Mode::Recording,
                payload: Payload::default(),
            },
        );
        send(&s, Command::SetLevels(LEVELS.to_vec()));
        s.advance(SETTLE_MS);
        send(&s, Command::Hide);
        s.advance(64);
        s.shot("hide-exit-64ms");
    }
}
