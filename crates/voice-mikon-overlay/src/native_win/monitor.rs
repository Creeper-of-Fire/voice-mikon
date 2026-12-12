//! 多屏：显示器枚举、设备名与 per-monitor DPI。
//!
//! 数据层的 crate::orb 已经管好了「位置怎么记、怎么换算」（相对工作区的逻辑偏移，
//! 银行家舍入，与 C# / Python 版逐位一致）。宿主层只补数据层够不着的两件事：
//! 设备名（\\.\DISPLAY1 这类，跨会话稳定）与每块屏自己的有效 DPI。
//! 位置记忆要把设备名和 crate::orb::encode_offset 的结果一起存，换缩放率或换分辨率后
//! 球才落回原来的相对位置。
//!
//! 这里不做任何持久化，也不重复数据层的位置换算 —— 两套舍入规则并存迟早会让球偏一个像素。

use crate::geom::PxRect;
use windows::core::BOOL;
use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, MonitorFromPoint, MonitorFromWindow, HDC, HMONITOR,
    MONITORINFO, MONITORINFOEXW, MONITOR_DEFAULTTONEAREST,
};

/// `MONITORINFOF_PRIMARY`（winuser.h）：`MONITORINFO::dwFlags` 里标主屏的那一位。
/// 本 crate 用的这一版 windows crate 没有导出它，按头文件的定义原样写出来。
const MONITORINFOF_PRIMARY: u32 = 1;
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};

/// 一块显示器的几何与缩放；全部为虚拟桌面物理像素。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MonitorInfo {
    /// 设备名（MONITORINFOEXW::szDevice），如 \\.\DISPLAY1；位置记忆的键。
    pub device: String,
    /// 整屏矩形。
    pub monitor: PxRect,
    /// 工作区（扣掉任务栏等）。
    pub work: PxRect,
    /// 该屏的有效 DPI（96 = 100%）。
    pub dpi: u32,
    /// 系统标的主显示器（`MONITORINFOF_PRIMARY`）。
    pub is_primary: bool,
}

impl MonitorInfo {
    /// 缩放率（DPI / 96）；DPI 为 0（系统未报告）时按 100% 算。
    pub fn scale(&self) -> f32 {
        if self.dpi == 0 {
            1.0
        } else {
            self.dpi as f32 / 96.0
        }
    }
}

fn px_rect(rect: RECT) -> PxRect {
    PxRect::new(rect.left, rect.top, rect.right - rect.left, rect.bottom - rect.top)
}

/// 读取一块显示器的设备名、几何与有效 DPI。
fn info_for(monitor: HMONITOR) -> Option<MonitorInfo> {
    let mut info = MONITORINFOEXW {
        monitorInfo: MONITORINFO {
            // cbSize 必须填 EX 结构的大小，Win32 靠它判断要写多少字段。
            cbSize: std::mem::size_of::<MONITORINFOEXW>() as u32,
            ..Default::default()
        },
        szDevice: [0; 32],
    };
    // SAFETY: MONITORINFOEXW 以完整的 MONITORINFO 开头，Win32 按 cbSize 写入整块结构；
    // 把 EX 结构的地址当作 MONITORINFO 传入是文档允许的用法，设备名落在 szDevice 里。
    let ok = unsafe {
        GetMonitorInfoW(monitor, &mut info as *mut MONITORINFOEXW as *mut MONITORINFO)
    }
    .as_bool();
    if !ok {
        return None;
    }
    let end = info
        .szDevice
        .iter()
        .position(|unit| *unit == 0)
        .unwrap_or(info.szDevice.len());
    let device = String::from_utf16_lossy(&info.szDevice[..end]);
    let mut dpi_x = 0u32;
    let mut dpi_y = 0u32;
    // SAFETY: 两个出参指向栈上的 u32，Win32 只写这两个值；失败时保持 0，按 100% 处理。
    let _ = unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) };
    Some(MonitorInfo {
        device,
        monitor: px_rect(info.monitorInfo.rcMonitor),
        work: px_rect(info.monitorInfo.rcWork),
        dpi: dpi_x,
        is_primary: info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY != 0,
    })
}

/// 点所在的显示器；点不在任何屏上时取最近的一块。
pub fn monitor_at(x: i32, y: i32) -> Option<MonitorInfo> {
    // SAFETY: MonitorFromPoint 只读坐标，返回的 HMONITOR 由系统持有，不需要释放。
    let monitor = unsafe { MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST) };
    info_for(monitor)
}

/// 窗口所在（面积最大）的显示器。
pub fn monitor_for_window(hwnd: HWND) -> Option<MonitorInfo> {
    // SAFETY: 同上；hwnd 为空时 Win32 退回主屏。
    let monitor = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
    info_for(monitor)
}

/// 全部显示器；枚举回调只在调用线程、调用期间有效。
pub fn monitors() -> Vec<MonitorInfo> {
    unsafe extern "system" fn collect(
        monitor: HMONITOR,
        _dc: HDC,
        _rect: *mut RECT,
        data: LPARAM,
    ) -> BOOL {
        // SAFETY: data 是 monitors() 传进来的 Vec 裸指针，回调只在 EnumDisplayMonitors
        // 的调用期间执行，枚举结束前该 Vec 不会被移动或释放。
        let out = &mut *(data.0 as *mut Vec<MonitorInfo>);
        if let Some(info) = info_for(monitor) {
            out.push(info);
        }
        // 返回 TRUE 继续枚举。
        BOOL(1)
    }
    let mut out: Vec<MonitorInfo> = Vec::new();
    // SAFETY: 回调签名与 MONITORENUMPROC 一致；data 指向的 Vec 在整个调用期间有效。
    let _ = unsafe {
        EnumDisplayMonitors(
            None,
            None,
            Some(collect),
            LPARAM(&mut out as *mut Vec<MonitorInfo> as isize),
        )
    };
    out
}

/// 主显示器：Windows 用 `MONITORINFOF_PRIMARY` 标出来的那块屏。
///
/// 不是「虚拟桌面原点 (0, 0) 所在的那块」—— 主屏可以被用户摆到任意位置，那时 (0, 0)
/// 启发式会选错屏。枚举不到带标志的屏时才退回 (0, 0) 启发式，再不行给第一块
/// （与 C# 的 `Monitors.PrimaryMonitor` 同一套兜底顺序）。
pub fn primary() -> Option<MonitorInfo> {
    let all = monitors();
    all.iter()
        .find(|info| info.is_primary)
        .cloned()
        .or_else(|| {
            all.iter()
                .find(|info| info.monitor.x == 0 && info.monitor.y == 0)
                .cloned()
        })
        .or_else(|| all.first().cloned())
}

/// 按设备名找显示器；设备已拔掉或改名时为 None（调用方回退默认位置）。
pub fn monitor_by_device(device: &str) -> Option<MonitorInfo> {
    monitors().into_iter().find(|info| info.device == device)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_monitor_reports_a_stable_device_name_and_its_own_dpi() {
        let all = monitors();
        assert!(!all.is_empty(), "至少应枚举到一块显示器");
        for info in &all {
            assert!(!info.device.is_empty(), "设备名不能为空");
            assert_eq!(monitor_by_device(&info.device).as_ref(), Some(info));
            assert!(info.monitor.width > 0 && info.monitor.height > 0);
            // 工作区不会超出整屏。
            assert!(info.work.x >= info.monitor.x);
            assert!(info.work.y >= info.monitor.y);
            assert!(info.work.right() <= info.monitor.right());
            assert!(info.work.bottom() <= info.monitor.bottom());
            // scale 与 dpi 同源：DPI 为 0 时按 100%。
            let expected = if info.dpi == 0 { 1.0 } else { info.dpi as f32 / 96.0 };
            assert!((info.scale() - expected).abs() < f32::EPSILON);
        }
    }

    #[test]
    fn the_primary_monitor_is_the_one_the_system_flags() {
        let all = monitors();
        let primary = primary().expect("至少应有一块主屏");
        assert!(all.contains(&primary), "主屏必须是枚举结果里的一块");
        // 系统带标志的那块屏就是主屏（枚举不到带标志的屏时才走兜底）。
        if let Some(flagged) = all.iter().find(|info| info.is_primary) {
            assert_eq!(&primary, flagged);
        }
        assert_eq!(monitor_by_device(&primary.device).as_ref(), Some(&primary));
    }

    #[test]
    fn unknown_device_name_does_not_resolve() {
        assert!(monitor_by_device("\\\\.\\DISPLAY_NOT_THERE").is_none());
    }

    #[test]
    fn point_lookup_agrees_with_enumeration() {
        for info in monitors() {
            let found = monitor_at(info.work.x + 8, info.work.y + 8).expect("工作区内的点应命中一块屏");
            assert_eq!(found.device, info.device);
        }
    }
}
