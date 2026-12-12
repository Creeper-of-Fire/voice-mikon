//! 显示器枚举（多显示器 + 每屏不同缩放）。
//!
//! 翻译自 `VoiceMikonCSharp.Core/Interop/Monitors.cs`。
//!
//! `GetSystemMetrics` 只能回答主屏的问题，多屏场景全错 —— 这里用
//! `EnumDisplayMonitors` 逐个枚举。
//!
//! 两个容易踩的坑：
//! 1. **DPI 不能用 `GetDeviceCaps(LOGPIXELSX)`**。那是"调用线程的 DPI 上下文"，进程声明了
//!    Per-Monitor V2 之后不同线程拿到的结果不一样（实测：主线程 96、探测线程 168），位置会算飞。
//!    这里用 `GetDpiForMonitor(MDT_EFFECTIVE_DPI)` —— 它给的是显示器本身的有效缩放，与线程无关。
//! 2. **工作区不是整块屏幕**。`rcWork` 才是任务栏之外的可用区域。

use windows::core::BOOL;
use windows::Win32::Foundation::{LPARAM, RECT};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFOEXW,
};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, GetDpiForSystem, MDT_EFFECTIVE_DPI};

/// `MONITORINFO.dwFlags` 里的"主显示器"标志。
///
/// windows crate 的 Gdi 模块没有导出它（只导出了 `MONITOR_DEFAULTTOPRIMARY`），
/// 值是 Win32 头文件里写死的 1。
const MONITORINFOF_PRIMARY: u32 = 1;

/// 一块显示器。坐标全是**物理像素**。
#[derive(Clone, Debug, PartialEq)]
pub struct Monitor {
    /// 设备名（如 `\\.\DISPLAY1`）—— 位置记忆靠它认出"上次是哪块屏"。
    pub device: String,
    /// 工作区（任务栏之外的可用区域）。
    pub work_area: RECT,
    /// 整块屏幕。
    pub monitor_rect: RECT,
    /// 有效缩放系数（1.0 = 100%）。
    pub scale: f64,
    /// Windows 认定的主显示器（`MONITORINFOF_PRIMARY`）。
    pub is_primary: bool,
}

impl Monitor {
    /// 物理像素点 (x, y) 是否落在这块屏上。
    pub fn contains(&self, x: i32, y: i32) -> bool {
        self.monitor_rect.left <= x
            && x < self.monitor_rect.right
            && self.monitor_rect.top <= y
            && y < self.monitor_rect.bottom
    }

    /// 工作区宽高（物理像素）。
    pub fn work_size(&self) -> (i32, i32) {
        (
            self.work_area.right - self.work_area.left,
            self.work_area.bottom - self.work_area.top,
        )
    }
}

/// 枚举当前所有显示器。
pub fn list_monitors() -> Vec<Monitor> {
    let mut found: Vec<Monitor> = Vec::new();

    // SAFETY: 回调只在 `EnumDisplayMonitors` 返回之前被**同步**调用（它不保存指针），
    // 期间 `found` 一直活着；`lparam` 传的就是 `&mut found` 的指针。
    unsafe extern "system" fn callback(
        hmonitor: HMONITOR,
        _hdc: HDC,
        _lprc: *mut RECT,
        lparam: LPARAM,
    ) -> BOOL {
        // SAFETY: `lparam` 是 `list_monitors` 里 `found` 的独占指针（见上面的说明），
        // 枚举期间只有这一个回调在用它，没有别名。
        let found = unsafe { &mut *(lparam.0 as *mut Vec<Monitor>) };

        let mut info = MONITORINFOEXW::default();
        info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;

        // SAFETY: `info` 是栈上的 `MONITORINFOEXW`，`GetMonitorInfoW` 按 `cbSize` 往里写；
        // `MONITORINFOEXW` 的前半截与 `MONITORINFO` 布局相同，传 `MONITORINFO` 指针是
        // Win32 头文件里的标准用法（这样才能拿到设备名）。
        let ok = unsafe { GetMonitorInfoW(hmonitor, &mut info.monitorInfo) };
        if ok.as_bool() {
            found.push(Monitor {
                device: device_name(&info.szDevice),
                work_area: info.monitorInfo.rcWork,
                monitor_rect: info.monitorInfo.rcMonitor,
                scale: monitor_scale(hmonitor),
                is_primary: info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY != 0,
            });
        }

        // 继续枚举下一块
        BOOL(1)
    }

    // SAFETY: `callback` 的签名与 `MONITORENUMPROC` 一致；枚举是同步的、不跨线程，
    // 回调活着的那段时间 `found` 的指针一直有效。
    unsafe {
        let _ = EnumDisplayMonitors(
            None,
            None,
            Some(callback),
            LPARAM(&mut found as *mut Vec<Monitor> as isize),
        );
    }

    found
}

/// 物理像素点 (x, y) 所在的那块显示器。
///
/// 找不到（点在缝隙里、或枚举失败）就返回 `None` —— 调用方该走兜底，别猜。
pub fn monitor_at_point(x: i32, y: i32) -> Option<Monitor> {
    list_monitors().into_iter().find(|mon| mon.contains(x, y))
}

/// 按设备名找显示器（用来还原"上次拖到哪块屏上"）。
///
/// 设备名对不上（换机器、拔了显示器）就返回 `None` —— 调用方该退回主屏，
/// 而不是硬套一个旧坐标。
pub fn monitor_by_device(device: &str) -> Option<Monitor> {
    if device.is_empty() {
        return None;
    }

    list_monitors().into_iter().find(|mon| mon.device == device)
}

/// 主显示器。
///
/// 主屏 = Windows 用 `MONITORINFOF_PRIMARY` 标出来的那块屏 —— **不是**"虚拟桌面左上角
/// (0, 0) 所在的那块"：用户可以把主屏拖到任意位置（很常见），那时 (0, 0) 启发式会选错屏。
/// 枚举不到带标志的屏（枚举失败 / 系统没给标志）才退回 (0, 0) 启发式，再不行返回第一块。
pub fn primary_monitor() -> Option<Monitor> {
    let all = list_monitors();

    if let Some(mon) = all.iter().find(|mon| mon.is_primary) {
        return Some(mon.clone());
    }

    all.iter()
        .find(|mon| mon.contains(0, 0))
        .cloned()
        .or_else(|| all.into_iter().next())
}

/// `MONITORINFOEXW.szDevice`（定长、以 NUL 结尾的 UTF-16）→ `String`。
fn device_name(raw: &[u16; 32]) -> String {
    let len = raw.iter().position(|&ch| ch == 0).unwrap_or(raw.len());
    String::from_utf16_lossy(&raw[..len])
}

/// 显示器的有效缩放系数（拿不到就退回系统 DPI）。
fn monitor_scale(hmonitor: HMONITOR) -> f64 {
    let mut dpi_x = 0u32;
    let mut dpi_y = 0u32;
    // SAFETY: 两个输出都是栈上的 u32，`GetDpiForMonitor` 只往这两个地址写。
    let effective = unsafe { GetDpiForMonitor(hmonitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) };
    if effective.is_ok() && dpi_x > 0 {
        return (dpi_x as f64 / 96.0).max(1.0);
    }

    // shcore.dll 在个别精简系统上可能没有 / 拿不到 → 退回系统 DPI。
    // SAFETY: 无参数、无输出的纯查询。
    let dpi = unsafe { GetDpiForSystem() };
    if dpi > 0 {
        (dpi as f64 / 96.0).max(1.0)
    } else {
        1.0
    }
}
