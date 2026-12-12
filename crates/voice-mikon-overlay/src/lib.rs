//! 原生覆盖层的数据层：画什么、何时画、如何响应输入。**零平台 API**。
//!
//! 派生自 henjicc/say-it（GPL-3.0，https://github.com/henjicc/say-it）的
//! `src-tauri/crates/overlay-core`。本 crate 整体按 **AGPL-3.0-or-later** 发布
//! （GPL-3.0 第 13 条允许两者合并为一件）—— say-it 的衍生内容只允许落在 AGPL 区
//! （voice-mikon-overlay / voice-mikon-panel / voice-mikon-app），**绝不能**流进 MIT 区（voice-mikon-utils / voice-mikon-core /
//! voice-mikon-shell / voice-mikon-engines / voice-mikon-audio）。
//!
//! ## 四种形态
//!
//! | 形态 | 模块 | 说明 |
//! |---|---|---|
//! | 悬浮球 | [`orb`] + [`capsule`] | 球**就是**胶囊收窄到 40px 的正圆，同一个窗口、同一个元素 |
//! | 胶囊 | [`capsule`] | 录音时横向长开：上方实时识别文字条、下方电平波形与计时、左边一颗 ✕ |
//! | 球菜单 | [`orb_menu`] | 右键球弹出的一排小圆圈（设置 / 二维码 / 画板 / 退出） |
//! | 指示器 | [`indicator`] | 球上方的一句话提示气泡（"模型还在加载"），几秒后自己淡掉 |
//!
//! ## 裁剪
//!
//! say-it 特有的形态直接删掉了：答案浮窗（answer）、助手挂起条（assistant_dock）、
//! 输入法候选窗（ime_candidate）、字幕（subtitle）、录音器（recorder）、markdown，
//! 以及只服务它们的 `ui::rich_text` / `ui::scroll` / `ui::text_field`。
//! 通用基础设施全部保留：spec / geom / look / canvas / svg / window / anim /
//! screen / blur / present / testing / ui。
//!
//! ## 硬规矩（都写在各自的注释里）
//!
//! * **命中**：按**像素 alpha** 命中测试，圆形可点区域自然成立 —— 不是 SetWindowRgn。
//! * **图标**：lucide 是 stroke 风格，按填充语义闭合图形会让 X、箭头这类开放路径
//!   多出首尾相连的回连线 —— 所以走 `stroke_icon` / `stroke_path`。
//! * **视觉参数**：尺寸 / 色值 / 动画时长一律照搬 C# 版的 capsule.css / capsule.js，
//!   一个数不改；say-it 的数值只借结构、不借数值。
//! * **测试**：[`testing`] 提供固定字宽的假文本引擎与录制画布，原生窗口也能写动画单测。

pub mod anim;
pub mod blur;
pub mod canvas;
pub mod capsule;
pub mod geom;
pub mod indicator;
pub mod look;
pub mod orb;
pub mod orb_menu;
pub mod present;
pub mod screen;
pub mod spec;
pub mod svg;
#[cfg(test)]
mod testing;
pub mod ui;
pub mod window;

// Windows 宿主层（窗口 / D2D 表面 / alpha 命中测试 / 动作回传）由另一个 worker 写在 native_win/。
pub mod native_win;

// 接线层：presenter 的显示状态 ↔ 三个窗口。依赖宿主层，所以只在 Windows 上编译。
#[cfg(windows)]
pub mod binding;

pub use capsule::{Capsule, CapsuleAction, Command as CapsuleCommand, Mode, Payload, Phase};
pub use indicator::{Command as IndicatorCommand, Indicator, IndicatorAction};
pub use orb_menu::{Command as OrbMenuCommand, OrbMenu, OrbMenuAction};
