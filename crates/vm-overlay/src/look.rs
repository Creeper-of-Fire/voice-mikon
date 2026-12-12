// 派生自 henjicc/say-it（GPL-3.0，https://github.com/henjicc/say-it）
// 的 src-tauri/crates/overlay-core/src/look.rs（**只借结构**）。
// 本 crate 整体按 AGPL-3.0-or-later 发布（GPL-3.0 第 13 条允许合并为一件）。
//
// ⚠ 色值**不是** say-it 的：全部来自 voice-mikon 的
// `src/VoiceMikonCSharp.WebView/Static/capsule.css` 的 `:root` token 块
// （深色是基准，浅色在媒体查询与 `[data-theme="light"]` 两处，值完全一致）。
// 每个常量旁边注着 CSS 原始写法，改色时两边一起改。

use crate::geom::Color;

pub type Rgb8 = [u8; 3];

/// 解析 3 或 6 个 ASCII 十六进制数字（不含 # 或空白），无效输入返回 None。
pub fn parse_hex_rgb(hex: &str) -> Option<Rgb8> {
    let stride = match hex.len() {
        3 => 1,
        6 => 2,
        _ => return None,
    };
    let digit = |byte: u8| match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    };
    let mut rgb = [0; 3];
    for (channel, digits) in rgb.iter_mut().zip(hex.as_bytes().chunks_exact(stride)) {
        let high = digit(digits[0])?;
        let low = if stride == 1 { high } else { digit(digits[1])? };
        *channel = high * 16 + low;
    }
    Some(rgb)
}

/// CSS 颜色通道 → 归一化浮点。写成 const fn 是为了让色值与 CSS 逐位对应：
/// `Color::new(c(0x0b), c(0x0b), c(0x0c), 1.0)` 一眼能对回 `#0b0b0c`，不写 0.0431 这种近似值。
pub const fn c(v: u8) -> f32 {
    v as f32 / 255.0
}

/// CSS 的 8 位十六进制 alpha（`#ffffff33` 的 `33`）→ 归一化浮点。
pub const fn a(v: u8) -> f32 {
    v as f32 / 255.0
}

/// 宿主契约的一部分（say-it 的 Windows 宿主固定传 `Look::WINDOWS_LEGACY`）。
/// voice-mikon 只有一种 alpha 语义，两种 profile 的渲染结果**完全相同** ——
/// 见 `Look::color` 的说明。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Profile {
    WindowsLegacy,
    Css,
}

/// 主题色调。voice-mikon 的主题是三档（auto / light / dark），`auto` 由宿主按系统主题
/// 解析成其中一个 —— 数据层只认色调，不认"跟随系统"这个档位。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Dark,
    Light,
}

/// 主题。voice-mikon 的界面没有强调色与自定义背景（capsule.css 里没有这两个概念），
/// 字段只为兼容宿主侧沿用 say-it 写法的代码而保留，**模型不读它们**。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Theme {
    pub tone: Tone,
    pub accent: Rgb8,
    pub custom_background: Option<Rgb8>,
}
impl Theme {
    pub const DEFAULT: Self = Self {
        tone: Tone::Dark,
        accent: [255, 90, 90],
        custom_background: None,
    };

    pub fn parse_hex_rgb(value: Option<&str>) -> Option<Rgb8> {
        let value = value?.trim();
        let value = value.strip_prefix('#').unwrap_or(value);
        if value.len() != 6 {
            return None;
        }
        parse_hex_rgb(value)
    }
}

/// 毛玻璃材质。voice-mikon **禁用**毛玻璃：capsule.css 的两条硬规矩之一是
/// "不写 box-shadow / backdrop-filter —— 在透明窗口上它们会渲染成一条灰带"。
/// 类型保留只为宿主契约（`OverlayModel::glass()` 恒返回空），不要在这里加材质。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GlassMaterial {
    UnderWindow,
    Content,
    Sidebar,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Glass {
    pub material: GlassMaterial,
    pub tint_percent: u8,
    pub border_percent: u8,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Look {
    pub profile: Profile,
    pub theme: Theme,
    pub glass: Option<Glass>,
}
impl Look {
    pub const WINDOWS_LEGACY: Self = Self {
        profile: Profile::WindowsLegacy,
        theme: Theme::DEFAULT,
        glass: None,
    };
    pub const MACOS_DEFAULT: Self = Self {
        profile: Profile::Css,
        theme: Theme::DEFAULT,
        glass: None,
    };

    /// 画刷颜色，**恒为 straight alpha**。
    ///
    /// say-it 的 `WindowsLegacy` profile 会做一次 rgb×a（它自己历史上是双重预乘的缓冲）。
    /// voice-mikon 没有这个包袱：capsule.css 的颜色就是 straight alpha，原生后端按预乘输出，
    /// 这里绝不能再乘一次 —— 乘了半透明描边会被压暗成一条黑边。
    /// `profile` 字段只影响宿主行为，不影响颜色。
    pub fn color(&self, r: f32, g: f32, b: f32, alpha: f32) -> Color {
        Color::new(r, g, b, alpha)
    }

    /// 当前色调对应的全套 token。
    pub fn palette(&self) -> Palette {
        Palette::for_tone(self.theme.tone)
    }
}

/// capsule.css `:root` 的 token 块（深色基准 + 浅色变体）。全部 straight alpha。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Palette {
    /// 卡片底色（文字条 + 胶囊）：`--deep`。
    pub deep: Color,
    /// 前景字色：`--fg`。
    pub fg: Color,
    /// 描边：`--stroke`。
    pub stroke: Color,

    /// 错误态底色：`--err-bg`。
    pub err_bg: Color,
    /// 错误态描边：`--err-stroke`。
    pub err_stroke: Color,
    /// 错误态字色：`--err-fg`。
    pub err_fg: Color,
    /// 错误态图标：`--err-icon`。
    pub err_icon: Color,

    /// 警告态底色：`--warn-bg`。警告 = 内容拿到了、只是没送进目标窗口。
    pub warn_bg: Color,
    /// 警告态描边：`--warn-stroke`。
    pub warn_stroke: Color,
    /// 警告态字色：`--warn-fg`。
    pub warn_fg: Color,
    /// 警告态图标：`--warn-icon`。
    pub warn_icon: Color,

    /// 取消钮底色：`--cancel-btn`。
    pub cancel_btn: Color,
    /// 取消钮悬停底色：`--cancel-btn-hover`。
    pub cancel_btn_hover: Color,

    /// 状态图标圆的底：`--state-bg`。
    pub state_bg: Color,
    /// 红色块上的字色（结束钮 / 完成圆钮 / 球里的图标）：`--wave-fg`。
    pub wave_fg: Color,

    /// 空态占位文字：`--dim`。
    pub dim: Color,
    /// 计时：`--dim2`。
    pub dim2: Color,
    /// 取消态文字：`--dim3`。
    pub dim3: Color,

    /// 录音红：`--wave`。两套主题一样 —— 红是"正在录"的语义色，不是主题色。
    pub wave: Color,
    /// 波形里的静音条：`--wave-dim`。底噪时画灰，别让人以为一直在响。
    pub wave_dim: Color,

    /// 球形态的悬停底色（`body.orb-mode.orb-idle .recording-pill:hover`）。
    /// ⚠ CSS 里这里**不能用** `filter: brightness()`：filter 会把元素提升成离屏合成层，
    /// 在透明窗口上就是一层灰底 + 重影 —— 所以是换底色。
    pub orb_hover: Color,
    /// 球形态的描边（红底上再压一圈半透明白边，把球从背景里托出来）。
    pub orb_stroke: Color,
}

impl Palette {
    /// 深色是**基准**（写在 `:root` 里），浅色在媒体查询与 `[data-theme="light"]` 两处，
    /// 值必须一致 —— 改一处就要改另一处。
    pub const fn for_tone(tone: Tone) -> Self {
        match tone {
            Tone::Dark => Self::DARK,
            Tone::Light => Self::LIGHT,
        }
    }

    pub const DARK: Self = Self {
        deep: Color::new(c(0x0b), c(0x0b), c(0x0c), 1.0), // #0b0b0c
        fg: Color::new(c(0xf4), c(0xf4), c(0xf5), 1.0),   // #f4f4f5
        stroke: Color::new(c(0xff), c(0xff), c(0xff), a(0x33)), // #ffffff33

        err_bg: Color::new(c(0x2a), c(0x0f), c(0x11), 1.0), // #2a0f11
        err_stroke: Color::new(c(0xff), c(0x6b), c(0x6b), a(0x4d)), // #ff6b6b4d
        err_fg: Color::new(c(0xfe), c(0xca), c(0xca), 1.0), // #fecaca
        err_icon: Color::new(c(0xfc), c(0xa5), c(0xa5), 1.0), // #fca5a5

        warn_bg: Color::new(c(0x2a), c(0x1f), c(0x0b), 1.0), // #2a1f0b
        warn_stroke: Color::new(c(0xfb), c(0xbf), c(0x24), a(0x4d)), // #fbbf244d
        warn_fg: Color::new(c(0xfd), c(0xe6), c(0x8a), 1.0), // #fde68a
        warn_icon: Color::new(c(0xfc), c(0xd3), c(0x4d), 1.0), // #fcd34d

        cancel_btn: Color::new(c(0x3a), c(0x3a), c(0x3e), 1.0), // #3a3a3e
        cancel_btn_hover: Color::new(c(0x4a), c(0x4a), c(0x4f), 1.0), // #4a4a4f

        state_bg: Color::new(c(0xff), c(0xff), c(0xff), a(0x14)), // #ffffff14
        wave_fg: Color::new(c(0x0b), c(0x0b), c(0x0c), 1.0),     // #0b0b0c

        dim: Color::new(c(0xf4), c(0xf4), c(0xf5), 0.5), // rgba(244,244,245,.5)
        dim2: Color::new(c(0xf4), c(0xf4), c(0xf5), 0.7), // rgba(244,244,245,.7)
        dim3: Color::new(c(0xf4), c(0xf4), c(0xf5), 0.65), // rgba(244,244,245,.65)

        wave: Color::new(c(0xff), c(0x5a), c(0x5a), 1.0), // #ff5a5a
        wave_dim: Color::new(c(0xf4), c(0xf4), c(0xf5), 0.28), // rgba(244,244,245,.28)

        orb_hover: Color::new(c(0xff), c(0x6b), c(0x6b), 1.0), // #ff6b6b
        orb_stroke: Color::new(c(0xff), c(0xff), c(0xff), 0.28), // rgba(255,255,255,.28)
    };

    pub const LIGHT: Self = Self {
        deep: Color::new(1.0, 1.0, 1.0, 1.0),        // #fff
        fg: Color::new(c(0x11), c(0x11), c(0x13), 1.0), // #111113
        stroke: Color::new(c(0x11), c(0x11), c(0x13), 0.12), // rgba(17,17,19,.12)

        err_bg: Color::new(c(0xfe), c(0xf2), c(0xf2), 1.0), // #fef2f2
        err_stroke: Color::new(c(0xe5), c(0x48), c(0x4d), 0.35), // rgba(229,72,77,.35)
        err_fg: Color::new(c(0xb9), c(0x1c), c(0x1c), 1.0), // #b91c1c
        err_icon: Color::new(c(0xb9), c(0x1c), c(0x1c), 1.0), // #b91c1c

        warn_bg: Color::new(c(0xff), c(0xfb), c(0xeb), 1.0), // #fffbeb
        warn_stroke: Color::new(c(0xd9), c(0x77), c(0x06), 0.35), // rgba(217,119,6,.35)
        warn_fg: Color::new(c(0xb4), c(0x53), c(0x09), 1.0), // #b45309
        warn_icon: Color::new(c(0xb4), c(0x53), c(0x09), 1.0), // #b45309

        cancel_btn: Color::new(c(0xec), c(0xec), c(0xee), 1.0), // #ececee
        cancel_btn_hover: Color::new(c(0xe4), c(0xe4), c(0xe7), 1.0), // #e4e4e7

        state_bg: Color::new(c(0x11), c(0x11), c(0x13), 0.08), // rgba(17,17,19,.08)
        wave_fg: Color::new(c(0x11), c(0x11), c(0x13), 1.0),   // #111113

        dim: Color::new(c(0x11), c(0x11), c(0x13), 0.45), // rgba(17,17,19,.45)
        dim2: Color::new(c(0x11), c(0x11), c(0x13), 0.6), // rgba(17,17,19,.6)
        dim3: Color::new(c(0x11), c(0x11), c(0x13), 0.55), // rgba(17,17,19,.55)

        wave: Color::new(c(0xff), c(0x5a), c(0x5a), 1.0), // #ff5a5a
        wave_dim: Color::new(c(0x11), c(0x11), c(0x13), 0.22), // rgba(17,17,19,.22)

        orb_hover: Color::new(c(0xff), c(0x6b), c(0x6b), 1.0), // #ff6b6b
        orb_stroke: Color::new(c(0xff), c(0xff), c(0xff), 0.28), // rgba(255,255,255,.28)
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_rgb_parses_six_and_three_digit_forms() {
        for value in ["#FF4013", "ff4013", "  #Ff4013  "] {
            assert_eq!(Theme::parse_hex_rgb(Some(value)), Some([255, 64, 19]));
        }
        assert_eq!(Theme::parse_hex_rgb(None), None);
        for value in ["", "#fff", "#11223344", "gg0000", "##112233"] {
            assert_eq!(Theme::parse_hex_rgb(Some(value)), None);
        }
        assert_eq!(parse_hex_rgb("fff"), Some([255, 255, 255]));
    }

    #[test]
    fn hex_rgb_rejects_non_ascii_and_non_hex_input() {
        for value in ["#中abc", "#中", "#中中", "#ａｂｃ", "#", "#+11223"] {
            assert_eq!(Theme::parse_hex_rgb(Some(value)), None, "{value:?}");
            assert_eq!(
                parse_hex_rgb(value.strip_prefix('#').unwrap_or(value)),
                None,
                "{value:?}"
            );
        }
    }

    /// 浅色档在 capsule.css 里写了两遍（媒体查询 + `[data-theme="light"]`），
    /// 两处必须一致 —— 这里锁住"只有一套浅色"，改一处忘了另一处时这里会红。
    #[test]
    fn palette_follows_tone_and_keeps_the_recording_red_in_both() {
        assert_eq!(Palette::for_tone(Tone::Dark), Palette::DARK);
        assert_eq!(Palette::for_tone(Tone::Light), Palette::LIGHT);
        // 录音红是语义色，两套主题一样。
        assert_eq!(Palette::DARK.wave, Palette::LIGHT.wave);
        assert_eq!(Palette::DARK.wave, Color::new(1.0, c(0x5a), c(0x5a), 1.0));
        // 深色基准是 #0b0b0c，浅色是纯白。
        assert_eq!(Palette::DARK.deep, Color::new(c(0x0b), c(0x0b), c(0x0c), 1.0));
        assert_eq!(Palette::LIGHT.deep, Color::new(1.0, 1.0, 1.0, 1.0));
        // 浅底上的描边是深色（白描边在白底上根本看不见）。
        assert_eq!(Palette::DARK.stroke.a, a(0x33));
        assert_eq!(Palette::LIGHT.stroke.a, 0.12);
    }

    /// 两种 profile 的画刷 alpha 契约相同：恒 straight alpha，不做二次预乘。
    #[test]
    fn every_profile_keeps_straight_alpha() {
        for look in [Look::WINDOWS_LEGACY, Look::MACOS_DEFAULT] {
            assert_eq!(look.color(0.8, 0.4, 0.2, 0.5), Color::new(0.8, 0.4, 0.2, 0.5));
            // 全透明时 RGB 原样保留 —— 做了二次预乘的话会变成 Color::TRANSPARENT（0,0,0,0）。
            assert_eq!(look.color(1.0, 1.0, 1.0, 0.0), Color::new(1.0, 1.0, 1.0, 0.0));
            assert_ne!(look.color(1.0, 1.0, 1.0, 0.0), Color::TRANSPARENT);
        }
    }
}
