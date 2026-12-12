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

/// 启动首帧（窗口淡入的起点，整窗透明度还是 0）球心必须可点。
///
/// 整窗透明度只决定"看得见多少"，不决定"这一下归谁"：把它乘进命中判定会让刚露脸的
/// 球整窗被判成透明，用户在球出现的那一下点它会穿透到底下的窗口。
#[test]
fn the_orb_is_clickable_on_the_very_first_frame() {
    use windows::Win32::Foundation::{LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{SendMessageW, WM_NCHITTEST};

    let mut snaps = Snapshots::new("capsule");
    let dpi = 96u32;
    let s = snaps.session(DRIVER, dpi);
    let scale = f64::from(dpi) / 96.0;
    let bounds = PxRect::new(
        ORIGIN.0,
        ORIGIN.1,
        (f64::from(orb::WINDOW_W) * scale).round() as i32,
        (f64::from(orb::WINDOW_H) * scale).round() as i32,
    );
    // 与生产 binding::install 的订阅即投递顺序一致。
    send(&s, Command::SetOrbMode(true));
    send(&s, Command::SetBounds { bounds, dpi });
    send(&s, Command::Show);
    send(
        &s,
        Command::SetMode {
            mode: Mode::Orb,
            payload: Payload::default(),
        },
    );

    // 这一刻窗口淡入还没推进：整窗透明度是 0，屏幕上看不见，但球已经画进缓冲了。
    let capture = driver::capture(s.hwnd()).expect("启动首帧必须已经上屏");
    assert_eq!(capture.presented.alpha, 0, "这一帧应当是淡入的起点");

    let center = orb::orb_center();
    let sx = bounds.x + (center.x * scale as f32).round() as i32;
    let sy = bounds.y + (center.y * scale as f32).round() as i32;
    let lparam = (((sy & 0xFFFF) << 16) | (sx & 0xFFFF)) as isize;
    let hit = unsafe {
        SendMessageW(s.hwnd(), WM_NCHITTEST, Some(WPARAM(0)), Some(LPARAM(lparam)))
    };
    assert_eq!(
        hit.0, 1,
        "球心必须命中本窗口（HTCLIENT=1），而不是穿透到底下的窗口"
    );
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

/// 启动后很久（淡入早已落定）的**第一次**完整点击序列就必须开始录音。
///
/// 序列按系统处理真实鼠标输入的顺序走全：先问"这一下归谁"（`WM_NCHITTEST`）、
/// 再问"要不要激活"（`WM_MOUSEACTIVATE`）、然后才是鼠标进入、按下、抬起。
/// 只发 `WM_LBUTTONDOWN` 的探针会跳过前两步，测不到"点击被系统让给底下的窗口"这类
/// 只有真实路由才会出现的情况；第二次点击在这里也一并跑一遍，确认两条序列没有差别。
#[test]
fn the_first_full_click_sequence_after_startup_starts_recording() {
    use crate::capsule::CapsuleAction;
    use crate::native_win::capsule::set_action_handler;
    use std::sync::Mutex;
    use windows::Win32::Foundation::{LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{
        SendMessageW, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEACTIVATE, WM_MOUSEMOVE, WM_NCHITTEST,
    };

    static ACTIONS: Mutex<Vec<CapsuleAction>> = Mutex::new(Vec::new());
    assert!(
        set_action_handler(|action| ACTIONS.lock().unwrap().push(action)),
        "本 crate 只有这一处注册胶囊动作处理器，重复注册说明有测试抢了先"
    );

    let mut snaps = Snapshots::new("capsule");
    let dpi = 96u32;
    let mut s = snaps.session(DRIVER, dpi);
    let scale = f64::from(dpi) / 96.0;
    let bounds = PxRect::new(
        ORIGIN.0,
        ORIGIN.1,
        (f64::from(orb::WINDOW_W) * scale).round() as i32,
        (f64::from(orb::WINDOW_H) * scale).round() as i32,
    );
    // 与生产 binding::install 的订阅即投递顺序一致。
    send(&s, Command::SetOrbMode(true));
    send(&s, Command::SetBounds { bounds, dpi });
    send(&s, Command::Show);
    send(
        &s,
        Command::SetMode {
            mode: Mode::Orb,
            payload: Payload::default(),
        },
    );
    // 启动后很久：淡入早已落定，球仍在呼吸要帧。
    s.advance(5_000);

    let center = orb::orb_center();
    let cx = (center.x * scale as f32).round() as i32;
    let cy = (center.y * scale as f32).round() as i32;
    let client = (((cy & 0xFFFF) << 16) | (cx & 0xFFFF)) as isize;
    let screen = ((((bounds.y + cy) & 0xFFFF) << 16) | ((bounds.x + cx) & 0xFFFF)) as isize;
    let corner = ((((bounds.y + 2) & 0xFFFF) << 16) | ((bounds.x + 2) & 0xFFFF)) as isize;

    for round in 1..=2 {
        // SAFETY: 窗口存在；同线程 SendMessageW 直接进窗口过程。
        let hit_center =
            unsafe { SendMessageW(s.hwnd(), WM_NCHITTEST, Some(WPARAM(0)), Some(LPARAM(screen))) }
                .0;
        // SAFETY: 同上。
        let hit_corner =
            unsafe { SendMessageW(s.hwnd(), WM_NCHITTEST, Some(WPARAM(0)), Some(LPARAM(corner))) }
                .0;
        assert_eq!(hit_center, 1, "第 {round} 次：球心必须落在本窗口（HTCLIENT）");
        assert_eq!(
            hit_corner, -1,
            "第 {round} 次：球的透明角必须穿透（HTTRANSPARENT）"
        );
        // SAFETY: 同上。
        let activate = unsafe {
            SendMessageW(
                s.hwnd(),
                WM_MOUSEACTIVATE,
                Some(WPARAM(0)),
                Some(LPARAM(WM_LBUTTONDOWN as isize)),
            )
        }
        .0;
        assert_eq!(
            activate, 1,
            "第 {round} 次：MA_ACTIVATE 激活窗口但不丢鼠标消息"
        );
        // SAFETY: 同上。
        unsafe {
            SendMessageW(s.hwnd(), WM_MOUSEMOVE, Some(WPARAM(0)), Some(LPARAM(client)));
            SendMessageW(
                s.hwnd(),
                WM_LBUTTONDOWN,
                Some(WPARAM(1)),
                Some(LPARAM(client)),
            );
            SendMessageW(s.hwnd(), WM_LBUTTONUP, Some(WPARAM(0)), Some(LPARAM(client)));
        }
    }

    assert_eq!(
        ACTIONS.lock().unwrap().as_slice(),
        &[
            CapsuleAction::StartRecording,
            CapsuleAction::StartRecording
        ],
        "两次完整序列都必须开始录音：第一次点击不能被吃掉"
    );
}

