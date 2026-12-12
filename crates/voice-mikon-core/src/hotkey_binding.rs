//! 热键串解析：把 `"ctrl+alt+space"` 这样的字符串变成（修饰键, 主键）。
//!
//! 翻译自 `VoiceMikonCSharp.Core/Controller/HotkeyBinding.cs` 的 `Parse`
//!（对齐 Python 的 `parse_hotkey`）。
//!
//! ⚠ 这里**只有解析**，没有注册：注册要 Win32 窗口 + 独立线程（
//! `RegisterHotKey` 的 hWnd 必须是接收 `WM_HOTKEY` 的那个窗口，消息要由它自己
//! 线程的循环取走），那是 `voice-mikon-shell` / 装配层的事，`voice-mikon-core` 不认识 Win32。
//!
//! ⚠ **解析失败必须返回 `Err`，不许 panic**：热键串来自用户配置，
//! 写错了只该发一条 `hotkey_invalid` 通知，不是把程序搞死。

/// `MOD_ALT`。
pub const MOD_ALT: u32 = 0x0001;
/// `MOD_CONTROL`。
pub const MOD_CONTROL: u32 = 0x0002;
/// `MOD_SHIFT`。
pub const MOD_SHIFT: u32 = 0x0004;
/// `MOD_WIN`。
pub const MOD_WIN: u32 = 0x0008;
/// `MOD_NOREPEAT`：长按不重复触发。
///
/// 总是带上：按住热键说话时重复触发会变成"录一句停一下再录一句"。
pub const MOD_NOREPEAT: u32 = 0x4000;

/// 命名主键表（对齐 Python 的 `NAMED_KEYS`）。
pub const NAMED_KEYS: [(&str, u32); 17] = [
    ("space", 0x20),
    ("enter", 0x0D),
    ("return", 0x0D),
    ("tab", 0x09),
    ("esc", 0x1B),
    ("escape", 0x1B),
    ("backspace", 0x08),
    ("insert", 0x2D),
    ("delete", 0x2E),
    ("home", 0x24),
    ("end", 0x23),
    ("pageup", 0x21),
    ("pagedown", 0x22),
    ("up", 0x26),
    ("down", 0x28),
    ("left", 0x25),
    ("right", 0x27),
];

/// 查命名主键。
pub fn named_key(name: &str) -> Option<u32> {
    NAMED_KEYS.iter().find(|(n, _)| *n == name).map(|(_, vk)| *vk)
}

/// 解析结果：修饰键位掩码（已含 [`MOD_NOREPEAT`]）+ 虚拟键码。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ParsedHotkey {
    /// 修饰键位掩码（`MOD_*` 的按位或）。
    pub modifiers: u32,
    /// 主键的虚拟键码。
    pub vk: u32,
}

/// 热键串解析失败。
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum HotkeyError {
    /// 有片段认不出来（消息里带**原始**片段，没 trim 过 —— 用户照着改配置时
    /// 看到的应该是自己写的那一截）。
    #[error("无法识别的热键片段: '{0}'")]
    UnknownPart(String),
    /// 一路解析下来没有主键（空串 / 只有修饰键 / `f25` 这种超范围的都落这儿）。
    #[error("热键缺少主键")]
    MissingMainKey,
}

/// 把热键字符串解析成（修饰键, 主键）。
///
/// * 修饰键：ctrl / alt / shift / win（win 也认 super / cmd / meta）
/// * 主键：命名键（space / enter / …）、功能键（f1..f24）、单个字符
/// * 总是带上 [`MOD_NOREPEAT`]
///
/// 与 C# 版的出入：功能键编号越界（`f25` / `f99999999999`）时 C# 会在
/// `int.Parse` 上抛 `OverflowException`（没人接，直接崩）；这里解析不出来就
/// 当作"没给出主键"，最终以 [`HotkeyError::MissingMainKey`] 返回。
pub fn parse(spec: &str) -> Result<ParsedHotkey, HotkeyError> {
    let mut modifiers = 0u32;
    let mut vk: Option<u32> = None;

    for raw in spec.to_lowercase().split('+') {
        let part = raw.trim();
        if part.is_empty() {
            continue;
        }

        if part == "ctrl" {
            modifiers |= MOD_CONTROL;
        } else if part == "alt" {
            modifiers |= MOD_ALT;
        } else if part == "shift" {
            modifiers |= MOD_SHIFT;
        } else if part == "win" || part == "super" || part == "cmd" || part == "meta" {
            modifiers |= MOD_WIN;
        } else if let Some(named) = named_key(part) {
            vk = Some(named);
        } else if part.len() > 1 && part.starts_with('f') && part[1..].bytes().all(|b| b.is_ascii_digit()) {
            // f1..f24 → VK_F1(0x70) 起。越界（f25、f99999999999）不算错误，
            // 只是"没给出主键"—— 与 C# 版逐字一致。
            if let Ok(n) = part[1..].parse::<u32>() {
                if (1..=24).contains(&n) {
                    vk = Some(0x6F + n);
                }
            }
        } else if part.chars().count() == 1 {
            // 单个字符：取**大写**的码位。键位是按大写字母定义的（VK_A = 0x41），
            // 小写 'a' 那个码位根本不是 A 键。
            let c = part.chars().next().unwrap_or('\0');
            let upper = c.to_uppercase().next().unwrap_or(c);
            vk = Some(upper as u32);
        } else {
            return Err(HotkeyError::UnknownPart(raw.to_string()));
        }
    }

    match vk {
        Some(vk) => Ok(ParsedHotkey { modifiers: modifiers | MOD_NOREPEAT, vk }),
        None => Err(HotkeyError::MissingMainKey),
    }
}

// ---------------------------------------------------------------- 测试

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 典型组合() {
        let parsed = parse("ctrl+alt+v").unwrap();
        assert_eq!(parsed.modifiers, MOD_CONTROL | MOD_ALT | MOD_NOREPEAT);
        assert_eq!(parsed.vk, 0x56, "VK_V");

        let parsed = parse(" Ctrl + Alt + Space ").unwrap();
        assert_eq!(parsed.modifiers, MOD_CONTROL | MOD_ALT | MOD_NOREPEAT);
        assert_eq!(parsed.vk, 0x20);
    }

    #[test]
    fn win_的别名都认() {
        for alias in ["win", "super", "cmd", "meta"] {
            let parsed = parse(&format!("{alias}+a")).unwrap();
            assert_eq!(parsed.modifiers, MOD_WIN | MOD_NOREPEAT);
            assert_eq!(parsed.vk, 0x41);
        }
    }

    #[test]
    fn 功能键与边界() {
        assert_eq!(parse("f1").unwrap().vk, 0x70);
        assert_eq!(parse("ctrl+f24").unwrap().vk, 0x87);
        assert_eq!(parse("f25").unwrap_err(), HotkeyError::MissingMainKey);
        assert_eq!(parse("f99999999999").unwrap_err(), HotkeyError::MissingMainKey, "不许 panic");
        assert_eq!(parse("fx").unwrap_err(), HotkeyError::UnknownPart("fx".to_string()));
    }

    #[test]
    fn 单字符取大写码位() {
        assert_eq!(parse("a").unwrap().vk, 0x41);
        assert_eq!(parse("A").unwrap().vk, 0x41);
        assert_eq!(parse("1").unwrap().vk, 0x31);
    }

    #[test]
    fn 缺主键与空串都是错() {
        assert_eq!(parse("").unwrap_err(), HotkeyError::MissingMainKey);
        assert_eq!(parse("   ").unwrap_err(), HotkeyError::MissingMainKey);
        assert_eq!(parse("ctrl+alt").unwrap_err(), HotkeyError::MissingMainKey);
        assert_eq!(parse("ctrl+").unwrap_err(), HotkeyError::MissingMainKey);
    }

    #[test]
    fn 认不出的片段报原始那一截() {
        assert_eq!(
            parse("ctrl+ control +v").unwrap_err(),
            HotkeyError::UnknownPart(" control ".to_string())
        );
    }

    #[test]
    fn 总是带_norepeat() {
        assert_eq!(parse("v").unwrap().modifiers, MOD_NOREPEAT);
    }
}
