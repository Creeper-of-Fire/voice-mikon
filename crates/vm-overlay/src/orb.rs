//! 常驻悬浮球的**形态数据**与**摆位计算**（纯计算，零窗口 API）。
//!
//! ⚠ 球不是独立窗口、也不是独立元素：它就是胶囊收窄到 40px 的正圆
//! （capsule.css「常驻悬浮球」一节）。所以这里只有"球长什么样、球在屏幕哪儿"，
//! 球的展开/收回动画在 [`crate::capsule`] 里 —— 那里是唯一持有窗口几何的模型。
//!
//! 尺寸与位置常量来自 capsule.css 与 `Placement.cs`（后者又是逐条翻译自
//! voice-mikon 的 placement.py）。摆位函数与 C# 版**逐位一致**，包括银行家舍入：
//! 位置记忆 `"dx,dy"` 要能被旧的 config.json 直接用，舍入规则差一位球就偏一个像素。

use crate::canvas::SvgIcon;
use crate::geom::{PxRect, Point, Shape, Transform};

/// 球的直径（逻辑像素）。来源：placement.py 的 `ORB_SIZE = 40`。
///
/// ⚠ 必须等于胶囊的高度（capsule.css 的 `.recording-pill { height: 40px }`）：
/// 球就是这颗胶囊收窄成的正圆，两者尺寸不一致时，展开那一瞬间球的上下会被切掉一条。
pub const ORB_SIZE: f32 = 40.0;

/// 球的下边到窗口下边（逻辑像素）。来源：placement.py 的 `ORB_INSET_Y = 10`
/// （= CSS `.stack` 的 padding-bottom 10px）。
pub const ORB_INSET_Y: f32 = 10.0;

/// 球与工作区边缘的最小留白（逻辑像素）。来源：placement.py 的 `ORB_MARGIN = 16`。
pub const ORB_MARGIN: i32 = 16;

/// 窗口与工作区边缘的最小留白（逻辑像素）。来源：placement.py 的 `EDGE_MARGIN = 8`。
pub const EDGE_MARGIN: i32 = 8;

/// 窗口宽（逻辑像素）。来源：capsule.py 的 `WIN_W = 512`。
pub const WINDOW_W: f32 = 512.0;

/// 窗口高（逻辑像素）。来源：capsule.py 的 `WIN_H = 260`。
pub const WINDOW_H: f32 = 260.0;

/// 球里的图标边长（逻辑像素）。来源：capsule.html 的 `<svg width="20" height="20">`。
pub const ICON_SIZE: f32 = 20.0;

/// 图标路径的视框边长（lucide 的 24×24）。
pub const ICON_VIEWBOX: f32 = 24.0;

/// 图标线宽（视框坐标）。来源：capsule.html 的 `stroke-width="2"`。
pub const ICON_STROKE: f32 = 2.0;

/// 点击与拖动的分界：按下后位移超过这么多**逻辑**像素才算拖动。
/// 来源：capsule.js 的 `ORB_DRAG_THRESHOLD = 5`。
/// 太小：想点击却被当成拖动；太大：想拖动却触发了录音。
pub const ORB_DRAG_THRESHOLD: f64 = 5.0;

/// 球里麦克风图标的呼吸周期（秒）。来源：capsule.css 的 `orb-breathe 2.8s`。
pub const BREATHE_PERIOD_S: f32 = 2.8;
/// 呼吸的透明度下限。来源：`orb-breathe` 的 `0%, 100% { opacity: .72 }`。
pub const BREATHE_MIN_ALPHA: f32 = 0.72;

/// 加载圈 / 状态图标的旋转周期（秒）。来源：capsule.css 的 `bar-spin 1.1s linear infinite`。
pub const SPIN_PERIOD_S: f32 = 1.1;

/// 展开时球图标让位给胶囊控件的淡出时长（秒）。来源：`.bar-orb { transition: opacity .07s }`。
/// 快一点：胶囊拉开的头几十毫秒里它还杵在正中间，会跟左边的取消钮挤在一起。
pub const ICON_EXIT_S: f32 = 0.07;
/// 收起时球图标**晚一点**出现的延迟（秒）。来源：`body.orb-mode.orb-idle .bar-orb { transition-delay: .76s }`。
/// 胶囊要先收得差不多了、底色也要先褪回红（麦克风是深色图标，红底上才看得清）。
pub const ICON_ENTER_DELAY_S: f32 = 0.76;

/// 麦克风图标（capsule.html 的 `.orb-mic`，三段 path + 一条 line 合并成一条 d）。
/// line 元素 SVG path 里没有，`<line x1=12 x2=12 y1=19 y2=22>` 等价于 `M12 19V22`。
pub const MIC_ICON: SvgIcon = SvgIcon {
    key: "orb-mic",
    d: "M12 2a3 3 0 0 0-3 3v7a3 3 0 0 0 6 0V5a3 3 0 0 0-3-3zM19 10v2a7 7 0 0 1-14 0v-2M12 19V22",
};

/// 模型加载圈（capsule.html 的 `.orb-loader` / `.icon-loader`，同一段 path）。
pub const LOADER_ICON: SvgIcon = SvgIcon {
    key: "orb-loader",
    d: "M21 12a9 9 0 1 1-6.219-8.56",
};

/// 球形态只有两种相位。展开成胶囊之后的一切状态都归 [`crate::capsule`]。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OrbPhase {
    /// 待机：麦克风图标极轻地呼吸。
    Idle,
    /// 模型加载中：麦克风退场，loader 顶上并旋转 —— "这个球暂时不能用"一眼可读。
    Loading,
}

/// 球在窗口里的圆（DIP，布局坐标）。窗口底边居中 = 球和胶囊共用一条中心线，
/// 展开时不用挪位置。
pub fn orb_center() -> Point {
    Point::new(WINDOW_W / 2.0, WINDOW_H - ORB_INSET_Y - ORB_SIZE / 2.0)
}

/// 球的命中形状：按**像素 alpha** 命中，圆形可点区域自然成立。
///
/// ⚠ 不是 `SetWindowRgn`：原生渲染的窗口整窗都是自己的，圆形靠 alpha 命中测试得到，
/// 不需要再裁窗口形状（裁形还会把描边两端切掉 —— C# 版踩过这个坑）。
pub fn orb_shape() -> Shape {
    Shape::Circle {
        center: orb_center(),
        radius: ORB_SIZE / 2.0,
    }
}

/// 图标在球里的变换：20×20 的图标居中于球心，线宽随之缩放。
pub fn icon_transform() -> Transform {
    let scale = ICON_SIZE / ICON_VIEWBOX;
    let offset = (ORB_SIZE - ICON_SIZE) / 2.0;
    Transform {
        scale,
        dx: orb_center().x - ORB_SIZE / 2.0 + offset,
        dy: orb_center().y - ORB_SIZE / 2.0 + offset,
    }
}

/// 呼吸中的麦克风图标透明度（0.72 ↔ 1.0，ease-in-out，周期 2.8s）。
/// 只动 opacity —— 透明窗口上不许有阴影，也就没有"呼吸"之外的表现手段。
pub fn breathe_alpha(elapsed_s: f32) -> f32 {
    let phase = (elapsed_s.rem_euclid(BREATHE_PERIOD_S) / BREATHE_PERIOD_S * std::f32::consts::TAU)
        .cos();
    // cos(0)=1（起点 .72），cos(π)=-1（中点 1.0）—— 与 CSS 的 0%/50%/100% 关键帧同向。
    let t = (1.0 - phase) / 2.0;
    BREATHE_MIN_ALPHA + (1.0 - BREATHE_MIN_ALPHA) * t
}

/// 加载圈的旋转角（度）。`bar-spin` 是 linear infinite，从 0 到 360。
pub fn spin_angle(elapsed_s: f32) -> f32 {
    (elapsed_s.rem_euclid(SPIN_PERIOD_S) / SPIN_PERIOD_S * 360.0) % 360.0
}

// ---------------------------------------------------------------- 摆位
//
// 坐标约定（与 C# / Python 版一致）：对外全是**物理像素**；位置记忆存的是**逻辑**偏移。
// ⚠ win_w / win_h 必须与 scale 属于同一块屏：传进来的尺寸得是"窗口逻辑尺寸 × scale"，
// 而不是窗口此刻的物理尺寸 —— 混用会让球落不到记住的位置上。

/// C# 的 `Math.Round(double, MidpointRounding.ToEven)`（= Python 的 `round()`）。
/// Rust 的 `f64::round` 是"远离零"，与它逐位不同 —— 位置记忆必须用这个。
fn round_to_even(value: f64) -> i64 {
    let floor = value.floor();
    let diff = value - floor;
    if (diff - 0.5).abs() < f64::EPSILON {
        let floor_i = floor as i64;
        if floor_i % 2 == 0 {
            floor_i
        } else {
            floor_i + 1
        }
    } else {
        value.round() as i64
    }
}

fn scale_or_one(scale: f64) -> f64 {
    if scale > 0.0 {
        scale
    } else {
        1.0
    }
}

/// 把窗口左上角夹进工作区（留 `margin` 的边距）。
/// 窗口比工作区还大时（极小分辨率 + 高缩放）不能算出负的边界 —— `max` 保证
/// 左/上界不小于最小留白，至少不会跑到屏幕外。
pub fn clamp_to_work_area(
    x: i32,
    y: i32,
    win_w: i32,
    win_h: i32,
    work: PxRect,
    margin: i32,
) -> (i32, i32) {
    let min_x = work.x + margin;
    let min_y = work.y + margin;
    let max_x = (work.right() - win_w - margin).max(min_x);
    let max_y = (work.bottom() - win_h - margin).max(min_y);
    (x.clamp(min_x, max_x), y.clamp(min_y, max_y))
}

/// 把窗口左上角的物理坐标存成"相对工作区的逻辑偏移" `"dx,dy"`。
///
/// 存逻辑偏移而不是绝对坐标：换一台缩放率不同的显示器时，球相对工作区的位置不变；
/// 存相对工作区而不是绝对屏幕坐标：多屏场景下副屏的绝对坐标含该屏物理原点，换机器就全错。
pub fn encode_offset(x_phys: i32, y_phys: i32, work: PxRect, scale: f64) -> String {
    let divisor = scale_or_one(scale);
    let dx = round_to_even(f64::from(x_phys - work.x) / divisor);
    let dy = round_to_even(f64::from(y_phys - work.y) / divisor);
    format!("{dx},{dy}")
}

/// 解析 `"dx,dy"`；解析不了返回 None（调用方走兜底）。
pub fn decode_offset(geometry: &str) -> Option<(i32, i32)> {
    if geometry.is_empty() {
        return None;
    }
    let mut parts = geometry.split(',');
    let dx = parts.next()?.trim().parse::<i32>().ok()?;
    let dy = parts.next()?.trim().parse::<i32>().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((dx, dy))
}

/// 球在窗口里底边居中 → 球左边到窗口左边的偏移（逻辑像素）。
pub fn orb_inset_x(client_w: i32, orb_size: i32) -> i32 {
    ((client_w - orb_size) / 2).max(0)
}

/// 窗口左上角（物理像素）→ 球的左上角（物理像素）。
pub fn orb_screen_position(win_x: i32, win_y: i32, win_w: i32, win_h: i32, scale: f64) -> (i32, i32) {
    let client_w = round_to_even(f64::from(win_w) / scale_or_one(scale)) as i32;
    let x = win_x + round_to_even(f64::from(orb_inset_x(client_w, ORB_SIZE as i32)) * scale) as i32;
    let y = win_y + win_h
        - round_to_even((ORB_INSET_Y + ORB_SIZE) as f64 * scale_or_one(scale)) as i32;
    (x, y)
}

/// 把球夹回"允许待着"的范围内（物理像素）。
///
/// 纵向比横向严：球拖得太靠上，展开后的胶囊（文字条 + 胶囊）会出屏，
/// 所以球的上边至少要留出"预留高度 − (下边距 + 球高)"的高度。
/// `reserve_height` 为 None 时按 `win_h` 推（窗口固定 260 时就是这个）。
pub fn clamp_orb_position(
    orb_x: i32,
    orb_y: i32,
    win_h: i32,
    scale: f64,
    work: PxRect,
    reserve_height: Option<i32>,
) -> (i32, i32) {
    let scale = scale_or_one(scale);
    let size_phys = round_to_even(ORB_SIZE as f64 * scale) as i32;
    let edge = round_to_even(f64::from(ORB_MARGIN) * scale) as i32;
    let head = ((reserve_height.unwrap_or(win_h))
        - round_to_even((ORB_INSET_Y + ORB_SIZE) as f64 * scale) as i32)
        .max(0);

    let min_x = work.x + edge;
    let max_x = (work.right() - edge - size_phys).max(min_x);
    let min_y = work.y + head;
    let max_y = (work.bottom() - edge - size_phys).max(min_y);
    (orb_x.clamp(min_x, max_x), orb_y.clamp(min_y, max_y))
}

/// 球的位置（物理像素）→ 窗口左上角（物理像素）。
/// 球的位置先夹回允许的范围，再反推窗口该摆哪 —— 拖到屏幕边上也不会把窗口甩到屏幕外。
#[allow(clippy::too_many_arguments)]
pub fn orb_window_position(
    orb_x: i32,
    orb_y: i32,
    win_w: i32,
    win_h: i32,
    scale: f64,
    work: PxRect,
    reserve_height: Option<i32>,
) -> (i32, i32) {
    let (ox, oy) = clamp_orb_position(orb_x, orb_y, win_h, scale, work, reserve_height);
    let scale = scale_or_one(scale);
    let client_w = round_to_even(f64::from(win_w) / scale) as i32;
    let x = ox - round_to_even(f64::from(orb_inset_x(client_w, ORB_SIZE as i32)) * scale) as i32;
    let y = oy + round_to_even((ORB_INSET_Y + ORB_SIZE) as f64 * scale) as i32 - win_h;
    (x, y)
}

/// 默认摆在工作区**右下角**（物理像素）。右下角是这类悬浮球的惯例位置：
/// 不挡中间的编辑区，也不挡任务栏。
pub fn default_orb_position(work: PxRect, scale: f64) -> (i32, i32) {
    let scale = scale_or_one(scale);
    let edge = round_to_even(f64::from(ORB_MARGIN) * scale) as i32;
    let size_phys = round_to_even(ORB_SIZE as f64 * scale) as i32;
    (work.right() - edge - size_phys, work.bottom() - edge - size_phys)
}

/// 记忆的偏移 → 窗口左上角（物理像素）；记忆无效时返回 None。
/// 存的是**球**的偏移（不是窗口的）：球是用户真正盯着的那一小块。
pub fn orb_position_from_geometry(
    geometry: &str,
    work: PxRect,
    scale: f64,
    win_w: i32,
    win_h: i32,
    reserve_height: Option<i32>,
) -> Option<(i32, i32)> {
    let (dx, dy) = decode_offset(geometry)?;
    let scale = scale_or_one(scale);
    let orb_x = work.x + round_to_even(f64::from(dx) * scale) as i32;
    let orb_y = work.y + round_to_even(f64::from(dy) * scale) as i32;
    Some(orb_window_position(
        orb_x,
        orb_y,
        win_w,
        win_h,
        scale,
        work,
        reserve_height,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geom::Rect;

    const WORK: PxRect = PxRect::new(0, 0, 1920, 1040);

    #[test]
    fn orb_sits_at_the_bottom_center_of_the_window() {
        // 512×260 的窗口，底边留 10px，球 40px：球心在 (256, 230)。
        assert_eq!(orb_center(), Point::new(256.0, 230.0));
        assert_eq!(
            orb_shape(),
            Shape::Circle {
                center: Point::new(256.0, 230.0),
                radius: 20.0
            }
        );
        // 圆形的命中区：球心命中，角上的透明像素不命中（按 alpha 命中，不是裁窗口）。
        assert!(orb_shape().contains(Point::new(256.0, 230.0)));
        assert!(orb_shape().contains(Point::new(256.0, 210.5)));
        assert!(!orb_shape().contains(Point::new(238.0, 212.0)));
        // 图标 20×20 居中：左上角落在 (246, 220)，缩放 20/24。
        let transform = icon_transform();
        assert!((transform.scale - 20.0 / 24.0).abs() < 1e-6);
        assert!((transform.dx - 246.0).abs() < 1e-6);
        assert!((transform.dy - 220.0).abs() < 1e-6);
        assert!(Rect::new(246.0, 220.0, 266.0, 240.0).contains(Point::new(256.0, 230.0)));
    }

    #[test]
    fn breathing_and_spinning_follow_the_css_keyframes() {
        // 起点 .72，中点 1.0，终点回到 .72。
        assert!((breathe_alpha(0.0) - 0.72).abs() < 1e-5);
        assert!((breathe_alpha(BREATHE_PERIOD_S / 2.0) - 1.0).abs() < 1e-5);
        assert!((breathe_alpha(BREATHE_PERIOD_S) - 0.72).abs() < 1e-5);
        // 1.1s 转一圈。
        assert_eq!(spin_angle(0.0), 0.0);
        assert!((spin_angle(SPIN_PERIOD_S / 4.0) - 90.0).abs() < 1e-4);
        assert!((spin_angle(SPIN_PERIOD_S) - 0.0).abs() < 1e-4);
    }

    #[test]
    fn offset_round_trip_uses_banker_rounding() {
        // 2.5 → 2、3.5 → 4（银行家舍入），Rust 的 round() 会给 3 和 4。
        assert_eq!(encode_offset(2, 3, PxRect::new(0, 0, 100, 100), 2.0), "1,2");
        assert_eq!(encode_offset(5, 7, PxRect::new(0, 0, 100, 100), 2.0), "2,4");
        assert_eq!(encode_offset(12, 34, PxRect::new(10, 20, 100, 100), 1.0), "2,14");
        assert_eq!(decode_offset("12,34"), Some((12, 34)));
        assert_eq!(decode_offset(" 12 , 34 "), Some((12, 34)));
        for bad in ["", "12", "12,34,56", "a,b", "12,"] {
            assert_eq!(decode_offset(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn orb_and_window_positions_are_inverse_at_scale_one() {
        let (orb_x, orb_y) = default_orb_position(WORK, 1.0);
        assert_eq!((orb_x, orb_y), (1920 - 16 - 40, 1040 - 16 - 40));
        let (win_x, win_y) = orb_window_position(orb_x, orb_y, 512, 260, 1.0, WORK, None);
        assert_eq!(orb_screen_position(win_x, win_y, 512, 260, 1.0), (orb_x, orb_y));
        // 球夹在工作区内：纵向要给上方展开的胶囊留出 260 − 50 = 210 的高度。
        let (clamped_x, clamped_y) = clamp_orb_position(0, 0, 260, 1.0, WORK, None);
        assert_eq!((clamped_x, clamped_y), (16, 210));
    }

    #[test]
    fn remembered_geometry_lands_the_orb_on_the_same_relative_spot() {
        let (win_x, win_y) =
            orb_position_from_geometry("100,300", WORK, 1.0, 512, 260, None).expect("有效记忆");
        assert_eq!(orb_screen_position(win_x, win_y, 512, 260, 1.0), (100, 300));
        // 换到 2 倍缩放的屏：球相对工作区的逻辑位置不变。
        let hidpi = PxRect::new(0, 0, 3840, 2080);
        let (win_x, win_y) =
            orb_position_from_geometry("100,300", hidpi, 2.0, 1024, 520, None).expect("有效记忆");
        assert_eq!(orb_screen_position(win_x, win_y, 1024, 520, 2.0), (200, 600));
        assert_eq!(orb_position_from_geometry("乱码", WORK, 1.0, 512, 260, None), None);
    }

    #[test]
    fn window_is_clamped_into_the_work_area_even_when_larger_than_it() {
        let tiny = PxRect::new(0, 0, 300, 200);
        assert_eq!(clamp_to_work_area(-50, -50, 512, 260, tiny, EDGE_MARGIN), (8, 8));
        assert_eq!(clamp_to_work_area(9999, 9999, 512, 260, WORK, EDGE_MARGIN), (1400, 772));
    }
}
