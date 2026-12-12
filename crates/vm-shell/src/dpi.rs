//! 进程 DPI 感知与按显示器的 DPI 查询。
//!
//! 翻译自 `VoiceMikonCSharp.Core/Interop/Dpi.cs`。
//!
//! ⚠ **`set_dpi_awareness()` 必须在创建任何窗口之前调用**（装配链第 1 步）。
//! 窗口建好之后再改感知模式，Windows 不会追溯已经建出来的窗口 ——
//! 结果就是"进程声明了 per-monitor-v2，窗口却按系统 DPI 布局"，
//! 尺寸和字体全是错的（`Dpi.cs` 的注释里记着这个后果：窗口实际尺寸会是设定值的 1.75 倍，布局互相重叠）。

use std::sync::atomic::{AtomicBool, Ordering};

use windows::Win32::Graphics::Gdi::HMONITOR;
use windows::Win32::UI::HiDpi::{
    GetDpiForMonitor, GetDpiForSystem, GetSystemMetricsForDpi, SetProcessDpiAwareness,
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, MDT_EFFECTIVE_DPI,
    PROCESS_PER_MONITOR_DPI_AWARE,
};
use windows::Win32::UI::WindowsAndMessaging::{SetProcessDPIAware, SYSTEM_METRICS_INDEX};

/// 96 DPI = 100% 缩放（Windows 的基准值，所有缩放率都按它换算）。
pub const BASE_DPI: u32 = 96;

/// 进程实际生效的 DPI 感知模式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DpiAwareness {
    /// 之前已经声明过（幂等返回）。
    Already,
    /// Win10 1703+ 的 Per-Monitor V2 —— 目标模式。
    PerMonitorV2,
    /// Win8.1+ 的 Per-Monitor（退而求其次）。
    PerMonitor,
    /// Vista+ 的 System aware（再退）。
    System,
    /// 一个都没设上（系统太老，或者进程已经被清单 / 启动器声明过了）。
    None,
}

/// 感知模式只对进程生效一次，改不了也补不上 —— 所以用原子标志把"已声明"钉住。
static AWARENESS_DECLARED: AtomicBool = AtomicBool::new(false);

/// 声明进程 DPI 感知（目标：per-monitor-v2）。**幂等**，返回实际生效的模式。
///
/// 必须在任何窗口创建之前调用。退化顺序照 C# 版：
/// `SetProcessDpiAwarenessContext`（Win10 1703+）→ `SetProcessDpiAwareness`（Win8.1+）
/// → `SetProcessDPIAware`（Vista+）。
pub fn set_dpi_awareness() -> DpiAwareness {
    if AWARENESS_DECLARED.load(Ordering::SeqCst) {
        return DpiAwareness::Already;
    }

    // SAFETY: 三个 API 都没有指针参数；老系统上入口不存在时返回错误而不是崩，
    // 所以这里可以放心往下退化。
    unsafe {
        if SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2).is_ok() {
            AWARENESS_DECLARED.store(true, Ordering::SeqCst);
            return DpiAwareness::PerMonitorV2;
        }

        if SetProcessDpiAwareness(PROCESS_PER_MONITOR_DPI_AWARE).is_ok() {
            AWARENESS_DECLARED.store(true, Ordering::SeqCst);
            return DpiAwareness::PerMonitor;
        }

        if SetProcessDPIAware().as_bool() {
            AWARENESS_DECLARED.store(true, Ordering::SeqCst);
            return DpiAwareness::System;
        }
    }

    DpiAwareness::None
}

/// 某块显示器的**有效 DPI**（含系统缩放与用户的缩放调整）。
///
/// ⚠ **不用 `GetDeviceCaps(LOGPIXELSX)`**：那是"调用线程的 DPI 上下文"，
/// 进程声明 Per-Monitor V2 之后不同线程拿到的结果不一样（实测：主线程 96、探测线程 168），
/// 位置会算飞。`GetDpiForMonitor` 给的是显示器本身的有效缩放，与线程无关。
///
/// 取不到就退回系统 DPI，再取不到退回 96（= 100%）。
pub fn dpi_for_monitor(hmonitor: HMONITOR) -> u32 {
    let mut dpi_x = 0u32;
    let mut dpi_y = 0u32;

    // SAFETY: 两个 out 指针指向栈上的 u32，GetDpiForMonitor 只往这两个地址写。
    let ok = unsafe { GetDpiForMonitor(hmonitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) }.is_ok();
    if ok && dpi_x > 0 {
        return dpi_x;
    }

    // SAFETY: 无参数、无指针。
    let system = unsafe { GetDpiForSystem() };
    if system > 0 {
        system
    } else {
        BASE_DPI
    }
}

/// 某个 DPI 下的系统度量值（Win10 1607+）。
///
/// ⚠ **不能用 `GetSystemMetrics` 代替**：后者在 DPI aware 进程里返回的是**系统 DPI**
/// （主显示器）的值；托盘图标实际画在**任务栏所在显示器**上，
/// 多屏且各屏 DPI 不同时两边不一样（用户机器就是 1.75 / 1.50 混搭）。
pub fn system_metrics_for_dpi(index: SYSTEM_METRICS_INDEX, dpi: u32) -> i32 {
    // SAFETY: 纯数值入参，无指针。
    unsafe { GetSystemMetricsForDpi(index, dpi) }
}
