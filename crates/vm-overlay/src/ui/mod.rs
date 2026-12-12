// 派生自 henjicc/say-it（GPL-3.0，https://github.com/henjicc/say-it）
// 的 src-tauri/crates/overlay-core/src/ui/mod.rs。
// 本 crate 整体按 AGPL-3.0-or-later 发布（GPL-3.0 第 13 条允许合并为一件）。
//
// 裁掉了 `rich_text` / `scroll` / `text_field`：它们只被 say-it 的答案浮窗与
// 字幕用（见 overlay-core 的 answer.rs / markdown.rs），voice-mikon 没有这两个形态。

//! 原生窗口共用的界面组件：窗口模型靠拼这些组件完成布局、绘制与指针交互。
//!
//! 模型在渲染线程排出各组件的矩形，把可交互区域登记进 `HitMap` 作为命中快照发布；
//! `UiPointer` 在指针所在线程只读这份快照，输出悬停、按下、点击与系统拖拽。
pub mod gesture;
pub mod hit;
pub mod layout;
pub mod paint;
pub mod pointer;

pub use hit::{HitKind, HitMap};
pub use pointer::{UiInput, UiPointer};
