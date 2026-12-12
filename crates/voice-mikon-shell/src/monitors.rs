//! 显示器枚举（多显示器 + 每屏不同缩放）。
//!
//! 翻译自 `VoiceMikonCSharp.Core/Interop/Monitors.cs`。
//!
//! `GetSystemMetrics` 只能回答主屏的问题，多屏场景全错 —— 这里用
//! `EnumDisplayMonitors` 逐个枚举。
//!
//! 两个容易踩的坑（C# 版的注释里都记着）：
//! 1. **DPI 不能用 `GetDeviceCaps(LOGPIXELSX)`** —— 见 [`crate::dpi::dpi_for_monitor`]。
//! 2. **工作区不是整块屏幕**：`rcWork` 才是任务栏之外的可用区域。

use std::mem::size_of;

use windows::core::BOOL;
use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT, TRUE};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, MonitorFromWindow, HMONITOR, MONITORINFO,
    MONITORINFOEXW, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::UI::WindowsAndMessaging::MONITORINFOF_PRIMARY;

use crate::dpi::{dpi_for_monitor, BASE_DPI};
use crate::native::wide_to_string;

/// 一块显示器。坐标全是**物理像素**。
#[derive(Debug, Clone, PartialEq)]
pub struct Monitor {
    /// 设备名（如 `\\.\DISPLAY1`）—— 显示器的稳定标识，用来还原"上次拖到哪块屏上"。
    pub device: String,
    /// **工作区**（任务栏之外的可用区域）。胶囊窗口的"固定底部"要落在这一块里，
    /// 落在整屏矩形上会被任务栏盖住。
    pub work_area: RECT,
    /// 整块屏幕矩形。
    pub monitor_rect: RECT,
    /// 缩放系数（1.0 = 100%，1.75 = 175%）。
    pub scale: f64,
    /// 是不是 Windows 认定的**主显示器**（`MONITORINFOF_PRIMARY`）。
    pub is_primary: bool,
}

impl Monitor {
    /// 物理像素点 (x, y) 是否落在这块屏上。
    pub fn contains(&self, x: i32, y: i32) -> bool {
        let rect = &self.monitor_rect;
        rect.left <= x && x < rect.right && rect.top <= y && y < rect.bottom
    }
}

/// 枚举当前所有显示器。
pub fn list_monitors() -> Vec<Monitor> {
    let mut found: Vec<Monitor> = Vec::new();

    // SAFETY: `lparam` 传的是 `found` 的可变裸指针；`EnumDisplayMonitors` 是**同步**调用，
    // 枚举期间 `found` 一直活在栈上，回调不会拿到悬垂指针。
    // `hdc` / `lprcclip` 传 None = 枚举所有显示器（不裁剪）。
    let ok = unsafe {
        EnumDisplayMonitors(
            None,
            None,
            Some(enum_monitor_proc),
            LPARAM(&mut found as *mut Vec<Monitor> as isize),
        )
    }
    .as_bool();

    if !ok {
        // 枚举失败不该让调用方拿到"空列表"还以为是单屏 —— 记一条，列表照实返回。
        voice_mikon_utils::get_logger("shell.monitors").warning("枚举显示器失败（EnumDisplayMonitors 返回 false）");
    }

    found
}

/// `EnumDisplayMonitors` 的回调：读一块屏的信息塞进结果表，返回 TRUE 继续枚举。
///
/// # Safety
///
/// 只允许由 `EnumDisplayMonitors` 调用；`lparam` 必须是 `list_monitors` 传进去的
/// `Vec<Monitor>` 指针。
unsafe extern "system" fn enum_monitor_proc(
    hmonitor: HMONITOR,
    _hdc: windows::Win32::Graphics::Gdi::HDC,
    _lprc_monitor: *mut RECT,
    lparam: LPARAM,
) -> BOOL {
    // SAFETY: lparam 是 list_monitors 传进来的 &mut Vec<Monitor>，枚举期间有效；
    // 回调与枚举在同一条线程上同步执行，不存在并发借用。
    let out = unsafe { &mut *(lparam.0 as *mut Vec<Monitor>) };
    if let Some(monitor) = read_monitor(hmonitor) {
        out.push(monitor);
    }
    // 返回 TRUE = 继续枚举下一块。
    TRUE
}

/// 读一块显示器的信息；`GetMonitorInfoW` 失败返回 `None`。
fn read_monitor(hmonitor: HMONITOR) -> Option<Monitor> {
    let mut info = MONITORINFOEXW::default();
    // ⚠ cbSize 要填 **MONITORINFOEXW** 的尺寸（不是 MONITORINFO 的）——
    // Win32 正是靠 cbSize 认出"传进来的是带设备名的 EX 版本"，填小了 szDevice 不会被写。
    info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;

    // SAFETY: GetMonitorInfoW 的签名收 *mut MONITORINFO，而 MONITORINFOEXW 的**首字段**
    // 就是 MONITORINFO（布局兼容，Win32 官方就是这么用的）；`info` 在调用期间存活，
    // 写回的字段都在结构体范围内。
    let ok = unsafe {
        GetMonitorInfoW(
            hmonitor,
            &mut info as *mut MONITORINFOEXW as *mut MONITORINFO,
        )
    }
    .as_bool();

    if !ok {
        return None;
    }

    let dpi = dpi_for_monitor(hmonitor);
    Some(Monitor {
        device: wide_to_string(&info.szDevice),
        work_area: info.monitorInfo.rcWork,
        monitor_rect: info.monitorInfo.rcMonitor,
        // 缩放率不会小于 1.0：拿到的 DPI 异常小（< 96）时按 100% 算，别把窗口缩成看不见。
        scale: (dpi as f64 / BASE_DPI as f64).max(1.0),
        is_primary: (info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY) != 0,
    })
}

/// 物理像素点 (x, y) 所在的那块显示器。
///
/// 找不到（点在缝隙里、或枚举失败）就返回 `None` —— 调用方该走兜底，别猜。
pub fn monitor_at_point(x: i32, y: i32) -> Option<Monitor> {
    list_monitors().into_iter().find(|monitor| monitor.contains(x, y))
}

/// 按设备名找显示器（用来还原"上次拖到哪块屏上"）。
///
/// 设备名对不上（换机器、拔了显示器）就返回 `None` —— 调用方该退回当前位置或主屏，
/// 而不是硬套一个旧坐标。
pub fn monitor_by_device(device: &str) -> Option<Monitor> {
    if device.is_empty() {
        return None;
    }

    list_monitors().into_iter().find(|monitor| monitor.device == device)
}

/// 窗口所在的那块显示器（取最近的屏）。
pub fn monitor_for_window(hwnd: HWND) -> Option<Monitor> {
    // SAFETY: 纯句柄入参，无指针；失败返回空 HMONITOR。
    let hmonitor = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
    if hmonitor.0.is_null() {
        return None;
    }

    read_monitor(hmonitor)
}

/// 主显示器（胶囊的"固定底部"模式默认落在这里）。
///
/// 主屏 = Windows 用 `MONITORINFOF_PRIMARY` 标出来的那块屏 —— **不是**"虚拟桌面左上角
/// (0, 0) 所在的那块"：用户可以把主屏拖到任意位置（很常见），那时 (0, 0) 启发式会选错屏。
/// 枚举不到带标志的屏才退回 (0, 0) 启发式，再不行返回第一块。
pub fn primary_monitor() -> Option<Monitor> {
    let all = list_monitors();

    if let Some(primary) = all.iter().find(|monitor| monitor.is_primary) {
        return Some(primary.clone());
    }

    // 兜底：没有屏带 MONITORINFOF_PRIMARY —— 退回旧的 (0, 0) 启发式。
    if let Some(origin) = all
        .iter()
        .find(|monitor| monitor.monitor_rect.left == 0 && monitor.monitor_rect.top == 0)
    {
        return Some(origin.clone());
    }

    all.into_iter().next()
}

/// 按设备名找屏，**对不上就退回主屏**。
///
/// 这是"上次拖到哪块屏"那条路径的入口：设备名还在就用它（位置跟着用户走），
/// 设备名没了（换机器 / 拔了显示器 / 改了显示设置）就用主屏 —— 不硬套旧坐标。
pub fn resolve_monitor(device: Option<&str>) -> Option<Monitor> {
    if let Some(device) = device {
        if let Some(monitor) = monitor_by_device(device) {
            return Some(monitor);
        }
    }

    primary_monitor()
}

/// 屏幕点的辅助：把 `POINT` 包一层（`MonitorFromPoint` 用得上）。
pub fn point(x: i32, y: i32) -> POINT {
    POINT { x, y }
}
