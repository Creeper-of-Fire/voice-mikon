// 派生自 henjicc/say-it（GPL-3.0，https://github.com/henjicc/say-it）
// 的 src-tauri/crates/overlay-core/src/canvas.rs。
// 本 crate 整体按 AGPL-3.0-or-later 发布（GPL-3.0 第 13 条允许合并为一件）。

use crate::geom::{Color, Point, Rect, Stroke, Transform};
use crate::svg::SvgSeg;

/// 编译期常量 SVG 图标；后端按 (key, 填充/描边) 缓存平台路径。
#[derive(Clone, Copy, Debug)]
pub struct SvgIcon {
    pub key: &'static str,
    pub d: &'static str,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FontFamily<'a> {
    /// 系统界面字体。Windows："Microsoft YaHei UI"；macOS：CTFontCreateUIFontForLanguage(System, "zh-Hans")。
    SystemUi,
    /// 用户配置的族名。找不到时由 DirectWrite 回退。
    Named(&'a str),
    /// 等宽字体（代码）。Windows："Consolas"；macOS：Menlo。中文由系统字体回退补齐。
    Monospace,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TextAlign {
    Leading,
    Center,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ParagraphAlign {
    Near,
    Center,
}

/// 排版所用字体的垂直度量（DIP）。
///
/// CSS 的 `line-height` 不是"把行高设成某个值"就完事：基线落在行框的哪里由 half-leading
/// 规则定（CSS2.1 §10.8.1）—— `half-leading = (line-height − (ascent + descent)) / 2`，
/// 基线距行框顶 = `half-leading + ascent`。两个值都来自**字体本身的度量**，
/// 所以定行距之前必须先问字体要这两个数。
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct FontMetrics {
    /// 基线以上的高度。
    pub ascent: f32,
    /// 基线以下的高度。
    pub descent: f32,
}

/// 等同 DWRITE_LINE_SPACING_METHOD_UNIFORM：每行高 height，基线距行顶 baseline。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct UniformLineSpacing {
    pub height: f32,
    pub baseline: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TextStyle<'a> {
    pub family: FontFamily<'a>,
    pub size: f32,
    /// 400 / 600 / 700。macOS 映射 kCTFontWeightTrait 0.0 / 0.3 / 0.4。
    pub weight: u16,
    /// 每行在 max_width 内的对齐。
    pub align: TextAlign,
    /// 整段在 max_height 内的对齐。
    pub paragraph: ParagraphAlign,
    /// false = 不换行（胶囊里的单行状态文字）。
    pub wrap: bool,
    /// None = 字体默认行距（胶囊、悬浮球）。
    pub line_spacing: Option<UniformLineSpacing>,
}

/// 与 DWRITE_TEXT_METRICS 同义：width 不含行尾空白；left/top 相对布局框原点。
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct TextMetrics {
    pub left: f32,
    pub top: f32,
    pub width: f32,
    pub height: f32,
    pub line_count: u32,
}

/// 绘制时把 [utf16_start, utf16_start + utf16_len) 换成另一颜色（新增文字淡入）。两平台字符串索引都是 UTF-16。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TextTint {
    pub utf16_start: u32,
    pub utf16_len: u32,
    pub color: Color,
}

/// 排版与测量。与 Canvas 分开：模型在 apply 阶段（没有画布）就要测量文字条。
/// 实现只在一个线程使用（Windows 窗口线程 / Mac 渲染线程），不要求 Send。
pub trait TextEngine {
    /// 句柄型，Clone 只增引用计数；可缓存在模型里跨帧复用。
    type Layout: Clone;
    /// 布局框原点 (0,0)，尺寸 max_width × max_height。locale 由后端固定为中文简体。
    fn layout(
        &self,
        text: &str,
        style: &TextStyle<'_>,
        max_width: f32,
        max_height: f32,
    ) -> Option<Self::Layout>;
    fn metrics(&self, layout: &Self::Layout) -> TextMetrics;

    /// `style` 实际会用来排版的字体的垂直度量（DIP）。拿不到时返回 `None`，
    /// 由调用方按 em 框兜底。
    fn font_metrics(&self, style: &TextStyle<'_>) -> Option<FontMetrics> {
        let _ = style;
        None
    }

    /// 布局坐标处最近的字符边界（UTF-16 索引）：点在某个字后半时落在它之后。
    fn hit_test(&self, layout: &Self::Layout, point: Point) -> u32 {
        let _ = (layout, point);
        0
    }
    /// 字符边界 index 处的光标矩形（布局坐标）：宽 0，高为所在行高。
    fn caret_rect(&self, layout: &Self::Layout, index: u32) -> Rect {
        let _ = (layout, index);
        Rect::ZERO
    }
    /// [start, start + len) 覆盖的矩形，每行一个（布局坐标），供画选中底色。
    fn range_rects(&self, layout: &Self::Layout, start: u32, len: u32) -> Vec<Rect> {
        let _ = (layout, start, len);
        Vec::new()
    }
}

pub type LayoutOf<C> = <<C as Canvas>::Text as TextEngine>::Layout;

/// 一帧的绘图面。坐标为 DIP；帧开始时已清为全透明。
pub trait Canvas {
    type Text: TextEngine;
    fn text(&self) -> &Self::Text;
    /// 96 × 缩放；按设备像素对齐的计算（波形柱）用。
    fn dpi(&self) -> u32;

    /// 保存/恢复变换与裁剪（共用一条栈，严格嵌套）。
    fn save(&mut self);
    fn restore(&mut self);
    /// 硬边裁剪：只保留像素中心落在矩形内的像素（D2D ANTIALIAS_MODE_ALIASED 语义；CG 端取整到设备像素）。
    fn clip_rect(&mut self, rect: Rect);
    fn concat_transform(&mut self, transform: Transform);

    fn fill_rounded_rect(&mut self, rect: Rect, radius: f32, color: Color);
    fn stroke_rounded_rect(&mut self, rect: Rect, radius: f32, color: Color, stroke: Stroke);
    fn fill_circle(&mut self, center: Point, radius: f32, color: Color);
    fn stroke_circle(&mut self, center: Point, radius: f32, color: Color, stroke: Stroke);
    fn line(&mut self, from: Point, to: Point, color: Color, stroke: Stroke);
    /// 填充：每个子路径闭合，nonzero 规则。
    fn fill_icon(&mut self, icon: &SvgIcon, color: Color);
    /// 描边：子路径开放；Z 也只结束子路径（与现有 D2D 构建一致）。
    fn stroke_icon(&mut self, icon: &SvgIcon, color: Color, stroke: Stroke);
    /// 每帧变化、不缓存的描边路径（spinner 弧），语义同 stroke_icon。
    fn stroke_path(&mut self, path: &[SvgSeg], color: Color, stroke: Stroke);

    fn draw_text(
        &mut self,
        layout: &LayoutOf<Self>,
        origin: Point,
        color: Color,
        tint: Option<TextTint>,
    );
    /// 整段换新的模糊入场：布局以 bounds 左上 + offset 绘制，bounds 四周留 18 DIP 后
    /// 用 `blur::fast_blur_premultiplied` 模糊再贴回；参数形状与现有 blurred_text_bitmap 一致，保证浮点顺序。
    fn draw_text_blurred(
        &mut self,
        layout: &LayoutOf<Self>,
        bounds: Rect,
        offset: Point,
        color: Color,
        sigma: f32,
    ) -> Result<(), String>;
}
