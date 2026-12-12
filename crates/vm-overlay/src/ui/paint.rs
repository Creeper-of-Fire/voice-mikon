// 派生自 henjicc/say-it（GPL-3.0，https://github.com/henjicc/say-it）
// 的 src-tauri/crates/overlay-core/src/ui/paint.rs。
// 本 crate 整体按 AGPL-3.0-or-later 发布（GPL-3.0 第 13 条允许合并为一件）。
//
// 裁掉了 `soft_rounded_shadow` / `soft_circle_shadow` / `fluid_dots` /
// `label_feathered` / `LevelBars`：
//   * 阴影：capsule.css 的硬规矩 —— 透明窗口上 box-shadow 会渲染成一条灰带，
//     层次只靠"底色 + 半透明描边"表达；
//   * 流体三点、羽化文字、固定柱波形：voice-mikon 没有对应形态（波形是 13 根滚动条，见 capsule.rs）。

//! 共用的绘制组件：卡片底、单行文字标签、计时文本。
use crate::canvas::{Canvas, FontFamily, ParagraphAlign, TextAlign, TextEngine, TextStyle};
use crate::geom::{Color, Point, Rect, Stroke};
use crate::look::Palette;

/// 卡片底：整块铺底色，再向内半个像素画一圈 1 像素描边。
///
/// 对应 CSS 的 `background: var(--deep); border: 1px solid var(--stroke)`：
/// border 画在 border-box **内侧**，所以底色要铺满整个矩形（含边框区），
/// 描边中心线落在 0.5 处、宽 1 —— 正好盖住最外那一圈像素。
/// 这是 voice-mikon 唯一的层次手段（透明窗口上不许有阴影）。
pub fn panel<C: Canvas>(canvas: &mut C, rect: Rect, radius: f32, fill: Color, stroke: Color) {
    canvas.fill_rounded_rect(rect, radius, fill);
    let inner = Rect::new(
        rect.left + 0.5,
        rect.top + 0.5,
        rect.right - 0.5,
        rect.bottom - 0.5,
    );
    canvas.stroke_rounded_rect(inner, (radius - 0.5).max(0.0), stroke, Stroke::plain(1.0));
}

/// 胶囊里的状态文字（`.bar-label`）：单行、不换行、垂直居中。
pub fn label_style(size: f32, weight: u16) -> TextStyle<'static> {
    TextStyle {
        family: FontFamily::SystemUi,
        size,
        weight,
        align: TextAlign::Leading,
        paragraph: ParagraphAlign::Center,
        wrap: false,
        line_spacing: None,
    }
}

/// 按与 `label` 完全一致的规则生成单行文字排版（超出宽度时自动二分截断并追加 `…`），
/// 供模型跨帧缓存，避免动画每帧重复排版。
pub fn layout_label<T: TextEngine>(
    engine: &T,
    text: &str,
    style: &TextStyle<'_>,
    width: f32,
    height: f32,
) -> Option<T::Layout> {
    if width <= 0.0 || height <= 0.0 {
        return None;
    }
    let mut layout = engine.layout(text, style, width, height)?;
    if !style.wrap && engine.metrics(&layout).width > width + 0.5 {
        let rect = Rect::new(0.0, 0.0, width, height);
        if let Some(fitted) = fit_single_line_ellipsis(engine, text, style, rect) {
            layout = fitted;
        }
    }
    Some(layout)
}

/// 绘制由 `layout_label` 预排版好的文字布局，并做矩形裁剪兜底。
pub fn draw_label_layout<C: Canvas>(
    canvas: &mut C,
    layout: &<C::Text as TextEngine>::Layout,
    rect: Rect,
    color: Color,
) {
    if rect.width() <= 0.0 || rect.height() <= 0.0 {
        return;
    }
    canvas.save();
    canvas.clip_rect(rect);
    canvas.draw_text(layout, Point::new(rect.left, rect.top), color, None);
    canvas.restore();
}

/// 在 rect 内画一行文字。单行不换行模式（`!style.wrap`）超出宽度时自动按字宽截断并追加 `…`，
/// 同时用 `clip_rect(rect)` 硬边界兜底，确保任何字形或高 DPI 缩放都不会溢出矩形或压盖相邻按钮。
pub fn label<C: Canvas>(
    canvas: &mut C,
    text: &str,
    style: &TextStyle<'_>,
    rect: Rect,
    color: Color,
) {
    let Some(layout) = layout_label(canvas.text(), text, style, rect.width(), rect.height()) else {
        return;
    };
    draw_label_layout(canvas, &layout, rect, color);
}

fn fit_single_line_ellipsis<T: TextEngine>(
    engine: &T,
    text: &str,
    style: &TextStyle<'_>,
    rect: Rect,
) -> Option<T::Layout> {
    let boundaries: Vec<usize> = text
        .char_indices()
        .map(|(idx, _)| idx)
        .chain(std::iter::once(text.len()))
        .collect();
    if boundaries.len() <= 1 {
        return None;
    }
    // 二分查找在 rect.width() 内可容纳的最长前缀 + "…"。
    let mut lo = 0usize;
    let mut hi = boundaries.len() - 1;
    let mut best: Option<T::Layout> = None;
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        let candidate = if mid == 0 {
            "…".to_string()
        } else {
            format!("{}…", &text[..boundaries[mid]])
        };
        if let Some(layout) = engine.layout(&candidate, style, rect.width(), rect.height()) {
            if engine.metrics(&layout).width <= rect.width() + 0.5 {
                best = Some(layout);
                lo = mid;
                continue;
            }
        }
        hi = mid - 1;
    }
    best.or_else(|| engine.layout("…", style, rect.width(), rect.height()))
}

/// 计时文本 `m:ss`（分钟不补零，秒补两位）—— 与 capsule.js 的 `formatTime` 逐字一致，
/// 也与 capsule.html 里 `.bar-timer` 的初始文本 `0:00` 一致。
/// ⚠ 别写成 `mm:ss`：胶囊只有 40px 高、宽度跟着内容走，多一位数字会让胶囊宽度跳一下。
pub fn format_elapsed(seconds: u64) -> String {
    let minutes = seconds / 60;
    let seconds = seconds % 60;
    format!("{minutes}:{seconds:02}")
}

/// 球形态的卡片底（红底 + 半透明白边），与 `panel` 同一画法。
pub fn orb_panel<C: Canvas>(canvas: &mut C, rect: Rect, radius: f32, palette: &Palette, hovering: bool) {
    let fill = if hovering { palette.orb_hover } else { palette.wave };
    panel(canvas, rect, radius, fill, palette.orb_stroke);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{Draw, RecordingCanvas};

    #[test]
    fn elapsed_keeps_minutes_unpadded_and_seconds_padded() {
        assert_eq!(format_elapsed(0), "0:00");
        assert_eq!(format_elapsed(9), "0:09");
        assert_eq!(format_elapsed(59), "0:59");
        assert_eq!(format_elapsed(60), "1:00");
        assert_eq!(format_elapsed(59 * 60 + 59), "59:59");
        assert_eq!(format_elapsed(3600), "60:00");
    }

    #[test]
    fn single_line_label_truncates_with_ellipsis_and_clips_to_rect() {
        let mut canvas = RecordingCanvas::new(96);
        let style = label_style(12.5, 400);
        // FakeText 按 0.6 × 12.5 = 7.5 DIP/字计，60 DIP 最多放 8 个字符（含 "…"）。
        let rect = Rect::new(32.0, 0.0, 92.0, 38.0);
        label(
            &mut canvas,
            "Rust，它相对来说最大的优势是什么",
            &style,
            rect,
            Color::new(0.0, 0.0, 0.0, 1.0),
        );
        assert!(canvas.calls.contains(&Draw::Clip(rect)));
        let drawn = canvas
            .calls
            .iter()
            .find_map(|call| match call {
                Draw::Text(text, _, _, _) => Some(text.as_str()),
                _ => None,
            })
            .expect("label should draw text");
        assert!(drawn.ends_with('…'), "expected ellipsis truncation, got: {drawn:?}");
        assert!(drawn.chars().count() <= 8, "truncated text exceeded rect width: {drawn:?}");
    }

    #[test]
    fn panel_fills_the_border_box_then_strokes_half_a_pixel_inside() {
        let mut canvas = RecordingCanvas::new(96);
        let rect = Rect::new(10.0, 20.0, 110.0, 60.0);
        let fill = Color::new(0.1, 0.1, 0.1, 1.0);
        let stroke = Color::new(1.0, 1.0, 1.0, 0.2);
        panel(&mut canvas, rect, 14.0, fill, stroke);
        assert_eq!(
            canvas.calls,
            vec![
                Draw::FillRounded(rect, 14.0, fill),
                Draw::StrokeRounded(
                    Rect::new(10.5, 20.5, 109.5, 59.5),
                    13.5,
                    stroke,
                    Stroke::plain(1.0)
                ),
            ]
        );
    }
}
