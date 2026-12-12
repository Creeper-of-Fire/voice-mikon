//! 设置面板：Win32 窗口 + WebView2 前端。
//!
//! 翻译自 `VoiceMikonCSharp.WebView`（`PanelWindow.cs` / `PanelGeometry.cs` /
//! `WebViewBridge.cs` / `WebViewForm.cs` / `DragSession.cs` / `Placement.cs`）。
//!
//! ## 授权
//!
//! 本 crate 按 **AGPL-3.0-or-later** 发布：`static/` 下的 `panel.css` / `panel.html`
//! 衍生自 OpenType（AGPL-3.0，<https://github.com/ct-jyjntc/opentype-public>）。
//! ⚠ 这里的 AGPL 内容**不许**流进 MIT crate（`voice-mikon-utils` / `voice-mikon-core` / `voice-mikon-shell` /
//! `voice-mikon-engines` / `voice-mikon-audio`），也不许把 say-it（GPL-3.0）的代码引进来。
//!
//! ## 规矩
//!
//! * **UI 只"演"，不做"决策"**：面板改配置一律走 presenter
//!   （[`voice_mikon_core::panel::PanelPresenter`]），不直接摸 `Config` / 剪贴板 / `CoreController`。
//! * **切后端 / 切模型不返回结果**：切换在后台做，拒绝与失败只走**通知流** ——
//!   面板想给用户反馈只能等 presenter 把通知翻译成快照里的提示语再推过来。
//! * **portable**：WebView2 的用户数据目录指到 [`voice_mikon_utils::Paths::webview_dir`]
//!   （项目内的 `data/webview/`）。WebView2 默认写 `%LOCALAPPDATA%`，那违反仓库的
//!   portable 约定 —— 项目目录之外的东西 `git status` 看不到、删项目也删不掉。
//! * **关闭即销毁，再开重建**：不学 Python 版那样常驻隐藏（那只是 pywebview `start()`
//!   生命周期的限制）。
//!
//! ## 线程
//!
//! WebView2 的 COM 对象是 STA 的，窗口与控件都建在面板自己的 UI 线程上
//! （`PanelHost::open` 现起的 `panel-ui` 线程）。presenter 的事件在**触发它的那条线程**
//! 上发出（模型加载线程 / 识别线程 / 调用方线程），所以一律经消息队列切回 UI 线程。

pub mod bridge;
pub mod geometry;
pub mod monitors;
mod webview;
mod window;

pub use geometry::PanelGeometry;
pub use webview::static_dir;
pub use window::{PanelError, PanelHost, PanelOptions};
