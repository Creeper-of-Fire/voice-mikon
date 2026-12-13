//! WebView2 环境与控件（COM，全程在 UI 线程上）。
//!
//! 翻译自 `VoiceMikonCSharp.WebView/WebViewBridge.cs`（`WebViewEnvironment`）
//! 与 `WebViewForm.cs` 的初始化段。

use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::mpsc;
use std::time::Duration;

use voice_mikon_utils::{get_logger, Paths};
use webview2_com::Microsoft::Web::WebView2::Win32::{
    CreateCoreWebView2EnvironmentWithOptions, ICoreWebView2, ICoreWebView2Controller,
    ICoreWebView2Controller2, ICoreWebView2Environment, ICoreWebView2EnvironmentOptions,
    ICoreWebView2_3,
    COREWEBVIEW2_COLOR, COREWEBVIEW2_HOST_RESOURCE_ACCESS_KIND_ALLOW,
};
use webview2_com::{
    CoTaskMemPWSTR, CoreWebView2EnvironmentOptions, CreateCoreWebView2ControllerCompletedHandler,
    CreateCoreWebView2EnvironmentCompletedHandler, Error, ExecuteScriptCompletedHandler,
    WebMessageReceivedEventHandler,
};
use windows::core::{Interface, PCWSTR, PWSTR};
use windows::Win32::Foundation::{E_POINTER, HWND, RECT};
use windows::Win32::UI::WindowsAndMessaging::GetClientRect;

/// 虚拟主机名。前端资源通过 `https://vm.local/panel.html` 访问。
///
/// 为什么不用 `file://`：file:// 下 fetch/XHR 会被同源策略挡住，而且 `file://` 的 origin 是
/// `null`，Chromium 的一批特性直接不可用。虚拟主机映射是官方推荐的做法。
pub const VIRTUAL_HOST: &str = "vm.local";

/// 静态资源里的页面文件名（相对虚拟主机根）。
pub const PAGE_FILE: &str = "panel.html";

/// 前端静态资源目录（随程序发布的 `static/`）。
///
/// 先按"exe 旁的 static/"找，找不到再退到上一级（发布时资源可能与 exe 分目录），
/// 最后退到工作区里的源码目录（`cargo run` 时 exe 在 `target/debug/` 下）。
/// 候选都找不到返回 `None` —— 调用方必须报错，不许静默开一个空白面板。
pub fn static_dir() -> Option<PathBuf> {
    let exe_dir = std::env::current_exe().ok()?.parent()?.to_path_buf();

    let mut candidates = vec![exe_dir.join("static")];
    if let Some(parent) = exe_dir.parent() {
        candidates.push(parent.join("static"));
        if let Some(grand) = parent.parent() {
            candidates.push(grand.join("static"));
        }
    }
    candidates.push(Paths::project_dir().join("crates").join("voice-mikon-panel").join("static"));

    candidates.into_iter().find(|dir| dir.join(PAGE_FILE).is_file())
}

/// `&str` → 以 NUL 结尾的 UTF-16（给 Win32 / COM 的入参用；返回值必须在调用期间活着）。
fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// 一个已经就绪的 WebView2 控件（**只能在创建它的 UI 线程上用**）。
pub struct WebView {
    controller: ICoreWebView2Controller,
    core: ICoreWebView2,
    /// 建控件的那个环境。留着它：控件是环境建的，环境先被丢掉会踩坑。
    _environment: ICoreWebView2Environment,
    /// `WebMessageReceived` 的事件令牌（关闭前要摘掉）。
    message_token: i64,
}

impl WebView {
    /// 建环境 + 控件，铺满 `hwnd` 的客户区，映射静态资源并导航到面板页面。
    ///
    /// `on_message` 收到的是前端 `postMessage` 的 JSON 原文（`{"id","method","args"}`）。
    pub fn create(
        hwnd: HWND,
        background: (u8, u8, u8),
        disable_gpu: bool,
        on_message: impl FnMut(HWND, &str) + 'static,
    ) -> webview2_com::Result<Self> {
        let log = get_logger("webview.panel");

        // ⚠ 用户数据目录必须指到项目内：WebView2 默认写 `%LOCALAPPDATA%`，
        // 那违反 portable 约定（项目目录之外的东西 git status 看不到、删项目也删不掉）。
        let user_data_dir = Paths::webview_dir();
        std::fs::create_dir_all(&user_data_dir).map_err(|e| {
            Error::CallbackError(format!(
                "建 WebView2 用户数据目录失败（{}）: {e}",
                user_data_dir.display()
            ))
        })?;

        let static_dir = static_dir()
            .ok_or_else(|| Error::CallbackError(format!("找不到前端静态资源（{PAGE_FILE}）")))?;
        log.info(format!(
            "WebView2 初始化开始（用户数据目录: {}，静态资源目录: {}）",
            user_data_dir.display(),
            static_dir.display()
        ));

        let environment = create_environment(&user_data_dir, disable_gpu)?;
        log.info("WebView2 环境就绪");

        // 控制器是异步建的：回调在 UI 线程的消息循环里回来，
        // `wait_for_async_operation` 会一边泵消息一边等（窗口就是这条线程建的）。
        let keep_environment = environment.clone();
        let controller = {
            let (tx, rx) = mpsc::channel();
            CreateCoreWebView2ControllerCompletedHandler::wait_for_async_operation(
                Box::new(move |handler| {
                    // SAFETY: `environment` 是刚建好的环境对象，`hwnd` 是这条线程建的窗口；
                    // `handler` 由 webview2-com 造好并交给 WebView2 持有。
                    unsafe { environment.CreateCoreWebView2Controller(hwnd, &handler) }
                        .map_err(Error::WindowsError)
                }),
                Box::new(move |error_code, controller| {
                    error_code?;
                    tx.send(controller.ok_or_else(|| windows::core::Error::from(E_POINTER)))
                        .expect("send over mpsc channel");
                    Ok(())
                }),
            )?;
            rx.recv().map_err(|_| Error::SendError)??
        };
        log.info("WebView2 控件就绪");

        // 控件铺满客户区并置可见。
        let mut client = RECT::default();
        // SAFETY: 输出参数是栈上的 RECT。
        unsafe { GetClientRect(hwnd, &mut client) }.map_err(Error::WindowsError)?;
        // SAFETY: 控件与环境都是这条线程上的 COM 对象，`RECT` 按值传。
        unsafe {
            controller.SetBounds(RECT {
                left: 0,
                top: 0,
                right: client.right - client.left,
                bottom: client.bottom - client.top,
            })?;
            controller.SetIsVisible(true)?;
        }

        // SAFETY: 同上 —— 核心对象从控件上取，生命周期跟着控件。
        let core = unsafe { controller.CoreWebView2()? };

        let host = wide(VIRTUAL_HOST);
        let folder = wide(&static_dir.to_string_lossy());
        // SAFETY: `host` / `folder` 是以 NUL 结尾的 UTF-16，在这次调用期间活着；
        // 设置对象从 `core` 取，生命周期跟着 `core`。
        unsafe {
            let settings = core.Settings()?;
            settings.SetIsWebMessageEnabled(true)?;
            // 关掉 WebView2 自带的右键菜单：面板的右键是**前端自绘**的，
            // 再叠一层浏览器菜单会露怯。
            settings.SetAreDefaultContextMenusEnabled(false)?;
            // 虚拟主机映射在 ICoreWebView2_3 上（不是基础的 ICoreWebView2）。
            core.cast::<ICoreWebView2_3>()?.SetVirtualHostNameToFolderMapping(
                PCWSTR(host.as_ptr()),
                PCWSTR(folder.as_ptr()),
                COREWEBVIEW2_HOST_RESOURCE_ACCESS_KIND_ALLOW,
            )?;
        }

        // 页面未绘制区域的兜底底色（必须与 panel.css 的 `--bg` 一致）。
        if let Ok(controller2) = controller.cast::<ICoreWebView2Controller2>() {
            let (r, g, b) = background;
            // SAFETY: 控件是这条线程上的 COM 对象。
            let _ = unsafe {
                controller2.SetDefaultBackgroundColor(COREWEBVIEW2_COLOR { A: 255, R: r, G: g, B: b })
            };
        }

        // 前端 → 宿主。
        let mut on_message = on_message;
        let mut token = 0i64;
        let handler = WebMessageReceivedEventHandler::create(Box::new(move |_sender, args| {
            if let Some(args) = args {
                let mut raw = PWSTR(ptr::null_mut());
                // SAFETY: `raw` 是栈上的 PWSTR；WebView2 用 CoTaskMemAlloc 填它，
                // `CoTaskMemPWSTR` 负责释放。
                if unsafe { args.WebMessageAsJson(&mut raw) }.is_ok() {
                    let text = CoTaskMemPWSTR::from(raw).to_string();
                    // 回调里 panic 不能穿过 COM 的 FFI 边界（那是未定义行为 / 直接 abort）。
                    let handled = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        on_message(hwnd, &text)
                    }));
                    if handled.is_err() {
                        get_logger("webview.panel").error("处理前端消息时 panic，已拦下");
                    }
                }
            }
            Ok(())
        }));
        // SAFETY: `handler` 注册时由 WebView2 持有（AddRef），这里可以丢；
        // `token` 是栈上的输出参数。
        unsafe { core.add_WebMessageReceived(&handler, &mut token)?; }

        // 导航到虚拟主机上的页面。
        let url = wide(&format!("https://{VIRTUAL_HOST}/{PAGE_FILE}"));
        // SAFETY: `url` 在这次调用期间活着。
        unsafe { core.Navigate(PCWSTR(url.as_ptr()))?; }
        log.info(format!("已导航: https://{VIRTUAL_HOST}/{PAGE_FILE}"));

        Ok(Self { controller, core, _environment: keep_environment, message_token: token })
    }

    /// 把控件铺到 `rect`（相对父窗口客户区）。
    pub fn set_bounds(&self, rect: RECT) {
        // SAFETY: 控件是这条线程上的 COM 对象，`RECT` 按值传。
        if let Err(e) = unsafe { self.controller.SetBounds(rect) } {
            get_logger("webview.panel").debug(format!("调整 WebView2 尺寸失败: {e}"));
        }
    }

    /// 在前端执行一段脚本（不等结果）。
    pub fn execute(&self, script: &str) {
        let js = wide(script);
        let handler = ExecuteScriptCompletedHandler::create(Box::new(|_error_code, _result| Ok(())));
        // SAFETY: `js` 在这次调用期间活着；`handler` 交给 WebView2 持有。
        let result = unsafe { self.core.ExecuteScript(PCWSTR(js.as_ptr()), &handler) };
        if let Err(e) = result {
            get_logger("webview.panel").debug(format!("向前端执行脚本失败: {e}"));
        }
    }

    /// 摘掉事件回调并关掉控件。
    pub fn close(self) {
        // SAFETY: 都在创建它们的 UI 线程上；先摘事件再关控件，
        // 免得关的过程中还有回调打进来。
        // 关失败 = 面板关不掉 / 事件还挂着（关闭过程中继续收前端消息），用户看到的是
        // "点了关闭没反应"，必须留痕。
        if let Err(error) = unsafe { self.core.remove_WebMessageReceived(self.message_token) } {
            get_logger("webview.panel").warning(format!("摘掉前端消息回调失败: {error}"));
        }
        if let Err(error) = unsafe { self.controller.Close() } {
            get_logger("webview.panel").warning(format!("关闭 WebView2 控件失败: {error}"));
        }
    }
}

/// 建 WebView2 环境（每开一次面板建一个）。
fn create_environment(
    user_data_dir: &Path,
    disable_gpu: bool,
) -> webview2_com::Result<ICoreWebView2Environment> {
    // 关掉面板马上又开时，上一个浏览器进程可能还在退出 —— 同一个用户数据目录同一时刻
    // 只能被一个环境打开，所以失败时隔一小会儿再试。
    // （WebView2 运行时没装之类的硬错误，重试几次后照样原样报出去。）
    const ATTEMPTS: usize = 3;
    const BACKOFF: Duration = Duration::from_millis(200);

    let mut last: Option<Error> = None;
    for attempt in 1..=ATTEMPTS {
        match create_environment_once(user_data_dir, disable_gpu) {
            Ok(environment) => return Ok(environment),
            Err(e) => {
                get_logger("webview.panel")
                    .debug(format!("建 WebView2 环境失败（第 {attempt}/{ATTEMPTS} 次）: {e}"));
                last = Some(e);
                if attempt < ATTEMPTS {
                    std::thread::sleep(BACKOFF);
                }
            }
        }
    }

    Err(last.unwrap_or(Error::SendError))
}

fn create_environment_once(
    user_data_dir: &Path,
    disable_gpu: bool,
) -> webview2_com::Result<ICoreWebView2Environment> {
    let folder = wide(&user_data_dir.to_string_lossy());
    // ⚠ 硬件加速只能在**建环境时**定：环境建好之后再改启动参数就来不及了。
    let options = if disable_gpu { Some(gpu_disabled_options()?) } else { None };
    let (tx, rx) = mpsc::channel();

    CreateCoreWebView2EnvironmentCompletedHandler::wait_for_async_operation(
        Box::new(move |handler| {
            // SAFETY: `folder` 是以 NUL 结尾的 UTF-16，随这个闭包活着直到调用返回；
            // 浏览器可执行文件传 null = 用 Evergreen 运行时；选项为 None = 默认（GPU 加速）。
            unsafe {
                CreateCoreWebView2EnvironmentWithOptions(
                    PCWSTR::null(),
                    PCWSTR(folder.as_ptr()),
                    options.as_ref(),
                    &handler,
                )
                .map_err(Error::WindowsError)
            }
        }),
        Box::new(move |error_code, environment| {
            error_code?;
            tx.send(environment.ok_or_else(|| windows::core::Error::from(E_POINTER)))
                .expect("send over mpsc channel");
            Ok(())
        }),
    )?;

    Ok(rx.recv().map_err(|_| Error::SendError)??)
}

/// `--disable-gpu` 的环境选项：只多带一个浏览器启动参数。
///
/// 面板只是几行表单，软件渲染足够；关掉硬件加速能省掉一整个 GPU 进程的开销，
/// 也能躲开"显卡驱动抽风导致面板白屏"那一类问题。
fn gpu_disabled_options() -> webview2_com::Result<ICoreWebView2EnvironmentOptions> {
    let options = CoreWebView2EnvironmentOptions::default();
    // SAFETY: 只往 COM 选项对象里塞一个字符串，webview2-com 负责转成 UTF-16；
    // 调用方拿到的对象在这次调用期间一直活着。
    unsafe { options.set_additional_browser_arguments("--disable-gpu".to_string()) };
    Ok(options.into())
}
