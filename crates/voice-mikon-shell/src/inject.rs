//! 文本注入：把识别结果送进当前光标位置。
//!
//! 翻译自 `VoiceMikonCSharp.Core/Inject/Injector.cs`。
//!
//! 策略：**剪贴板 + 模拟 Ctrl+V**。
//! * 不依赖目标应用的输入法状态，中文绝不出错
//! * 一次粘贴，不存在逐字输入的丢字/乱序问题
//!
//! 为什么不用 `SendInput` + `KEYEVENTF_UNICODE` 逐字打字：
//! 那种方式不碰剪贴板，看着更"干净"，但 1) 打字路径下 `\r` `\n` `\t` 会被 Windows
//! 当成真实按键 —— 回车在聊天软件里就是"发送消息"，太危险；2) 部分应用（记事本、
//! WordPad）接受 Unicode 键事件但丢弃字形，表现为"光标在动但没字"。保持剪贴板为主路径。
//!
//! 关于"占用剪贴板"的处理：剪贴板只有一份，借来用完必须还回去。但**无脑还回去会吃掉
//! 用户刚复制的新内容** —— 用户在这半秒里复制了别的东西，我们的恢复就把它盖掉了，
//! 那才是真的丢数据。所以恢复前先做归属判定（序号 + 内容比对）。
//!
//! **没送达就不还**（本项目自己的规矩）：我们没有 UI Automation 那种读回控件内容校验的
//! 能力，只认"事件确实送出去了"这一个信号。代价是失败时用户原来那份剪贴板内容被顶掉了
//! —— 宁可丢一份旧的，也不能丢刚说出口的。

use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::mem::size_of;
use std::sync::Arc;
use std::time::{Duration, Instant};

use voice_mikon_core::controller::kinds;
use voice_mikon_core::notify::{NotificationHub, FIELD_TEXT};
use voice_mikon_core::traits::{Clipboard, InjectResult, Injector};
use voice_mikon_utils::{get_logger, Logger};
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYBD_EVENT_FLAGS,
    KEYEVENTF_KEYUP, VIRTUAL_KEY, VK_CONTROL, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT, VK_V,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetWindowThreadProcessId, SetForegroundWindow,
};

use crate::clipboard::{
    WRITE_REASON_OPEN_FAILED, WRITE_REASON_VERIFY_FAILED, WRITE_REASON_WRITE_FAILED,
};

/// 粘贴后等待目标应用消费剪贴板的时间（C# 版 `PasteSettle = 0.15`）。
pub const PASTE_SETTLE: Duration = Duration::from_millis(150);

/// 归还原内容前等待的时间（给目标应用留出消费窗口；C# 版 `RestoreSettle = 1.0`）。
pub const RESTORE_SETTLE: Duration = Duration::from_secs(1);

/// 注入整体重试：总尝试次数（C# 版 `InjectAttempts = 3`）。
pub const INJECT_ATTEMPTS: u32 = 3;

/// 重试间隔（C# 版 `InjectRetryDelay = 0.2`）。
pub const INJECT_RETRY_DELAY: Duration = Duration::from_millis(200);

/// 等修饰键松开的耐心上限（C# 版 `ModWaitTimeout = 2.5`）。
///
/// 用户按完热键松手是必然的，等比报失败便宜；2.5s 是"真按住不放"（有意长按）
/// 与"还没松完"的分界。
pub const MOD_WAIT_TIMEOUT: Duration = Duration::from_millis(2500);

/// 等修饰键的采样步长（C# 版 `ModWaitStep = 0.03`）。
pub const MOD_WAIT_STEP: Duration = Duration::from_millis(30);

/// 焦点还给目标窗口后、按键投递前的缓冲（C# 版写死 0.25s）。
const FOCUS_SETTLE: Duration = Duration::from_millis(250);

// 失败原因码：把"到底卡在哪一步"说清楚。
//
// 以前所有失败都长成同一个样子（一个 false），上层只好写一句万能文案
// "注入失败,文字已留在剪贴板" —— 复制其实失败的时候，这句话是**假的**
// （剪贴板里什么都没有）。有了原因码 + 剪贴板实况，失败通知才能说实话。
// ⚠ 这些字符串是**逐字契约**，别改。

/// 识别文本是空的。
pub const REASON_EMPTY_TEXT: &str = "empty_text";

/// 剪贴板被别人占着，压根没打开。
pub const REASON_CLIPBOARD_OPEN_FAILED: &str = "clipboard_open_failed";

/// `SetClipboardData` 没成功。
pub const REASON_CLIPBOARD_WRITE_FAILED: &str = "clipboard_write_failed";

/// 写完读回来对不上。
pub const REASON_CLIPBOARD_VERIFY_FAILED: &str = "clipboard_verify_failed";

/// 等修饰键松开超时（根本没碰按键事件）。
pub const REASON_MODIFIER_TIMEOUT: &str = "modifier_timeout";

/// 按键事件没投出去。
pub const REASON_KEYS_NOT_SENT: &str = "keys_not_sent";

fn log() -> Logger {
    get_logger("core.inject")
}

/// 等修饰键的结果。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ModState {
    /// 全松开，正常合成 Ctrl+V。
    Clear,
    /// **稳定**只剩 Ctrl 按住（连续两个采样周期都是）—— 判定为用户有意按住，可顺势补 V。
    Ctrl,
    /// 等满上限还按着 —— 由调用方如实报 `modifier_timeout`。
    Timeout,
}

/// Win32 注入器。
pub struct Win32Injector {
    clipboard: Arc<dyn Clipboard>,
    /// 可选的通知出口：只在"真的在等修饰键"时发一条 `modifier_wait` 提示。
    ///
    /// C# 版用的是静态 `NotificationHub.Notify`；Rust 侧通知中心是实例，
    /// 装配层没给就不提示（行为不差：全松的轮次本来就零通知）。
    notifier: Option<NotificationHub>,
}

impl Win32Injector {
    /// 建一个注入器（不带通知出口）。
    pub fn new(clipboard: Arc<dyn Clipboard>) -> Self {
        Self {
            clipboard,
            notifier: None,
        }
    }

    /// 建一个带通知出口的注入器（等修饰键时提示用户松手）。
    pub fn with_notifier(clipboard: Arc<dyn Clipboard>, notifier: NotificationHub) -> Self {
        Self {
            clipboard,
            notifier: Some(notifier),
        }
    }

    /// 单次注入尝试，返回（是否送达, 发布时的剪贴板序号, 失败原因）。
    ///
    /// 任何一步失败都返回 false —— 由上层决定是否重试。
    /// 粘贴已触发（见下方 sent 判定）必须返回 true：重试会造成重复文本。
    ///
    /// 剪贴板写入失败（含**读回校验**不过）都发生在发按键**之前**，此时粘贴还没触发，
    /// 重试是安全的 —— 不会贴出重复文字。
    fn attempt_inject(&self, text: &str, hwnd: isize, attempt: u32) -> (bool, u32, &'static str) {
        // ---- 先把文字写进剪贴板（保住文字优先于贴出去）----
        // 无论修饰键状态如何，识别出的话必须先存在于剪贴板 —— "没送达就不还"的铁律：
        // 哪怕后面等键超时，文字已经在板上，用户松手后 Ctrl+V 就能拿到。
        // 反过来（先等键再写板）超时路径文字哪儿都不在，文案却说"可直接 Ctrl+V" —— 又是谎报。
        //
        // 代价是占板窗口变长（写入到粘贴之间隔着等键，最多 MOD_WAIT_TIMEOUT）：
        // 用户在这期间复制新内容 → 序号变了 → 归属守卫会让位，不会覆盖他的新内容。
        let write = self.clipboard.write_text(text);
        if !write.ok {
            // 写不进去就别往下走：剪贴板里没有文字，Ctrl+V 贴出来的会是用户原来那份
            // （或空的）—— 那比不贴更糟。
            log().debug(format!(
                "写入剪贴板失败(第 {attempt} 次尝试):{}",
                write.reason
            ));
            return (false, 0, map_clipboard_reason(&write.reason));
        }

        // 写入自带的读回校验用的是 GetClipboardData，**不递增变更序号** ——
        // 这里取到的序号仍然是"我们这份"的序号，归属判定不受影响。
        let published_seq = self.clipboard.sequence_number();

        // ---- 等修饰键松开（决定"怎么贴"，不影响"文字已在板上"）----
        // 用户结束录音的方式就是再按一次热键，识别完成时手指常还留在修饰键上 ——
        // 这不是故障，是必然的时间差：
        //   - 全松 → 正常合成 Ctrl+V
        //   - 稳定只剩 Ctrl（用户有意按住）→ **顺势只补一个 V**
        //   - Alt/Shift/Win 按着 → 发什么都不再是普通粘贴，继续等
        //   - 等满 MOD_WAIT_TIMEOUT → 放弃"贴"，但文字已在剪贴板里
        let ctrl_held_by_user = match self.wait_modifiers(attempt, text) {
            ModState::Timeout => {
                // 注意带上 published_seq：text_in_clipboard 判定据此走
                // "已复制到剪贴板但没自动粘贴"文案（这句现在是真的）。
                return (false, published_seq, REASON_MODIFIER_TIMEOUT);
            }
            ModState::Ctrl => true,
            ModState::Clear => false,
        };

        // 转写这 1 秒里用户可能切了窗口，把焦点还回去再贴
        if hwnd != 0 && foreground_window() != hwnd {
            restore_foreground(hwnd);
            std::thread::sleep(FOCUS_SETTLE);
        }

        // (实际投递数, V↓ 在数组里的下标+1, 数组总长)
        let (sent, v_down_at, total) = if ctrl_held_by_user {
            // 顺势补 V：Ctrl 是用户手指物理按着的（真实按下状态），我们只投 V↓/V↑。
            // 绝不合成 Ctrl↓/Ctrl↑ —— 那会跟他真实的手指状态打架。
            (send_v(), 1, 2) // [V↓, V↑]：投出 1 个 = V↓ 已送达
        } else {
            (send_ctrl_v(), 2, 4) // [Ctrl↓, V↓, V↑, Ctrl↑]：前 2 个 = V↓ 已送达
        };

        // **V↓ 送出去 = 目标应用已经收到"粘贴"这个动作了**；
        // 没送出去才是"什么都没发生"（重试安全）。
        if sent < v_down_at {
            log().warning(format!(
                "粘贴按键没送出去(sent={sent}/{total},第 {attempt} 次尝试)"
            ));
            return (false, published_seq, REASON_KEYS_NOT_SENT);
        }

        if sent < total {
            // 抬起事件没全送达，但 V↓ 已送 = 粘贴**已经触发**（补抬是微秒级，
            // 远快过按键重复间隔）—— 绝不能重贴，那会重复文本。
            log().info(format!("粘贴只投递了 {sent}/{total} 个事件,V↓ 已送达"));
        }

        std::thread::sleep(PASTE_SETTLE);
        (true, published_seq, "")
    }

    /// 等修饰键松开。
    ///
    /// "稳定"这个条件是在滤掉松键途中的一瞬（全松的路径会经过 {ctrl,alt}→{ctrl}→{}，
    /// 那一瞬的 ctrl-only 说明用户其实在松手）。
    fn wait_modifiers(&self, attempt: u32, final_text: &str) -> ModState {
        let deadline = Instant::now() + MOD_WAIT_TIMEOUT;
        let mut ctrl_stable = 0;
        let mut notified = false;

        loop {
            let mods = held_modifiers();
            if mods.is_empty() {
                return ModState::Clear;
            }

            // 真的在等才提示（全松的大多数轮次零通知零打扰）：
            // 胶囊的"识别中…"实时换成"松开修饰键后粘贴"，用户看到就会松，
            // 等待实际时长随之缩短。
            if !notified {
                notified = true;
                if let Some(hub) = &self.notifier {
                    hub.publish(
                        "warning",
                        kinds::MODIFIER_WAIT,
                        "松开修饰键后自动粘贴；按住 Ctrl 也可以直接粘贴",
                        HashMap::from([(FIELD_TEXT.to_string(), final_text.to_string())]),
                    );
                }
            }

            if mods.len() == 1 && mods.contains("ctrl") {
                ctrl_stable += 1;
                if ctrl_stable >= 2 {
                    return ModState::Ctrl;
                }
            } else {
                ctrl_stable = 0;
            }

            if Instant::now() >= deadline {
                let held: Vec<&str> = mods.iter().map(|m| m.as_str()).collect();
                log().debug(format!(
                    "等修饰键松开超时(第 {attempt} 次尝试,仍按着:{})",
                    held.join(",")
                ));
                return ModState::Timeout;
            }

            std::thread::sleep(MOD_WAIT_STEP);
        }
    }

    /// 剪贴板里现在是不是我们的那份文本（读回来比对，不猜）。
    fn text_in_clipboard(&self, text: &str) -> bool {
        matches!(self.clipboard.read_text(), Ok(Some(current)) if current == text)
    }
}

impl Injector for Win32Injector {
    fn paste_text(&self, text: &str, hwnd: isize, restore: bool, trailing_space: bool) -> InjectResult {
        if text.is_empty() {
            return InjectResult {
                ok: false,
                reason: REASON_EMPTY_TEXT.to_string(),
                text_in_clipboard: false,
            };
        }

        let mut text = text.to_string();
        if trailing_space && !ends_neutral(&text) {
            text.push(' ');
        }

        // ---- 备份原剪贴板（只备份文本，**只做一次**）----
        // 必须在重试循环外：第一次尝试写过剪贴板之后，里面已经是我们的文本，
        // 循环里再备份会把它误当成"原内容"还回去。
        // "读失败"和"里面没有文本"必须分得清：读失败说明我们**不知道**原内容是什么，
        // 也就没法归还 —— 那就干脆不还，把识别结果留在剪贴板里。
        let mut original: Option<String> = None;
        if restore {
            match self.clipboard.read_text() {
                Ok(current) => original = current,
                Err(_) => log().warning(
                    "读不到原剪贴板内容(可能被别的程序占着),本次不归还,识别结果将留在剪贴板",
                ),
            }
        }

        let mut reason = REASON_EMPTY_TEXT;

        for attempt in 1..=INJECT_ATTEMPTS {
            let (delivered, published_seq, attempt_reason) = self.attempt_inject(&text, hwnd, attempt);
            reason = attempt_reason;

            if delivered {
                // 恢复原剪贴板放到后台：restore 里要等 RESTORE_SETTLE（约 1 秒）才动手，
                // 同步等它的话 UI 状态会滞后 —— 用户已经看到文字进输入框了，
                // 胶囊却还转着"识别中"。
                // 归属守卫（序号比对）在后台做完全等价：比对的是**这次成功尝试**
                // 发布时的序号，谁先检查都一样。
                //
                // original 为 None 有两种情况：配置关了归还，或者原剪贴板里确实没有文本。
                // 两种都不动 —— 识别结果留在剪贴板里，用户自己还能用。
                match original.clone() {
                    Some(original) => {
                        log().debug(format!(
                            "启动归还线程(original={} 字, seq={published_seq})",
                            original.chars().count()
                        ));
                        let clipboard = Arc::clone(&self.clipboard);
                        let written = text.clone();
                        std::thread::spawn(move || {
                            restore_original(clipboard, original, written, published_seq)
                        });
                    }
                    None => log().debug("不归还:原内容为 null"),
                }

                return InjectResult {
                    ok: true,
                    reason: String::new(),
                    text_in_clipboard: true,
                };
            }

            if reason == REASON_MODIFIER_TIMEOUT {
                // 等键超时不重试：修饰键不会因为重试而松开，再等 2.5s×N 只是拖时间。
                // 文字已在剪贴板里（写板在等键之前），直接如实上报。
                log().warning(format!(
                    "修饰键 {:.1}s 未松开,放弃自动粘贴(文本已在剪贴板)",
                    MOD_WAIT_TIMEOUT.as_secs_f64()
                ));
                let in_clipboard = self.text_in_clipboard(&text);
                return InjectResult {
                    ok: false,
                    reason: reason.to_string(),
                    text_in_clipboard: in_clipboard,
                };
            }

            if attempt < INJECT_ATTEMPTS {
                log().info(format!(
                    "注入未送达(第 {attempt}/{INJECT_ATTEMPTS} 次尝试),{}ms 后重试",
                    INJECT_RETRY_DELAY.as_millis()
                ));
                std::thread::sleep(INJECT_RETRY_DELAY);
            }
        }

        // 失败时的实况：剪贴板里到底有没有我们的那份文本 —— **读回比对**，不猜。
        // 这一句决定了上层能不能说"按 Ctrl+V 就能拿到"。
        let in_clipboard = self.text_in_clipboard(&text);
        log().warning(format!(
            "注入重试 {INJECT_ATTEMPTS} 次仍未送达({reason}),识别结果{}",
            if in_clipboard {
                "保留在剪贴板里"
            } else {
                "没能写进剪贴板"
            }
        ));
        InjectResult {
            ok: false,
            reason: reason.to_string(),
            text_in_clipboard: in_clipboard,
        }
    }

    fn foreground_window(&self) -> isize {
        foreground_window()
    }

    fn restore_foreground(&self, hwnd: isize) -> bool {
        restore_foreground(hwnd)
    }

    fn held_modifiers(&self) -> HashSet<String> {
        held_modifiers()
    }
}

/// 文本结尾已经是"天然的停顿"了吗（不需要再补空格）。
///
/// 逐字对齐 C# 版：空格 / 换行 / 中文句号 / 感叹号 / 问号 / 中文逗号。
fn ends_neutral(text: &str) -> bool {
    const TAILS: [&str; 6] = [" ", "\n", "。", "!", "?", "，"];
    TAILS.iter().any(|tail| text.ends_with(tail))
}

/// 剪贴板层的原因码 → 注入层的原因码。
fn map_clipboard_reason(clipboard_reason: &str) -> &'static str {
    match clipboard_reason {
        WRITE_REASON_OPEN_FAILED => REASON_CLIPBOARD_OPEN_FAILED,
        WRITE_REASON_WRITE_FAILED => REASON_CLIPBOARD_WRITE_FAILED,
        WRITE_REASON_VERIFY_FAILED => REASON_CLIPBOARD_VERIFY_FAILED,
        _ => REASON_CLIPBOARD_WRITE_FAILED,
    }
}

/// 把原剪贴板还回去 —— 但只在它还是"我们写的那份"时才还。
fn restore_original(
    clipboard: Arc<dyn Clipboard>,
    original: String,
    written: String,
    published_seq: u32,
) {
    std::thread::sleep(RESTORE_SETTLE);

    let current_seq = clipboard.sequence_number();
    log().debug(format!("归还检查: 当前序号={current_seq} 发布序号={published_seq}"));
    if current_seq != published_seq {
        // 序号变了 = 有人在这期间动过剪贴板（多半是用户复制了新内容）。
        // 用户的新内容优先，我们的文本让位 —— 但**不覆盖**它。
        log().info("剪贴板在这期间被改动,放弃恢复(用户的新内容优先)");
        return;
    }

    match clipboard.read_text() {
        Ok(Some(current)) if current == written => {}
        Ok(_) => {
            log().info("剪贴板内容已不是我们写入的,放弃恢复");
            return;
        }
        Err(e) => {
            log().debug(format!("读取剪贴板失败: {e}"));
            return;
        }
    }

    if !clipboard.write_text(&original).ok {
        log().debug("恢复剪贴板失败");
    }
}

/// 当前前台窗口句柄。
fn foreground_window() -> isize {
    // SAFETY: 无参数、无副作用的查询；拿不到前台窗口时返回空句柄。
    unsafe { GetForegroundWindow() }.0 as isize
}

/// 把焦点还给指定窗口。
///
/// `AttachThreadInput` 是关键：不挂线程的话 `SetForegroundWindow` 在后台线程调用时
/// 经常失败（Windows 的前台锁策略）。挂载**必须成对解绑**。
fn restore_foreground(hwnd: isize) -> bool {
    if hwnd == 0 {
        return false;
    }

    let target = HWND(hwnd as *mut c_void);
    // SAFETY: 纯线程查询。
    let cur_thread = unsafe { GetCurrentThreadId() };

    let mut attached: Vec<u32> = Vec::new();
    for win in [foreground_window(), hwnd] {
        if win == 0 {
            continue;
        }

        // SAFETY: 句柄可能已经失效，但 GetWindowThreadProcessId 对无效句柄只返回 0。
        let tid = unsafe { GetWindowThreadProcessId(HWND(win as *mut c_void), None) };
        if tid != 0 && tid != cur_thread && !attached.contains(&tid) {
            // SAFETY: 线程 id 来自系统查询；挂载失败最多返回 FALSE（只记不报，
            // 后面照样成对解绑）。
            let _ = unsafe { AttachThreadInput(tid, cur_thread, true) };
            // 无论挂上没挂上都记下来 —— 解绑是成对的，没挂上时再解一次也无害。
            attached.push(tid);
        }
    }

    // SAFETY: target 可能是无效句柄，SetForegroundWindow 只会返回 FALSE。
    let ok = unsafe { SetForegroundWindow(target) }.as_bool();

    for tid in attached {
        // SAFETY: 与上面的挂载成对；不解绑的话两条线程的输入队列会一直连着，
        // 用户的键盘状态会被我们拖着走。
        let _ = unsafe { AttachThreadInput(tid, cur_thread, false) };
    }

    ok
}

/// 此刻正按着的修饰键集合（`"ctrl"` / `"alt"` / `"shift"` / `"win"`）。
///
/// 注入的"等松键"策略需要知道**具体是谁**按着：只剩 Ctrl 时可以顺势只补一个 V
/// （用户的 Ctrl + 我们的 V = 粘贴），Alt/Shift 按着时发什么都不是普通粘贴。
fn held_modifiers() -> HashSet<String> {
    let mut mods = HashSet::new();
    if key_is_down(VK_CONTROL) {
        mods.insert("ctrl".to_string());
    }
    if key_is_down(VK_MENU) {
        mods.insert("alt".to_string());
    }
    if key_is_down(VK_SHIFT) {
        mods.insert("shift".to_string());
    }
    if key_is_down(VK_LWIN) || key_is_down(VK_RWIN) {
        mods.insert("win".to_string());
    }
    mods
}

/// 某个键当前是否被按住。
fn key_is_down(vk: VIRTUAL_KEY) -> bool {
    // SAFETY: 纯查询，无副作用。
    let state = unsafe { GetAsyncKeyState(vk.0 as i32) };
    // 最高位（0x8000）= 当前按下。按 u16 看位：返回值是 i16，直接跟 0x8000 字面量比会越界。
    (state as u16 & 0x8000) != 0
}

/// 模拟 Ctrl+V，返回**实际投递**的事件数（4 = 全部成功）。
///
/// 用 `SendInput` 而不是 `keybd_event`：后者投递成功与否完全不可知，被 UIPI 拦掉时
/// 也照样"成功"，表现出来就是"按了热键没反应"。
///
/// 投递不全时**只补发抬起事件**，绝不重贴：重贴会造成重复文本。
fn send_ctrl_v() -> u32 {
    let keys = [
        make_key(VK_CONTROL, false),
        make_key(VK_V, false),
        make_key(VK_V, true),
        make_key(VK_CONTROL, true),
    ];

    // SAFETY: keys 是合法的 INPUT 数组；cbSize 必须传 sizeof(INPUT)，传错会直接失败。
    let sent = unsafe { SendInput(&keys, size_of::<INPUT>() as i32) };

    if (sent as usize) < keys.len() {
        // 只把**确实按下过**的键抬起来：索引 0 = Ctrl↓，索引 1 = V↓
        let mut release = Vec::new();
        if sent >= 2 {
            release.push(make_key(VK_V, true));
        }
        if sent >= 1 {
            release.push(make_key(VK_CONTROL, true));
        }
        if !release.is_empty() {
            // SAFETY: 同上。
            unsafe { SendInput(&release, size_of::<INPUT>() as i32) };
        }
    }

    sent
}

/// 只发 V↓/V↑（不带 Ctrl），返回实际投递数（2 = 全部成功）。
///
/// 用在"用户自己按住 Ctrl、我们顺势补 V"的路径 —— Ctrl 是用户手指按着的，状态真实
/// 存在；我们**绝不能替他发 Ctrl↓/Ctrl↑**：合成的 Ctrl↓ 会跟物理按键状态打架，
/// 合成的 Ctrl↑ 会打断他继续按住的本意。
fn send_v() -> u32 {
    let keys = [make_key(VK_V, false), make_key(VK_V, true)];

    // SAFETY: 同 send_ctrl_v。
    let sent = unsafe { SendInput(&keys, size_of::<INPUT>() as i32) };

    if sent > 0 && (sent as usize) < keys.len() {
        // V↓ 投出去了但 V↑ 没有：补抬，别留一个"按住的 V"
        let ups = [make_key(VK_V, true)];
        // SAFETY: 同上。
        unsafe { SendInput(&ups, size_of::<INPUT>() as i32) };
    }

    sent
}

/// 造一个键盘事件（`wScan = 0`，按**虚拟键码**走）。
///
/// 显式虚拟键码 + 不设 `KEYEVENTF_SCANCODE`：扫描码路径会受键盘布局 / IME 影响，
/// 布局一变扫描码就对不上，按出来的根本不是 V。
fn make_key(vk: VIRTUAL_KEY, up: bool) -> INPUT {
    let ki = KEYBDINPUT {
        wVk: vk,
        wScan: 0,
        dwFlags: if up {
            KEYEVENTF_KEYUP
        } else {
            KEYBD_EVENT_FLAGS(0)
        },
        time: 0,
        dwExtraInfo: 0,
    };

    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 { ki },
    }
}
