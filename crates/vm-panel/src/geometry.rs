//! 面板窗口的位置记忆（**纯函数**，可单测）。
//!
//! 翻译自 `VoiceMikonCSharp.WebView/PanelGeometry.cs`。
//!
//! 格式 `"dx,dy,w,h"`：**dx/dy 是相对所在显示器工作区的逻辑偏移**（不是屏幕绝对坐标），
//! 与悬浮球的 `orb.geometry` 同一套约定。
//!
//! **为什么不用绝对坐标**：绝对坐标只在"哪一块屏、哪种缩放"都固定时才有意义。
//! 本机是两块缩放率不同的屏（主屏 175%、副屏 150%），同一个绝对坐标换块屏就跑到别处去了 ——
//! 面板每次打开都在漂，看着像"位置没保存"。
//! 存"相对那块屏工作区的偏移 + 设备名"，换屏换缩放都能还原到同一个相对位置。

/// 面板位置记忆的编解码与换算。
pub struct PanelGeometry;

impl PanelGeometry {
    /// 面板宽度（逻辑像素）。来源：voice-mikon 的 `host/panel.py` `BASE_W = 320`。
    ///
    /// 为什么固定 320：配置行的分段控件（"本地/网络""0.6B/1.7B""自动/白天/黑夜"）
    /// 加上标签，320 刚好不挤。
    pub const BASE_WIDTH: i32 = 320;

    /// 面板高度（逻辑像素）。来源：voice-mikon 的 `host/panel.py` `BASE_H = 340`。
    ///
    /// Python 那边是**下限**（内容装不下时窗口自己长高）；这里内容是固定布局，
    /// 用不着量高度，固定 340 即可。
    pub const BASE_HEIGHT: i32 = 340;

    /// 解析保存过的窗口位置。
    ///
    /// 格式 `"dx,dy,w,h"`，四个整数，dx/dy 是**相对工作区的逻辑偏移**。
    /// 解析不出来（空串 / 段数不对 / 某段不是整数）就返回 `None` ——
    /// 调用方退回默认摆位，**不崩**。
    pub fn try_parse(geometry: &str) -> Option<(i32, i32)> {
        if geometry.trim().is_empty() {
            return None;
        }

        let parts: Vec<&str> = geometry.split(',').collect();
        if parts.len() != 4 {
            return None;
        }

        let dx = parts[0].trim().parse::<i32>().ok()?;
        let dy = parts[1].trim().parse::<i32>().ok()?;

        // 宽高两段只做格式校验（写的是基准尺寸，不是当次窗口的实际尺寸）。
        parts[2].trim().parse::<i32>().ok()?;
        parts[3].trim().parse::<i32>().ok()?;

        Some((dx, dy))
    }

    /// 编码窗口位置（相对工作区的逻辑偏移）成配置里的 `"dx,dy,w,h"`。
    ///
    /// 宽高写的是**基准尺寸**，不是当次窗口的实际尺寸（位置记忆只管位置）。
    pub fn format(dx: i32, dy: i32) -> String {
        Self::format_with(dx, dy, Self::BASE_WIDTH, Self::BASE_HEIGHT)
    }

    /// 同 [`PanelGeometry::format`]，宽高可指定。
    pub fn format_with(dx: i32, dy: i32, width: i32, height: i32) -> String {
        format!("{dx},{dy},{width},{height}")
    }

    /// 物理窗口左上角 → 相对所在工作区的逻辑偏移。
    pub fn to_offset(
        left: i32,
        top: i32,
        work_area_left: i32,
        work_area_top: i32,
        scale: f64,
    ) -> (i32, i32) {
        let s = safe_scale(scale);
        (
            round_even((left - work_area_left) as f64 / s),
            round_even((top - work_area_top) as f64 / s),
        )
    }

    /// 相对工作区的逻辑偏移 → 物理窗口左上角。
    pub fn to_physical(
        dx: i32,
        dy: i32,
        work_area_left: i32,
        work_area_top: i32,
        scale: f64,
    ) -> (i32, i32) {
        let s = safe_scale(scale);
        (
            work_area_left + round_even(dx as f64 * s),
            work_area_top + round_even(dy as f64 * s),
        )
    }

    /// 把窗口左上角夹进工作区（留 `margin` 的边距）。**物理像素**。
    ///
    /// `area` 是 `(left, top, right, bottom)`。
    ///
    /// 窗口比工作区还大时（极小分辨率 + 高缩放）不能算出负的边界 ——
    /// `max` 保证左 / 上界不小于最小留白，至少不会跑到屏幕外。
    pub fn clamp_to_work_area(
        x: i32,
        y: i32,
        win_w: i32,
        win_h: i32,
        area: (i32, i32, i32, i32),
        margin: i32,
    ) -> (i32, i32) {
        let (left, top, right, bottom) = area;
        let min_x = left + margin;
        let min_y = top + margin;
        let max_x = (right - win_w - margin).max(min_x);
        let max_y = (bottom - win_h - margin).max(min_y);
        (x.clamp(min_x, max_x), y.clamp(min_y, max_y))
    }
}

/// 缩放系数兜底：拿不到（<= 0 或 NaN）时按 1:1 —— 免得算出 NaN / 除零。
fn safe_scale(scale: f64) -> f64 {
    if scale > 0.0 {
        scale
    } else {
        1.0
    }
}

/// 四舍五入到最近整数，**恰好一半时取偶数**（银行家舍入）。
///
/// 与 Python 的 `round()`、C# 的 `Math.Round(MidpointRounding.ToEven)` 逐位一致；
/// 换成"远离零"的舍入，存下来的位置会和旧版差 1 像素。
pub(crate) fn round_even(value: f64) -> i32 {
    value.round_ties_even() as i32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 编码_是逗号分隔的四个整数() {
        assert_eq!(PanelGeometry::format(120, 80), "120,80,320,340");
    }

    #[test]
    fn 解码_读出偏移() {
        assert_eq!(PanelGeometry::try_parse("120,80,320,340"), Some((120, 80)));
    }

    #[test]
    fn 往返_编完再解还是同一个位置() {
        let text = PanelGeometry::format(-37, 1543);
        assert_eq!(PanelGeometry::try_parse(&text), Some((-37, 1543)));
    }

    #[test]
    fn 解码_认不出来就返回_none() {
        // 段数不对 / 不是整数 → 退回默认摆位（不崩）。
        for geometry in [
            "",
            "   ",
            "120,80",
            "120,80,320,340,1",
            "a,b,320,340",
            "120.5,80,320,340",
        ] {
            assert_eq!(PanelGeometry::try_parse(geometry), None, "{geometry:?}");
        }
    }

    #[test]
    fn 基准尺寸固定() {
        assert_eq!(PanelGeometry::BASE_WIDTH, 320);
        assert_eq!(PanelGeometry::BASE_HEIGHT, 340);
    }

    #[test]
    fn 转偏移_减去工作区原点再除缩放() {
        // 窗口在物理 (2120, 100)，工作区从 (1920, 0) 开始，缩放 2.0
        // → 偏移 = ((2120-1920)/2, (100-0)/2) = (100, 50)
        assert_eq!(PanelGeometry::to_offset(2120, 100, 1920, 0, 2.0), (100, 50));
    }

    #[test]
    fn 转偏移_主屏工作区原点为零() {
        assert_eq!(PanelGeometry::to_offset(300, 200, 0, 0, 1.5), (200, 133));
    }

    #[test]
    fn 转物理_偏移乘缩放再加工作区原点() {
        assert_eq!(PanelGeometry::to_physical(100, 50, 1920, 0, 2.0), (2120, 100));
    }

    #[test]
    fn 转物理_与转偏移往返一致() {
        let area_left = -960;
        let area_top = 0;
        let scale = 1.5;

        let (dx, dy) = PanelGeometry::to_offset(-500, 300, area_left, area_top, scale);
        let (x, y) = PanelGeometry::to_physical(dx, dy, area_left, area_top, scale);

        assert_eq!((x, y), (-500, 300));
    }

    #[test]
    fn 转偏移_缩放为零按一比一处理() {
        // 拿不到缩放时不该算出 NaN / 崩溃。
        assert_eq!(PanelGeometry::to_offset(100, 200, 0, 0, 0.0), (100, 200));
    }

    #[test]
    fn 转物理_缩放为零按一比一处理() {
        assert_eq!(PanelGeometry::to_physical(100, 200, 0, 0, 0.0), (100, 200));
    }

    #[test]
    fn 夹进工作区_留边距且不出界() {
        // 工作区 (0, 0, 1920, 1040)，窗口 320×340，留 8
        let area = (0, 0, 1920, 1040);
        assert_eq!(PanelGeometry::clamp_to_work_area(-50, -50, 320, 340, area, 8), (8, 8));
        assert_eq!(
            PanelGeometry::clamp_to_work_area(5000, 5000, 320, 340, area, 8),
            (1920 - 320 - 8, 1040 - 340 - 8)
        );
        assert_eq!(PanelGeometry::clamp_to_work_area(100, 200, 320, 340, area, 8), (100, 200));
    }

    #[test]
    fn 夹进工作区_窗口比工作区还大时贴左上留白() {
        // 极小分辨率 + 高缩放：边界不能算成负数把窗口甩到屏幕外。
        let area = (0, 0, 200, 200);
        assert_eq!(PanelGeometry::clamp_to_work_area(500, 500, 320, 340, area, 8), (8, 8));
    }
}
