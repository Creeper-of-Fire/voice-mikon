//! 窗口层：DPI / 显示器 / 全局热键 / 托盘图标 + 本仓库全部 Win32 调用。
//!
//! 翻译自 `VoiceMikonCSharp.Shell`（`NativeMethods.cs` / `HotKeyWindow.cs` / `TrayIcon.cs`）
//! 与 `VoiceMikonCSharp.Core/Interop`（`Dpi.cs` / `Monitors.cs`）。
//!
//! ## 规矩（来自 `voice-mikon/AGENTS.md`）
//!
//! * **Win32 调用集中在这一层**：C# 那边是「P/Invoke 只进 `Shell/NativeMethods.cs`」，
//!   Rust 侧对应「只有 `voice-mikon-shell` 直接调 `windows` crate」。别的 crate 要 Win32 能力
//!   只能经过这里，别自己 `extern "system"`。
//! * **不碰桌面**：本 crate 只做查询 / 窗口 / 托盘 / 热键，**不注入输入** ——
//!   注入能力只在 `inject.rs` 一处（剪贴板 + Ctrl+V，且必须读回校验）。
//! * **portable**：不写 `%APPDATA%` / `%LOCALAPPDATA%` / 注册表 / 用户主目录。
//! * **每个 Win32 常量旁边注着踩过的坑**：注释写"为什么"，不写"是什么"。

pub mod clipboard;
pub mod dpi;
pub mod hotkey;
pub mod inject;
pub mod monitors;
pub mod native;
pub mod tray;
