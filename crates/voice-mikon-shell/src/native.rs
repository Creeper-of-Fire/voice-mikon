//! 本 crate 共用的 Win32 小封装：窗口类注册、message-only 窗口、消息循环、窗口数据槽。
//!
//! 对应 C# 的 `VoiceMikonCSharp.Shell/NativeMethods.cs`。
//!
//! ⚠ 这里只放 `hotkey` / `tray` / `monitors` / `dpi` **共用**的东西。
//! `clipboard.rs` / `inject.rs` 直接用 `windows` crate 的类型化 API，不依赖本文件 ——
//! 别把只有它们要用的 API 塞进来。

use std::mem::size_of;
use std::panic::{catch_unwind, AssertUnwindSafe};

use windows::core::PCWSTR;
use windows::Win32::Foundation::{GetLastError, ERROR_CLASS_ALREADY_EXISTS, HINSTANCE, HWND};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, DispatchMessageW, GetMessageW, GetWindowLongPtrW,
    RegisterClassExW, SetWindowLongPtrW, TranslateMessage, GWLP_USERDATA, HWND_MESSAGE, MSG,
    WINDOW_EX_STYLE, WINDOW_STYLE, WNDCLASSEXW, WNDPROC,
};

use voice_mikon_utils::get_logger;

/// 字符串 → null 结尾的 UTF-16（Win32 宽字符 API 的入参形态）。
///
/// 返回值**必须活到 API 调用结束** —— `PCWSTR` 只是指向它的裸指针。
pub fn wide(text: &str) -> Vec<u16> {
    let mut buffer: Vec<u16> = text.encode_utf16().collect();
    // Win32 靠结尾的 0 判断字符串到哪儿结束，漏了它会一路读到别人的内存。
    buffer.push(0);
    buffer
}

/// 定长宽字符缓冲区（`[u16; N]`，如 `MONITORINFOEXW.szDevice`）→ `String`。
///
/// 到第一个 0 截断；缓冲区没写满时后面全是 0。
pub fn wide_to_string(buffer: &[u16]) -> String {
    let end = buffer.iter().position(|&unit| unit == 0).unwrap_or(buffer.len());
    String::from_utf16_lossy(&buffer[..end])
}

/// 取最近一次 Win32 错误码（`GetLastError`）。
pub fn last_error() -> u32 {
    // SAFETY: 无参数、无指针；只读线程的 last-error 值。
    unsafe { GetLastError().0 }
}

/// 当前进程主模块句柄（注册窗口类 / 建窗口都要）。
pub fn module_handle() -> HINSTANCE {
    // SAFETY: 模块名传 NULL = 取当前进程的主模块，没有指针参数。
    match unsafe { GetModuleHandleW(None::<&PCWSTR>) } {
        Ok(module) => HINSTANCE(module.0),
        // 取不到就退回空句柄：窗口类注册 / 建窗会自己失败并报错误码，
        // 比在这里 panic 好（这一层在后台线程上跑，panic 没人接）。
        Err(_) => HINSTANCE::default(),
    }
}

/// 注册窗口类。**幂等**：类已存在（`ERROR_CLASS_ALREADY_EXISTS`）也算成功。
///
/// 为什么不当失败处理：`RegisterClassExW` 在"类已存在"时返回 0，
/// 和真正的失败长得一模一样 —— 进程里第二次起托盘 / 热键窗口就会撞上。
pub fn register_window_class(class_name: PCWSTR, wndproc: WNDPROC) -> Result<(), u32> {
    let class = WNDCLASSEXW {
        // cbSize 必须等于 sizeof(WNDCLASSEXW)，Windows 靠它认结构体版本。
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        lpfnWndProc: wndproc,
        hInstance: module_handle(),
        lpszClassName: class_name,
        ..Default::default()
    };

    // SAFETY: `class` 是栈上完整的 WNDCLASSEXW（cbSize 已按 sizeof 填好，字段里没有裸指针）；
    // `class_name` 指向 `'static` 的 null 结尾宽字符串（调用方传 `w!` 字面量）。
    let atom = unsafe { RegisterClassExW(&class) };
    if atom != 0 {
        return Ok(());
    }

    let code = last_error();
    if code == ERROR_CLASS_ALREADY_EXISTS.0 {
        return Ok(());
    }

    Err(code)
}

/// 建一个 message-only 窗口（`HWND_MESSAGE` 父窗口）：不出现在屏幕上、不进任务栏，
/// 只用来收消息（`WM_HOTKEY` / 托盘回调）。
///
/// ⚠ 窗口属于**创建它的线程**，线程退出窗口就没了 —— 所以调用方必须在
/// 自己的消息循环线程上调用，并且循环要一直跑到不再需要这个窗口为止。
pub fn create_message_only_window(class_name: PCWSTR, title: &str) -> Result<HWND, u32> {
    let title = wide(title);
    let instance = module_handle();

    // SAFETY: `class_name` 是已注册窗口类的 `'static` 宽字符串；`title` 是本函数
    // 持有的 null 结尾缓冲区，CreateWindowExW 会把文本拷进窗口，不会保存这个指针。
    // 父窗口传 `HWND_MESSAGE`（-3）= message-only 窗口。
    unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class_name,
            PCWSTR::from_raw(title.as_ptr()),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            Some(instance),
            None,
        )
    }
    .map_err(|_| last_error())
}

/// 销毁窗口。窗口必须属于当前线程。
pub fn destroy_window(hwnd: HWND) {
    // SAFETY: `hwnd` 由调用方保证是本线程建的有效窗口（跨线程销毁会直接失败）。
    let _ = unsafe { DestroyWindow(hwnd) };
}

/// 消息循环的退出原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoopExit {
    /// 取到 `WM_QUIT`：正常收尾。
    Quit,
    /// `GetMessageW` 返回 -1（出错），同样要退出循环，不能死循环。
    Failed(i32),
}

/// 阻塞式消息循环：`GetMessageW` 在队列为空时挂起，直到有消息或 `WM_QUIT`。
///
/// ⚠ **不能用 `PeekMessage` 轮询代替**：那样只是"把当前队列抽干就返回"，
/// 循环体一结束窗口就跟着线程没了 —— 托盘图标从来没出现过（C# 版的注释里记着这个坑）。
pub fn run_message_loop() -> LoopExit {
    loop {
        let mut msg = MSG::default();

        // SAFETY: `msg` 是栈上有效的 MSG；`hwnd` 传 None = 取本线程**所有**窗口的消息
        // （message-only 窗口没有自己的"当前消息"，按窗口过滤会漏掉线程消息）。
        let result = unsafe { GetMessageW(&mut msg, None, 0, 0) };
        if result.0 <= 0 {
            return if result.0 == 0 {
                LoopExit::Quit
            } else {
                LoopExit::Failed(result.0)
            };
        }

        // SAFETY: `msg` 刚由 GetMessageW 填好；TranslateMessage / DispatchMessageW 只读它，
        // 派发完就不再引用（Win32 会在窗口过程里同步处理完这条消息）。
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

/// 把实例状态挂到窗口上（`GWLP_USERDATA`），窗口过程靠它找回状态。
///
/// # Safety
///
/// * `hwnd` 必须是有效窗口且**属于当前线程**（`SetWindowLongPtrW` 跨线程无效）。
/// * `data` 必须在窗口销毁前一直有效（通常来自 `Box::into_raw`，窗口销毁时由线程收尾代码 `Box::from_raw`）。
pub unsafe fn set_window_data<T>(hwnd: HWND, data: *mut T) {
    // SAFETY: 由调用方保证 hwnd 有效且属于本线程、data 指针指向存活的堆对象。
    unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, data as isize) };
}

/// 取回 `set_window_data` 存进去的实例状态；没存过返回空指针。
///
/// # Safety
///
/// * `hwnd` 必须有效，且只在**创建它的线程**上调用。
/// * 返回的裸指针由调用方决定怎么用 —— 窗口过程可能被重入（`TrackPopupMenu` 会在
///   窗口过程里再跑一层消息循环），要 `&mut` 就自己保证此刻没有别的借用。
pub unsafe fn window_data<T>(hwnd: HWND) -> *mut T {
    // SAFETY: 由调用方保证 hwnd 有效；读的是我们自己在 set_window_data 里写进去的值。
    unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut T }
}

/// 在窗口过程里安全地调用用户回调。
///
/// 为什么需要：窗口过程是 `extern "system"`，Rust 的 panic **不能**穿过这个边界
/// （穿过就是未定义行为）。这里把 panic 拦下来记一条 error，窗口过程继续跑。
pub fn guard_ffi_call<F>(what: &str, f: F)
where
    F: FnOnce(),
{
    if catch_unwind(AssertUnwindSafe(f)).is_err() {
        get_logger("shell.native")
            .error(format!("{what} 回调 panic（已拦下，避免穿过 Win32 窗口过程）"));
    }
}

/// 把 Win32 错误码包成可打印的字符串。
///
/// 记错误码而不是 HRESULT：`GetLastError` 的值能直接拿去搜（1400 = 窗口句柄无效之类），
/// windows crate 的 `Error` 会把它折成 `0x8007xxxx` 的 HRESULT，反而不认得。
pub fn win32_error_text(code: u32) -> String {
    format!("win32 错误码 {code}")
}
